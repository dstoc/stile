use super::objects::*;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use serde_json::{Value, json};
use wayland_client::{Proxy, WEnum};

use crate::command::{OutputConfigPatch, OutputModeSpec, OutputTransform, PowerMode};
use crate::model::DesktopState;
use crate::river::RiverApp;

#[derive(Debug, Default, Clone, PartialEq)]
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
    pub generation: u64,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum OutputReport {
    Query,
    Applied,
    Rejected,
}

pub struct WlOutputInfo {
    pub wl: WlOutput,
    pub name: Option<String>,
    pub power: Option<ZwlrOutputPowerV1>,
    pub on: bool,
}

#[derive(Default)]
pub struct OutputController {
    pub serial: Option<u32>,
    pub heads: HashMap<ZwlrOutputHeadV1, WlrHeadInfo>,
    // WLR sends head and mode changes in batches terminated by manager.done.
    pub(super) reported_heads: HashMap<ZwlrOutputHeadV1, WlrHeadInfo>,
    pub(super) report_dirty: bool,
    pub globals: HashMap<u32, WlOutputInfo>,
    pub session_overrides: BTreeMap<String, OutputConfigPatch>,
    pub pending_batch: Option<PendingOutputBatch>,
    pub defaults_pending: bool,
}

impl OutputController {
    pub(super) fn output_rows(&self, state: &DesktopState, report: OutputReport) -> Vec<Value> {
        let heads = if report == OutputReport::Query {
            &self.reported_heads
        } else {
            &self.heads
        };
        let mut named: Vec<_> = heads
            .values()
            .filter_map(|h| Some((h.name.as_ref()?, h)))
            .collect();
        named.sort_by_key(|(name, _)| *name);
        named
            .into_iter()
            .map(|(name, head)| {
                let logical = state.outputs.values().find(|o| &o.name == name);
                let mut layout = head.observed.clone();
                layout.name.clone_from(name);
                if report != OutputReport::Rejected {
                    layout.mode = Some(head.current_mode().map(|(_, mode)| *mode).unwrap_or_else(
                        || {
                            let rect = logical.map(|out| out.full_rect).unwrap_or_default();
                            OutputModeSpec::new(rect.width, rect.height, 0)
                        },
                    ));
                }
                let mut row = json!(layout);
                if report == OutputReport::Query {
                    let power = self
                        .globals
                        .values()
                        .find(|o| o.name.as_ref() == Some(name));
                    row["description"] = json!(head.description);
                    row["power_on"] = json!(power.is_none_or(|o| o.on));
                    let mut modes: Vec<_> = head.modes.values().collect();
                    modes.sort_unstable_by_key(|m| (m.width, m.height, m.refresh_mhz));
                    row["modes"] = json!(modes);
                }
                row
            })
            .collect()
    }

    pub fn set_power(
        &mut self,
        mode: PowerMode,
        target: Option<&str>,
        state: &crate::model::DesktopState,
    ) -> super::CommandResult {
        let all = target == Some("*");
        let target = target
            .or_else(|| Some(state.outputs.get(&state.focused_output?)?.name.as_str()))
            .ok_or(("not_found", "no focused output".to_owned()))?;
        let want = mode == PowerMode::On;
        let mut changed = false;
        let mut names = Vec::new();
        if all && self.globals.is_empty() {
            return Err(("not_found", "no outputs available".to_owned()));
        }
        for out in self
            .globals
            .values_mut()
            .filter(|o| all || o.name.as_deref() == Some(target))
        {
            let power = out.power.as_ref().ok_or_else(|| {
                (
                    "unsupported",
                    "output power management is unavailable for target output".to_owned(),
                )
            })?;
            if out.on != want {
                power.set_mode(if want {
                    WlrPowerMode::On
                } else {
                    WlrPowerMode::Off
                });
                out.on = want;
                self.report_dirty = true;
                changed = true;
            }
            if !all {
                return Ok(json!({"changed": changed, "output": target}));
            }
            names.extend(out.name.as_deref());
        }
        if !all {
            return Err(("not_found", format!("output '{target}' not found")));
        }
        Ok(json!({"changed": changed, "outputs": names}))
    }
}

impl RiverApp {
    pub(super) fn output_report_changed(&mut self) {
        self.output_ctl.report_dirty = true;
        self.extensions.wm.manage_dirty();
    }

    pub(super) fn start_configure(
        &mut self,
        mut patches: Vec<OutputConfigPatch>,
        ipc_reply: Option<super::ReplyTo>,
    ) -> Result<(), String> {
        let ctl = &self.output_ctl;
        require! { ctl.pending_batch.is_none() => "another output configuration transaction is already in flight"; }
        crate::config::validate_output_patches(&patches)?;
        for patch in &mut patches {
            if let Some(previous) = ctl.session_overrides.get(&patch.name) {
                patch.inherit(previous);
            }
        }
        self.submit_output_batch(
            PendingOutputBatch {
                ipc_reply,
                patches,
                generation: self.config_gen,
            },
            true,
        )
    }

    fn submit_output_batch(
        &mut self,
        batch: PendingOutputBatch,
        testing: bool,
    ) -> Result<(), String> {
        let ctl = &mut self.output_ctl;
        let mgr = self
            .extensions
            .output_manager
            .as_ref()
            .ok_or("zwlr_output_manager_v1 is not advertised")?;
        let serial = ctl
            .serial
            .ok_or("output manager has not completed initial discovery")?;
        let mut requested: BTreeMap<_, _> =
            batch.patches.iter().map(|p| (p.name.as_str(), p)).collect();
        let mut disabled = Vec::new();
        let mut enabled = Vec::new();
        let mut origin = [0, 0];
        for (proxy, head) in &ctl.heads {
            let Some(name) = &head.name else {
                continue;
            };
            let proposal = requested
                .remove(name.as_str())
                .or_else(|| ctl.session_overrides.get(name));
            let mut layout = proposal.cloned().unwrap_or_default();
            let requested_vrr = layout.adaptive_sync;
            layout.inherit(&head.observed);
            let advertised = if let Some(spec) = &layout.mode {
                let found = head
                    .modes
                    .iter()
                    .find(|(_, mode)| *mode == spec)
                    .map(|(proxy, _)| proxy);
                require! {
                    found.is_some() || head.modes.is_empty() =>
                        "unsupported mode {}x{}@{}mHz for output '{name}'", spec.width, spec.height, spec.refresh_mhz;
                }
                found
            } else {
                head.current_mode().map(|(proxy, spec)| {
                    layout.mode = Some(*spec);
                    proxy
                })
            };
            require! {
                requested_vrr.is_none() || mgr.version() >= 4 => "adaptive_sync requires zwlr_output_manager_v1 version 4";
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
        require! { !enabled.is_empty() => "refusing configuration that disables the last enabled output"; }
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
            if self.caps.xwayland_enabled
                && (pos[0].saturating_add(w) > i32::from(i16::MAX)
                    || pos[1].saturating_add(h) > i32::from(i16::MAX))
            {
                return Err("normalized output coordinates exceed Xwayland i16 bounds".into());
            }
        }
        let cfg = mgr.create_configuration(serial, &self.qh, testing);
        for proxy in disabled {
            cfg.disable_head(proxy);
        }
        for (proxy, layout, advertised) in enabled {
            let ch = cfg.enable_head(proxy, &self.qh, ());
            if let Some(mode) = advertised {
                ch.set_mode(mode);
            } else if let Some(m) = layout.mode {
                ch.set_custom_mode(m.width, m.height, m.refresh_mhz);
            }
            let [x, y] = layout.position.unwrap_or_default();
            ch.set_position(x, y);
            ch.set_transform(layout.transform.unwrap_or(OutputTransform::Normal).into());
            ch.set_scale(layout.scale.unwrap_or(1.0));
            if let Some(vrr) = layout.adaptive_sync {
                ch.set_adaptive_sync(if vrr {
                    AdaptiveSyncState::Enabled
                } else {
                    AdaptiveSyncState::Disabled
                });
            }
        }
        if testing {
            cfg.test();
        } else {
            cfg.apply();
        }
        ctl.pending_batch = Some(batch);
        Ok(())
    }
}

impl RiverApp {
    fn finish_output_batch(
        &mut self,
        batch: PendingOutputBatch,
        testing: bool,
        event: ConfigEvent,
    ) {
        use ConfigEvent as E;
        if matches!(event, E::Succeeded) && testing {
            let reply = batch.ipc_reply.clone();
            if let Err(msg) = self.submit_output_batch(batch, false)
                && let Some(to) = reply
            {
                self.reply(to, Err(("output_config_failed", msg)));
            }
            return;
        }
        let Some(to) = batch.ipc_reply else {
            return;
        };
        let rejected = match event {
            E::Succeeded => {
                if batch.generation == self.config_gen {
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
        let report = if rejected.is_some() {
            OutputReport::Rejected
        } else {
            OutputReport::Applied
        };
        let outputs = Value::Array(self.output_ctl.output_rows(&self.state, report));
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
            if let Err(e) = self.start_configure(self.state.config.raw.outputs.clone(), None) {
                tracing::warn!("could not apply configured outputs: {e}");
            }
        }
    }
}

protocol_events! {
    ZwlrOutputManagerV1 [()] |app, _, _, _| {
        E::Head { head } => {
            app.output_ctl.heads.entry(head).or_insert_with(|| WlrHeadInfo {
                observed: OutputConfigPatch::initial_head(),
                ..Default::default()
            });
        }
        E::Done { serial } => {
            let ctl = &mut app.output_ctl;
            ctl.serial = Some(serial);
            if ctl.reported_heads != ctl.heads {
                ctl.reported_heads.clone_from(&ctl.heads);
                app.output_report_changed();
            }
            app.apply_output_defaults();
        }
    } => children [EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),]
    ZwlrOutputHeadV1 [()] |app, proxy, _, _| {
        E::Finished => {
            app.output_ctl.heads.remove(proxy);
            if proxy.version() >= 3 { proxy.release(); }
        }
        event => {
            let Some(head) = app.output_ctl.heads.get_mut(proxy) else { return };
            match event {
                E::Name { name } => head.name = Some(name),
                E::Description { description } => head.description = description,
                E::Mode { mode } => {
                    let owner = mode.data::<OnceLock<ZwlrOutputHeadV1>>().expect("mode registered with owner data");
                    let _ = owner.set(proxy.clone());
                    head.modes.entry(mode).or_default();
                }
                E::Enabled { enabled } => head.observed.enabled = Some(enabled != 0),
                E::CurrentMode { mode } => head.current_mode = Some(mode),
                E::Position { x, y } => head.observed.position = Some([x, y]),
                E::Transform { transform: WEnum::Value(t) } => head.observed.transform = Some(t.into()),
                E::Scale { scale } => head.observed.scale = Some(scale),
                E::AdaptiveSync { state: WEnum::Value(s) } =>
                    head.observed.adaptive_sync = Some(matches!(s, AdaptiveSyncState::Enabled)),
                _ => {}
            }
        }
    } => children [EVT_MODE_OPCODE => (ZwlrOutputModeV1, OnceLock::<ZwlrOutputHeadV1>::new()),]
    ZwlrOutputModeV1 [OnceLock<ZwlrOutputHeadV1>] |app, proxy, owner, _|
        [let head = owner.get().and_then(|id| app.output_ctl.heads.get_mut(id))]
        [let mode = head.modes.get_mut(proxy)] {
        E::Size { width, height } => (mode.width, mode.height) = (width, height),
        E::Refresh { refresh } => mode.refresh_mhz = refresh,
        E::Finished => {
            head.modes.remove(proxy);
            if proxy.version() >= 3 { proxy.release(); }
        }
    }
    ZwlrOutputConfigurationV1 [bool] |app, config, testing, _| {
        event => {
            config.destroy();
            if let Some(batch) = app.output_ctl.pending_batch.take() {
                app.finish_output_batch(batch, *testing, event);
                app.apply_output_defaults();
            }
        }
    }
    ZwlrOutputPowerV1 [u32] |app, _, global, _| [let out = app.output_ctl.globals.get_mut(global)] {
        E::Mode { mode: WEnum::Value(m) } if super::changed(&mut out.on, m == WlrPowerMode::On) =>
            app.output_report_changed(),
    }
}
