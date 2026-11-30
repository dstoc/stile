use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_output::Transform;
use wayland_client::{Proxy, QueueHandle, WEnum};

use crate::command::{
    OutputConfigPatch, OutputModeSpec, OutputTransform, PowerMode, ResponseEnvelope,
};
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

#[derive(Debug, Clone)]
pub struct WlrModeInfo {
    pub proxy: ZwlrOutputModeV1,
    pub spec: OutputModeSpec,
    pub preferred: bool,
}

#[derive(Debug)]
pub struct WlrHeadInfo {
    pub proxy: ZwlrOutputHeadV1,
    pub name: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub current_mode: Option<ObjectId>,
    pub modes: HashMap<ObjectId, WlrModeInfo>,
    pub position: [i32; 2],
    pub transform: OutputTransform,
    pub scale: f64,
    pub adaptive_sync: bool,
}

impl WlrHeadInfo {
    fn new(proxy: ZwlrOutputHeadV1) -> Self {
        Self {
            proxy,
            name: None,
            description: None,
            enabled: true,
            current_mode: None,
            modes: HashMap::new(),
            position: [0, 0],
            transform: OutputTransform::Normal,
            scale: 1.0,
            adaptive_sync: false,
        }
    }
}

#[derive(Debug)]
pub struct PendingOutputBatch {
    pub ipc_reply: Option<(u64, u64)>,
    pub patches: Vec<OutputConfigPatch>,
    pub testing: bool,
    pub record_overrides: bool,
}

#[derive(Default)]
pub struct OutputController {
    pub manager: Option<ZwlrOutputManagerV1>,
    pub power_manager: Option<ZwlrOutputPowerManagerV1>,
    pub serial: Option<u32>,
    pub heads: HashMap<ObjectId, WlrHeadInfo>,
    pub mode_to_head: HashMap<ObjectId, ObjectId>,
    pub power_objs: HashMap<u32, (ZwlrOutputPowerV1, bool)>,
    pub session_overrides: BTreeMap<String, OutputConfigPatch>,
    pub pending_batch: Option<PendingOutputBatch>,
    pub defaults_pending: bool,
}

impl OutputController {
    pub fn bind_power_for_wl_output(
        &mut self,
        wl_global_name: u32,
        wl_out: &wayland_client::protocol::wl_output::WlOutput,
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
        wl_outputs: &HashMap<
            u32,
            (
                wayland_client::protocol::wl_output::WlOutput,
                Option<String>,
            ),
        >,
        logical_outputs: &BTreeMap<u64, crate::model::OutputState>,
    ) -> Vec<EffectiveOutputInfo> {
        let mut out: Vec<EffectiveOutputInfo> = self
            .heads
            .values()
            .filter_map(|h| {
                let name = h.name.clone()?;
                let mode = h
                    .current_mode
                    .as_ref()
                    .and_then(|mid| h.modes.get(mid))
                    .map(|m| (m.spec.width, m.spec.height, m.spec.refresh_mhz))
                    .or_else(|| {
                        logical_outputs
                            .values()
                            .find(|lo| lo.name == name)
                            .map(|lo| (lo.full_rect.width, lo.full_rect.height, 0))
                    })
                    .unwrap_or((0, 0, 0));
                let wl_global = wl_outputs
                    .iter()
                    .find(|(_, (_, n))| n.as_deref() == Some(name.as_str()))
                    .map(|(&g, _)| g);
                let power_on = wl_global
                    .and_then(|g| self.power_objs.get(&g))
                    .map(|(_, on)| *on)
                    .unwrap_or(true);
                Some(EffectiveOutputInfo {
                    name,
                    description: h.description.clone().unwrap_or_default(),
                    enabled: h.enabled,
                    power_on,
                    width: mode.0,
                    height: mode.1,
                    refresh_mhz: mode.2,
                    x: h.position[0],
                    y: h.position[1],
                    scale: h.scale,
                    transform: Some(h.transform),
                    adaptive_sync: h.adaptive_sync,
                    modes: h
                        .modes
                        .values()
                        .map(|m| (m.spec.width, m.spec.height, m.spec.refresh_mhz))
                        .collect(),
                })
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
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
        ipc_reply: Option<(u64, u64)>,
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
        struct EnabledHead<'a> {
            head: &'a WlrHeadInfo,
            patch: Option<&'a OutputConfigPatch>,
            advertised: Option<&'a WlrModeInfo>,
            mode: Option<&'a OutputModeSpec>,
            position: [i32; 2],
        }
        let mut disabled = Vec::new();
        let mut enabled = Vec::new();
        let mut origin = [0, 0];
        for head in self.heads.values() {
            let Some(name) = head.name.as_deref() else {
                continue;
            };
            let patch = requested
                .remove(name)
                .or_else(|| self.session_overrides.get(name));
            let requested_mode = patch.and_then(|p| p.mode.as_ref());
            let advertised = if let Some(spec) = requested_mode {
                let matched = head.modes.values().find(|m| m.spec == *spec);
                if matched.is_none() && !head.modes.is_empty() {
                    return Err(format!(
                        "unsupported mode {}x{}@{}mHz for output '{name}'",
                        spec.width, spec.height, spec.refresh_mhz
                    ));
                }
                matched
            } else {
                head.current_mode.as_ref().and_then(|id| head.modes.get(id))
            };
            if patch.and_then(|p| p.adaptive_sync).is_some() && mgr.version() < 4 {
                return Err("adaptive_sync requires zwlr_output_manager_v1 version 4".into());
            }
            if !patch.and_then(|p| p.enabled).unwrap_or(head.enabled) {
                disabled.push(&head.proxy);
                continue;
            }
            let [x, y] = patch.and_then(|p| p.position).unwrap_or(head.position);
            origin = [x.min(origin[0]), y.min(origin[1])];
            enabled.push(EnabledHead {
                head,
                patch,
                advertised,
                mode: requested_mode.or_else(|| advertised.map(|m| &m.spec)),
                position: [x, y],
            });
        }
        if let Some((name, _)) = requested.first_key_value() {
            return Err(format!("unknown output '{name}'"));
        }
        if enabled.is_empty() {
            return Err("refusing configuration that disables the last enabled output".into());
        }
        for entry in &mut enabled {
            for (coord, offset) in entry.position.iter_mut().zip(origin) {
                *coord = coord
                    .checked_sub(offset)
                    .ok_or("normalized output position exceeds i32 bounds")?;
            }
            let [x, y] = entry.position;
            let (w, h) = entry.mode.map_or((1920, 1080), |m| (m.width, m.height));
            if xwayland_enabled
                && (x.saturating_add(w) > i32::from(i16::MAX)
                    || y.saturating_add(h) > i32::from(i16::MAX))
            {
                return Err("normalized output coordinates exceed Xwayland i16 bounds".into());
            }
        }

        let cfg = mgr.create_configuration(serial, qh, ());
        for head in disabled {
            cfg.disable_head(head);
        }
        for entry in enabled {
            let (head, patch) = (entry.head, entry.patch);
            let ch = cfg.enable_head(&head.proxy, qh, ());
            if let Some(m) = entry.advertised {
                ch.set_mode(&m.proxy);
            } else if let Some(m) = entry.mode {
                ch.set_custom_mode(m.width, m.height, m.refresh_mhz);
            }
            ch.set_position(entry.position[0], entry.position[1]);
            ch.set_transform(to_wl_transform(
                patch.and_then(|p| p.transform).unwrap_or(head.transform),
            ));
            ch.set_scale(patch.and_then(|p| p.scale).unwrap_or(head.scale));
            if let Some(vrr) = patch.and_then(|p| p.adaptive_sync) {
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
    match t {
        OutputTransform::Normal => Transform::Normal,
        OutputTransform::Rotate90 => Transform::_90,
        OutputTransform::Rotate180 => Transform::_180,
        OutputTransform::Rotate270 => Transform::_270,
        OutputTransform::Flipped => Transform::Flipped,
        OutputTransform::Flipped90 => Transform::Flipped90,
        OutputTransform::Flipped180 => Transform::Flipped180,
        OutputTransform::Flipped270 => Transform::Flipped270,
    }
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
            state
                .output_ctl
                .heads
                .insert(head.id(), WlrHeadInfo::new(head));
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
    let hid = proxy.id();
    if let zwlr_output_head_v1::Event::Finished = event {
        if let Some(h) = state.output_ctl.heads.remove(&hid) {
            for mid in h.modes.keys() {
                state.output_ctl.mode_to_head.remove(mid);
            }
            if h.proxy.version() >= 3 {
                h.proxy.release();
            }
        }
        return;
    }

    let Some(head) = state.output_ctl.heads.get_mut(&hid) else {
        return;
    };
    match event {
        zwlr_output_head_v1::Event::Name { name } => head.name = Some(name),
        zwlr_output_head_v1::Event::Description { description } => {
            head.description = Some(description);
        }
        zwlr_output_head_v1::Event::Mode { mode } => {
            let mid = mode.id();
            head.modes.insert(
                mid.clone(),
                WlrModeInfo {
                    proxy: mode,
                    spec: OutputModeSpec::default(),
                    preferred: false,
                },
            );
            state.output_ctl.mode_to_head.insert(mid, hid);
        }
        zwlr_output_head_v1::Event::Enabled { enabled } => head.enabled = enabled != 0,
        zwlr_output_head_v1::Event::CurrentMode { mode } => head.current_mode = Some(mode.id()),
        zwlr_output_head_v1::Event::Position { x, y } => head.position = [x, y],
        zwlr_output_head_v1::Event::Transform {
            transform: WEnum::Value(t),
        } => {
            head.transform = from_wl_transform(t);
        }
        zwlr_output_head_v1::Event::Scale { scale } => head.scale = scale,
        zwlr_output_head_v1::Event::AdaptiveSync {
            state: WEnum::Value(s),
        } => {
            head.adaptive_sync = matches!(s, AdaptiveSyncState::Enabled);
        }
        _ => {}
    }
}, children: [
    zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
]);

river_dispatch!(ZwlrOutputModeV1, (), |state, proxy, event, _d, _qh| {
    let mid = proxy.id();
    let Some(hid) = state.output_ctl.mode_to_head.get(&mid).cloned() else {
        return;
    };
    let Some(head) = state.output_ctl.heads.get_mut(&hid) else {
        return;
    };
    match event {
        zwlr_output_mode_v1::Event::Size { width, height } => {
            if let Some(m) = head.modes.get_mut(&mid) {
                m.spec.width = width;
                m.spec.height = height;
            }
        }
        zwlr_output_mode_v1::Event::Refresh { refresh } => {
            if let Some(m) = head.modes.get_mut(&mid) {
                m.spec.refresh_mhz = refresh;
            }
        }
        zwlr_output_mode_v1::Event::Preferred => {
            if let Some(m) = head.modes.get_mut(&mid) {
                m.preferred = true;
            }
        }
        zwlr_output_mode_v1::Event::Finished => {
            state.output_ctl.mode_to_head.remove(&mid);
            if let Some(m) = head.modes.remove(&mid)
                && m.proxy.version() >= 3
            {
                m.proxy.release();
            }
        }
        _ => {}
    }
});

river_dispatch!(
    ZwlrOutputConfigurationV1,
    (),
    |state, proxy, event, _d, _qh| {
        proxy.destroy();
        let Some(mut batch) = state.output_ctl.pending_batch.take() else {
            return;
        };

        match event {
            zwlr_output_configuration_v1::Event::Succeeded if batch.testing => {
                match state.output_ctl.build_wlr_config(
                    &batch.patches,
                    state.caps.xwayland_enabled,
                    &state.qh,
                ) {
                    Ok(cfg) => {
                        cfg.apply();
                        batch.testing = false;
                        state.output_ctl.pending_batch = Some(batch);
                    }
                    Err(msg) => {
                        if let Some((cid, rid)) = batch.ipc_reply {
                            state.send_ipc_err(cid, rid, "output_config_failed", msg);
                        }
                    }
                }
            }
            zwlr_output_configuration_v1::Event::Succeeded => {
                if batch.record_overrides {
                    for p in batch.patches {
                        state.output_ctl.session_overrides.insert(p.name.clone(), p);
                    }
                }
                if let Some((cid, rid)) = batch.ipc_reply {
                    let eff = state
                        .output_ctl
                        .effective_outputs(&state.wl_outputs, &state.state.outputs);
                    let resp = ResponseEnvelope::ok(
                        rid,
                        &state.state.instance_id,
                        state.state.revision,
                        json!({ "changed": true, "outputs": eff.iter().map(|o| json!({
                        "name": o.name, "enabled": o.enabled, "position": [o.x, o.y],
                        "mode": { "width": o.width, "height": o.height, "refresh_mhz": o.refresh_mhz },
                        "scale": o.scale, "transform": o.transform, "adaptive_sync": o.adaptive_sync
                    })).collect::<Vec<_>>() }),
                    );
                    state.ipc.send_response(cid, &resp);
                }
            }
            zwlr_output_configuration_v1::Event::Failed
            | zwlr_output_configuration_v1::Event::Cancelled => {
                let kind = if matches!(event, zwlr_output_configuration_v1::Event::Cancelled) {
                    "cancelled"
                } else {
                    "failed"
                };
                if let Some((cid, rid)) = batch.ipc_reply {
                    let eff = state
                        .output_ctl
                        .effective_outputs(&state.wl_outputs, &state.state.outputs);
                    let resp = ResponseEnvelope::err(
                        rid,
                        &state.state.instance_id,
                        state.state.revision,
                        "output_config_rejected",
                        Value::Object(Default::default()).to_string(),
                    );
                    let mut resp = resp;
                    resp.error.as_mut().unwrap().message = format!(
                    "output configuration {kind}; surviving effective outputs: {}",
                    serde_json::to_string(&eff.iter().map(|o| json!({
                        "name": o.name, "enabled": o.enabled, "position": [o.x, o.y],
                        "scale": o.scale, "transform": o.transform, "adaptive_sync": o.adaptive_sync
                    })).collect::<Vec<_>>())
                    .unwrap_or_default()
                );
                    state.ipc.send_response(cid, &resp);
                }
            }
            _ => {}
        }
        state.apply_output_defaults();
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
