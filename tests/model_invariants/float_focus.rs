use super::*;

#[test]
fn directional_float_focus_steps_through_coincident_ids_before_leaving() {
    let mut s = setup_two_outputs();
    let at = Rect::new(100, 100, 500, 400);
    for (id, rect) in [
        ("c", Rect::new(150, 150, 400, 300)),
        ("a", at),
        ("far", Rect::new(900, 100, 500, 400)),
        ("b", at),
    ] {
        s.add_window(id.into(), Some("google-chrome".into()), None, None);
        s.set_window_geometry(id, rect).unwrap();
    }
    let step = |s: &mut DesktopState, direction, expected| {
        s.apply_command(&Command::Focus { direction }, None, true)
            .unwrap();
        assert_eq!(s.focused_window.as_deref(), Some(expected));
    };
    s.focus_window_direct("a");
    for expected in ["b", "c", "far", "a"] {
        step(&mut s, Direction::Right, expected);
    }
    for expected in ["far", "c", "b", "a"] {
        step(&mut s, Direction::Left, expected);
    }
    s.remove_window("far");
    for (direction, expected) in [
        (Direction::Up, "c"),
        (Direction::Up, "b"),
        (Direction::Down, "c"),
        (Direction::Down, "a"),
    ] {
        step(&mut s, direction, expected);
    }
}

#[test]
fn directional_float_focus_can_enter_an_offset_contained_float() {
    let mut s = setup_two_outputs();
    for (id, rect) in [
        ("outer", Rect::new(300, 200, 600, 400)),
        ("inner", Rect::new(650, 300, 120, 100)),
        ("far", Rect::new(1100, 200, 400, 400)),
    ] {
        s.add_window(id.into(), Some("google-chrome".into()), None, None);
        s.set_window_geometry(id, rect).unwrap();
    }
    s.focus_window_direct("outer");
    for expected in ["inner", "far"] {
        s.apply_command(
            &Command::Focus {
                direction: Direction::Right,
            },
            None,
            true,
        )
        .unwrap();
        assert_eq!(s.focused_window.as_deref(), Some(expected));
    }
}
