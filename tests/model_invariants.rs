mod common;

use stile::command::{
    Axis, Command, Direction, FloatsOp, LayerTarget, Point, Rect, SplitOp, ToggleMode,
    WorkspaceTarget,
};
use stile::config::parse_and_validate;
use stile::model::{DesktopState, WarpGoal};

fn setup_two_outputs() -> DesktopState {
    let cfg = parse_and_validate(
        r#"
version = 1
[[window_rules]]
app_id = "google-chrome"
floating = true
"#,
    )
    .unwrap();
    let mut s = DesktopState::new("test-inst", cfg);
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
    common::check_invariants(&s).unwrap();
    s
}

#[test]
fn move_to_adjacent_tile_and_move_window_to_workspace() {
    let mut s = setup_two_outputs();
    s.add_window("w1".into(), None, None, None);
    s.add_window("w2".into(), None, None, None);
    s.add_window("w3".into(), None, None, None);
    common::check_invariants(&s).unwrap();

    // Move the master into the stack. The tile ID breaks the tie between equally near cells.
    s.apply_command(
        &Command::FocusWindow {
            window: "w1".into(),
        },
        None,
        false,
    )
    .unwrap();
    assert!(
        s.apply_command(
            &Command::Move {
                direction: Direction::Right,
            },
            None,
            false,
        )
        .unwrap()
        .changed
    );
    let rects: std::collections::BTreeMap<_, _> = s.workspaces[&1]
        .layout
        .compute_layout(Rect::new(0, 0, 1920, 1080))
        .into_iter()
        .collect();
    assert!(rects["w2"].x < rects["w1"].x);
    assert_eq!(rects["w1"].x, rects["w3"].x);

    // MoveToWorkspace moves only the focused leaf (w3), leaving w1 and w2 on ws 1.
    s.apply_command(
        &Command::FocusWindow {
            window: "w3".into(),
        },
        None,
        false,
    )
    .unwrap();
    s.apply_command(
        &Command::MoveToWorkspace {
            target: WorkspaceTarget::Number(5),
            follow: false,
        },
        None,
        false,
    )
    .unwrap();
    common::check_invariants(&s).unwrap();
    assert_eq!(s.windows["w1"].workspace(), Some(1));
    assert_eq!(s.windows["w2"].workspace(), Some(1));
    assert_eq!(s.windows["w3"].workspace(), Some(5));

    // Switch to ws 5 and verify floating toggle works on the moved leaf.
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(5),
        },
        None,
        false,
    )
    .unwrap();
    assert_eq!(s.focused_window.as_deref(), Some("w3"));
    s.apply_command(
        &Command::Floating {
            mode: ToggleMode::Toggle,
            window: None,
        },
        None,
        false,
    )
    .unwrap();
    assert!(s.windows["w3"].is_floating());
    common::check_invariants(&s).unwrap();
}

#[test]
fn master_stack_tiles_cover_the_output_in_both_orientations() {
    let mut s = setup_two_outputs();
    for window in ["a", "b", "c", "d"] {
        s.add_window(window.into(), None, None, None);
    }
    let layout = &mut s.workspaces.get_mut(&1).unwrap().layout;
    layout.set_fraction(0.25);
    for axis in [Axis::Horizontal, Axis::Vertical] {
        layout.axis = axis;
        // Three stack windows must share 101 pixels without gaps or overlaps.
        let area = if axis == Axis::Horizontal {
            Rect::new(-32, 17, 160, 101)
        } else {
            Rect::new(-32, 17, 101, 160)
        };
        let cells = layout.compute_layout(area);
        assert_eq!(
            cells.iter().map(|(w, _)| w.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c", "d"]
        );
        let master = cells[0].1;
        match axis {
            Axis::Horizontal => assert_eq!(master, Rect::new(area.x, area.y, 40, 101)),
            Axis::Vertical => assert_eq!(master, Rect::new(area.x, area.y, 101, 40)),
        }
        let mut offset = 0;
        for (_, rect) in &cells[1..] {
            let span = match axis {
                Axis::Horizontal => {
                    assert_eq!(
                        (rect.x, rect.y, rect.width),
                        (master.right(), area.y + offset, 120)
                    );
                    rect.height
                }
                Axis::Vertical => {
                    assert_eq!(
                        (rect.x, rect.y, rect.height),
                        (area.x + offset, master.bottom(), 120)
                    );
                    rect.width
                }
            };
            assert!([33, 34].contains(&span));
            offset += span;
        }
        assert_eq!(offset, 101);
    }
    common::check_invariants(&s).unwrap();
}

#[test]
fn adding_and_closing_tiles_preserves_master_fraction_and_order() {
    let mut s = setup_two_outputs();
    let area = Rect::new(0, 0, 1920, 1080);
    s.add_window("a".into(), None, None, None);
    s.workspaces.get_mut(&1).unwrap().layout.set_fraction(0.7);
    assert_eq!(s.workspaces[&1].layout.compute_layout(area)[0].1, area);
    s.add_window("b".into(), None, None, None);
    let two = s.workspaces[&1].layout.compute_layout(area);
    assert_eq!(two[0].1, Rect::new(0, 0, 1344, 1080));
    assert_eq!(two[1].1, Rect::new(1344, 0, 576, 1080));
    s.add_window("c".into(), None, None, None);
    let three = s.workspaces[&1].layout.compute_layout(area);
    assert_eq!(three[0], two[0]);
    assert_eq!(three[1].1, Rect::new(1344, 0, 576, 540));
    assert_eq!(three[2].1, Rect::new(1344, 540, 576, 540));
    s.remove_window("c");
    assert_eq!(s.workspaces[&1].layout.compute_layout(area), two);
    s.remove_window("a");
    assert_eq!(
        s.workspaces[&1].layout.compute_layout(area),
        [("b".into(), area)]
    );
    common::check_invariants(&s).unwrap();
}

#[test]
fn failed_tile_placement_preserves_order_and_ownership() {
    let mut s = setup_two_outputs();
    for w in ["a", "b"] {
        s.add_window(w.into(), None, None, None);
    }
    s.add_window("float".into(), Some("google-chrome".into()), None, None);
    let original = s.workspaces[&1].layout.clone();
    for (window, ws, before) in [
        ("missing", 1, None),
        ("float", 1, None),
        ("a", 99, None),
        ("b", 1, Some("missing")),
        ("a", 2, Some("b")),
    ] {
        assert!(s.place_tile(window, ws, before).is_err());
        assert_eq!(s.workspaces[&1].layout, original);
        common::check_invariants(&s).unwrap();
    }
    assert!(!s.place_tile("a", 1, Some("a")).unwrap());
    assert!(!s.place_tile("b", 1, None).unwrap());
    assert_eq!(s.workspaces[&1].layout, original);
}

#[test]
fn accumulating_stash_across_workspaces_and_stashed_transient() {
    let mut s = setup_two_outputs();
    s.add_window("f1".into(), Some("google-chrome".into()), None, None);
    assert!(s.windows["f1"].is_floating());

    s.apply_command(
        &Command::Floats {
            mode: FloatsOp::Toggle,
        },
        None,
        false,
    )
    .unwrap();
    assert!(s.windows["f1"].is_stashed());

    // New transient dialog of stashed parent stays stashed.
    s.add_window("d1".into(), None, None, Some("f1".into()));
    assert!(s.windows["d1"].is_stashed());

    // Move to ws 2, add float f2, stash it too.
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(2),
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("f2".into(), Some("google-chrome".into()), None, None);
    s.apply_command(
        &Command::Floats {
            mode: FloatsOp::Toggle,
        },
        None,
        false,
    )
    .unwrap();
    assert_eq!(s.stash, vec!["f1", "d1", "f2"]);

    // Restore onto ws 3 (empty): all 3 appear on ws 3, f2 focused.
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(3),
        },
        None,
        false,
    )
    .unwrap();
    s.apply_command(
        &Command::Floats {
            mode: FloatsOp::Toggle,
        },
        None,
        false,
    )
    .unwrap();
    assert!(s.stash.is_empty());
    assert_eq!(s.workspaces[&3].floats, vec!["f1", "d1", "f2"]);
    assert_eq!(s.focused_window.as_deref(), Some("f2"));
    common::check_invariants(&s).unwrap();
}

#[test]
fn directional_focus_wrapping_and_monitor_swap_warp() {
    let mut s = setup_two_outputs();
    s.add_window("l1".into(), None, None, None);
    s.add_window("l2".into(), None, None, None);

    // Focus l2 (right side of DP-1). Focus right crosses to DP-2 if populated, else wraps to l1.
    assert_eq!(s.focused_window.as_deref(), Some("l2"));
    s.apply_command(
        &Command::Focus {
            direction: Direction::Right,
        },
        None,
        true,
    )
    .unwrap();
    assert_eq!(s.focused_window.as_deref(), Some("l1"));

    // Swap workspaces between differently sized DP-1 and DP-2 while focusing l1 on ws 1.
    let out = s
        .apply_command(
            &Command::OutputsSwapWorkspaces { outputs: None },
            None,
            true,
        )
        .unwrap();
    assert!(out.changed);
    assert!(out.needs_warp_on_render);
    assert_eq!(s.outputs[&2].visible_workspace, 1);
    assert_eq!(s.focused_output, Some(2));
    assert_eq!(s.focused_window.as_deref(), Some("l1"));
    assert_eq!(
        s.pending_warp.as_ref().map(|w| &w.goal),
        Some(&WarpGoal::OutputCenter(2))
    );
    let warp_pt = s.take_ready_warp_target().unwrap();
    assert_eq!(warp_pt, Rect::new(1920, 0, 1280, 1024).center());
    common::check_invariants(&s).unwrap();
}

#[test]
fn hover_focus_warp_and_stationary_pointer_rules() {
    let mut s = setup_two_outputs();
    s.add_window("w1".into(), None, None, None);
    s.add_window("w2".into(), None, None, None);
    assert_eq!(s.focused_window.as_deref(), Some("w2"));

    // Observe initial pointer at w2.
    s.observe_pointer_position(Point { x: 1400, y: 500 }, Some("w2"));

    // Stationary layout change sends enter for w1 at same coordinates: must NOT steal focus.
    s.observe_pointer_position(Point { x: 1400, y: 500 }, Some("w1"));
    assert_eq!(s.focused_window.as_deref(), Some("w2"));

    // Keyboard focus w1 with warp -> take warp -> compositor delivers enter at warp destination:
    // must keep focus on w1 even if output center happens to overlap w2!
    s.apply_command(
        &Command::Focus {
            direction: Direction::Left,
        },
        Some(true),
        true,
    )
    .unwrap();
    assert_eq!(s.focused_window.as_deref(), Some("w1"));
    let warp_pt = s.take_ready_warp_target().unwrap();
    s.observe_pointer_position(warp_pt, Some("w2"));
    assert_eq!(s.focused_window.as_deref(), Some("w1"));

    // Subsequent real boundary crossing (w2 -> w1 -> w2) transfers focus properly.
    s.observe_pointer_position(
        Point {
            x: warp_pt.x + 100,
            y: warp_pt.y,
        },
        Some("w1"),
    );
    assert_eq!(s.focused_window.as_deref(), Some("w1"));
    s.observe_pointer_position(
        Point {
            x: warp_pt.x + 200,
            y: warp_pt.y,
        },
        Some("w2"),
    );
    assert_eq!(s.focused_window.as_deref(), Some("w2"));

    // Pointer displacement cancels pending warp.
    s.apply_command(
        &Command::Focus {
            direction: Direction::Left,
        },
        Some(true),
        true,
    )
    .unwrap();
    assert!(s.pending_warp.is_some());
    s.observe_pointer_position(
        Point {
            x: warp_pt.x + 120,
            y: warp_pt.y,
        },
        Some("w2"),
    );
    assert!(s.pending_warp.is_none());
}

#[test]
fn fullscreen_transient_dialog_demotes_and_restores() {
    let mut s = setup_two_outputs();
    s.add_window("bg".into(), None, None, None);
    s.add_window("main".into(), None, None, None);
    s.apply_command(
        &Command::Fullscreen {
            mode: ToggleMode::On,
            window: Some("main".into()),
        },
        None,
        false,
    )
    .unwrap();

    let plan1 = s.compute_frame_plan();
    let main1 = plan1.windows.iter().find(|p| p.window == "main").unwrap();
    assert_eq!(main1.native_fullscreen_output, Some(1));
    assert!(main1.inform_fullscreen);

    // Open transient dialog of main -> native fullscreen temporarily exited, inform_fullscreen stays true,
    // bg hidden, dialog stacked above main and focused.
    s.add_window("dlg".into(), None, None, Some("main".into()));
    let plan2 = s.compute_frame_plan();
    let main2 = plan2.windows.iter().find(|p| p.window == "main").unwrap();
    let dlg2 = plan2.windows.iter().find(|p| p.window == "dlg").unwrap();
    let bg2 = plan2.windows.iter().find(|p| p.window == "bg").unwrap();
    assert_eq!(main2.native_fullscreen_output, None);
    assert!(main2.inform_fullscreen);
    assert_eq!(main2.rect, Rect::new(0, 0, 1920, 1080));
    assert!(dlg2.visible);
    assert!(!bg2.visible);

    // Close dialog -> native fullscreen restored.
    s.remove_window("dlg");
    let plan3 = s.compute_frame_plan();
    let main3 = plan3.windows.iter().find(|p| p.window == "main").unwrap();
    assert_eq!(main3.native_fullscreen_output, Some(1));
    assert!(main3.inform_fullscreen);
    assert_eq!(s.focused_window.as_deref(), Some("main"));
    common::check_invariants(&s).unwrap();
}

#[test]
fn output_hotplug_park_and_return() {
    let mut s = setup_two_outputs();
    s.add_window("a".into(), None, None, None);
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(2),
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("b".into(), None, None, None);

    // Unplug DP-2 -> ws 2 evacuates to DP-1.
    s.remove_output(2);
    common::check_invariants(&s).unwrap();
    assert_eq!(s.windows["b"].workspace(), Some(2));
    assert_eq!(s.workspaces[&2].assigned_output, Some(1));

    // Unplug DP-1 -> 0 outputs remaining, workspaces parked.
    s.remove_output(1);
    common::check_invariants(&s).unwrap();
    assert!(s.outputs.is_empty());
    assert!(s.workspaces.contains_key(&1));
    assert!(s.workspaces.contains_key(&2));

    // Reconnect DP-1 and DP-2 -> windows and workspaces remain intact.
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
    common::check_invariants(&s).unwrap();
    assert!(s.windows.contains_key("a"));
    assert!(s.windows.contains_key("b"));
}

#[test]
fn seeded_fuzz_sequence_preserves_all_invariants() {
    let mut s = setup_two_outputs();
    let mut rng: u64 = 0x5EED_CAFE_BABE_1234;
    let mut next_rand = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut win_seq = 1u64;

    for step in 0..1200 {
        let op = next_rand() % 18;
        match op {
            0..=3 => {
                let id = format!("w{win_seq}");
                win_seq += 1;
                let app = if next_rand().is_multiple_of(5) {
                    Some("google-chrome".into())
                } else {
                    None
                };
                let parent = if next_rand().is_multiple_of(7) && !s.windows.is_empty() {
                    let keys: Vec<_> = s.windows.keys().cloned().collect();
                    Some(keys[(next_rand() as usize) % keys.len()].clone())
                } else {
                    None
                };
                s.add_window(id, app, None, parent);
            }
            4 if !s.windows.is_empty() => {
                let keys: Vec<_> = s.windows.keys().cloned().collect();
                let victim = keys[(next_rand() as usize) % keys.len()].clone();
                s.remove_window(&victim);
            }
            5 => {
                let dirs = [
                    Direction::Left,
                    Direction::Right,
                    Direction::Up,
                    Direction::Down,
                ];
                let _ = s.apply_command(
                    &Command::Focus {
                        direction: dirs[(next_rand() as usize) % 4],
                    },
                    None,
                    true,
                );
            }
            6 => {
                let dirs = [
                    Direction::Left,
                    Direction::Right,
                    Direction::Up,
                    Direction::Down,
                ];
                let _ = s.apply_command(
                    &Command::Move {
                        direction: dirs[(next_rand() as usize) % 4],
                    },
                    None,
                    false,
                );
            }
            7 => {
                let axis = if next_rand().is_multiple_of(2) {
                    SplitOp::Horizontal
                } else {
                    SplitOp::Vertical
                };
                let _ = s.apply_command(&Command::Split { axis }, None, false);
            }
            16 => {
                if let Some(ws) = s.focused_workspace_num()
                    && let [first, rest @ ..] = s.workspaces[&ws].layout.tiles.as_slice()
                    && !rest.is_empty()
                {
                    let moving = rest[next_rand() as usize % rest.len()].clone();
                    let before = first.clone();
                    s.place_tile(&moving, ws, Some(&before)).unwrap();
                }
            }
            8 => {
                if let Some(ws) = s.focused_workspace_num() {
                    let fraction = (next_rand() % 1000) as f64 / 1000.0;
                    s.workspaces
                        .get_mut(&ws)
                        .unwrap()
                        .layout
                        .set_fraction(fraction);
                }
            }
            9 => {
                let _ = s.apply_command(
                    &Command::Split {
                        axis: SplitOp::Toggle,
                    },
                    None,
                    false,
                );
            }
            10 => {
                let _ = s.apply_command(
                    &Command::Floating {
                        mode: ToggleMode::Toggle,
                        window: None,
                    },
                    None,
                    false,
                );
            }
            11 => {
                let _ = s.apply_command(
                    &Command::Fullscreen {
                        mode: ToggleMode::Toggle,
                        window: None,
                    },
                    None,
                    false,
                );
            }
            12 => {
                let _ = s.apply_command(
                    &Command::Floats {
                        mode: FloatsOp::Toggle,
                    },
                    None,
                    false,
                );
            }
            13 => {
                let n = ((next_rand() % 5) + 1) as u32;
                let _ = s.apply_command(
                    &Command::Workspace {
                        target: WorkspaceTarget::Number(n),
                    },
                    None,
                    false,
                );
            }
            14 => {
                let n = ((next_rand() % 5) + 1) as u32;
                let _ = s.apply_command(
                    &Command::MoveToWorkspace {
                        target: WorkspaceTarget::Number(n),
                        follow: next_rand().is_multiple_of(2),
                    },
                    None,
                    false,
                );
            }
            15 => {
                let _ = s.apply_command(
                    &Command::OutputsSwapWorkspaces { outputs: None },
                    None,
                    false,
                );
            }
            _ => {
                if s.outputs.contains_key(&2) {
                    s.remove_output(2);
                } else {
                    s.add_output(
                        2,
                        "DP-2".into(),
                        Rect::new(1920, 0, 1280, 1024),
                        Rect::new(1920, 0, 1280, 1024),
                    );
                }
            }
        }
        common::check_invariants(&s)
            .unwrap_or_else(|e| panic!("invariant failed at step {step} (op {op}): {e}"));
        let _ = s.compute_frame_plan();
    }
}

#[test]
fn floating_keyboard_focus_raises_to_top_while_hover_does_not() {
    let mut s = setup_two_outputs();
    s.add_window("t1".into(), None, None, None);
    s.add_window("f1".into(), Some("google-chrome".into()), None, None);
    s.add_window("f2".into(), Some("google-chrome".into()), None, None);
    s.windows.get_mut("f1").unwrap().float_rect = Some(Rect::new(100, 100, 400, 300));
    s.windows.get_mut("f2").unwrap().float_rect = Some(Rect::new(300, 100, 400, 300));

    assert_eq!(s.workspaces[&1].floats, vec!["f1", "f2"]);
    assert_eq!(s.focused_window.as_deref(), Some("f2"));

    // Keyboard directional focus raises the newly focused floating window to the top.
    let outcome = s
        .apply_command(
            &Command::Focus {
                direction: Direction::Left,
            },
            None,
            false,
        )
        .unwrap();
    assert!(outcome.changed);
    assert_eq!(s.focused_window.as_deref(), Some("f1"));
    assert_eq!(s.workspaces[&1].floats, vec!["f2", "f1"]);
    let frame_order: Vec<String> = s
        .compute_frame_plan()
        .windows
        .into_iter()
        .map(|w| w.window)
        .collect();
    assert_eq!(frame_order, vec!["t1", "f2", "f1"]);

    // Hover focus switches focus to f2 without raising it above f1.
    s.observe_pointer_position(Point { x: 200, y: 200 }, Some("f1"));
    s.observe_pointer_position(Point { x: 600, y: 200 }, Some("f2"));
    assert_eq!(s.focused_window.as_deref(), Some("f2"));
    assert_eq!(s.workspaces[&1].floats, vec!["f2", "f1"]);

    // Explicit FocusWindow on an already-focused non-top float raises it and reports changed.
    let outcome = s
        .apply_command(
            &Command::FocusWindow {
                window: "f2".into(),
            },
            None,
            false,
        )
        .unwrap();
    assert!(outcome.changed);
    assert_eq!(s.workspaces[&1].floats, vec!["f1", "f2"]);

    // FocusLayer switching from tiling back to floating keeps the focused float on top.
    s.apply_command(
        &Command::FocusLayer {
            layer: LayerTarget::Tiled,
        },
        None,
        false,
    )
    .unwrap();
    assert_eq!(s.focused_window.as_deref(), Some("t1"));
    s.apply_command(
        &Command::FocusLayer {
            layer: LayerTarget::Floating,
        },
        None,
        false,
    )
    .unwrap();
    assert_eq!(s.focused_window.as_deref(), Some("f2"));
    assert_eq!(s.workspaces[&1].floats, vec!["f1", "f2"]);
    common::check_invariants(&s).unwrap();
}

#[test]
fn warp_on_new_window_schedules_only_when_enabled_and_visible_focused() {
    // 1. Default config leaves warp_on_new_window disabled.
    let mut s = setup_two_outputs();
    assert!(!s.config.raw.cursor.warp_on_new_window);
    s.add_window("w_default".into(), None, None, None);
    assert!(s.pending_warp.is_none());

    // 2. Enable cursor.warp_on_new_window via parsed config.
    let cfg = parse_and_validate(
        r#"
version = 1
[cursor]
warp_on_new_window = true
[[window_rules]]
app_id = "google-chrome"
floating = true
"#,
    )
    .unwrap();
    s.config = cfg;

    // Visible tiled window schedules warp to its tiled center.
    s.add_window("t1".into(), None, None, None);
    assert_eq!(
        s.pending_warp.as_ref().map(|w| &w.goal),
        Some(&WarpGoal::FocusedWindow)
    );
    let plan = s.compute_frame_plan();
    let t1_rect = plan.windows.iter().find(|w| w.window == "t1").unwrap().rect;
    assert_eq!(s.take_ready_warp_target(), Some(t1_rect.center()));

    // Visible floating window schedules warp to its float rect center.
    s.add_window("f1".into(), Some("google-chrome".into()), None, None);
    assert_eq!(
        s.pending_warp.as_ref().map(|w| &w.goal),
        Some(&WarpGoal::FocusedWindow)
    );
    let f1_rect = s.windows["f1"].float_rect.unwrap();
    assert_eq!(s.take_ready_warp_target(), Some(f1_rect.center()));

    // Suppressed when locked, exclusive_layer_focus, or grab_active.
    s.locked = true;
    s.add_window("t_locked".into(), None, None, None);
    assert!(s.pending_warp.is_none());
    s.locked = false;

    s.exclusive_layer_focus = true;
    s.add_window("t_layer".into(), None, None, None);
    assert!(s.pending_warp.is_none());
    s.exclusive_layer_focus = false;

    s.grab_active = true;
    s.add_window("t_grab".into(), None, None, None);
    assert!(s.pending_warp.is_none());
    s.grab_active = false;

    // Transient child of stashed parent is stashed without warping.
    s.apply_command(
        &Command::Floats {
            mode: FloatsOp::Stash,
        },
        None,
        false,
    )
    .unwrap();
    assert!(s.windows["f1"].is_stashed());
    s.pending_warp = None;
    s.add_window("child_stashed".into(), None, None, Some("f1".into()));
    assert!(s.windows["child_stashed"].is_stashed());
    assert!(s.pending_warp.is_none());

    // Transient child whose parent lives on an invisible workspace does not warp.
    s.apply_command(
        &Command::FocusWindow {
            window: "t1".into(),
        },
        None,
        false,
    )
    .unwrap();
    s.apply_command(
        &Command::MoveToWorkspace {
            target: WorkspaceTarget::Number(3),
            follow: false,
        },
        None,
        false,
    )
    .unwrap();
    s.pending_warp = None;
    s.add_window("child_hidden".into(), None, None, Some("t1".into()));
    assert_eq!(s.windows["child_hidden"].workspace(), Some(3));
    assert!(s.pending_warp.is_none());

    common::check_invariants(&s).unwrap();
}
