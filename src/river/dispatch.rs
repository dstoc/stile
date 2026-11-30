use super::*;
use crate::command::ToggleMode;
use crate::protocol::river_window_management_v1::{
    river_output_v1 as output, river_seat_v1 as seat, river_window_manager_v1 as manager,
    river_window_v1 as window,
};
use crate::protocol::river_xkb_bindings_v1::river_xkb_binding_v1 as key;
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_output,
    wl_registry::{self, WlRegistry},
};
river_dispatch!(
    WlRegistry,
    GlobalListContents,
    |state, registry, ev, _data, qh| {
        match ev {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_output" => {
                registry.bind::<WlOutput, _, Self>(name, version.min(4), qh, name);
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.names.remove(&name);
            }
            _ => {}
        }
    }
);
river_dispatch!(WlOutput, u32, |state, _p, ev, name, _qh| {
    if let wl_output::Event::Name { name: label } = ev {
        state.names.insert(*name, label);
    }
});
impl wayland_client::Dispatch<RiverWindowManagerV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        _: &RiverWindowManagerV1,
        ev: manager::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match ev {
            manager::Event::Unavailable => {
                state.failed = true;
                state.stopped = true;
            }
            manager::Event::Finished => state.stopped = true,
            manager::Event::SessionLocked => state.state.locked = true,
            manager::Event::SessionUnlocked => state.state.locked = false,
            manager::Event::ManageStart => state.manage(),
            manager::Event::RenderStart => state.render(),
            manager::Event::Window { id } => {
                state.windows.insert(
                    window_id(&id),
                    Window {
                        proxy: id,
                        node: None,
                        title: None,
                        app_id: None,
                        parent: None,
                        initial_dimensions: None,
                        last: None,
                    },
                );
            }
            manager::Event::Output { id } => {
                state.outputs.insert(
                    u64::from(id.id().protocol_id()),
                    Output {
                        proxy: id,
                        geometry: Rect::new(0, 0, 0, 0),
                        global: None,
                    },
                );
            }
            manager::Event::Seat { id } => {
                let bindings = state
                    .state
                    .config
                    .bindings
                    .keys()
                    .map(|k| {
                        let px = state.xkb.get_xkb_binding(
                            &id,
                            k.keysym,
                            Modifiers::from_bits_truncate(k.modifiers),
                            qh,
                            k.clone(),
                        );
                        (k.clone(), px, false)
                    })
                    .collect();
                let seat_id = id.id().protocol_id();
                let modifiers = Modifiers::from_bits_truncate(state.state.config.mod_mask);
                let buttons = [(0x110, GestureKind::Move), (0x111, GestureKind::Resize)].map(
                    |(button, kind)| id.get_pointer_binding(button, modifiers, qh, (seat_id, kind)),
                );
                state.seats.insert(
                    id.id().protocol_id(),
                    Seat {
                        proxy: id,
                        bindings,
                        entered: None,
                        buttons,
                        buttons_enabled: false,
                        position: None,
                        press: None,
                        grab: None,
                        delta: None,
                        release: false,
                    },
                );
            }
        }
    }
    wayland_client::event_created_child!(RiverApp, RiverWindowManagerV1, [
        manager::EVT_WINDOW_OPCODE => (RiverWindowV1,()),
        manager::EVT_OUTPUT_OPCODE => (RiverOutputV1,()),
        manager::EVT_SEAT_OPCODE => (RiverSeatV1, ()),
    ]);
}
river_dispatch!(RiverWindowV1, (), |state, px, ev, _d, _qh| {
    let id = window_id(px);
    let Some(w) = state.windows.get_mut(&id) else {
        return;
    };
    match ev {
        window::Event::AppId { app_id } => w.app_id = app_id,
        window::Event::Title { title } => w.title = title,
        window::Event::Parent { parent } => w.parent = parent.as_ref().map(window_id),
        window::Event::Closed => {
            if let Some(node) = w.node.take() {
                node.destroy();
            }
            px.destroy();
            state.windows.remove(&id);
            state.state.remove_window(&id);
        }
        window::Event::Dimensions { width, height } => {
            if let Some(rec) = state.state.windows.get_mut(&id) {
                rec.observed_dimensions = Some((width, height));
            } else {
                w.initial_dimensions = Some((width, height));
            }
        }
        window::Event::FullscreenRequested { .. } | window::Event::ExitFullscreenRequested => {
            let mode = if matches!(ev, window::Event::ExitFullscreenRequested) {
                ToggleMode::Off
            } else {
                ToggleMode::On
            };
            state.actions.push(Action {
                cmd: Command::Fullscreen {
                    mode,
                    window: Some(id),
                },
                reply: None,
                warp: Some(false),
            });
        }
        _ => {}
    }
});
river_dispatch!(RiverOutputV1, (), |state, px, ev, _d, _qh| {
    let id = u64::from(px.id().protocol_id());
    let Some(o) = state.outputs.get_mut(&id) else {
        return;
    };
    match ev {
        output::Event::WlOutput { name } => o.global = Some(name),
        output::Event::Position { x, y } => {
            o.geometry.x = x;
            o.geometry.y = y;
        }
        output::Event::Dimensions { width, height } => {
            o.geometry.width = width;
            o.geometry.height = height;
        }
        output::Event::Removed => {
            state.state.remove_output(id);
            state.outputs.remove(&id);
            px.destroy();
        }
        _ => {}
    }
});
river_dispatch!(RiverSeatV1, (), |state, px, ev, _d, _qh| {
    let id = px.id().protocol_id();
    let Some(s) = state.seats.get_mut(&id) else {
        return;
    };
    match ev {
        seat::Event::PointerEnter { window } => s.entered = Some(window_id(&window)),
        seat::Event::PointerLeave => {
            s.entered = None;
            state.state.pointer_left_window();
        }
        seat::Event::PointerPosition { x, y } => {
            let pos = Point { x, y };
            s.position = Some(pos);
            state
                .state
                .observe_pointer_position(pos, s.entered.as_deref());
        }
        seat::Event::OpDelta { dx, dy } => s.delta = Some((dx, dy)),
        seat::Event::OpRelease => s.release = true,
        seat::Event::WindowInteraction { window } => {
            state.state.handle_window_interaction(&window_id(&window));
        }
        seat::Event::Removed => {
            if let Some(grab) = s.grab.take() {
                cancel_grab(&mut state.state, grab);
            }
            for b in &s.buttons {
                b.destroy();
            }
            for (_, b, _) in s.bindings.drain(..) {
                b.destroy();
            }
            px.destroy();
            state.seats.remove(&id);
        }
        _ => {}
    }
});
river_dispatch!(RiverXkbBindingV1, KeyChord, |state, _px, ev, k, _qh| {
    if let key::Event::Pressed = ev {
        let binding = &state.state.config.bindings[k];
        state.actions.push(Action {
            cmd: binding.command.clone(),
            reply: None,
            warp: binding.warp,
        });
    }
});
wayland_client::delegate_noop!(RiverApp: ignore RiverXkbBindingsV1);
wayland_client::delegate_noop!(RiverApp: ignore RiverNodeV1);

river_dispatch!(
    RiverPointerBindingV1,
    (u32, GestureKind),
    |app, _p, event, binding, _qh| {
        if let pointer::Event::Pressed = event
            && let Some(seat) = app.seats.get_mut(&binding.0)
        {
            seat.press = Some(binding.1);
        }
    }
);
