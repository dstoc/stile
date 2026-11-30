use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use wayland_client::{Proxy, WEnum};
use xkbcommon::xkb;

use crate::command::Rect;
use crate::config::{
    KeyChord, MOD_CTRL, MOD_MOD1, MOD_MOD3, MOD_MOD4, MOD_MOD5, MOD_SHIFT, ResolvedKeyBinding,
};
use crate::protocol::river_layer_shell_v1::{
    river_layer_shell_output_v1::{self, RiverLayerShellOutputV1},
    river_layer_shell_seat_v1::{self, RiverLayerShellSeatV1},
    river_layer_shell_v1::RiverLayerShellV1,
};
use crate::protocol::river_window_management_v1::river_output_v1::RiverOutputV1;
use crate::protocol::river_window_management_v1::river_seat_v1::{Modifiers, RiverSeatV1};
use crate::protocol::river_xkb_bindings_v1::{
    river_xkb_binding_v1::{self, RiverXkbBindingV1},
    river_xkb_bindings_seat_v1::{self, RiverXkbBindingsSeatV1},
    river_xkb_bindings_v1::RiverXkbBindingsV1,
};
use crate::river::{PendingManageAction, RiverApp, SeatProxyEntry};

const WATCHED_MOD_BITS: u32 = MOD_SHIFT | MOD_CTRL | MOD_MOD1 | MOD_MOD3 | MOD_MOD4 | MOD_MOD5;
const DEFAULT_REPEAT_DELAY_MS: u64 = 600;
const DEFAULT_REPEAT_INTERVAL_MS: u64 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayerFocus {
    #[default]
    None,
    NonExclusive,
    Exclusive,
}

#[derive(Debug)]
pub struct BindingSlot {
    pub proxy: RiverXkbBindingV1,
    pub enabled: bool,
    pub held: bool,
    pub held_release: Option<ResolvedKeyBinding>,
}

pub type BindingId = (RiverSeatV1, KeyChord);

#[derive(Debug)]
pub enum PendingKeyEvent {
    Binding(BindingId, river_xkb_binding_v1::Event),
    ModifiersUpdate(u32),
}

#[derive(Default)]
pub struct BindingsController {
    pub global: Option<RiverXkbBindingsV1>,
    pub pending_events: Vec<PendingKeyEvent>,
    pub active_repeat: Option<(BindingId, RegistrationToken)>,
}

impl RiverApp {
    pub(super) fn reconcile_keys(&mut self) {
        let Some(xb) = &self.bindings.global else {
            return;
        };
        let cfg = &self.state.config;
        let grab_active = self.active_grab.is_some();
        let esc = escape_chord();
        for (sid, seat) in &mut self.seats {
            if xb.version() >= 2 && seat.kb_seat.is_none() {
                let kb_seat = xb.get_seat(sid, &self.qh, sid.clone());
                if kb_seat.version() >= 3 {
                    kb_seat.modifiers_watch(Modifiers::from_bits_truncate(WATCHED_MOD_BITS));
                }
                seat.kb_seat = Some(kb_seat);
            }
            for chord in cfg.bindings.keys().chain(grab_active.then_some(&esc)) {
                seat.slots
                    .entry(chord.clone())
                    .or_insert_with(|| BindingSlot {
                        proxy: xb.get_xkb_binding(
                            sid,
                            chord.keysym,
                            Modifiers::from_bits_truncate(chord.modifiers),
                            &self.qh,
                            (sid.clone(), chord.clone()),
                        ),
                        enabled: false,
                        held: false,
                        held_release: None,
                    });
            }
            seat.slots.retain(|chord, slot| {
                let binding = cfg.bindings.get(chord);
                let active_esc = grab_active && *chord == esc;
                let configured = binding.is_some() || active_esc;
                let want = !self.state.locked
                    && configured
                    && (!self.state.passthrough
                        || active_esc
                        || binding.is_some_and(|b| b.passthrough));
                if slot.enabled != want {
                    if want {
                        slot.proxy.enable();
                    } else {
                        slot.proxy.disable();
                    }
                    slot.enabled = want;
                }
                let keep = configured || slot.held;
                if !keep {
                    slot.proxy.destroy();
                }
                keep
            });
        }
    }

    pub(super) fn cancel_repeat(&mut self) {
        if let Some((_, token)) = self.bindings.active_repeat.take() {
            self.loop_handle.remove(token);
        }
    }

    pub(super) fn start_repeat(&mut self, key: BindingId, binding: ResolvedKeyBinding) {
        self.cancel_repeat();
        let keyboard = &self.state.config.raw.keyboard;
        let rate = keyboard.repeat_rate;
        if rate == Some(0) {
            return;
        }
        let delay = Duration::from_millis(
            keyboard
                .repeat_delay
                .map_or(DEFAULT_REPEAT_DELAY_MS, |d| d.max(0) as u64),
        );
        let interval = Duration::from_millis(rate.map_or(DEFAULT_REPEAT_INTERVAL_MS, |r| {
            (1000 / r.max(1) as u64).max(1)
        }));
        if let Ok(token) =
            self.loop_handle
                .insert_source(Timer::from_duration(delay), move |_, _, app| {
                    if app.state.locked || app.state.passthrough {
                        return TimeoutAction::Drop;
                    }
                    app.pending_actions
                        .push(PendingManageAction::KeyRepeat(binding.clone()));
                    app.wm.manage_dirty();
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
            .any(|s| s.layer_focus == LayerFocus::Exclusive);
    }

    pub(crate) fn clear_non_exclusive_defer(&mut self) {
        for seat in self.seats.values_mut() {
            if seat.layer_focus == LayerFocus::NonExclusive {
                seat.layer_focus = LayerFocus::None;
            }
        }
    }

    pub(crate) fn drain_armed_cleanups(&mut self) {
        self.cancel_repeat();
        let cleanups = self
            .seats
            .values_mut()
            .flat_map(|s| s.slots.values_mut())
            .filter_map(|slot| slot.held_release.take_if(|b| b.cleanup))
            .collect();
        self.run_cleanup_bindings(cleanups);
    }
}

impl SeatProxyEntry {
    pub(crate) fn destroy(self, proxy: &RiverSeatV1) -> Vec<ResolvedKeyBinding> {
        let cleanups = self
            .slots
            .into_values()
            .filter_map(|slot| {
                slot.proxy.destroy();
                slot.held_release.filter(|b| b.cleanup)
            })
            .collect();
        if let Some(kb) = self.kb_seat {
            kb.destroy();
        }
        if let Some(layer) = self.layer_seat {
            layer.destroy();
        }
        for (_, binding) in self.pointer_bindings {
            binding.destroy();
        }
        proxy.destroy();
        cleanups
    }
}

pub fn escape_chord() -> KeyChord {
    KeyChord {
        modifiers: 0,
        keysym: xkb::keysyms::KEY_Escape,
    }
}

river_dispatch!(
    RiverLayerShellOutputV1,
    RiverOutputV1,
    |state, _p, event, oid, _qh| {
        if let river_layer_shell_output_v1::Event::NonExclusiveArea {
            x,
            y,
            width,
            height,
        } = event
            && let Some(entry) = state.outputs.get_mut(oid)
        {
            entry.usable = Some(Rect::new(x, y, width, height));
        }
    }
);

river_dispatch!(
    RiverLayerShellSeatV1,
    RiverSeatV1,
    |state, _p, event, sid, _qh| {
        use river_layer_shell_seat_v1::Event as E;
        let Some(entry) = state.seats.get_mut(sid) else {
            return;
        };
        entry.layer_focus = match event {
            E::FocusExclusive => LayerFocus::Exclusive,
            E::FocusNonExclusive => LayerFocus::NonExclusive,
            E::FocusNone => LayerFocus::None,
        };
        state.update_layer_focus();
    }
);

river_dispatch!(
    RiverXkbBindingsSeatV1,
    RiverSeatV1,
    |state, _p, event, _sid, _qh| {
        if let river_xkb_bindings_seat_v1::Event::ModifiersUpdate {
            new: WEnum::Value(new_mods),
            ..
        } = event
        {
            state
                .bindings
                .pending_events
                .push(PendingKeyEvent::ModifiersUpdate(new_mods.bits()));
        }
    }
);

river_dispatch!(
    RiverXkbBindingV1,
    (RiverSeatV1, KeyChord),
    |state, _p, event, data, _qh| {
        state
            .bindings
            .pending_events
            .push(PendingKeyEvent::Binding(data.clone(), event));
    }
);

wayland_client::delegate_noop!(RiverApp: ignore RiverLayerShellV1);
wayland_client::delegate_noop!(RiverApp: ignore RiverXkbBindingsV1);
