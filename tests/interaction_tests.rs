mod common;

use stile::command::{Axis, Command, Point, Rect, WorkspaceTarget};
use stile::config::ValidatedConfig;
use stile::interaction::{GestureKind, begin_grab, cancel_grab, finish_grab, update_grab};
use stile::model::{DesktopState, Placement};

fn setup_state() -> DesktopState {
    let mut s = DesktopState::new("inter", ValidatedConfig::default());
    s.add_output(
        1,
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    s.add_output(
        2,
        "DP-2".into(),
        Rect::new(1920, 0, 1280, 1024),
        Rect::new(1920, 0, 1280, 1024),
    );
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(1),
        },
        None,
        false,
    )
    .unwrap();
    s
}

#[test]
fn tiled_drag_center_and_edge_drop_keeps_tree_unchanged_until_release() {
    let mut s = setup_state();
    s.add_window("a".into(), None, None, None);
    s.add_window("b".into(), None, None, None);

    let mut grab = begin_grab(&s, "a", GestureKind::Move, Point { x: 200, y: 500 }, None).unwrap();
    let tree_before = (s.workspaces[&1].tree, s.layout.clone());

    // Drag to center of "b" (around x=1440, y=540 -> dx=1240, dy=40).
    assert!(update_grab(&mut s, &mut grab, 1240, 40));
    // Tree remains unchanged until release.
    assert_eq!((s.workspaces[&1].tree, s.layout.clone()), tree_before);
    // A center drop previews the entire target, then exchanges both leaves on release.
    assert_eq!(grab.preview_rect(), Some(Rect::new(960, 0, 960, 1080)));

    assert!(finish_grab(&mut s, grab));
    common::check_invariants(&s).unwrap();
    let layout = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080));
    assert_eq!(layout[0].0, "b");
    assert_eq!(layout[1].0, "a");

    // Drag "b" to bottom edge of "a" (now at x=1440, y=1000).
    let mut grab2 = begin_grab(&s, "b", GestureKind::Move, Point { x: 200, y: 500 }, None).unwrap();
    assert!(update_grab(&mut s, &mut grab2, 1240, 500));
    assert!(finish_grab(&mut s, grab2));
    common::check_invariants(&s).unwrap();
    let layout2 = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080));
    assert_eq!(layout2[0].1.height, 540);
    assert_eq!(layout2[1].1.height, 540);
}

#[test]
fn tiled_drag_to_empty_output_and_cancel_after_window_close() {
    let mut s = setup_state();
    s.add_window("a".into(), None, None, None);
    s.add_window("b".into(), None, None, None);

    // Drag "a" onto empty DP-2 (x=2100, y=300).
    let mut grab = begin_grab(&s, "a", GestureKind::Move, Point { x: 200, y: 300 }, None).unwrap();
    assert!(update_grab(&mut s, &mut grab, 1900, 0));
    assert!(finish_grab(&mut s, grab));
    common::check_invariants(&s).unwrap();
    assert_eq!(
        s.windows["a"].workspace(),
        Some(s.outputs[&2].visible_workspace)
    );

    // Close target mid-drag -> update returns false and cancel does not restore closed window.
    s.add_window("c".into(), None, None, None);
    let mut grab2 =
        begin_grab(&s, "c", GestureKind::Move, Point { x: 2100, y: 300 }, None).unwrap();
    s.remove_window("c");
    assert!(!update_grab(&mut s, &mut grab2, 100, 100));
    cancel_grab(&mut s, grab2);
    assert!(!s.windows.contains_key("c"));
    common::check_invariants(&s).unwrap();
}

#[test]
fn nested_split_resize_captures_one_divider_per_axis_and_reverses() {
    let mut s = setup_state();
    s.add_window("a".into(), None, None, None);
    s.add_window("b".into(), None, None, None);
    s.apply_command(
        &Command::SplitNext {
            axis: Axis::Vertical,
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("c".into(), None, None, None);

    let initial = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080));
    // Pointer near top-left corner of "c" (c is at x=960..1920, y=540..1080):
    // top-left quadrant picks left horiz divider (between a and [b,c]) and top vert divider (between b and c).
    let mut grab = begin_grab(
        &s,
        "c",
        GestureKind::Resize,
        Point { x: 1000, y: 600 },
        None,
    )
    .unwrap();
    assert!(update_grab(&mut s, &mut grab, 200, 100));
    let mid = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080));
    assert_eq!(mid[0].1.width, initial[0].1.width + 200);
    assert_eq!(mid[1].1.height, initial[1].1.height + 100);

    // Reversing back to (0, 0) or cancelling restores initial geometry exactly!
    assert!(update_grab(&mut s, &mut grab, 0, 0));
    let back = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080));
    assert_eq!(back, initial);

    assert!(update_grab(&mut s, &mut grab, 150, -50));
    cancel_grab(&mut s, grab);
    assert_eq!(
        s.layout
            .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080)),
        initial
    );
    common::check_invariants(&s).unwrap();
}

#[test]
fn float_move_and_resize_from_chosen_corner() {
    let mut s = setup_state();
    s.add_window("f".into(), None, None, None);
    s.apply_command(
        &Command::Floating {
            mode: stile::command::ToggleMode::On,
            window: Some("f".into()),
        },
        None,
        false,
    )
    .unwrap();
    assert!(matches!(s.windows["f"].placement, Placement::Floating(..)));
    let start_rect = s.windows["f"].float_rect.unwrap();

    // Move by (50, -30) and cancel -> restores start_rect.
    let mut mgrab = begin_grab(&s, "f", GestureKind::Move, start_rect.center(), None).unwrap();
    assert!(update_grab(&mut s, &mut mgrab, 50, -30));
    assert_eq!(
        s.windows["f"].float_rect.unwrap(),
        Rect::new(
            start_rect.x + 50,
            start_rect.y - 30,
            start_rect.width,
            start_rect.height
        )
    );
    cancel_grab(&mut s, mgrab);
    assert_eq!(s.windows["f"].float_rect.unwrap(), start_rect);

    // Resize from bottom-right corner.
    let corner = Point {
        x: start_rect.right() - 10,
        y: start_rect.bottom() - 10,
    };
    let mut rgrab = begin_grab(&s, "f", GestureKind::Resize, corner, None).unwrap();
    assert!(update_grab(&mut s, &mut rgrab, 100, 50));
    assert_eq!(
        s.windows["f"].float_rect.unwrap(),
        Rect::new(
            start_rect.x,
            start_rect.y,
            start_rect.width + 100,
            start_rect.height + 50
        )
    );
    let _ = finish_grab(&mut s, rgrab);
    common::check_invariants(&s).unwrap();
}

#[test]
fn resize_tracks_a_moved_split_and_rejects_its_replacement() {
    use stile::command::TreeNodeSpec;
    let leaf = |s: &str| TreeNodeSpec::Leaf {
        window: s.into(),
        weight: None,
    };
    let split = |children| TreeNodeSpec::Split {
        children,
        axis: Axis::Horizontal,
        weight: None,
    };
    let mut s = setup_state();
    for w in ["a", "b", "c", "d"] {
        s.add_window(w.into(), None, None, None);
    }
    s.set_workspace_tree(
        Some(1),
        &split(vec![
            leaf("a"),
            leaf("b"),
            split(vec![leaf("c"), leaf("d")]),
        ]),
    )
    .unwrap();
    let pointer = Point { x: 1601, y: 500 };
    let mut grab = begin_grab(&s, "d", GestureKind::Resize, pointer, None).unwrap();
    s.remove_window("a");
    let before = s.compute_frame_plan();
    assert!(update_grab(&mut s, &mut grab, -60, 0));
    assert_ne!(s.compute_frame_plan(), before);
    cancel_grab(&mut s, grab);
    assert_eq!(s.compute_frame_plan(), before);

    let mut grab = begin_grab(&s, "d", GestureKind::Resize, pointer, None).unwrap();
    s.set_workspace_tree(
        Some(1),
        &split(vec![leaf("b"), split(vec![leaf("d"), leaf("c")])]),
    )
    .unwrap();
    let replacement = s.compute_frame_plan();
    assert!(!update_grab(&mut s, &mut grab, 60, 0));
    cancel_grab(&mut s, grab);
    assert_eq!(s.compute_frame_plan(), replacement);
}
