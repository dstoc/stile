use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use serde_json::{Value, json};
use wayland_client::protocol::wl_output::{Transform, WlOutput};
use wayland_client::{Proxy, QueueHandle, WEnum};

use crate::command::{OutputConfigPatch, OutputModeSpec, OutputTransform, PowerMode};
use crate::model::query::EffectiveOutputInfo;
use crate::protocol::wlr_output_management::zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1;
use crate::protocol::wlr_output_management::zwlr_output_configuration_v1::{
    self, ZwlrOutputConfigurationV1,
};
use crate::protocol::wlr_output_management::zwlr_output_head_v1::{
    self, AdaptiveSyncState, ZwlrOutputHeadV1,
};
use crate::protocol::wlr_output_management::zwlr_output_manager_v1::{self, ZwlrOutputManagerV1};
use crate::protocol::wlr_output_management::zwlr_output_mode_v1::{self, ZwlrOutputModeV1};
use crate::protocol::wlr_output_power_management::zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1;
use crate::protocol::wlr_output_power_management::zwlr_output_power_v1::{
    self, Mode as WlrPowerMode, ZwlrOutputPowerV1,
};
use crate::river::RiverApp;

#[derive(Debug, Default)]
pub struct WlrHeadInfo {
    name: Option<String>,
    observed: OutputConfigPatch,
    description: String,
    current_mode: Option<ZwlrOutputModeV1>,
    modes: HashMap<ZwlrOutputModeV1, OutputModeSpec>,
}

impl WlrHeadInfo {
    fn current_mode(&self) -> Option<(&ZwlrOutputModeV1, &OutputModeSpec)> {
        self.modes.get_key_value(self.current_mode.as_ref()?)
    }
}

#[derive(Debug)]
pub struct PendingOutputBatch {
    pub ipc_reply: Option<super::ReplyTo>,
    pub patches: Vec<OutputConfigPatch>,
    pub testing: bool,
    pub record_overrides: bool,
}

#[derive(Default)]
pub struct OutputController {
    pub manager: Option<ZwlrOutputManagerV1>,
    pub power_manager: Option<ZwlrOutputPowerManagerV1>,
    pub serial: Option<u32>,
    pub heads: HashMap<ZwlrOutputHeadV1, WlrHeadInfo>,
    pub power_objs: HashMap<u32, (ZwlrOutputPowerV1, bool)>,
    pub session_overrides: BTreeMap<String, OutputConfigPatch>,
    pub pending_batch: Option<PendingOutputBatch>,
    pub defaults_pending: bool,
}

impl OutputController {
    pub fn bind_power_for_wl_output(
        &mut self,
        wl_global_name: u32,
        wl_out: &WlOutput,
        qh: &QueueHandle<RiverApp>,
    ) {
        if let Some(pm) = &self.power_manager
            && !self.power_objs.contains_key(&wl_global_name)
        {
            let pwr = pm.get_output_power(wl_out, qh, wl_global_name);
            self.power_objs.insert(wl_global_name, (pwr, true));
        }
    }

    pub fn effective_outputs(
        &self,
        wl_outputs: &HashMap<u32, (WlOutput, Option<String>)>,
        logical_outputs: &BTreeMap<u64, crate::model::OutputState>,
    ) -> Vec<EffectiveOutputInfo> {
        let mut out: Vec<EffectiveOutputInfo> = self
            .heads
            .values()
            .filter_map(|h| {
                let name = h.name.as_ref()?;
                let mut layout = h.observed.clone();
                layout.name.clone_from(name);
                layout.enabled.get_or_insert(true);
                layout.position.get_or_insert([0, 0]);
                layout.scale.get_or_insert(1.0);
                layout.transform.get_or_insert(OutputTransform::Normal);
                layout.adaptive_sync.get_or_insert(false);
                layout.mode = Some(
                    h.current_mode()
                        .map(|(_, mode)| mode.clone())
                        .or_else(|| {
                            let out = logical_outputs.values().find(|lo| lo.name == layout.name)?;
                            Some(OutputModeSpec {
                                width: out.full_rect.width,
                                height: out.full_rect.height,
                                refresh_mhz: 0,
                            })
                        })
                        .unwrap_or_default(),
                );
                let power_on = wl_outputs
                    .iter()
                    .find(|(_, (_, name))| name.as_ref() == Some(&layout.name))
                    .and_then(|(id, _)| self.power_objs.get(id))
                    .is_none_or(|(_, on)| *on);
                Some(EffectiveOutputInfo {
                    layout,
                    description: h.description.clone(),
                    power_on,
                    modes: h.modes.values().cloned().collect(),
                })
            })
            .collect();
        out.sort_by(|a, b| a.layout.name.cmp(&b.layout.name));
        out
    }

    pub fn set_power(&mut self, wl_global_name: u32, mode: PowerMode) -> Result<bool, String> {
        let Some((pwr, on)) = self.power_objs.get_mut(&wl_global_name) else {
            return Err("output power management is unavailable for target output".into());
        };
        let want_on = mode == PowerMode::On;
        if *on == want_on {
            return Ok(false);
        }
        pwr.set_mode(if want_on {
            WlrPowerMode::On
        } else {
            WlrPowerMode::Off
        });
        *on = want_on;
        Ok(true)
    }

    pub fn start_configure(
        &mut self,
        mut patches: Vec<OutputConfigPatch>,
        ipc_reply: Option<super::ReplyTo>,
        record_overrides: bool,
        xwayland_enabled: bool,
        qh: &QueueHandle<RiverApp>,
    ) -> Result<(), String> {
        if self.pending_batch.is_some() {
            return Err("another output configuration transaction is already in flight".into());
        }
        crate::config::validate_output_patches(&patches)?;
        for patch in &mut patches {
            if let Some(previous) = self.session_overrides.get(&patch.name) {
                patch.inherit(previous);
            }
        }
        self.build_wlr_config(&patches, xwayland_enabled, qh)?
            .test();
        self.pending_batch = Some(PendingOutputBatch {
            ipc_reply,
            patches,
            testing: true,
            record_overrides,
        });
        Ok(())
    }

    fn build_wlr_config(
        &self,
        patches: &[OutputConfigPatch],
        xwayland_enabled: bool,
        qh: &QueueHandle<RiverApp>,
    ) -> Result<ZwlrOutputConfigurationV1, String> {
        let mgr = self
            .manager
            .as_ref()
            .ok_or("zwlr_output_manager_v1 is not advertised")?;
        let serial = self
            .serial
            .ok_or("output manager has not completed initial discovery")?;
        let mut requested: BTreeMap<_, _> = patches.iter().map(|p| (p.name.as_str(), p)).collect();
        let mut disabled = Vec::new();
        let mut enabled = Vec::new();
        let mut origin = [0, 0];
        for (proxy, head) in &self.heads {
            let Some(name) = &head.name else {
                continue;
            };
            let proposal = requested
                .remove(name.as_str())
                .or_else(|| self.session_overrides.get(name));
            let mut layout = proposal.cloned().unwrap_or_default();
            let requested_vrr = layout.adaptive_sync;
            layout.inherit(&head.observed);
            let advertised = if let Some(spec) = &layout.mode {
                let found = head
                    .modes
                    .iter()
                    .find(|(_, mode)| *mode == spec)
                    .map(|(proxy, _)| proxy);
                if found.is_none() && !head.modes.is_empty() {
                    return Err(format!(
                        "unsupported mode {}x{}@{}mHz for output '{name}'",
                        spec.width, spec.height, spec.refresh_mhz
                    ));
                }
                found
            } else {
                head.current_mode().map(|(proxy, spec)| {
                    layout.mode = Some(spec.clone());
                    proxy
                })
            };
            if requested_vrr.is_some() && mgr.version() < 4 {
                return Err("adaptive_sync requires zwlr_output_manager_v1 version 4".into());
            }
            if layout.enabled == Some(false) {
                disabled.push(proxy);
                continue;
            }
            let [x, y] = layout.position.unwrap_or_default();
            origin = [origin[0].min(x), origin[1].min(y)];
            layout.adaptive_sync = requested_vrr;
            enabled.push((proxy, layout, advertised));
        }
        if let Some((name, _)) = requested.first_key_value() {
            return Err(format!("unknown output '{name}'"));
        }
        if enabled.is_empty() {
            return Err("refusing configuration that disables the last enabled output".into());
        }
        // Normalize every position before creating the protocol configuration.
        for (_, layout, _) in &mut enabled {
            let pos = layout.position.get_or_insert([0, 0]);
            for (coord, base) in pos.iter_mut().zip(origin) {
                *coord = coord
                    .checked_sub(base)
                    .ok_or("normalized output position exceeds i32 bounds")?;
            }
            let (w, h) = layout
                .mode
                .as_ref()
                .map_or((1920, 1080), |m| (m.width, m.height));
            if xwayland_enabled
                && (pos[0].saturating_add(w) > i32::from(i16::MAX)
                    || pos[1].saturating_add(h) > i32::from(i16::MAX))
            {
                return Err("normalized output coordinates exceed Xwayland i16 bounds".into());
            }
        }
        let cfg = mgr.create_configuration(serial, qh, ());
        for proxy in disabled {
            cfg.disable_head(proxy);
        }
        for (proxy, layout, advertised) in enabled {
            let ch = cfg.enable_head(proxy, qh, ());
            if let Some(mode) = advertised {
                ch.set_mode(mode);
            } else if let Some(m) = layout.mode {
                ch.set_custom_mode(m.width, m.height, m.refresh_mhz);
            }
            let [x, y] = layout.position.unwrap_or_default();
            ch.set_position(x, y);
            ch.set_transform(to_wl_transform(
                layout.transform.unwrap_or(OutputTransform::Normal),
            ));
            ch.set_scale(layout.scale.unwrap_or(1.0));
            if let Some(vrr) = layout.adaptive_sync {
                ch.set_adaptive_sync(if vrr {
                    AdaptiveSyncState::Enabled
                } else {
                    AdaptiveSyncState::Disabled
                });
            }
        }
        Ok(cfg)
    }
}

pub fn to_wl_transform(t: OutputTransform) -> Transform {
    Transform::try_from(t as u32).expect("OutputTransform variants use wl_output discriminants")
}

pub fn from_wl_transform(t: Transform) -> OutputTransform {
    match t {
        Transform::_90 => OutputTransform::Rotate90,
        Transform::_180 => OutputTransform::Rotate180,
        Transform::_270 => OutputTransform::Rotate270,
        Transform::Flipped => OutputTransform::Flipped,
        Transform::Flipped90 => OutputTransform::Flipped90,
        Transform::Flipped180 => OutputTransform::Flipped180,
        Transform::Flipped270 => OutputTransform::Flipped270,
        _ => OutputTransform::Normal,
    }
}

impl RiverApp {
    fn finish_output_batch(
        &mut self,
        mut batch: PendingOutputBatch,
        event: zwlr_output_configuration_v1::Event,
    ) {
        use zwlr_output_configuration_v1::Event as E;
        let rejected = match event {
            E::Succeeded if batch.testing => {
                match self.output_ctl.build_wlr_config(
                    &batch.patches,
                    self.caps.xwayland_enabled,
                    &self.qh,
                ) {
                    Ok(cfg) => {
                        cfg.apply();
                        batch.testing = false;
                        self.output_ctl.pending_batch = Some(batch);
                    }
                    Err(msg) => {
                        if let Some(to) = batch.ipc_reply {
                            self.reply(to, Err(("output_config_failed", msg)));
                        }
                    }
                }
                return;
            }
            E::Succeeded => {
                if batch.record_overrides {
                    self.output_ctl
                        .session_overrides
                        .extend(batch.patches.into_iter().map(|p| (p.name.clone(), p)));
                }
                None
            }
            E::Failed => Some("failed"),
            E::Cancelled => Some("cancelled"),
            _ => return,
        };
        let Some(to) = batch.ipc_reply else {
            return;
        };
        let outputs: Value = self
            .output_ctl
            .effective_outputs(&self.wl_outputs, &self.state.outputs)
            .into_iter()
            .map(|o| {
                let mut layout = o.layout;
                if rejected.is_some() {
                    layout.mode = None;
                }
                json!(layout)
            })
            .collect();
        let result = match rejected {
            Some(kind) => Err((
                "output_config_rejected",
                format!("output configuration {kind}; surviving effective outputs: {outputs}"),
            )),
            None => Ok(json!({"changed":true,"outputs":outputs})),
        };
        self.reply(to, result);
    }

    pub(crate) fn apply_output_defaults(&mut self) {
        let ctl = &mut self.output_ctl;
        if ctl.defaults_pending && ctl.pending_batch.is_none() && ctl.serial.is_some() {
            ctl.defaults_pending = false;
            if let Err(e) = ctl.start_configure(
                self.state.config.raw.outputs.clone(),
                None,
                false,
                self.caps.xwayland_enabled,
                &self.qh,
            ) {
                tracing::warn!("could not apply configured outputs: {e}");
            }
        }
    }
}

river_dispatch!(ZwlrOutputManagerV1, (), |state, _p, event, _d, _qh| {
    match event {
        zwlr_output_manager_v1::Event::Head { head } => {
            state.output_ctl.heads.entry(head).or_default();
        }
        zwlr_output_manager_v1::Event::Done { serial } => {
            state.output_ctl.serial = Some(serial);
            state.apply_output_defaults();
        }
        _ => {}
    }
}, children: [
    zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
]);

river_dispatch!(ZwlrOutputHeadV1, (), |state, proxy, event, _d, _qh| {
    if let zwlr_output_head_v1::Event::Finished = event {
        state.output_ctl.heads.remove(proxy);
        if proxy.version() >= 3 { proxy.release(); }
        return;
    }

    let Some(head) = state.output_ctl.heads.get_mut(proxy) else {
        return;
    };
    match event {
        zwlr_output_head_v1::Event::Name { name } => head.name = Some(name),
        zwlr_output_head_v1::Event::Description { description } => {
            head.description = description;
        }
        zwlr_output_head_v1::Event::Mode { mode } => {
            let owner = mode.data::<OnceLock<ZwlrOutputHeadV1>>().expect("mode registered with owner data");
            let _ = owner.set(proxy.clone());
            head.modes.entry(mode).or_default();
        }
        zwlr_output_head_v1::Event::Enabled { enabled } => head.observed.enabled = Some(enabled != 0),
        zwlr_output_head_v1::Event::CurrentMode { mode } => head.current_mode = Some(mode),
        zwlr_output_head_v1::Event::Position { x, y } => head.observed.position = Some([x, y]),
        zwlr_output_head_v1::Event::Transform {
            transform: WEnum::Value(t),
        } => {
            head.observed.transform = Some(from_wl_transform(t));
        }
        zwlr_output_head_v1::Event::Scale { scale } => head.observed.scale = Some(scale),
        zwlr_output_head_v1::Event::AdaptiveSync {
            state: WEnum::Value(s),
        } => {
            head.observed.adaptive_sync = Some(matches!(s, AdaptiveSyncState::Enabled));
        }
        _ => {}
    }
}, children: [
    zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, OnceLock::<ZwlrOutputHeadV1>::new()),
]);

river_dispatch!(
    ZwlrOutputModeV1,
    OnceLock<ZwlrOutputHeadV1>,
    |state, proxy, event, owner, _qh| {
        use zwlr_output_mode_v1::Event as E;
        let Some(head) = owner
            .get()
            .and_then(|id| state.output_ctl.heads.get_mut(id))
        else {
            return;
        };
        let modes = &mut head.modes;
        let Some(m) = modes.get_mut(proxy) else {
            return;
        };
        match event {
            E::Size { width, height } => {
                m.width = width;
                m.height = height;
            }
            E::Refresh { refresh } => m.refresh_mhz = refresh,
            E::Finished => {
                modes.remove(proxy);
                if proxy.version() >= 3 {
                    proxy.release();
                }
            }
            _ => {}
        }
    }
);

river_dispatch!(
    ZwlrOutputConfigurationV1,
    (),
    |state, proxy, event, _d, _qh| {
        proxy.destroy();
        if let Some(batch) = state.output_ctl.pending_batch.take() {
            state.finish_output_batch(batch, event);
            state.apply_output_defaults();
        }
    }
);

river_dispatch!(
    ZwlrOutputPowerV1,
    u32,
    |state, _p, event, wl_global, _qh| {
        if let zwlr_output_power_v1::Event::Mode {
            mode: WEnum::Value(m),
        } = event
            && let Some((_, on)) = state.output_ctl.power_objs.get_mut(wl_global)
        {
            *on = matches!(m, WlrPowerMode::On);
        }
    }
);

wayland_client::delegate_noop!(RiverApp: ignore ZwlrOutputConfigurationHeadV1);
wayland_client::delegate_noop!(RiverApp: ignore ZwlrOutputPowerManagerV1);
