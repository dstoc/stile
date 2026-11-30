use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use wayland_client::{Proxy, WEnum};
use xkbcommon::xkb;

use super::*;
use crate::config::{MOD_CTRL, MOD_MOD1, MOD_MOD3, MOD_MOD4, MOD_MOD5, MOD_SHIFT};
const WATCHED_MOD_BITS: u32 = MOD_SHIFT | MOD_CTRL | MOD_MOD1 | MOD_MOD3 | MOD_MOD4 | MOD_MOD5;

pub type BindingId = (RiverSeatV1, KeyChord);

#[derive(Default)]
pub struct BindingsController {
    pub pending_events: Vec<(BindingId, KeyEvent)>,
    pub modifiers: Option<u32>,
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
                if *enabled != want {
                    if want {
                        proxy.enable();
                    } else {
                        proxy.disable();
                    }
                    *enabled = want;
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
        let keyboard = &self.state.config.raw.keyboard;
        let rate = keyboard.repeat_rate.unwrap_or(25);
        if rate == 0 {
            return;
        }
        let delay = Duration::from_millis(keyboard.repeat_delay.unwrap_or(600).max(0) as u64);
        let interval = Duration::from_millis((1000 / rate.max(1) as u64).max(1));
        if let Ok(token) =
            self.loop_handle
                .insert_source(Timer::from_duration(delay), move |_, _, app| {
                    if app.state.locked || app.state.passthrough {
                        return TimeoutAction::Drop;
                    }
                    app.txn
                        .actions
                        .push(PendingManageAction::KeyRepeat(binding.clone()));
                    app.extensions.wm.manage_dirty();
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
        for seat in self.seats.values_mut() {
            if matches!(seat.layer_focus, Some(LayerFocus::FocusNonExclusive)) {
                seat.layer_focus = None;
            }
        }
    }

    pub(crate) fn drain_armed_cleanups(&mut self) {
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
    RiverXkbBindingsSeatV1 [RiverSeatV1] |app, _, _, _| {
        E::ModifiersUpdate { new: WEnum::Value(modifiers), .. } =>
            app.bindings.modifiers = Some(modifiers.bits()),
    }
    RiverXkbBindingV1 [BindingId] |app, _, id, _| {
        event => app.bindings.pending_events.push((id.clone(), event)),
    }
}
