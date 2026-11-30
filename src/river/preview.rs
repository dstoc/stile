use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_surface::WlSurface;

use super::Protocols;
use crate::command::Rect;
use crate::protocol::river_window_management_v1::river_node_v1::RiverNodeV1;
use crate::protocol::river_window_management_v1::river_shell_surface_v1::RiverShellSurfaceV1;
use crate::protocol::river_window_management_v1::river_window_manager_v1::RiverWindowManagerV1;
use crate::protocol::single_pixel_buffer::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use crate::protocol::viewporter::wp_viewport::WpViewport;
use crate::protocol::viewporter::wp_viewporter::WpViewporter;

pub struct DropPreview {
    surface: WlSurface,
    buffer: WlBuffer,
    viewport: WpViewport,
    shell_surface: RiverShellSurfaceV1,
    node: RiverNodeV1,
    last_rect: Option<Rect>,
}

impl DropPreview {
    pub(super) fn new(
        protocols: &Protocols<'_>,
        wm: &RiverWindowManagerV1,
    ) -> Result<Self, String> {
        let qh = protocols.qh;
        let compositor: WlCompositor = protocols.required(4..=6)?;
        let spbm: WpSinglePixelBufferManagerV1 = protocols.required(1..=1)?;
        let viewporter: WpViewporter = protocols.required(1..=1)?;
        let surface = compositor.create_surface(qh, ());
        let empty = compositor.create_region(qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();

        let buffer =
            spbm.create_u32_rgba_buffer(0x3333_3333, 0x8888_8888, 0xFFFF_FFFF, 0x5555_5555, qh, ());
        let viewport = viewporter.get_viewport(&surface, qh, ());
        let shell_surface = wm.get_shell_surface(&surface, qh, ());
        let node = shell_surface.get_node(qh, ());

        Ok(Self {
            surface,
            buffer,
            viewport,
            shell_surface,
            node,
            last_rect: None,
        })
    }

    pub fn sync_in_render(&mut self, rect: Option<Rect>) {
        let rect = rect.filter(|r| r.width > 0 && r.height > 0);
        if rect.is_some() {
            self.node.place_top();
        }
        if rect == self.last_rect {
            return;
        }
        if let Some(r) = rect {
            self.node.set_position(r.x, r.y);
            self.viewport.set_destination(r.width, r.height);
            self.surface.attach(Some(&self.buffer), 0, 0);
            self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        } else {
            self.viewport.set_destination(-1, -1);
            self.surface.attach(None, 0, 0);
        }
        self.shell_surface.sync_next_commit();
        self.surface.commit();
        self.last_rect = rect;
    }
}

impl Drop for DropPreview {
    fn drop(&mut self) {
        self.node.destroy();
        self.shell_surface.destroy();
        self.viewport.destroy();
        self.buffer.destroy();
        self.surface.destroy();
    }
}
