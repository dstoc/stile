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

#[test]
fn clicking_exposed_float_after_cross_output_drop_raises_it() {
    let cfg = "version = 1\n[[window_rules]]\napp_id = 'float-test'\nfloating = true";
    let mut env = E2eEnv::start("nested", "2", cfg);
    let mut pointer = Pointer::connect(&env);
    let outputs = env.cli(&["get", "outputs"]);
    let mut outputs: Vec<_> = outputs["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|output| {
            let rect: Rect = serde_json::from_value(output["usable_rect"].clone()).unwrap();
            (rect, output["visible_workspace"].clone())
        })
        .collect();
    outputs.sort_by_key(|(rect, _)| rect.x);
    let [(left, source_ws), (right, dest_ws)] = outputs.as_slice() else {
        panic!("expected two headless outputs");
    };
    let boundary = right.x;
    let y = right.y + 100;
    let source = Rect::new(left.right() - 300, y, 260, 220);
    let blocker = Rect::new(boundary + 150, y, 260, 220);

    let mut dragged_handle = None;
    for (index, (title, output, workspace, rect)) in [
        ("dragged", left, source_ws, source),
        ("blocker", right, dest_ws, blocker),
    ]
    .into_iter()
    .enumerate()
    {
        pointer.move_to(output.center());
        let handle =
            env.client
                .as_mut()
                .unwrap()
                .spawn_window("float-test", title, None, Some((260, 220)));
        if index == 0 {
            dragged_handle = Some(handle);
        }
        env.wait_windows_count(index + 1);
        let row = env.win_by_title(title);
        assert_eq!(&row["workspace"], workspace);
        env.cli(&[
            "window",
            "geometry",
            "--window",
            row["id"].as_str().unwrap(),
            "--json",
            &serde_json::to_string(&rect).unwrap(),
        ]);
    }

    let mut keyboard = std::process::Command::new("wtype")
        .args(["-M", "logo", "-s", "20000", "-m", "logo"])
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("WAYLAND_DISPLAY", &env.wayland_display)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while env.cli(&["get", "state"])["result"]["active_modifiers"] != 64 {
        assert!(Instant::now() < deadline, "Super modifier was not observed");
        thread::sleep(Duration::from_millis(20));
    }
    let from = source.center();
    let dx = boundary + 50 - source.x;
    pointer.drag((from.x, from.y), (dx, 0), 0x110);
    keyboard.kill().unwrap();
    keyboard.wait().unwrap();
    let dropped = env.win_by_title("dragged");
    assert_eq!(&dropped["workspace"], dest_ws);
    assert_eq!(dropped["requested_rect"]["x"], boundary + 50);

    // River's focus reports which surface receives a pointer enter in the overlap.
    let drag_edge = Point::new(boundary + 80, y + 100);
    let blocker_edge = Point::new(boundary + 380, y + 100);
    let overlap = Point::new(boundary + 220, y + 100);
    let click = |pointer: &mut Pointer, point| {
        pointer.move_to(point);
        pointer.device.button(5, 0x110, ButtonState::Pressed);
        pointer.frame();
        pointer.device.button(6, 0x110, ButtonState::Released);
        pointer.frame();
    };

    click(&mut pointer, blocker_edge);
    pointer.move_to(drag_edge);
    assert_eq!(env.win_by_title("dragged")["focused"], true);
    pointer.move_to(overlap);
    assert_eq!(env.win_by_title("blocker")["focused"], true);

    click(&mut pointer, drag_edge);
    pointer.move_to(blocker_edge);
    assert_eq!(env.win_by_title("blocker")["focused"], true);
    pointer.move_to(overlap);
    assert_eq!(env.win_by_title("dragged")["focused"], true);
    assert_eq!(&env.win_by_title("dragged")["workspace"], dest_ws);

    let dragged_id = dropped["id"].as_str().unwrap();
    env.cli(&["fullscreen", "on", "--window", dragged_id]);
    let fullscreen = env.win_by_title("dragged");
    assert_eq!(fullscreen["native_fullscreen"], true);
    assert_eq!(
        fullscreen["requested_rect"],
        serde_json::to_value(right).unwrap()
    );
    env.cli(&["fullscreen", "off", "--window", dragged_id]);
    assert_eq!(
        env.win_by_title("dragged")["requested_rect"],
        dropped["requested_rect"]
    );

    env.client.as_mut().unwrap().spawn_window(
        "dialog-test",
        "dialog",
        dragged_handle,
        Some((180, 160)),
    );
    env.wait_windows_count(3);
    let dialog_id = env.win_by_title("dialog")["id"].clone();
    let dialog = env.wait_for_parent(&dialog_id, dropped["id"].as_str().unwrap());
    assert_eq!(&dialog["workspace"], dest_ws);
    assert_eq!(dialog["placement"], "floating");
    let dialog_rect: Rect = serde_json::from_value(dialog["requested_rect"].clone()).unwrap();
    assert!(right.contains_point(dialog_rect.center()));
}
