mod common;

use stile::command::{
    Axis, Command, Direction, FloatsOp, LayerTarget, Point, Rect, SplitOp, ToggleMode,
    WorkspaceTarget,
};
use stile::config::parse_and_validate;
use stile::model::tree::NodeKind;
use stile::model::{DesktopState, Placement, WarpGoal};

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
fn selection_vs_focus_and_subtree_move() {
    let mut s = setup_two_outputs();
    s.add_window("w1".into(), None, None, None);
    s.add_window("w2".into(), None, None, None);
    s.apply_command(
        &Command::SplitNext {
            axis: Axis::Vertical,
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("w3".into(), None, None, None);
    common::check_invariants(&s).unwrap();

    // Focus w3 -> parent is vertical split [w2, w3].
    assert_eq!(s.focused_window.as_deref(), Some("w3"));
    let leaf_node = s.selected_node.unwrap();
    assert!(
        s.apply_command(&Command::FocusParent {}, None, false)
            .unwrap()
            .changed
    );
    let parent_node = s.selected_node.unwrap();
    assert_ne!(parent_node, leaf_node);
    // Focus stays on descendant leaf w3!
    assert_eq!(s.focused_window.as_deref(), Some("w3"));

    // Move selected parent subtree [w2, w3] to workspace 5: both move together!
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
    assert_eq!(s.windows["w2"].workspace(), Some(5));
    assert_eq!(s.windows["w3"].workspace(), Some(5));

    // Switch to ws 5, verify focus_parent -> focus_child returns toward w3, and floating applies to leaf.
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(5),
        },
        None,
        false,
    )
    .unwrap();
    assert!(
        s.apply_command(&Command::FocusParent {}, None, false)
            .unwrap()
            .changed
    );
    assert!(
        s.apply_command(&Command::FocusChild {}, None, false)
            .unwrap()
            .changed
    );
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
    assert!(!s.windows["w2"].is_floating());
    common::check_invariants(&s).unwrap();
}

#[test]
fn nested_resize_keeps_boundaries_and_reverses_cleanly() {
    let mut s = setup_two_outputs();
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

    let ws1 = &s.workspaces[&1];
    let root_id = ws1.tree.root.unwrap();
    let NodeKind::Split { children, .. } = &ws1.tree.nodes[&root_id].kind else {
        panic!("expected root horizontal split");
    };
    let left_child = children[0].node;
    let initial_layout = ws1.tree.compute_layout(Rect::new(0, 0, 1920, 1080));

    s.resize_split_node(root_id, left_child, 200).unwrap();
    let resized_layout = s.workspaces[&1]
        .tree
        .compute_layout(Rect::new(0, 0, 1920, 1080));
    assert_eq!(resized_layout[0].1.width, initial_layout[0].1.width + 200);

    s.resize_split_node(root_id, left_child, -200).unwrap();
    let restored_layout = s.workspaces[&1]
        .tree
        .compute_layout(Rect::new(0, 0, 1920, 1080));
    for (i, r) in restored_layout.iter().enumerate() {
        assert!((r.1.width - initial_layout[i].1.width).abs() <= 1);
        assert!((r.1.height - initial_layout[i].1.height).abs() <= 1);
    }
    common::check_invariants(&s).unwrap();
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
                let _ = s.apply_command(&Command::FocusParent {}, None, false);
            }
            8 => {
                let _ = s.apply_command(&Command::FocusChild {}, None, false);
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
            16 => {
                if let Some(Placement::Tiled { workspace, .. }) =
                    s.focused_window.as_ref().map(|w| &s.windows[w].placement)
                    && let Some(root) = s.workspaces[workspace].tree.root
                    && let NodeKind::Split { children, .. } =
                        &s.workspaces[workspace].tree.nodes[&root].kind
                {
                    let ch = children[0].node;
                    let delta = ((next_rand() % 80) as i32) - 40;
                    let _ = s.resize_split_node(root, ch, delta);
                }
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
