use wayland_client::QueueHandle;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_surface::WlSurface;

use crate::command::Rect;
use crate::protocol::river_window_management_v1::river_node_v1::RiverNodeV1;
use crate::protocol::river_window_management_v1::river_shell_surface_v1::RiverShellSurfaceV1;
use crate::protocol::river_window_management_v1::river_window_manager_v1::RiverWindowManagerV1;
use crate::protocol::single_pixel_buffer::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use crate::protocol::viewporter::wp_viewport::WpViewport;
use crate::protocol::viewporter::wp_viewporter::WpViewporter;
use crate::river::RiverApp;

pub struct DropPreview {
    surface: WlSurface,
    buffer: WlBuffer,
    viewport: WpViewport,
    shell_surface: RiverShellSurfaceV1,
    node: RiverNodeV1,
    visible: bool,
    last_rect: Option<Rect>,
}

impl DropPreview {
    pub fn new(
        qh: &QueueHandle<RiverApp>,
        compositor: &WlCompositor,
        spbm: &WpSinglePixelBufferManagerV1,
        viewporter: &WpViewporter,
        wm: &RiverWindowManagerV1,
    ) -> Self {
        let surface = compositor.create_surface(qh, ());
        let empty = compositor.create_region(qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();

        let buffer =
            spbm.create_u32_rgba_buffer(0x3333_3333, 0x8888_8888, 0xFFFF_FFFF, 0x5555_5555, qh, ());
        let viewport = viewporter.get_viewport(&surface, qh, ());
        let shell_surface = wm.get_shell_surface(&surface, qh, ());
        let node = shell_surface.get_node(qh, ());

        Self {
            surface,
            buffer,
            viewport,
            shell_surface,
            node,
            visible: false,
            last_rect: None,
        }
    }

    pub fn sync_in_render(&mut self, rect: Option<Rect>) {
        match rect {
            Some(r) if r.width > 0 && r.height > 0 => {
                if self.visible && self.last_rect == Some(r) {
                    self.node.place_top();
                    return;
                }
                self.node.place_top();
                self.node.set_position(r.x, r.y);
                self.viewport.set_destination(r.width, r.height);
                self.surface.attach(Some(&self.buffer), 0, 0);
                self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                self.shell_surface.sync_next_commit();
                self.surface.commit();
                self.visible = true;
                self.last_rect = Some(r);
            }
            _ if self.visible => {
                self.viewport.set_destination(-1, -1);
                self.surface.attach(None, 0, 0);
                self.shell_surface.sync_next_commit();
                self.surface.commit();
                self.visible = false;
                self.last_rect = None;
            }
            _ => {}
        }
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
