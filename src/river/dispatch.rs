use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_output::{self, WlOutput},
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
    wl_surface::WlSurface,
};
use wayland_client::{Proxy, WEnum};

use crate::command::{Point, ToggleMode};
use crate::interaction::GestureKind;
use crate::protocol::river_window_management_v1::{
    river_node_v1::RiverNodeV1,
    river_output_v1::{self, RiverOutputV1},
    river_pointer_binding_v1::{self, RiverPointerBindingV1},
    river_seat_v1::{self, RiverSeatV1},
    river_shell_surface_v1::RiverShellSurfaceV1,
    river_window_manager_v1::{self, RiverWindowManagerV1},
    river_window_v1::{self, RiverWindowV1},
};
use crate::protocol::single_pixel_buffer::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use crate::protocol::viewporter::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use crate::river::{
    OutputProxyEntry, PendingManageAction, PointerBindingKind, RiverApp, SeatProxyEntry,
    WindowProxyEntry,
};

river_dispatch!(
    WlRegistry,
    GlobalListContents,
    |state, registry, event, _d, qh| {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_output"
        {
            let wl_out = registry.bind::<WlOutput, u32, Self>(name, version.min(4), qh, name);
            state.output_ctl.bind_power_for_wl_output(name, &wl_out, qh);
            state.wl_outputs.entry(name).or_insert((wl_out, None));
        }
    }
);

river_dispatch!(WlOutput, u32, |state, _p, event, global_name, _qh| {
    if let wl_output::Event::Name { name } = event
        && let Some(entry) = state.wl_outputs.get_mut(global_name)
    {
        entry.1 = Some(name.clone());
        for out in state.outputs.values_mut() {
            if out.wl_output_name == Some(*global_name) {
                out.name = Some(name.clone());
            }
        }
    }
});

river_dispatch!(RiverWindowManagerV1, (), |state, _wm, event, _d, qh| {
    match event {
        river_window_manager_v1::Event::Unavailable => {
            tracing::error!("river_window_manager_v1 unavailable (another WM is active)");
            state.fatal_error =
                Some("river_window_manager_v1 is already owned or unavailable".into());
            state.stopped = true;
            state.loop_signal.stop();
        }
        river_window_manager_v1::Event::Finished => {
            state.stopped = true;
            state.loop_signal.stop();
        }
        river_window_manager_v1::Event::ManageStart => state.on_manage_start(),
        river_window_manager_v1::Event::RenderStart => state.on_render_start(),
        river_window_manager_v1::Event::SessionLocked => {
            state.pending_lock_change = Some(true);
        }
        river_window_manager_v1::Event::SessionUnlocked => {
            state.pending_lock_change = Some(false);
        }
        river_window_manager_v1::Event::Window { id } => {
            let oid = id.id();
            state.windows.insert(oid, WindowProxyEntry::new(id));
        }
        river_window_manager_v1::Event::Output { id } => {
            state.layer_shell.attach_output(&id, qh);
            let oid = id.id();
            state.outputs.insert(oid, OutputProxyEntry::new(id));
        }
        river_window_manager_v1::Event::Seat { id } => {
            state.layer_shell.attach_seat(&id, qh);
            state.bindings.attach_seat(&id, qh);
            state
                .input_ctl
                .apply_cursor_to_seat(&id, &state.state.config);
            let oid = id.id();
            state.seats.insert(oid, SeatProxyEntry::new(id));
        }
    }
}, children: [
    river_window_manager_v1::EVT_WINDOW_OPCODE => (RiverWindowV1, ()),
    river_window_manager_v1::EVT_OUTPUT_OPCODE => (RiverOutputV1, ()),
    river_window_manager_v1::EVT_SEAT_OPCODE => (RiverSeatV1, ()),
]);

river_dispatch!(RiverWindowV1, (), |state, proxy, event, _d, _qh| {
    let Some(entry) = state.windows.get_mut(&proxy.id()) else {
        return;
    };
    match event {
        river_window_v1::Event::Closed => {
            entry.closed = true;
        }
        river_window_v1::Event::Identifier { identifier } => {
            entry.identifier = Some(identifier);
        }
        river_window_v1::Event::AppId { app_id } => {
            entry.pending_app_id = Some(app_id);
        }
        river_window_v1::Event::Title { title } => {
            entry.pending_title = Some(title);
        }
        river_window_v1::Event::Parent { parent } => {
            entry.pending_parent = Some(parent.map(|p| p.id()));
        }
        river_window_v1::Event::DimensionsHint {
            min_width,
            min_height,
            max_width,
            max_height,
        } => {
            entry.min_size = (min_width, min_height);
            entry.max_size = (max_width, max_height);
        }
        river_window_v1::Event::Dimensions { width, height } => {
            entry.observed_dimensions = Some((width, height));
        }
        river_window_v1::Event::FullscreenRequested { .. } => {
            if let Some(wid) = entry.model_id.clone() {
                state.pending_actions.push(PendingManageAction::WindowCmd {
                    window: wid,
                    mode: ToggleMode::On,
                    fullscreen: true,
                });
            }
        }
        river_window_v1::Event::ExitFullscreenRequested => {
            if let Some(wid) = entry.model_id.clone() {
                state.pending_actions.push(PendingManageAction::WindowCmd {
                    window: wid,
                    mode: ToggleMode::Off,
                    fullscreen: true,
                });
            }
        }
        river_window_v1::Event::PointerMoveRequested { seat } => {
            if let Some(wid) = entry.model_id.clone() {
                state.pending_actions.push(PendingManageAction::StartGrab {
                    seat_obj: seat.id(),
                    window: wid,
                    kind: GestureKind::Move,
                    edges: None,
                });
            }
        }
        river_window_v1::Event::PointerResizeRequested { seat, edges } => {
            if let Some(wid) = entry.model_id.clone() {
                let bits = match edges {
                    WEnum::Value(e) => e.bits(),
                    WEnum::Unknown(b) => b,
                };
                let tuple = (bits & 4 != 0, bits & 8 != 0, bits & 1 != 0, bits & 2 != 0);
                state.pending_actions.push(PendingManageAction::StartGrab {
                    seat_obj: seat.id(),
                    window: wid,
                    kind: GestureKind::Resize,
                    edges: Some(tuple),
                });
            }
        }
        _ => {}
    }
});

river_dispatch!(RiverOutputV1, (), |state, proxy, event, _d, _qh| {
    let Some(out) = state.outputs.get_mut(&proxy.id()) else {
        return;
    };
    match event {
        river_output_v1::Event::Removed => out.removed = true,
        river_output_v1::Event::WlOutput { name } => {
            out.wl_output_name = Some(name);
            if let Some((_, Some(real_name))) = state.wl_outputs.get(&name) {
                out.name = Some(real_name.clone());
            }
        }
        river_output_v1::Event::Position { x, y } => out.pos = Some((x, y)),
        river_output_v1::Event::Dimensions { width, height } => out.dims = Some((width, height)),
        _ => {}
    }
});

river_dispatch!(RiverSeatV1, (), |state, proxy, event, _d, _qh| {
    let Some(seat) = state.seats.get_mut(&proxy.id()) else {
        return;
    };
    match event {
        river_seat_v1::Event::Removed => seat.removed = true,
        river_seat_v1::Event::WlSeat { name } => seat.wl_seat_name = Some(name),
        river_seat_v1::Event::PointerEnter { window } => {
            seat.entered_window = Some(window.id());
            seat.pointer_changed = true;
        }
        river_seat_v1::Event::PointerLeave => {
            seat.entered_window = None;
            seat.left_window = true;
            seat.pointer_changed = true;
        }
        river_seat_v1::Event::PointerPosition { x, y } => {
            seat.pointer_pos = Some(Point { x, y });
            seat.pointer_changed = true;
        }
        river_seat_v1::Event::WindowInteraction { window } => {
            seat.interacted_window = Some(window.id());
        }
        river_seat_v1::Event::OpDelta { dx, dy } => {
            seat.op_delta = Some((dx, dy));
        }
        river_seat_v1::Event::OpRelease => {
            seat.op_released = true;
        }
        _ => {}
    }
});

river_dispatch!(
    RiverPointerBindingV1,
    PointerBindingKind,
    |state, _p, event, kind, _qh| {
        if let river_pointer_binding_v1::Event::Pressed = event {
            state.pending_pointer_press = Some(*kind);
        }
    }
);

wayland_client::delegate_noop!(RiverApp: ignore WlCompositor);
wayland_client::delegate_noop!(RiverApp: ignore WlSurface);
wayland_client::delegate_noop!(RiverApp: ignore WlRegion);
wayland_client::delegate_noop!(RiverApp: ignore WlBuffer);
wayland_client::delegate_noop!(RiverApp: ignore WlSeat);
wayland_client::delegate_noop!(RiverApp: ignore WpSinglePixelBufferManagerV1);
wayland_client::delegate_noop!(RiverApp: ignore WpViewporter);
wayland_client::delegate_noop!(RiverApp: ignore WpViewport);
wayland_client::delegate_noop!(RiverApp: ignore RiverNodeV1);
wayland_client::delegate_noop!(RiverApp: ignore RiverShellSurfaceV1);
