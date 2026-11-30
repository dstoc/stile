use std::collections::{HashMap, HashSet};
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use calloop::{LoopHandle, RegistrationToken};
use wayland_client::backend::ObjectId;
use wayland_client::{Proxy, QueueHandle, WEnum};
use xkbcommon::xkb;

use crate::command::{Command, Rect};
use crate::config::{
    KeyChord, MOD_CTRL, MOD_MOD1, MOD_MOD3, MOD_MOD4, MOD_MOD5, MOD_SHIFT, ResolvedKeyBinding,
    ValidatedConfig,
};
use crate::protocol::river_layer_shell_v1::{
    river_layer_shell_output_v1::{self, RiverLayerShellOutputV1},
    river_layer_shell_seat_v1::{self, RiverLayerShellSeatV1},
    river_layer_shell_v1::RiverLayerShellV1,
};
use crate::protocol::river_window_management_v1::{
    river_output_v1::RiverOutputV1, river_seat_v1::Modifiers,
};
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
pub struct LayerOutputEntry {
    pub proxy: RiverLayerShellOutputV1,
    pub non_exclusive: Option<Rect>,
}

#[derive(Default)]
pub struct LayerShellController {
    pub global: Option<RiverLayerShellV1>,
    pub outputs: HashMap<ObjectId, LayerOutputEntry>,
    pub last_default_output: Option<ObjectId>,
}

impl LayerShellController {
    pub fn attach_output(&mut self, output: &RiverOutputV1, qh: &QueueHandle<RiverApp>) {
        if let Some(ls) = &self.global
            && !self.outputs.contains_key(&output.id())
        {
            let oid = output.id();
            let proxy = ls.get_output(output, qh, oid.clone());
            self.outputs.insert(
                oid,
                LayerOutputEntry {
                    proxy,
                    non_exclusive: None,
                },
            );
        }
    }

    pub fn remove_output(&mut self, output_id: &ObjectId) {
        if let Some(entry) = self.outputs.remove(output_id) {
            entry.proxy.destroy();
        }
        if self.last_default_output.as_ref() == Some(output_id) {
            self.last_default_output = None;
        }
    }

    pub fn non_exclusive_area(&self, output_id: &ObjectId) -> Option<Rect> {
        self.outputs.get(output_id).and_then(|o| o.non_exclusive)
    }

    pub fn sync_default_output(&mut self, focused_output_obj: Option<&ObjectId>) {
        if let Some(oid) = focused_output_obj
            && self.last_default_output.as_ref() != Some(oid)
            && let Some(entry) = self.outputs.get(oid)
        {
            entry.proxy.set_default();
            self.last_default_output = Some(oid.clone());
        }
    }
}

#[derive(Debug)]
pub struct BindingSlot {
    pub proxy: RiverXkbBindingV1,
    pub enabled: bool,
    pub held: bool,
    pub held_release: Option<ResolvedKeyBinding>,
}

#[derive(Debug)]
pub enum PendingKeyEvent {
    Pressed { seat_id: ObjectId, chord: KeyChord },
    StopRepeat { seat_id: ObjectId, chord: KeyChord },
    Released { seat_id: ObjectId, chord: KeyChord },
    ModifiersUpdate { new_mods: u32 },
}

#[derive(Debug)]
pub struct ActiveRepeat {
    pub gen_id: u64,
    pub seat_id: ObjectId,
    pub chord: KeyChord,
    pub token: RegistrationToken,
}

#[derive(Default)]
pub struct BindingsController {
    pub global: Option<RiverXkbBindingsV1>,
    pub pending_events: Vec<PendingKeyEvent>,
    pub active_repeat: Option<ActiveRepeat>,
    pub(crate) next_repeat_gen: u64,
}

impl BindingsController {
    pub fn reconcile(
        &mut self,
        seats: &mut HashMap<ObjectId, SeatProxyEntry>,
        cfg: &ValidatedConfig,
        locked: bool,
        passthrough: bool,
        grab_active: bool,
        qh: &QueueHandle<RiverApp>,
    ) {
        let Some(xb) = &self.global else {
            return;
        };
        let press_set: HashSet<&KeyChord> = cfg.press_bindings.iter().map(|b| &b.chord).collect();
        let rel_set: HashSet<&KeyChord> = cfg.release_bindings.iter().map(|b| &b.chord).collect();
        let pass_set: HashSet<&KeyChord> = cfg.passthrough_chords.iter().collect();
        let esc = escape_chord();

        for (sid, seat) in seats {
            if xb.version() >= 2 && seat.kb_seat.is_none() {
                let kb_seat = xb.get_seat(&seat.proxy, qh, sid.clone());
                if kb_seat.version() >= 3 {
                    kb_seat.modifiers_watch(Modifiers::from_bits_truncate(WATCHED_MOD_BITS));
                }
                seat.kb_seat = Some(kb_seat);
            }
            for chord in press_set
                .iter()
                .chain(rel_set.iter())
                .chain(pass_set.iter())
                .copied()
                .chain(grab_active.then_some(&esc))
            {
                seat.slots
                    .entry(chord.clone())
                    .or_insert_with(|| BindingSlot {
                        proxy: xb.get_xkb_binding(
                            &seat.proxy,
                            chord.keysym,
                            Modifiers::from_bits_truncate(chord.modifiers),
                            qh,
                            (sid.clone(), chord.clone()),
                        ),
                        enabled: false,
                        held: false,
                        held_release: None,
                    });
            }
            let mut to_remove = Vec::new();
            for (chord, slot) in &mut seat.slots {
                let in_cfg = press_set.contains(chord)
                    || rel_set.contains(chord)
                    || pass_set.contains(chord);
                let active_esc = grab_active && *chord == esc;
                if !in_cfg && !active_esc {
                    if slot.enabled {
                        slot.proxy.disable();
                        slot.enabled = false;
                    }
                    if !slot.held && slot.held_release.as_ref().is_none_or(|b| !b.cleanup) {
                        to_remove.push(chord.clone());
                    }
                    continue;
                }
                let want = !locked && (!passthrough || pass_set.contains(chord) || active_esc);
                if slot.enabled != want {
                    if want {
                        slot.proxy.enable();
                    } else {
                        slot.proxy.disable();
                    }
                    slot.enabled = want;
                }
            }
            for chord in to_remove {
                if let Some(slot) = seat.slots.remove(&chord) {
                    slot.proxy.destroy();
                }
            }
        }
    }

    pub fn cancel_repeat(&mut self, loop_handle: &LoopHandle<'static, RiverApp>) {
        self.next_repeat_gen = self.next_repeat_gen.wrapping_add(1);
        if let Some(rep) = self.active_repeat.take() {
            loop_handle.remove(rep.token);
        }
    }

    pub fn cancel_repeat_if_matching(
        &mut self,
        seat_id: &ObjectId,
        chord: &KeyChord,
        loop_handle: &LoopHandle<'static, RiverApp>,
    ) {
        if self
            .active_repeat
            .as_ref()
            .is_some_and(|r| &r.seat_id == seat_id && &r.chord == chord)
        {
            self.cancel_repeat(loop_handle);
        }
    }

    pub fn start_repeat(
        &mut self,
        seat_id: ObjectId,
        chord: KeyChord,
        command: Command,
        warp: bool,
        cfg: &ValidatedConfig,
        loop_handle: &LoopHandle<'static, RiverApp>,
    ) {
        self.cancel_repeat(loop_handle);
        let rate = cfg.raw.keyboard.repeat_rate;
        if rate == Some(0) {
            return;
        }
        let delay = Duration::from_millis(
            cfg.raw
                .keyboard
                .repeat_delay
                .map_or(DEFAULT_REPEAT_DELAY_MS, |d| d.max(0) as u64),
        );
        let interval = Duration::from_millis(rate.map_or(DEFAULT_REPEAT_INTERVAL_MS, |r| {
            (1000 / r.max(1) as u64).max(1)
        }));
        self.next_repeat_gen = self.next_repeat_gen.wrapping_add(1);
        let gen_id = self.next_repeat_gen;
        if let Ok(token) =
            loop_handle.insert_source(Timer::from_duration(delay), move |_, _, app| {
                let ok = app
                    .bindings
                    .active_repeat
                    .as_ref()
                    .is_some_and(|r| r.gen_id == gen_id);
                if !ok || app.state.locked || app.state.passthrough {
                    return TimeoutAction::Drop;
                }
                app.pending_actions.push(PendingManageAction::KeyRepeat {
                    command: command.clone(),
                    warp,
                });
                app.wm.manage_dirty();
                TimeoutAction::ToDuration(interval)
            })
        {
            self.active_repeat = Some(ActiveRepeat {
                gen_id,
                seat_id,
                chord,
                token,
            });
        }
    }
}

impl RiverApp {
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
        self.bindings.cancel_repeat(&self.loop_handle);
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
    pub(crate) fn destroy(self) -> Vec<ResolvedKeyBinding> {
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
        for binding in [self.move_binding, self.resize_binding]
            .into_iter()
            .flatten()
        {
            binding.destroy();
        }
        self.proxy.destroy();
        cleanups
    }
}

pub fn escape_chord() -> KeyChord {
    KeyChord {
        modifiers: 0,
        keysym: xkb::keysyms::KEY_Escape,
    }
}

pub fn find_press<'a>(
    cfg: &'a ValidatedConfig,
    chord: &KeyChord,
) -> Option<&'a ResolvedKeyBinding> {
    cfg.press_bindings.iter().find(|b| &b.chord == chord)
}

pub fn find_release<'a>(
    cfg: &'a ValidatedConfig,
    chord: &KeyChord,
) -> Option<&'a ResolvedKeyBinding> {
    cfg.release_bindings.iter().find(|b| &b.chord == chord)
}

pub fn is_passthrough_chord(cfg: &ValidatedConfig, chord: &KeyChord) -> bool {
    cfg.passthrough_chords.iter().any(|c| c == chord)
}

river_dispatch!(
    RiverLayerShellOutputV1,
    ObjectId,
    |state, _p, event, oid, _qh| {
        if let river_layer_shell_output_v1::Event::NonExclusiveArea {
            x,
            y,
            width,
            height,
        } = event
            && let Some(entry) = state.layer_shell.outputs.get_mut(oid)
        {
            entry.non_exclusive = Some(Rect {
                x,
                y,
                width,
                height,
            });
        }
    }
);

river_dispatch!(
    RiverLayerShellSeatV1,
    ObjectId,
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
    ObjectId,
    |state, _p, event, _sid, _qh| {
        if let river_xkb_bindings_seat_v1::Event::ModifiersUpdate {
            new: WEnum::Value(new_mods),
            ..
        } = event
        {
            state
                .bindings
                .pending_events
                .push(PendingKeyEvent::ModifiersUpdate {
                    new_mods: new_mods.bits(),
                });
        }
    }
);

river_dispatch!(
    RiverXkbBindingV1,
    (ObjectId, KeyChord),
    |state, _p, event, data, _qh| {
        use river_xkb_binding_v1::Event as E;
        let (seat_id, chord) = data;
        let (sid, ch) = (seat_id.clone(), chord.clone());
        let ev = match event {
            E::Pressed => PendingKeyEvent::Pressed {
                seat_id: sid,
                chord: ch,
            },
            E::StopRepeat => PendingKeyEvent::StopRepeat {
                seat_id: sid,
                chord: ch,
            },
            E::Released => PendingKeyEvent::Released {
                seat_id: sid,
                chord: ch,
            },
        };
        state.bindings.pending_events.push(ev);
    }
);

wayland_client::delegate_noop!(RiverApp: ignore RiverLayerShellV1);
wayland_client::delegate_noop!(RiverApp: ignore RiverXkbBindingsV1);
