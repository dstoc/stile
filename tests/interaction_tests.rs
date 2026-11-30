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
fn tiled_drag_previews_the_reordered_layout_before_committing() {
    let mut s = setup_state();
    for window in ["a", "b", "c"] {
        s.add_window(window.into(), None, None, None);
    }
    let original = s.workspaces[&1].layout.clone();
    let usable = s.outputs[&1].usable_rect;
    let cells = original.compute_layout(usable);
    let (source, source_cell) = &cells[0];
    let (_, last_cell) = &cells[2];
    let start = source_cell.center();
    let mut grab = begin_grab(&s, source, GestureKind::Move, start, None).unwrap();
    let dx = last_cell.right() - 1 - start.x;
    let dy = last_cell.bottom() - 1 - start.y;
    assert!(update_grab(&mut s, &mut grab, dx, dy));
    assert_eq!(s.workspaces[&1].layout, original);
    let preview = grab.preview_rect().unwrap();
    assert!(finish_grab(&mut s, grab));
    common::check_invariants(&s).unwrap();
    let updated = s.workspaces[&1].layout.compute_layout(usable);
    assert_eq!(updated.last().unwrap(), &(source.clone(), preview));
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
fn tile_resize_uses_the_master_divider_and_cancel_restores_it() {
    let mut s = setup_state();
    for window in ["a", "b", "c"] {
        s.add_window(window.into(), None, None, None);
    }
    for axis in [Axis::Horizontal, Axis::Vertical] {
        s.workspaces.get_mut(&1).unwrap().layout.axis = axis;
        let original = s.workspaces[&1].layout.clone();
        let usable = s.outputs[&1].usable_rect;
        let start = original.compute_layout(usable)[0].1.center();
        let mut grab = begin_grab(&s, "a", GestureKind::Resize, start, None).unwrap();
        let (dx, dy) = if axis == Axis::Horizontal {
            (96, 0)
        } else {
            (0, 54)
        };
        assert!(update_grab(&mut s, &mut grab, dx, dy));
        let adjusted = s.workspaces[&1].layout.fraction;
        assert!((adjusted - original.fraction - 0.05).abs() < 1e-9);
        cancel_grab(&mut s, grab);
        assert_eq!(s.workspaces[&1].layout, original);
    }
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
    assert!(matches!(
        s.windows["f"].placement,
        Placement::Floating { .. }
    ));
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
