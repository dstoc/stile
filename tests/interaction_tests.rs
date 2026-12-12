use stile::command::TreeKind;
mod common;

use stile::command::{Axis, Command, Point, Rect, WorkspaceTarget};
use stile::config::ValidatedConfig;
use stile::interaction::{GestureKind, GrabEnd, begin_grab};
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
    assert!(grab.update(&mut s, 1240, 40).is_some());
    // Tree remains unchanged until release.
    assert_eq!((s.workspaces[&1].tree, s.layout.clone()), tree_before);
    // A center drop previews the entire target, then exchanges both leaves on release.
    assert_eq!(grab.preview_rect(), Some(Rect::new(960, 0, 960, 1080)));

    assert!(grab.end(&mut s, GrabEnd::Release).is_some());
    common::check_invariants(&s).unwrap();
    let layout = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080));
    assert_eq!(layout[0].0, "b");
    assert_eq!(layout[1].0, "a");

    // Drag "b" to bottom edge of "a" (now at x=1440, y=1000).
    let mut grab2 = begin_grab(&s, "b", GestureKind::Move, Point { x: 200, y: 500 }, None).unwrap();
    assert!(grab2.update(&mut s, 1240, 500).is_some());
    assert!(grab2.end(&mut s, GrabEnd::Release).is_some());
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
    assert!(grab.update(&mut s, 1900, 0).is_some());
    assert!(grab.end(&mut s, GrabEnd::Release).is_some());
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
    assert!(grab2.update(&mut s, 100, 100).is_none());
    grab2.end(&mut s, GrabEnd::Cancel);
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
    assert!(grab.update(&mut s, 200, 100).is_some());
    let mid = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080));
    assert_eq!(mid[0].1.width, initial[0].1.width + 200);
    assert_eq!(mid[1].1.height, initial[1].1.height + 100);

    // Reversing back to (0, 0) or cancelling restores initial geometry exactly!
    assert!(grab.update(&mut s, 0, 0).is_some());
    let back = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080));
    assert_eq!(back, initial);

    assert!(grab.update(&mut s, 150, -50).is_some());
    grab.end(&mut s, GrabEnd::Cancel);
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
    assert!(mgrab.update(&mut s, 50, -30).is_some());
    assert_eq!(
        s.windows["f"].float_rect.unwrap(),
        Rect::new(
            start_rect.x + 50,
            start_rect.y - 30,
            start_rect.width,
            start_rect.height
        )
    );
    mgrab.end(&mut s, GrabEnd::Cancel);
    assert_eq!(s.windows["f"].float_rect.unwrap(), start_rect);

    // Resize from bottom-right corner.
    let corner = Point {
        x: start_rect.right() - 10,
        y: start_rect.bottom() - 10,
    };
    let mut rgrab = begin_grab(&s, "f", GestureKind::Resize, corner, None).unwrap();
    assert!(rgrab.update(&mut s, 100, 50).is_some());
    assert_eq!(
        s.windows["f"].float_rect.unwrap(),
        Rect::new(
            start_rect.x,
            start_rect.y,
            start_rect.width + 100,
            start_rect.height + 50
        )
    );
    rgrab.end(&mut s, GrabEnd::Release);
    common::check_invariants(&s).unwrap();
}

#[test]
fn dragged_floats_stay_above_tiles_on_either_output() {
    let mut s = setup_state();
    s.add_window("left-tile".into(), None, None, None);
    s.add_window("left-float".into(), None, None, Some("left-tile".into()));
    let right_ws = s.outputs[&2].visible_workspace;
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(right_ws),
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("right-tile".into(), None, None, None);
    s.add_window("right-float".into(), None, None, Some("right-tile".into()));

    for (window, target_tile, output) in [
        ("left-float", "right-tile", 2),
        ("right-float", "left-tile", 1),
    ] {
        let workspace = s.windows[window].workspace();
        let start = s.windows[window].float_rect.unwrap().center();
        let end = s.outputs[&output].usable_rect.center();
        let mut grab = begin_grab(&s, window, GestureKind::Move, start, None).unwrap();
        grab.update(&mut s, end.x - start.x, end.y - start.y)
            .unwrap();

        let assert_in_front = |state: &DesktopState| {
            let plan = state.compute_frame_plan();
            let index = |id| {
                plan.windows
                    .iter()
                    .position(|p| p.visible && p.window == id)
                    .unwrap()
            };
            let float = index(window);
            assert_eq!(plan.windows[float].rect.center(), end);
            assert!(
                float > index(target_tile),
                "{window} is behind {target_tile}"
            );
        };
        assert_in_front(&s);
        assert_eq!(s.windows[window].workspace(), workspace);
        grab.end(&mut s, GrabEnd::Release).unwrap();
        assert_in_front(&s);
        assert_eq!(
            s.windows[window].workspace(),
            Some(s.outputs[&output].visible_workspace)
        );
        common::check_invariants(&s).unwrap();
    }
}

#[test]
fn dropping_a_float_moves_its_family_and_fullscreens_on_the_destination() {
    use stile::command::ToggleMode;

    let mut s = setup_state();
    s.add_window("left-tile".into(), None, None, None);
    s.add_window("float".into(), None, None, Some("left-tile".into()));
    s.add_window("dialog".into(), None, None, Some("float".into()));
    let source = s.outputs[&1].visible_workspace;
    let destination = s.outputs[&2].visible_workspace;
    s.focused_output = Some(2);
    s.add_window("right-tile".into(), None, None, None);
    s.set_window_fullscreen("right-tile", ToggleMode::On)
        .unwrap();
    s.focus_window_direct("float");
    let initial = Rect::new(1450, 100, 500, 500);
    let dialog = Rect::new(1710, 170, 200, 160);
    s.set_window_geometry("float", initial).unwrap();
    s.set_window_geometry("dialog", dialog).unwrap();

    let mut grab = begin_grab(&s, "float", GestureKind::Move, initial.center(), None).unwrap();
    grab.update(&mut s, 300, 50).unwrap();
    let dropped = Rect::new(1750, 150, 500, 500);
    assert_eq!(s.windows["float"].workspace(), Some(source));
    grab.end(&mut s, GrabEnd::Release).unwrap();
    assert_eq!(s.windows["float"].workspace(), Some(destination));
    assert_eq!(s.windows["dialog"].workspace(), Some(destination));
    assert_eq!(s.windows["float"].float_rect, Some(dropped));
    assert_eq!(
        s.windows["dialog"].float_rect,
        Some(Rect::new(2010, 220, 200, 160))
    );
    assert_eq!(s.focused_output, Some(2));
    assert!(!s.windows["right-tile"].desired_fullscreen);

    s.set_window_fullscreen("float", ToggleMode::On).unwrap();
    let plan = s.compute_frame_plan();
    assert!(
        plan.windows
            .iter()
            .any(|p| p.window == "left-tile" && p.visible)
    );
    assert!(
        plan.windows
            .iter()
            .any(|p| p.window == "dialog" && p.visible)
    );
    let float = plan.windows.iter().find(|p| p.window == "float").unwrap();
    assert!(float.inform_fullscreen);
    assert_eq!(float.rect, s.outputs[&2].full_rect);
    assert_eq!(float.native_fullscreen_output, None); // A separate dialog is above it.

    s.remove_window("dialog");
    let plan = s.compute_frame_plan();
    assert_eq!(
        plan.windows
            .iter()
            .find(|p| p.window == "float")
            .unwrap()
            .native_fullscreen_output,
        Some(2)
    );
    s.set_window_fullscreen("float", ToggleMode::Off).unwrap();
    let plan = s.compute_frame_plan();
    assert_eq!(
        plan.windows
            .iter()
            .find(|p| p.window == "float")
            .unwrap()
            .rect,
        dropped
    );
    common::check_invariants(&s).unwrap();
}

#[test]
fn canceled_moves_resizes_and_drops_outside_outputs_keep_the_workspace() {
    for (kind, end, dx, dy) in [
        (GestureKind::Move, GrabEnd::Cancel, 1900, 0),
        (GestureKind::Resize, GrabEnd::Release, 3800, 0),
        (GestureKind::Move, GrabEnd::Release, 0, -1500),
    ] {
        let mut s = setup_state();
        s.add_window("left-tile".into(), None, None, None);
        s.add_window("float".into(), None, None, Some("left-tile".into()));
        let initial = Rect::new(1200, 150, 400, 350);
        s.set_window_geometry("float", initial).unwrap();
        let mut grab = begin_grab(
            &s,
            "float",
            kind,
            initial.center(),
            Some((false, true, false, true)),
        )
        .unwrap();
        grab.update(&mut s, dx, dy).unwrap();
        grab.end(&mut s, end).unwrap();
        assert_eq!(
            s.windows["float"].workspace(),
            Some(s.outputs[&1].visible_workspace)
        );
        if end == GrabEnd::Cancel {
            assert_eq!(s.windows["float"].float_rect, Some(initial));
        }
        common::check_invariants(&s).unwrap();
    }
}

#[test]
fn float_raises_keep_their_order_across_workspaces() {
    let mut s = setup_state();
    s.add_window("left-tile".into(), None, None, None);
    s.add_window("carried".into(), None, None, Some("left-tile".into()));
    let destination = s.outputs[&2].visible_workspace;
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(destination),
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("right-tile".into(), None, None, None);
    s.add_window("resident".into(), None, None, Some("right-tile".into()));
    let stack = |s: &DesktopState| {
        s.compute_frame_plan()
            .windows
            .into_iter()
            .filter(|p| p.visible && s.windows[&p.window].is_floating())
            .map(|p| p.window)
            .collect::<Vec<_>>()
    };

    let start = s.windows["carried"].float_rect.unwrap().center();
    let end = s.windows["resident"].float_rect.unwrap().center();
    assert!(s.handle_window_interaction("carried")); // River raises at drag start.
    let mut grab = begin_grab(&s, "carried", GestureKind::Move, start, None).unwrap();
    grab.update(&mut s, end.x - start.x + 25, end.y - start.y)
        .unwrap();
    assert_eq!(stack(&s), ["resident", "carried"]);
    grab.end(&mut s, GrabEnd::Release).unwrap();
    assert_eq!(stack(&s), ["resident", "carried"]);

    assert!(s.handle_window_interaction("resident"));
    assert_eq!(stack(&s), ["carried", "resident"]);
    s.observe_pointer_position(end, None);
    s.observe_pointer_position(Point::new(end.x + 25, end.y), Some("carried"));
    assert_eq!(s.focused_window.as_deref(), Some("carried"));
    assert_eq!(stack(&s), ["carried", "resident"]); // Hover does not raise.
    assert!(s.handle_window_interaction("carried")); // Already focused, but it must still rise.
    assert_eq!(stack(&s), ["resident", "carried"]);
    assert_eq!(s.windows["carried"].workspace(), Some(destination));

    s.focus_window_direct("right-tile");
    s.add_window("new".into(), None, None, Some("right-tile".into()));
    assert_eq!(stack(&s), ["resident", "carried", "new"]);
    common::check_invariants(&s).unwrap();
}

#[test]
fn fullscreen_with_a_dialog_stays_above_a_cross_output_float() {
    let mut s = setup_state();
    s.add_window("fullscreen".into(), None, None, None);
    let right_ws = s.outputs[&2].visible_workspace;
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(right_ws),
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("right-tile".into(), None, None, None);
    s.add_window("right-float".into(), None, None, Some("right-tile".into()));
    let start = s.windows["right-float"].float_rect.unwrap().center();
    let end = s.outputs[&1].usable_rect.center();
    let mut grab = begin_grab(&s, "right-float", GestureKind::Move, start, None).unwrap();
    grab.update(&mut s, end.x - start.x, end.y - start.y)
        .unwrap();

    s.apply_command(
        &Command::Fullscreen {
            mode: stile::command::ToggleMode::On,
            window: Some("fullscreen".into()),
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("dialog".into(), None, None, Some("fullscreen".into()));

    let plan = s.compute_frame_plan();
    let visible: Vec<_> = plan.windows.iter().filter(|p| p.visible).collect();
    assert_eq!(
        visible
            .iter()
            .map(|p| p.window.as_str())
            .collect::<Vec<_>>(),
        ["right-tile", "right-float", "fullscreen", "dialog"]
    );
    assert!(visible[2].inform_fullscreen);
    assert_eq!(visible[2].native_fullscreen_output, None);
    assert_eq!(visible[1].rect.center(), end);
    grab.end(&mut s, GrabEnd::Cancel).unwrap();
    common::check_invariants(&s).unwrap();
}

#[test]
fn resize_tracks_a_moved_split_and_rejects_its_replacement() {
    use stile::command::TreeNodeSpec;
    let leaf = |s: &str| TreeNodeSpec::Weighted {
        weight: None,
        kind: TreeKind::Leaf { window: s.into() },
    };
    let split = |children| TreeNodeSpec::Weighted {
        weight: None,
        kind: TreeKind::Split {
            axis: Axis::Horizontal,
            children,
        },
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
    assert!(grab.update(&mut s, -60, 0).is_some());
    assert_ne!(s.compute_frame_plan(), before);
    grab.end(&mut s, GrabEnd::Cancel);
    assert_eq!(s.compute_frame_plan(), before);

    let mut grab = begin_grab(&s, "d", GestureKind::Resize, pointer, None).unwrap();
    s.set_workspace_tree(
        Some(1),
        &split(vec![leaf("b"), split(vec![leaf("d"), leaf("c")])]),
    )
    .unwrap();
    let replacement = s.compute_frame_plan();
    assert!(grab.update(&mut s, 60, 0).is_none());
    grab.end(&mut s, GrabEnd::Cancel);
    assert_eq!(s.compute_frame_plan(), replacement);
}

#[test]
fn removing_the_following_tile_during_resize_preserves_unrelated_weights() {
    let mut state = setup_state();
    let mut children = Vec::new();
    for (id, weight) in [("a", 1.0), ("b", 3.0), ("c", 5.0), ("d", 1.0)] {
        state.add_window(id.into(), None, None, None);
        children.push(stile::command::TreeNodeSpec::Weighted {
            kind: TreeKind::Leaf { window: id.into() },
            weight: Some(weight),
        });
    }
    state
        .set_workspace_tree(
            Some(1),
            &stile::command::TreeNodeSpec::Weighted {
                kind: TreeKind::Split {
                    axis: Axis::Horizontal,
                    children,
                },
                weight: None,
            },
        )
        .unwrap();
    let mut reference = state.clone();
    reference.remove_window("b");

    let mut grab = begin_grab(
        &state,
        "a",
        GestureKind::Resize,
        Point { x: 170, y: 400 },
        None,
    )
    .unwrap();
    assert!(grab.update(&mut state, 60, 0).is_some());
    state.remove_window("b");
    assert!(grab.update(&mut state, 90, 0).is_none());
    grab.end(&mut state, GrabEnd::Cancel);
    assert_eq!(state.compute_frame_plan(), reference.compute_frame_plan());
    assert_eq!(state.to_checkpoint(), reference.to_checkpoint());
}
