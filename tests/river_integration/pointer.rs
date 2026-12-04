use super::E2eEnv;
use std::os::unix::net::UnixStream;
use std::{
    thread,
    time::{Duration, Instant},
};
use stile::command::{Point, Rect};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_pointer::ButtonState,
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

struct PointerEvents;
impl Dispatch<WlRegistry, GlobalListContents> for PointerEvents {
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
wayland_client::delegate_noop!(PointerEvents: ZwlrVirtualPointerManagerV1);
wayland_client::delegate_noop!(PointerEvents: ZwlrVirtualPointerV1);

struct Pointer {
    device: ZwlrVirtualPointerV1,
    queue: EventQueue<PointerEvents>,
    extent: Rect,
}
impl Pointer {
    fn connect(env: &E2eEnv) -> Self {
        let connection = Connection::from_socket(
            UnixStream::connect(env.runtime_dir.join(&env.wayland_display)).unwrap(),
        )
        .unwrap();
        let (globals, queue) = registry_queue_init::<PointerEvents>(&connection).unwrap();
        let manager: ZwlrVirtualPointerManagerV1 =
            globals.bind(&queue.handle(), 1..=2, ()).unwrap();
        let device = manager.create_virtual_pointer(None, &queue.handle(), ());
        let outputs = env.cli(&["get", "outputs"]);
        let rects: Vec<Rect> = outputs["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|output| serde_json::from_value(output["usable_rect"].clone()).unwrap())
            .collect();
        let x = rects.iter().map(|r| r.x).min().unwrap();
        let y = rects.iter().map(|r| r.y).min().unwrap();
        let right = rects.iter().map(|r| r.right()).max().unwrap();
        let bottom = rects.iter().map(|r| r.bottom()).max().unwrap();
        Self {
            device,
            queue,
            extent: Rect::new(x, y, right - x, bottom - y),
        }
    }
    fn frame(&mut self) {
        self.device.frame();
        self.queue.roundtrip(&mut PointerEvents).unwrap();
        // Allow River to finish this input frame before starting the next phase of the drag.
        thread::sleep(Duration::from_millis(60));
    }
    fn move_to(&mut self, point: Point) {
        self.device.motion_absolute(
            1,
            (point.x - self.extent.x) as u32,
            (point.y - self.extent.y) as u32,
            self.extent.width as u32,
            self.extent.height as u32,
        );
        self.frame();
    }
    fn drag(&mut self, from: (i32, i32), delta: (i32, i32), button: u32) {
        self.move_to(Point::new(from.0, from.1));
        self.device.button(2, button, ButtonState::Pressed);
        self.frame();
        self.device.motion(3, delta.0.into(), delta.1.into());
        self.frame();
        self.device.button(4, button, ButtonState::Released);
        self.frame();
    }
}

#[test]
fn pointer_drag_swaps_tiles_resizes_divider_and_moves_and_resizes_float() {
    let mut env = E2eEnv::start("nested", "1", "version = 1");
    for title in ["a", "b"] {
        env.client
            .as_mut()
            .unwrap()
            .spawn_window("term", title, None, None);
    }
    env.wait_windows_count(2);
    let mut pointer = Pointer::connect(&env);
    let rect = |title: &str| -> Rect {
        serde_json::from_value(env.win_by_title(title)["requested_rect"].clone()).unwrap()
    };
    let await_rect = |expected: Rect| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let current = rect("a");
            if current == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected {expected:?}, got {current:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    };
    let a = rect("a");
    let b = rect("b");
    let center = |r: Rect| (r.x + r.width / 2, r.y + r.height / 2);
    pointer.drag(center(a), (b.x - a.x, 0), 0x110);
    await_rect(a);
    let mut keyboard = std::process::Command::new("wtype")
        .args(["-M", "logo", "-s", "20000", "-m", "logo"])
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("WAYLAND_DISPLAY", &env.wayland_display)
        .spawn()
        .expect("start wtype virtual keyboard");
    let deadline = Instant::now() + Duration::from_secs(5);
    while env.cli(&["get", "state"])["result"]["active_modifiers"]
        .as_u64()
        .unwrap()
        & 64
        == 0
    {
        assert!(Instant::now() < deadline, "Super modifier was not observed");
        thread::sleep(Duration::from_millis(20));
    }
    pointer.drag(center(a), (b.x - a.x, 0), 0x110);
    await_rect(b);
    let left = b.x == 0;
    let edge = if left { b.x + b.width - 3 } else { b.x + 3 };
    pointer.drag((edge, center(b).1), (80, 0), 0x111);
    let resized = rect("a");
    assert_eq!(resized.width, b.width + if left { 80 } else { -80 });
    let id = env.win_by_title("a")["id"].as_str().unwrap().to_owned();
    env.cli(&["floating", "on", "--window", &id]);
    let f = rect("a");
    pointer.drag(center(f), (-70, 40), 0x110);
    let moved = Rect {
        x: f.x - 70,
        y: f.y + 40,
        ..f
    };
    await_rect(moved);
    pointer.drag(
        (moved.x + moved.width - 4, moved.y + moved.height - 4),
        (40, 36),
        0x111,
    );
    await_rect(Rect {
        width: moved.width + 40,
        height: moved.height + 36,
        ..moved
    });
    keyboard.kill().unwrap();
    keyboard.wait().unwrap();
}

#[test]
fn new_window_opens_under_pointer_on_empty_output_without_a_click() {
    let mut env = E2eEnv::start("nested", "2", "version = 1");
    env.client
        .as_mut()
        .unwrap()
        .spawn_window("term", "first", None, None);
    env.wait_windows_count(1);
    let first = env.win_by_title("first");
    assert_eq!(first["focused"], true);

    let outputs = env.cli(&["get", "outputs"]);
    let other = outputs["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|output| output["visible_workspace"] != first["workspace"])
        .unwrap();
    let rect: Rect = serde_json::from_value(other["usable_rect"].clone()).unwrap();
    let first_rect: Rect = serde_json::from_value(first["requested_rect"].clone()).unwrap();
    let mut pointer = Pointer::connect(&env);
    pointer.move_to(first_rect.center());
    pointer.move_to(rect.center());
    assert_eq!(env.win_by_title("first")["focused"], true);

    env.client
        .as_mut()
        .unwrap()
        .spawn_window("term", "second", None, None);
    env.wait_windows_count(2);
    assert_eq!(
        env.win_by_title("second")["workspace"],
        other["visible_workspace"]
    );
    assert_eq!(env.win_by_title("second")["focused"], true);
}
