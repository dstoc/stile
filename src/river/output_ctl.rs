use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value, json};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_output::Transform;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};

use crate::command::{OutputConfigPatch, OutputTransform, PowerMode, ResponseEnvelope};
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
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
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
    pub position: (i32, i32),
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
            position: (0, 0),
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
    pub config_proxy: Option<ZwlrOutputConfigurationV1>,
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
    pub startup_defaults_pending: bool,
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
                    .map(|m| (m.width, m.height, m.refresh_mhz))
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
                    x: h.position.0,
                    y: h.position.1,
                    scale: h.scale,
                    transform: Some(h.transform),
                    adaptive_sync: h.adaptive_sync,
                    modes: h
                        .modes
                        .values()
                        .map(|m| (m.width, m.height, m.refresh_mhz))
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
        patches: Vec<OutputConfigPatch>,
        ipc_reply: Option<(u64, u64)>,
        record_overrides: bool,
        xwayland_enabled: bool,
        qh: &QueueHandle<RiverApp>,
    ) -> Result<(), String> {
        let Some(mgr) = &self.manager else {
            return Err("zwlr_output_manager_v1 is not advertised".into());
        };
        let Some(serial) = self.serial else {
            return Err("output manager has not completed initial discovery".into());
        };
        if self.pending_batch.is_some() {
            return Err("another output configuration transaction is already in flight".into());
        }

        let mut seen = BTreeSet::new();
        for p in &patches {
            if !seen.insert(p.name.as_str()) {
                return Err(format!(
                    "duplicate output '{}' in configuration batch",
                    p.name
                ));
            }
            if let Some(s) = p.scale
                && (!s.is_finite() || s <= 0.0)
            {
                return Err(format!("output '{}': invalid scale {s}", p.name));
            }
            if let Some(m) = &p.mode
                && (m.width <= 0 || m.height <= 0 || m.refresh_mhz <= 0)
            {
                return Err(format!(
                    "output '{}': mode dimensions/refresh must be > 0",
                    p.name
                ));
            }
        }

        // Validate against currently known heads.
        let head_by_name: HashMap<&str, &WlrHeadInfo> = self
            .heads
            .values()
            .filter_map(|h| h.name.as_deref().map(|n| (n, h)))
            .collect();
        for p in &patches {
            let Some(head) = head_by_name.get(p.name.as_str()) else {
                return Err(format!("unknown output '{}'", p.name));
            };
            if let Some(m) = &p.mode
                && !head.modes.is_empty()
                && !head.modes.values().any(|hm| {
                    hm.width == m.width && hm.height == m.height && hm.refresh_mhz == m.refresh_mhz
                })
            {
                return Err(format!(
                    "unsupported mode {}x{}@{}mHz for output '{}'",
                    m.width, m.height, m.refresh_mhz, p.name
                ));
            }
            if p.adaptive_sync.is_some() && mgr.version() < 4 {
                return Err("adaptive_sync requires zwlr_output_manager_v1 version 4".into());
            }
        }

        // Ensure at least one output remains enabled.
        let patch_map: HashMap<&str, &OutputConfigPatch> =
            patches.iter().map(|p| (p.name.as_str(), p)).collect();
        let enabled_after = head_by_name
            .iter()
            .filter(|(name, h)| {
                patch_map
                    .get(*name)
                    .and_then(|p| p.enabled)
                    .unwrap_or(h.enabled)
            })
            .count();
        if enabled_after == 0 {
            return Err("refusing configuration that disables the last enabled output".into());
        }

        let cfg = self.build_wlr_config(mgr, serial, &patches, xwayland_enabled, qh)?;
        cfg.test();

        self.pending_batch = Some(PendingOutputBatch {
            ipc_reply,
            patches,
            testing: true,
            config_proxy: Some(cfg),
            record_overrides,
        });
        Ok(())
    }

    fn build_wlr_config(
        &self,
        mgr: &ZwlrOutputManagerV1,
        serial: u32,
        patches: &[OutputConfigPatch],
        xwayland_enabled: bool,
        qh: &QueueHandle<RiverApp>,
    ) -> Result<ZwlrOutputConfigurationV1, String> {
        let patch_map: HashMap<&str, &OutputConfigPatch> =
            patches.iter().map(|p| (p.name.as_str(), p)).collect();

        // Compute normalized positions across all enabled heads.
        struct ResolvedHead<'a> {
            head: &'a WlrHeadInfo,
            enabled: bool,
            pos: (i32, i32),
            scale: f64,
            transform: OutputTransform,
            adaptive_sync: Option<bool>,
            mode_patch: Option<crate::command::OutputModeSpec>,
            size_est: (i32, i32),
        }

        let mut resolved = Vec::new();
        for head in self.heads.values() {
            let Some(name) = head.name.as_deref() else {
                continue;
            };
            let override_patch = self.session_overrides.get(name);
            let req_patch = patch_map.get(name).copied();
            let merged_enabled = req_patch
                .and_then(|p| p.enabled)
                .or_else(|| override_patch.and_then(|p| p.enabled))
                .unwrap_or(head.enabled);
            let pos = req_patch
                .and_then(|p| p.position)
                .or_else(|| override_patch.and_then(|p| p.position))
                .map(|[x, y]| (x, y))
                .unwrap_or(head.position);
            let scale = req_patch
                .and_then(|p| p.scale)
                .or_else(|| override_patch.and_then(|p| p.scale))
                .unwrap_or(head.scale);
            let transform = req_patch
                .and_then(|p| p.transform)
                .or_else(|| override_patch.and_then(|p| p.transform))
                .unwrap_or(head.transform);
            let adaptive_sync = req_patch
                .and_then(|p| p.adaptive_sync)
                .or_else(|| override_patch.and_then(|p| p.adaptive_sync));
            let mode_patch = req_patch
                .and_then(|p| p.mode.clone())
                .or_else(|| override_patch.and_then(|p| p.mode.clone()));
            let size_est = mode_patch
                .as_ref()
                .map(|m| (m.width, m.height))
                .or_else(|| {
                    head.current_mode
                        .as_ref()
                        .and_then(|mid| head.modes.get(mid))
                        .map(|m| (m.width, m.height))
                })
                .unwrap_or((1920, 1080));
            resolved.push(ResolvedHead {
                head,
                enabled: merged_enabled,
                pos,
                scale,
                transform,
                adaptive_sync,
                mode_patch,
                size_est,
            });
        }

        let min_x = resolved
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.pos.0)
            .min()
            .unwrap_or(0);
        let min_y = resolved
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.pos.1)
            .min()
            .unwrap_or(0);
        let shift_x = if min_x < 0 { -min_x } else { 0 };
        let shift_y = if min_y < 0 { -min_y } else { 0 };

        if xwayland_enabled {
            for r in resolved.iter().filter(|r| r.enabled) {
                let nx = r.pos.0 + shift_x;
                let ny = r.pos.1 + shift_y;
                if nx + r.size_est.0 > i16::MAX as i32 || ny + r.size_est.1 > i16::MAX as i32 {
                    return Err("normalized output coordinates exceed Xwayland i16 bounds".into());
                }
            }
        }

        let cfg = mgr.create_configuration(serial, qh, ());
        for r in resolved {
            if !r.enabled {
                cfg.disable_head(&r.head.proxy);
                continue;
            }
            let ch = cfg.enable_head(&r.head.proxy, qh, ());
            if let Some(m) = r.mode_patch {
                if let Some(mode_obj) = r.head.modes.values().find(|hm| {
                    hm.width == m.width && hm.height == m.height && hm.refresh_mhz == m.refresh_mhz
                }) {
                    ch.set_mode(&mode_obj.proxy);
                } else {
                    ch.set_custom_mode(m.width, m.height, m.refresh_mhz);
                }
            } else if let Some(mid) = &r.head.current_mode
                && let Some(m) = r.head.modes.get(mid)
            {
                ch.set_mode(&m.proxy);
            }
            ch.set_position(r.pos.0 + shift_x, r.pos.1 + shift_y);
            ch.set_transform(to_wl_transform(r.transform));
            ch.set_scale(r.scale);
            if mgr.version() >= 4
                && let Some(vrr) = r.adaptive_sync
            {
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

impl Dispatch<ZwlrOutputManagerV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => {
                state
                    .output_ctl
                    .heads
                    .insert(head.id(), WlrHeadInfo::new(head));
            }
            zwlr_output_manager_v1::Event::Done { serial } => {
                state.output_ctl.serial = Some(serial);
                if state.output_ctl.startup_defaults_pending
                    && !state.state.config.raw.outputs.is_empty()
                    && state.output_ctl.pending_batch.is_none()
                {
                    state.output_ctl.startup_defaults_pending = false;
                    let patches = state.state.config.raw.outputs.clone();
                    let _ = state.output_ctl.start_configure(
                        patches,
                        None,
                        false,
                        state.caps.xwayland_enabled,
                        &state.qh,
                    );
                }
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(RiverApp, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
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
                        width: 0,
                        height: 0,
                        refresh_mhz: 0,
                        preferred: false,
                    },
                );
                state.output_ctl.mode_to_head.insert(mid, hid);
            }
            zwlr_output_head_v1::Event::Enabled { enabled } => head.enabled = enabled != 0,
            zwlr_output_head_v1::Event::CurrentMode { mode } => head.current_mode = Some(mode.id()),
            zwlr_output_head_v1::Event::Position { x, y } => head.position = (x, y),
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
    }

    wayland_client::event_created_child!(RiverApp, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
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
                    m.width = width;
                    m.height = height;
                }
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => {
                if let Some(m) = head.modes.get_mut(&mid) {
                    m.refresh_mhz = refresh;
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
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        proxy.destroy();
        let Some(mut batch) = state.output_ctl.pending_batch.take() else {
            return;
        };

        match event {
            zwlr_output_configuration_v1::Event::Succeeded if batch.testing => {
                if let (Some(mgr), Some(serial)) =
                    (&state.output_ctl.manager, state.output_ctl.serial)
                {
                    match state.output_ctl.build_wlr_config(
                        mgr,
                        serial,
                        &batch.patches,
                        state.caps.xwayland_enabled,
                        &state.qh,
                    ) {
                        Ok(apply_cfg) => {
                            apply_cfg.apply();
                            batch.testing = false;
                            batch.config_proxy = Some(apply_cfg);
                            state.output_ctl.pending_batch = Some(batch);
                        }
                        Err(msg) => {
                            if let Some((cid, rid)) = batch.ipc_reply {
                                let resp = ResponseEnvelope::err(
                                    rid,
                                    &state.state.instance_id,
                                    state.state.revision,
                                    "output_config_failed",
                                    msg,
                                );
                                state.ipc.send_response(cid, &resp);
                            }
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
    }
}

impl Dispatch<ZwlrOutputPowerV1, u32> for RiverApp {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        wl_global: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwlr_output_power_v1::Event::Mode {
            mode: WEnum::Value(m),
        } = event
            && let Some((_, on)) = state.output_ctl.power_objs.get_mut(wl_global)
        {
            *on = matches!(m, WlrPowerMode::On);
        }
    }
}

wayland_client::delegate_noop!(RiverApp: ignore ZwlrOutputConfigurationHeadV1);
wayland_client::delegate_noop!(RiverApp: ignore ZwlrOutputPowerManagerV1);
