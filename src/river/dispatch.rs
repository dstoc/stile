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

use super::*;
use crate::protocol::river_window_management_v1::{
    river_output_v1, river_pointer_binding_v1, river_seat_v1,
    river_shell_surface_v1::RiverShellSurfaceV1, river_window_manager_v1,
};
use crate::protocol::single_pixel_buffer::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use crate::protocol::viewporter::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};

river_dispatch!(
    WlRegistry,
    GlobalListContents,
    |state, registry, event, _d, _qh| {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_output"
        {
            state.bind_wl_output(registry, name, version);
        }
    }
);

river_dispatch!(WlOutput, u32, |state, _p, event, global_name, _qh| {
    if let wl_output::Event::Name { name } = event
        && let Some(entry) = state.output_ctl.globals.get_mut(global_name)
    {
        entry.name = Some(name.clone());
        for out in state.outputs.values_mut() {
            if out.wl_output_name == Some(*global_name) {
                out.name = Some(name.clone());
            }
        }
    }
});

river_dispatch!(RiverWindowManagerV1, (), |state, _wm, event, _d, qh| {
    use river_window_manager_v1::Event as E;
    match event {
        E::Unavailable => {
            tracing::error!("river_window_manager_v1 unavailable (another WM is active)");
            state.fatal_error =
                Some("river_window_manager_v1 is already owned or unavailable".into());
            state.stopped = true;
        }
        E::Finished => state.stopped = true,
        E::ManageStart => state.on_manage_start(),
        E::RenderStart => state.on_render_start(),
        E::SessionLocked => state.txn.lock_change = Some(true),
        E::SessionUnlocked => state.txn.lock_change = Some(false),
        E::Window { id } => {
            state.windows.insert(id, WindowProxyEntry::default());
        }
        E::Output { id } => {
            let layer = state.layer_shell.as_ref().map(|ls| ls.get_output(&id, qh, id.clone()));
            state.outputs.insert(id, OutputProxyEntry { layer, ..Default::default() });
        }
        E::Seat { id } => {
            let layer_seat = state.layer_shell.as_ref().map(|ls| ls.get_seat(&id, qh, id.clone()));
            let mut seat = SeatProxyEntry { layer_seat, ..Default::default() };
            seat.apply_cursor(&id, &state.state.config);
            state.seats.insert(id, seat);
        }
    }
}, children: [
    river_window_manager_v1::EVT_WINDOW_OPCODE => (RiverWindowV1, ()),
    river_window_manager_v1::EVT_OUTPUT_OPCODE => (RiverOutputV1, ()),
    river_window_manager_v1::EVT_SEAT_OPCODE => (RiverSeatV1, ()),
]);

river_dispatch!(RiverWindowV1, (), |state, proxy, event, _d, _qh| {
    let Some(entry) = state.windows.get_mut(proxy) else {
        return;
    };
    use river_window_v1::Event as E;
    match event {
        E::Closed => entry.closed = true,
        E::Identifier { identifier } if !state.window_proxies.contains_key(&entry.id) => {
            entry.id = identifier
        }
        E::AppId { app_id } => entry.pending.get_or_insert_default().app_id = app_id,
        E::Title { title } => entry.pending.get_or_insert_default().title = title,
        E::Parent { parent } => entry.pending.get_or_insert_default().parent = parent,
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
        E::FullscreenRequested { .. }
        | E::ExitFullscreenRequested
        | E::PointerMoveRequested { .. }
        | E::PointerResizeRequested { .. }
            if state.window_proxies.contains_key(&entry.id) =>
        {
            state
                .txn
                .actions
                .push(PendingManageAction::Window(entry.id.clone(), event));
        }
        _ => {}
    }
});

river_dispatch!(RiverOutputV1, (), |state, proxy, event, _d, _qh| {
    let Some(out) = state.outputs.get_mut(proxy) else {
        return;
    };
    use river_output_v1::Event as E;
    match event {
        E::Removed => out.removed = true,
        E::WlOutput { name } => {
            out.wl_output_name = Some(name);
            if let Some(wl) = state.output_ctl.globals.get(&name)
                && wl.name.is_some()
            {
                out.name.clone_from(&wl.name);
            }
        }
        E::Position { x, y } => out.pos = Some((x, y)),
        E::Dimensions { width, height } => out.dims = Some((width, height)),
        _ => {}
    }
});

river_dispatch!(RiverSeatV1, (), |state, proxy, event, _d, _qh| {
    let Some(seat) = state.seats.get_mut(proxy) else {
        return;
    };
    use river_seat_v1::Event as E;
    match event {
        E::Removed => seat.removed = true,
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
        _ => {}
    }
});

river_dispatch!(
    RiverPointerBindingV1,
    (RiverSeatV1, GestureKind),
    |state, _p, event, binding, _qh| {
        if let river_pointer_binding_v1::Event::Pressed = event {
            state.txn.pointer_press = Some(binding.clone());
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
