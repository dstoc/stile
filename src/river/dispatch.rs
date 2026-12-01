use wayland_client::globals::GlobalListContents;

use super::*;

protocol_events! {
    WlRegistry [GlobalListContents] |app, registry, _, _| {
        E::Global { name, interface, version } if interface == "wl_output" =>
            app.bind_wl_output(registry, name, version),
        E::GlobalRemove { name } => {
            if let Some(output) = app.output_ctl.globals.remove(&name) {
                if let Some(power) = output.power { power.destroy(); }
                if output.wl.version() >= 3 { output.wl.release(); }
                app.output_report_changed();
            }
        }
    }
    WlOutput [u32] |app, _, global, _| [let output = app.output_ctl.globals.get_mut(global)] {
        E::Name { name } if output.name.as_ref() != Some(&name) => {
            output.name = Some(name);
            app.output_report_changed();
        }
    }

    RiverWindowManagerV1 [()] |state, _, _, qh| {
        E::Unavailable => {
            tracing::error!("river_window_manager_v1 unavailable (another WM is active)");
            state.fatal_error =
                Some("river_window_manager_v1 is already owned or unavailable".into());
            state.shutdown = Some(Shutdown::Stop);
        }
        E::Finished => state.shutdown = Some(Shutdown::Stop),
        E::ManageStart => state.on_manage_start(),
        E::RenderStart => state.on_render_start(),
        E::SessionLocked => state.txn.lock_change = Some(true),
        E::SessionUnlocked => state.txn.lock_change = Some(false),
        E::Window { id } => {
            state.windows.insert(id, WindowProxyEntry::default());
        }
        E::Output { id } => {
            let layer = state.extensions.layer_shell.as_ref().map(|ls| ls.get_output(&id, qh, id.clone()));
            state.outputs.insert(id, OutputProxyEntry { layer, ..Default::default() });
        }
        E::Seat { id } => {
            let layer_seat = state.extensions.layer_shell.as_ref().map(|ls| ls.get_seat(&id, qh, id.clone()));
            let mut seat = SeatProxyEntry { layer_seat, ..Default::default() };
            seat.apply_cursor(&id, &state.state.config);
            state.seats.insert(id, seat);
        }
    } => children [
        EVT_WINDOW_OPCODE => (RiverWindowV1, ()),
        EVT_OUTPUT_OPCODE => (RiverOutputV1, ()),
        EVT_SEAT_OPCODE => (RiverSeatV1, ()),
    ]

    RiverWindowV1 [()] |state, proxy, _, _| [let entry = state.windows.get_mut(proxy)] {
        E::Closed => state.txn.closed.push(proxy.clone()),
        E::Identifier { identifier } if !state.window_proxies.contains_key(&entry.id) => {
            entry.id = identifier
        }
        E::AppId { app_id } => entry.pending.get_or_insert_default().app_id = app_id,
        E::Title { title } => entry.pending.get_or_insert_default().title = title,
        E::Parent { parent } => entry.pending.get_or_insert_default().parent = Some(parent),
        E::DimensionsHint {
            min_width,
            min_height,
            max_width,
            max_height,
        } => {
            entry.pending.get_or_insert_default().size_hint =
                Some([(min_width, min_height), (max_width, max_height)]);
        }
        E::Dimensions { width, height } => entry.observed_dimensions = Some((width, height)),
        event if state.window_proxies.contains_key(&entry.id) => {
            use crate::command::ToggleMode::{Off, On};
            use PendingManageAction::{Fullscreen, Grab};
            let id = &entry.id;
            state.txn.actions.push(match event {
                E::FullscreenRequested { .. } => Fullscreen(id.clone(), On),
                E::ExitFullscreenRequested => Fullscreen(id.clone(), Off),
                E::PointerMoveRequested { seat } => Grab(id.clone(), seat, GestureKind::Move, None),
                E::PointerResizeRequested { seat, edges } => {
                    let bits = u32::from(edges);
                    let sides = [Edges::Left, Edges::Right, Edges::Top, Edges::Bottom].map(|edge| bits & edge.bits() != 0);
                    Grab(id.clone(), seat, GestureKind::Resize, Some(sides.into()))
                }
                _ => return,
            });
        }
    }
    RiverOutputV1 [()] |state, proxy, _, _| [let out = state.outputs.get_mut(proxy)] {
        E::Removed => state.txn.removed_outputs.push(proxy.clone()),
        E::WlOutput { name } => out.wl_output_name = Some(name),
        E::Position { x, y } => out.pos = Some((x, y)),
        E::Dimensions { width, height } => out.dims = Some((width, height)),
    }
    RiverSeatV1 [()] |state, proxy, _, _| [let seat = state.seats.get_mut(proxy)] {
        E::Removed => {
            seat.removed = true;
            state.txn.removed_seats.push(proxy.clone());
        }
        E::PointerEnter { window } => {
            seat.entered_window = Some(window);
            seat.pointer_events.pointer_changed = true;
        }
        E::PointerLeave => {
            seat.entered_window = None;
            seat.pointer_events.left_window = true;
            seat.pointer_events.pointer_changed = true;
        }
        E::PointerPosition { x, y } => {
            seat.pointer_pos = Some(Point { x, y });
            seat.pointer_events.pointer_changed = true;
        }
        E::WindowInteraction { window } => seat.pointer_events.interacted_window = Some(window),
        E::OpDelta { dx, dy } => seat.pointer_events.op_delta = Some((dx, dy)),
        E::OpRelease => seat.pointer_events.op_released = true,
    }
    RiverPointerBindingV1 [(RiverSeatV1, GestureKind)] |app, _, binding, _| {
        E::Pressed => app.txn.pointer_press = Some(binding.clone()),
    }
}
