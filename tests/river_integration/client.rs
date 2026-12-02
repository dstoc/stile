use std::collections::HashMap;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_registry::{self, WlRegistry},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

enum ClientCmd {
    SpawnWindow {
        handle: u64,
        app_id: String,
        title: String,
        parent: Option<u64>,
        fixed_size: Option<(i32, i32)>,
        reply: mpsc::Sender<()>,
    },
    CloseWindow {
        handle: u64,
    },
    SetWindowParent {
        handle: u64,
        parent: Option<u64>,
        title: String,
    },
    Draw {
        handle: u64,
        width: i32,
        height: i32,
    },
    SpawnLayer {
        handle: u64,
        exclusive_zone: i32,
        kb: KeyboardInteractivity,
        reply: mpsc::Sender<()>,
    },
    CloseLayer {
        handle: u64,
    },
    Quit,
}

struct ManagedWindow {
    surface: WlSurface,
    xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    pending_size: (i32, i32),
    fixed_size: Option<(i32, i32)>,
    buffer: Option<WlBuffer>,
    ready_tx: Option<mpsc::Sender<()>>,
}

struct ManagedLayer {
    surface: WlSurface,
    layer_surface: ZwlrLayerSurfaceV1,
    buffer: Option<WlBuffer>,
    ready_tx: Option<mpsc::Sender<()>>,
}

struct WaylandApp {
    compositor: WlCompositor,
    shm: WlShm,
    xdg_wm_base: XdgWmBase,
    layer_shell: Option<ZwlrLayerShellV1>,
    windows: HashMap<u64, ManagedWindow>,
    xdg_to_handle: HashMap<ObjectId, u64>,
    toplevel_to_handle: HashMap<ObjectId, u64>,
    layers: HashMap<u64, ManagedLayer>,
    layer_to_handle: HashMap<ObjectId, u64>,
}

impl WaylandApp {
    fn attach_buffer(
        &self,
        qh: &QueueHandle<Self>,
        surface: &WlSurface,
        w: i32,
        h: i32,
    ) -> WlBuffer {
        let stride = w * 4;
        let len = (stride * h) as u64;
        let fd = memfd_create(c"stile-test-buf", MemfdFlags::CLOEXEC).unwrap();
        let file = std::fs::File::from(fd);
        file.set_len(len).unwrap();
        let pool = self.shm.create_pool(file.as_fd(), len as i32, qh, ());
        let buf = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
        pool.destroy();
        surface.attach(Some(&buf), 0, 0);
        surface.commit();
        buf
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for WaylandApp {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<XdgWmBase, ()> for WaylandApp {
    fn event(
        _: &mut Self,
        proxy: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            proxy.pong(serial);
        }
    }
}
impl Dispatch<XdgSurface, ()> for WaylandApp {
    fn event(
        state: &mut Self,
        proxy: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(&handle) = state.xdg_to_handle.get(&proxy.id())
        {
            proxy.ack_configure(serial);
            let (surf, (w, h), old_buf) = {
                let win = state.windows.get_mut(&handle).unwrap();
                let dims = win
                    .fixed_size
                    .unwrap_or((win.pending_size.0.max(240), win.pending_size.1.max(180)));
                (win.surface.clone(), dims, win.buffer.take())
            };
            if let Some(b) = old_buf {
                b.destroy();
            }
            let buf = state.attach_buffer(qh, &surf, w, h);
            if let Some(win) = state.windows.get_mut(&handle) {
                win.buffer = Some(buf);
                if let Some(tx) = win.ready_tx.take() {
                    let _ = tx.send(());
                }
            }
        }
    }
}
impl Dispatch<XdgToplevel, ()> for WaylandApp {
    fn event(
        state: &mut Self,
        proxy: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(&handle) = state.toplevel_to_handle.get(&proxy.id()) else {
            return;
        };
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if let Some(win) = state.windows.get_mut(&handle) {
                    win.pending_size = (width, height);
                }
            }
            xdg_toplevel::Event::Close => {
                if let Some(mut win) = state.windows.remove(&handle) {
                    state.xdg_to_handle.remove(&win.xdg_surface.id());
                    state.toplevel_to_handle.remove(&win.toplevel.id());
                    if let Some(b) = win.buffer.take() {
                        b.destroy();
                    }
                    win.toplevel.destroy();
                    win.xdg_surface.destroy();
                    win.surface.destroy();
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<ZwlrLayerSurfaceV1, ()> for WaylandApp {
    fn event(
        state: &mut Self,
        proxy: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(&handle) = state.layer_to_handle.get(&proxy.id()) else {
            return;
        };
        if let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            proxy.ack_configure(serial);
            let (surf, old_buf) = {
                let ls = state.layers.get_mut(&handle).unwrap();
                (ls.surface.clone(), ls.buffer.take())
            };
            if let Some(b) = old_buf {
                b.destroy();
            }
            let buf = state.attach_buffer(qh, &surf, width.max(200) as i32, height.max(40) as i32);
            if let Some(ls) = state.layers.get_mut(&handle) {
                ls.buffer = Some(buf);
                if let Some(tx) = ls.ready_tx.take() {
                    let _ = tx.send(());
                }
            }
        }
    }
}
wayland_client::delegate_noop!(WaylandApp: ignore WlCompositor);
wayland_client::delegate_noop!(WaylandApp: ignore WlSurface);
wayland_client::delegate_noop!(WaylandApp: ignore WlShm);
wayland_client::delegate_noop!(WaylandApp: ignore WlShmPool);
wayland_client::delegate_noop!(WaylandApp: ignore WlBuffer);
wayland_client::delegate_noop!(WaylandApp: ignore ZwlrLayerShellV1);

pub(super) struct WaylandDriver {
    tx: mpsc::Sender<ClientCmd>,
    join: Option<thread::JoinHandle<()>>,
    next_handle: u64,
}

impl WaylandDriver {
    pub(super) fn connect(sock_path: &Path) -> Self {
        let stream = UnixStream::connect(sock_path).expect("connect wayland display");
        let conn = Connection::from_socket(stream).expect("wayland Connection::from_socket");
        let (globals, mut queue) = registry_queue_init::<WaylandApp>(&conn).unwrap();
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).unwrap();
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let xdg_wm_base: XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let layer_shell: Option<ZwlrLayerShellV1> = globals.bind(&qh, 1..=4, ()).ok();
        let mut state = WaylandApp {
            compositor,
            shm,
            xdg_wm_base,
            layer_shell,
            windows: HashMap::new(),
            xdg_to_handle: HashMap::new(),
            toplevel_to_handle: HashMap::new(),
            layers: HashMap::new(),
            layer_to_handle: HashMap::new(),
        };
        queue.roundtrip(&mut state).unwrap();

        let (tx, rx) = mpsc::channel::<ClientCmd>();
        let join = thread::spawn(move || {
            loop {
                while let Ok(cmd) = rx.try_recv() {
                    match cmd {
                        ClientCmd::Quit => return,
                        ClientCmd::SpawnWindow {
                            handle,
                            app_id,
                            title,
                            parent,
                            fixed_size,
                            reply,
                        } => {
                            let surf = state.compositor.create_surface(&qh, ());
                            let xs = state.xdg_wm_base.get_xdg_surface(&surf, &qh, ());
                            let tl = xs.get_toplevel(&qh, ());
                            tl.set_app_id(app_id);
                            tl.set_title(title);
                            if let Some(ph) = parent
                                && let Some(pw) = state.windows.get(&ph)
                            {
                                tl.set_parent(Some(&pw.toplevel));
                            }
                            surf.commit();
                            state.xdg_to_handle.insert(xs.id(), handle);
                            state.toplevel_to_handle.insert(tl.id(), handle);
                            state.windows.insert(
                                handle,
                                ManagedWindow {
                                    surface: surf,
                                    xdg_surface: xs,
                                    toplevel: tl,
                                    pending_size: (0, 0),
                                    fixed_size,
                                    buffer: None,
                                    ready_tx: Some(reply),
                                },
                            );
                        }
                        ClientCmd::Draw {
                            handle,
                            width,
                            height,
                        } => {
                            let surface = &state.windows[&handle].surface;
                            let buffer = state.attach_buffer(&qh, surface, width, height);
                            if let Some(old) = state
                                .windows
                                .get_mut(&handle)
                                .unwrap()
                                .buffer
                                .replace(buffer)
                            {
                                old.destroy();
                            }
                        }
                        ClientCmd::SetWindowParent {
                            handle,
                            parent,
                            title,
                        } => {
                            let win = &state.windows[&handle];
                            let parent = parent.map(|p| &state.windows[&p].toplevel);
                            win.toplevel.set_parent(parent);
                            win.toplevel.set_title(title);
                            win.surface.commit();
                        }
                        ClientCmd::CloseWindow { handle } => {
                            if let Some(mut w) = state.windows.remove(&handle) {
                                state.xdg_to_handle.remove(&w.xdg_surface.id());
                                state.toplevel_to_handle.remove(&w.toplevel.id());
                                if let Some(b) = w.buffer.take() {
                                    b.destroy();
                                }
                                w.toplevel.destroy();
                                w.xdg_surface.destroy();
                                w.surface.destroy();
                            }
                        }
                        ClientCmd::SpawnLayer {
                            handle,
                            exclusive_zone,
                            kb,
                            reply,
                        } => {
                            let ls_global =
                                state.layer_shell.as_ref().expect("zwlr_layer_shell_v1");
                            let surf = state.compositor.create_surface(&qh, ());
                            let ls = ls_global.get_layer_surface(
                                &surf,
                                None,
                                Layer::Top,
                                "test".into(),
                                &qh,
                                (),
                            );
                            ls.set_size(0, exclusive_zone.max(20) as u32);
                            ls.set_anchor(Anchor::Top | Anchor::Left | Anchor::Right);
                            ls.set_exclusive_zone(exclusive_zone);
                            ls.set_keyboard_interactivity(kb);
                            surf.commit();
                            state.layer_to_handle.insert(ls.id(), handle);
                            state.layers.insert(
                                handle,
                                ManagedLayer {
                                    surface: surf,
                                    layer_surface: ls,
                                    buffer: None,
                                    ready_tx: Some(reply),
                                },
                            );
                        }
                        ClientCmd::CloseLayer { handle } => {
                            if let Some(mut ls) = state.layers.remove(&handle) {
                                state.layer_to_handle.remove(&ls.layer_surface.id());
                                if let Some(b) = ls.buffer.take() {
                                    b.destroy();
                                }
                                ls.layer_surface.destroy();
                                ls.surface.destroy();
                            }
                        }
                    }
                }
                let _ = conn.flush();
                let _ = queue.dispatch_pending(&mut state);
                if let Some(guard) = conn.prepare_read() {
                    let fd = conn.as_fd();
                    let mut pfd = [PollFd::new(&fd, PollFlags::IN)];
                    let _ = poll(
                        &mut pfd,
                        Some(&rustix::event::Timespec {
                            tv_sec: 0,
                            tv_nsec: 15_000_000,
                        }),
                    );
                    if pfd[0].revents().contains(PollFlags::IN) {
                        let _ = guard.read();
                    } else {
                        drop(guard);
                    }
                    let _ = queue.dispatch_pending(&mut state);
                }
            }
        });
        Self {
            tx,
            join: Some(join),
            next_handle: 1,
        }
    }

    pub(super) fn spawn_window(
        &mut self,
        app_id: &str,
        title: &str,
        parent: Option<u64>,
        fixed_size: Option<(i32, i32)>,
    ) -> u64 {
        let handle = self.next_handle;
        self.next_handle += 1;
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(ClientCmd::SpawnWindow {
                handle,
                app_id: app_id.to_owned(),
                title: title.to_owned(),
                parent,
                fixed_size,
                reply,
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(3))
            .expect("window configure ack timeout");
        handle
    }

    pub(super) fn draw(&self, handle: u64, width: i32, height: i32) {
        self.tx
            .send(ClientCmd::Draw {
                handle,
                width,
                height,
            })
            .unwrap();
    }

    pub(super) fn set_window_parent(&self, handle: u64, parent: Option<u64>, title: &str) {
        self.tx
            .send(ClientCmd::SetWindowParent {
                handle,
                parent,
                title: title.into(),
            })
            .unwrap();
    }

    pub(super) fn close_window(&self, handle: u64) {
        let _ = self.tx.send(ClientCmd::CloseWindow { handle });
    }

    pub(super) fn spawn_layer(&mut self, exclusive_zone: i32, kb: KeyboardInteractivity) -> u64 {
        let handle = self.next_handle;
        self.next_handle += 1;
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(ClientCmd::SpawnLayer {
                handle,
                exclusive_zone,
                kb,
                reply,
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(3))
            .expect("layer configure ack timeout");
        handle
    }

    pub(super) fn close_layer(&self, handle: u64) {
        let _ = self.tx.send(ClientCmd::CloseLayer { handle });
    }
}

impl Drop for WaylandDriver {
    fn drop(&mut self) {
        let _ = self.tx.send(ClientCmd::Quit);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
