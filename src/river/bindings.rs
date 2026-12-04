use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use wayland_client::Proxy;
use xkbcommon::xkb;

use super::*;
use crate::config::{MOD_CTRL, MOD_MOD1, MOD_MOD3, MOD_MOD4, MOD_MOD5, MOD_SHIFT};
const WATCHED_MOD_BITS: u32 = MOD_SHIFT | MOD_CTRL | MOD_MOD1 | MOD_MOD3 | MOD_MOD4 | MOD_MOD5;

pub type BindingId = (RiverSeatV1, KeyChord);

pub enum KeyboardEvent {
    Key(BindingId, KeyEvent),
    Modifiers(RiverSeatV1, u32),
}

#[derive(Debug, Default)]
pub struct ModifierReleases {
    active: u32,
    waiting: Vec<(u32, ResolvedKeyBinding)>,
}

impl ModifierReleases {
    pub fn pressed(&mut self, required: u32) {
        // A matched press proves its modifiers are active, even before the first watch update.
        self.active |= required;
    }

    pub fn released(
        &mut self,
        required: u32,
        binding: ResolvedKeyBinding,
    ) -> Option<ResolvedKeyBinding> {
        if binding.wait_for_modifiers && self.active & required != 0 {
            self.waiting.push((required, binding));
            None
        } else {
            Some(binding)
        }
    }

    pub fn update(&mut self, active: u32) -> impl Iterator<Item = ResolvedKeyBinding> {
        self.active = active;
        self.waiting
            .extract_if(.., move |(required, _)| active & *required == 0)
            .map(|(_, binding)| binding)
    }
}

pub(super) fn validate_binding_protocol(
    cfg: &crate::config::ValidatedConfig,
    xkb_version: Option<u32>,
) -> Result<(), String> {
    if xkb_version.unwrap_or(0) < 3
        && cfg
            .bindings
            .values()
            .any(|b| b.release.as_ref().is_some_and(|r| r.wait_for_modifiers))
    {
        return Err("wait_for_modifiers requires River xkb bindings protocol version 3".into());
    }
    Ok(())
}

#[derive(Default)]
pub struct BindingsController {
    pub pending_events: Vec<KeyboardEvent>,
    pub active_repeat: Option<(BindingId, RegistrationToken)>,
}

impl RiverApp {
    pub(super) fn reconcile_keys(&mut self) {
        let Some(xb) = &self.extensions.xkb_bindings else {
            return;
        };
        let cfg = &self.state.config;
        let grab_active = self.active_grab.is_some();
        for (sid, seat) in &mut self.seats {
            if xb.version() >= 2 && seat.kb_seat.is_none() {
                let kb_seat = xb.get_seat(sid, &self.qh, sid.clone());
                if kb_seat.version() >= 3 {
                    kb_seat.modifiers_watch(Modifiers::from_bits_truncate(WATCHED_MOD_BITS));
                }
                seat.kb_seat = Some(kb_seat);
            }
            for chord in cfg.bindings.keys().chain(grab_active.then_some(&ESCAPE)) {
                seat.slots.entry(chord.clone()).or_insert_with(|| {
                    let proxy = xb.get_xkb_binding(
                        sid,
                        chord.keysym,
                        Modifiers::from_bits_truncate(chord.modifiers),
                        &self.qh,
                        (sid.clone(), chord.clone()),
                    );
                    (proxy, false)
                });
            }
            seat.slots.retain(|chord, (proxy, enabled)| {
                let binding = cfg.bindings.get(chord);
                let active_esc = grab_active && *chord == ESCAPE;
                let configured = binding.is_some() || active_esc;
                let want = !self.state.locked
                    && configured
                    && (!self.state.passthrough
                        || active_esc
                        || binding.is_some_and(|b| b.passthrough));
                if changed(enabled, want) {
                    proxy.set_enabled(want);
                }
                let keep = configured || seat.held.contains_key(chord);
                if !keep {
                    proxy.destroy();
                }
                keep
            });
        }
    }

    pub(super) fn stop_repeat_if(&mut self, matches: impl FnOnce(&BindingId) -> bool) {
        if let Some((_, token)) = self.bindings.active_repeat.take_if(|(key, _)| matches(key)) {
            self.loop_handle.remove(token);
        }
    }

    pub(super) fn start_repeat(&mut self, key: BindingId, binding: ResolvedKeyBinding) {
        self.stop_repeat_if(|_| true);
        let (rate, delay) = self.state.config.raw.keyboard.repeat();
        if rate == 0 {
            return;
        }
        let delay = Duration::from_millis(delay as u64);
        let interval = Duration::from_millis((1000 / rate as u64).max(1));
        if let Ok(token) =
            self.loop_handle
                .insert_source(Timer::from_duration(delay), move |_, _, app| {
                    if app.state.locked || app.state.passthrough {
                        return TimeoutAction::Drop;
                    }
                    app.queue_command(None, binding.command.clone(), Some(binding.warp));
                    TimeoutAction::ToDuration(interval)
                })
        {
            self.bindings.active_repeat = Some((key, token));
        }
    }

    pub(crate) fn update_layer_focus(&mut self) {
        self.state.exclusive_layer_focus = self
            .seats
            .values()
            .any(|s| matches!(s.layer_focus, Some(LayerFocus::FocusExclusive)));
    }

    pub(crate) fn clear_non_exclusive_defer(&mut self) {
        if !self.state.exclusive_layer_focus {
            for seat in self.seats.values_mut() {
                seat.layer_focus = None;
            }
        }
    }

    pub(super) fn cancel_modifier_releases(&mut self) {
        for seat in self.seats.values_mut() {
            seat.modifier_releases.waiting.clear();
            for release in seat.held.values_mut() {
                release.take_if(|b| b.wait_for_modifiers);
            }
        }
    }

    pub(crate) fn drain_armed_cleanups(&mut self) {
        self.cancel_modifier_releases();
        self.stop_repeat_if(|_| true);
        let cleanups: Vec<_> = self
            .seats
            .values_mut()
            .flat_map(|seat| seat.held.values_mut())
            .filter_map(|release| release.take_if(|b| b.cleanup))
            .collect();
        self.run_cleanup_bindings(cleanups);
    }
}

impl SeatProxyEntry {
    pub(crate) fn destroy(self, proxy: &RiverSeatV1) -> impl Iterator<Item = ResolvedKeyBinding> {
        for (proxy, _) in self.slots.into_values() {
            proxy.destroy();
        }
        if let Some(kb) = self.kb_seat {
            kb.destroy();
        }
        if let Some(layer) = self.layer_seat {
            layer.destroy();
        }
        self.buttons.into_iter().for_each(|b| b.destroy());
        proxy.destroy();
        self.held.into_values().flatten().filter(|b| b.cleanup)
    }
}

pub(super) const ESCAPE: KeyChord = KeyChord {
    modifiers: 0,
    keysym: xkb::keysyms::KEY_Escape,
};

protocol_events! {
    RiverLayerShellOutputV1 [RiverOutputV1] |app, _, id, _| [let output = app.outputs.get_mut(id)] {
        E::NonExclusiveArea { x, y, width, height } => output.usable = Some(Rect::new(x, y, width, height)),
    }
    RiverLayerShellSeatV1 [RiverSeatV1] |app, _, id, _| [let seat = app.seats.get_mut(id)] {
        event => {
            seat.layer_focus = (!matches!(event, E::FocusNone)).then_some(event);
            app.update_layer_focus();
        }
    }
    RiverXkbBindingsSeatV1 [RiverSeatV1] |app, _, id, _| {
        E::ModifiersUpdate { new, .. } =>
            app.bindings.pending_events.push(KeyboardEvent::Modifiers(id.clone(), u32::from(new))),
    }
    RiverXkbBindingV1 [BindingId] |app, _, id, _| {
        event => app.bindings.pending_events.push(KeyboardEvent::Key(id.clone(), event)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(wait_for_modifiers: bool) -> ResolvedKeyBinding {
        ResolvedKeyBinding {
            command: crate::command::Command::Exit {},
            warp: false,
            repeat: false,
            cleanup: false,
            wait_for_modifiers,
        }
    }

    #[test]
    fn older_protocols_reject_only_configs_that_need_modifier_watch() {
        let unflagged = crate::config::parse_and_validate("version = 1").unwrap();
        let flagged = crate::config::parse_and_validate(
            r#"version = 1
[bindings.release]
"Mod+l" = { command = { op = "spawn", argv = ["true"] }, wait_for_modifiers = true }
"#,
        )
        .unwrap();
        for version in [None, Some(1), Some(2)] {
            assert!(validate_binding_protocol(&unflagged, version).is_ok());
            assert!(validate_binding_protocol(&flagged, version).is_err());
        }
        assert!(validate_binding_protocol(&flagged, Some(3)).is_ok());
    }

    #[test]
    fn modifier_release_waits_for_all_chord_modifiers_on_its_own_seat() {
        let mut origin = ModifierReleases::default();
        let mut other = ModifierReleases::default();
        let chord = MOD_MOD4 | MOD_SHIFT;
        origin.pressed(chord);
        assert!(origin.released(chord, release(true)).is_none());
        assert_eq!(other.update(0).count(), 0);
        assert_eq!(origin.update(MOD_SHIFT | MOD_CTRL).count(), 0);
        assert_eq!(origin.update(MOD_CTRL).count(), 1);
        assert_eq!(origin.update(0).count(), 0);
    }

    #[test]
    fn modifiers_can_release_first_and_ordinary_bindings_stay_immediate() {
        let mut seat = ModifierReleases::default();
        seat.pressed(MOD_MOD4);
        assert_eq!(seat.update(0).count(), 0);
        assert!(seat.released(MOD_MOD4, release(true)).is_some());
        assert_eq!(seat.update(0).count(), 0);
        seat.pressed(MOD_MOD4);
        assert!(seat.released(MOD_MOD4, release(false)).is_some());
    }
}
