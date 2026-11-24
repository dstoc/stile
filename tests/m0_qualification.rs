use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use stile::protocol::river_window_management_v1::{
    river_output_v1::RiverOutputV1,
    river_seat_v1::RiverSeatV1,
    river_window_manager_v1::{self, RiverWindowManagerV1},
    river_window_v1::RiverWindowV1,
};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle};

struct HeadlessRiver {
    runtime_dir: PathBuf,
    wayland_display: String,
    child: Child,
}

impl HeadlessRiver {
    fn spawn() -> Self {
        let river_bin = Path::new("/opt/tools/river-out/bin/river");
        assert!(
            river_bin.exists(),
            "missing River binary at {}",
            river_bin.display()
        );

        let unique = format!(
            "stile-m0-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let runtime_dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();

        let ready_file = runtime_dir.join("ready");
        let init_cmd = format!(
            "printf '%s' \"$WAYLAND_DISPLAY\" > '{}'",
            ready_file.display()
        );

        let child = Command::new(river_bin)
            .arg("-no-xwayland")
            .arg("-log-level")
            .arg("info")
            .arg("-c")
            .arg(&init_cmd)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("XKB_CONFIG_ROOT", "/usr/share/X11/xkb")
            .env("WLR_BACKENDS", "headless")
            .env("WLR_HEADLESS_OUTPUTS", "2")
            .env("WLR_RENDERER", "pixman")
            .env(
                "LD_LIBRARY_PATH",
                "/opt/tools/river-out/lib/x86_64-linux-gnu",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn headless river");

        let deadline = Instant::now() + Duration::from_secs(5);
        let wayland_display = loop {
            if ready_file.exists() {
                let s = fs::read_to_string(&ready_file).unwrap_or_default();
                if !s.is_empty() && runtime_dir.join(&s).exists() {
                    break s;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for headless river socket in {}",
                runtime_dir.display()
            );
            thread::sleep(Duration::from_millis(20));
        };

        Self {
            runtime_dir,
            wayland_display,
            child,
        }
    }

    fn connect(&self) -> Connection {
        let stream =
            std::os::unix::net::UnixStream::connect(self.runtime_dir.join(&self.wayland_display))
                .expect("failed to connect to headless river Wayland socket");
        Connection::from_socket(stream).expect("failed to create wayland Connection")
    }
}

impl Drop for HeadlessRiver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.runtime_dir);
    }
}

#[derive(Default)]
struct QualState {
    wm: Option<RiverWindowManagerV1>,
    output_names: Vec<String>,
    manage_starts: u32,
    render_starts: u32,
    unavailable: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for QualState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, ()> for QualState {
    fn event(
        state: &mut Self,
        _proxy: &WlOutput,
        event: wl_output::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.output_names.push(name);
        }
    }
}

impl Dispatch<RiverWindowManagerV1, ()> for QualState {
    fn event(
        state: &mut Self,
        wm: &RiverWindowManagerV1,
        event: river_window_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            river_window_manager_v1::Event::ManageStart => {
                state.manage_starts += 1;
                wm.manage_finish();
            }
            river_window_manager_v1::Event::RenderStart => {
                state.render_starts += 1;
                wm.render_finish();
            }
            river_window_manager_v1::Event::Unavailable => {
                state.unavailable = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(QualState, RiverWindowManagerV1, [
        river_window_manager_v1::EVT_WINDOW_OPCODE => (RiverWindowV1, ()),
        river_window_manager_v1::EVT_OUTPUT_OPCODE => (RiverOutputV1, ()),
        river_window_manager_v1::EVT_SEAT_OPCODE => (RiverSeatV1, ()),
    ]);
}

wayland_client::delegate_noop!(QualState: ignore stile::protocol::river_window_management_v1::river_output_v1::RiverOutputV1);
wayland_client::delegate_noop!(QualState: ignore stile::protocol::river_window_management_v1::river_seat_v1::RiverSeatV1);
wayland_client::delegate_noop!(QualState: ignore stile::protocol::river_window_management_v1::river_window_v1::RiverWindowV1);

#[test]
fn m0_river_protocol_qualification() {
    let mut river = HeadlessRiver::spawn();
    let conn1 = river.connect();
    let (globals, mut queue1) = registry_queue_init::<QualState>(&conn1).unwrap();
    let qh1 = queue1.handle();

    let advertised: HashMap<String, u32> = globals.contents().with_list(|list| {
        list.iter()
            .map(|g| (g.interface.clone(), g.version))
            .collect()
    });

    for (iface, min_ver) in [
        ("river_window_manager_v1", 6u32),
        ("river_xkb_bindings_v1", 3),
        ("river_layer_shell_v1", 1),
        ("river_input_manager_v1", 2),
        ("river_xkb_config_v1", 3),
        ("river_libinput_config_v1", 2),
        ("zwlr_output_manager_v1", 4),
        ("zwlr_output_power_manager_v1", 1),
        ("wp_single_pixel_buffer_manager_v1", 1),
        ("wp_viewporter", 1),
        ("wp_cursor_shape_manager_v1", 1),
    ] {
        let got = advertised
            .get(iface)
            .copied()
            .unwrap_or_else(|| panic!("missing required global {iface}"));
        assert!(
            got >= min_ver,
            "global {iface} version {got} < required {min_ver}"
        );
    }

    let mut state1 = QualState::default();
    let _outputs: Vec<WlOutput> = globals.contents().with_list(|list| {
        list.iter()
            .filter(|g| g.interface == "wl_output")
            .map(|g| {
                globals
                    .registry()
                    .bind::<WlOutput, _, _>(g.name, 4, &qh1, ())
            })
            .collect()
    });
    let wm1: RiverWindowManagerV1 = globals.bind(&qh1, 6..=6, ()).unwrap();
    state1.wm = Some(wm1.clone());

    let deadline = Instant::now() + Duration::from_secs(5);
    while (state1.manage_starts == 0 || state1.render_starts == 0) && Instant::now() < deadline {
        queue1.blocking_dispatch(&mut state1).unwrap();
    }
    assert!(
        !state1.unavailable,
        "primary WM client unexpectedly unavailable"
    );
    assert!(state1.manage_starts >= 1, "expected manage_start");
    assert!(state1.render_starts >= 1, "expected render_start");
    assert!(
        state1.output_names.iter().any(|n| n == "HEADLESS-1")
            && state1.output_names.iter().any(|n| n == "HEADLESS-2"),
        "expected HEADLESS-1 and HEADLESS-2, got {:?}",
        state1.output_names
    );

    // Second concurrent WM client must receive `unavailable`.
    let conn2 = river.connect();
    let (globals2, mut queue2) = registry_queue_init::<QualState>(&conn2).unwrap();
    let qh2 = queue2.handle();
    let mut state2 = QualState::default();
    let _wm2: RiverWindowManagerV1 = globals2.bind(&qh2, 6..=6, ()).unwrap();
    queue2.roundtrip(&mut state2).unwrap();
    assert!(
        state2.unavailable,
        "second WM client should receive river_window_manager_v1.unavailable"
    );

    // Clean session exit via exit_session.
    wm1.exit_session();
    conn1.flush().unwrap();
    let exit_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < exit_deadline {
        if let Ok(Some(status)) = river.child.try_wait() {
            assert!(
                status.success(),
                "river exited with non-zero status: {status}"
            );
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("river did not exit after exit_session()");
}
