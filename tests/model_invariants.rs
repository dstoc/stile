mod common;

use stile::command::{
    Axis, Command, Direction, FloatsOp, LayerTarget, Point, Rect, SplitOp, ToggleMode,
    TreeNodeSpec, WorkspaceTarget,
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
fn leaf_move_to_workspace_and_adjacent_split_swap() {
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

    // H[w1, V[w2, w3]]: moving focused w1 right swaps it with adjacent split V[w2, w3].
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
        .tree
        .compute_layout(Rect::new(0, 0, 1920, 1080))
        .into_iter()
        .collect();
    assert!(rects["w2"].x < rects["w1"].x && rects["w3"].x < rects["w1"].x);
    assert_eq!(rects["w2"].x, rects["w3"].x);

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
fn tree_set_reorganizes_rebalances_and_roundtrips() {
    let mut s = setup_two_outputs();
    s.add_window("a".into(), None, None, None);
    s.add_window("b".into(), None, None, None);
    s.add_window("c".into(), None, None, None);

    // Roundtripping the current spec is an idempotent no-op.
    let spec = s.workspaces[&1].tree.to_spec().unwrap();
    assert!(
        !s.apply_command(
            &Command::TreeSet {
                workspace: Some(1),
                root: spec,
            },
            None,
            false,
        )
        .unwrap()
        .changed
    );

    // Reorganize into H[V[c(1), a(2)] (default weight 1.0), b(3.0)] => 25% / 75% horizontally.
    let next = TreeNodeSpec::Split {
        axis: Axis::Horizontal,
        children: vec![
            TreeNodeSpec::Split {
                axis: Axis::Vertical,
                children: vec![
                    TreeNodeSpec::Leaf {
                        window: "c".into(),
                        weight: Some(1.0),
                    },
                    TreeNodeSpec::Leaf {
                        window: "a".into(),
                        weight: Some(2.0),
                    },
                ],
                weight: None,
            },
            TreeNodeSpec::Leaf {
                window: "b".into(),
                weight: Some(3.0),
            },
        ],
        weight: None,
    };
    assert!(
        s.apply_command(
            &Command::TreeSet {
                workspace: None,
                root: next,
            },
            None,
            false,
        )
        .unwrap()
        .changed
    );
    common::check_invariants(&s).unwrap();

    let rects: std::collections::BTreeMap<_, _> = s.workspaces[&1]
        .tree
        .compute_layout(Rect::new(0, 0, 1920, 1080))
        .into_iter()
        .collect();
    assert_eq!(rects["c"], Rect::new(0, 0, 480, 360));
    assert_eq!(rects["a"], Rect::new(0, 360, 480, 720));
    assert_eq!(rects["b"], Rect::new(480, 0, 1440, 1080));
}

#[test]
fn tree_set_strict_validation_is_atomic() {
    let mut s = setup_two_outputs();
    s.add_window("a".into(), None, None, None);
    s.add_window("b".into(), None, None, None);
    s.add_window("c".into(), None, None, None);
    s.add_window("f1".into(), Some("google-chrome".into()), None, None);
    s.apply_command(
        &Command::Workspace {
            target: WorkspaceTarget::Number(2),
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("other".into(), None, None, None);

    let before = s.workspaces[&1].tree.clone();
    let leaf = |w: &str, weight: Option<f64>| TreeNodeSpec::Leaf {
        window: w.into(),
        weight,
    };
    let split = |children: Vec<TreeNodeSpec>, weight: Option<f64>| TreeNodeSpec::Split {
        axis: Axis::Horizontal,
        children,
        weight,
    };

    let bad_specs = [
        // Missing tiled window "c"
        split(vec![leaf("a", None), leaf("b", None)], None),
        // Duplicate "a"
        split(
            vec![
                leaf("a", None),
                leaf("a", None),
                leaf("b", None),
                leaf("c", None),
            ],
            None,
        ),
        // Unknown window
        split(
            vec![leaf("a", None), leaf("b", None), leaf("ghost", None)],
            None,
        ),
        // Floating window on same workspace
        split(
            vec![
                leaf("a", None),
                leaf("b", None),
                leaf("c", None),
                leaf("f1", None),
            ],
            None,
        ),
        // Tiled window from workspace 2
        split(
            vec![
                leaf("a", None),
                leaf("b", None),
                leaf("c", None),
                leaf("other", None),
            ],
            None,
        ),
        // Single-child split
        split(vec![leaf("a", None)], None),
        // Zero, negative, and NaN weights (including on root)
        split(
            vec![leaf("a", Some(0.0)), leaf("b", None), leaf("c", None)],
            None,
        ),
        split(
            vec![leaf("a", Some(-1.0)), leaf("b", None), leaf("c", None)],
            None,
        ),
        split(
            vec![leaf("a", Some(f64::NAN)), leaf("b", None), leaf("c", None)],
            None,
        ),
        split(
            vec![leaf("a", None), leaf("b", None), leaf("c", None)],
            Some(-1.0),
        ),
    ];

    for root in bad_specs {
        assert!(
            s.set_workspace_tree(Some(1), &root).is_err(),
            "expected invalid tree {root:?} to be rejected"
        );
        assert_eq!(s.workspaces[&1].tree, before);
    }
    assert!(s.set_workspace_tree(Some(99), &leaf("a", None)).is_err());
    assert_eq!(s.workspaces[&1].tree, before);
    common::check_invariants(&s).unwrap();
}

#[test]
fn same_axis_insertion_distributes_space_and_reverses_on_close() {
    let mut s = setup_two_outputs();
    s.add_window("a".into(), None, None, None);
    s.add_window("b".into(), None, None, None);
    s.add_window("c".into(), None, None, None);

    let area = Rect::new(0, 0, 1920, 1080);
    let rects = s.workspaces[&1].tree.compute_layout(area);
    assert_eq!(rects.len(), 3);
    for (_, r) in &rects {
        assert_eq!(r.width, 640);
    }

    // Remove c and set custom 70% / 30% weights on [a, b].
    s.remove_window("c");
    s.apply_command(
        &Command::TreeSet {
            workspace: Some(1),
            root: TreeNodeSpec::Split {
                axis: Axis::Horizontal,
                children: vec![
                    TreeNodeSpec::Leaf {
                        window: "a".into(),
                        weight: Some(7.0),
                    },
                    TreeNodeSpec::Leaf {
                        window: "b".into(),
                        weight: Some(3.0),
                    },
                ],
                weight: None,
            },
        },
        None,
        false,
    )
    .unwrap();

    let by_win = |st: &DesktopState| -> std::collections::BTreeMap<_, _> {
        st.workspaces[&1]
            .tree
            .compute_layout(area)
            .into_iter()
            .collect()
    };
    let custom = by_win(&s);
    assert_eq!(custom["a"].width, 1344);
    assert_eq!(custom["b"].width, 576);

    // Focus b and open c: c gets 1/3 (640 px) while a and b retain their 7:3 ratio.
    s.apply_command(&Command::FocusWindow { window: "b".into() }, None, false)
        .unwrap();
    s.add_window("c".into(), None, None, None);
    let with_c = by_win(&s);
    assert_eq!(with_c["a"].width, 896);
    assert_eq!(with_c["b"].width, 384);
    assert_eq!(with_c["c"].width, 640);

    // Closing c restores exact 70% / 30% proportions.
    s.remove_window("c");
    let restored = by_win(&s);
    assert_eq!(restored["a"].width, 1344);
    assert_eq!(restored["b"].width, 576);
    common::check_invariants(&s).unwrap();
}

#[test]
fn checkpoint_roundtrip_preserves_full_desktop_state() {
    let mut s = setup_two_outputs();
    s.add_window("t1".into(), None, None, None);
    s.add_window("t2".into(), None, None, None);
    s.add_window("t3".into(), None, None, None);
    s.apply_command(
        &Command::TreeSet {
            workspace: Some(1),
            root: TreeNodeSpec::Split {
                axis: Axis::Horizontal,
                children: vec![
                    TreeNodeSpec::Leaf {
                        window: "t1".into(),
                        weight: Some(3.0),
                    },
                    TreeNodeSpec::Split {
                        axis: Axis::Vertical,
                        children: vec![
                            TreeNodeSpec::Leaf {
                                window: "t2".into(),
                                weight: Some(1.0),
                            },
                            TreeNodeSpec::Leaf {
                                window: "t3".into(),
                                weight: Some(2.0),
                            },
                        ],
                        weight: Some(1.0),
                    },
                ],
                weight: None,
            },
        },
        None,
        false,
    )
    .unwrap();

    s.add_window("flt".into(), None, None, None);
    s.apply_command(
        &Command::Floating {
            mode: ToggleMode::On,
            window: Some("flt".into()),
        },
        None,
        false,
    )
    .unwrap();
    s.apply_command(
        &Command::WindowGeometry {
            window: "flt".into(),
            rect: Rect::new(100, 120, 420, 310),
        },
        None,
        false,
    )
    .unwrap();

    s.add_window("stashed".into(), Some("google-chrome".into()), None, None);
    s.apply_command(
        &Command::Floats {
            mode: FloatsOp::Stash,
        },
        None,
        false,
    )
    .unwrap();
    // Put flt back as visible float while keeping stashed in global stash.
    s.add_window("flt2".into(), None, None, None);
    s.apply_command(
        &Command::Floating {
            mode: ToggleMode::On,
            window: Some("flt2".into()),
        },
        None,
        false,
    )
    .unwrap();

    // Workspace 2 on DP-2 with fullscreen window t4.
    s.apply_command(
        &Command::OutputFocus {
            direction: Direction::Right,
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("t4".into(), None, None, None);
    s.apply_command(
        &Command::Fullscreen {
            mode: ToggleMode::On,
            window: Some("t4".into()),
        },
        None,
        false,
    )
    .unwrap();

    s.apply_command(
        &Command::FocusWindow {
            window: "t2".into(),
        },
        None,
        false,
    )
    .unwrap();
    s.apply_command(
        &Command::SplitNext {
            axis: Axis::Vertical,
        },
        None,
        false,
    )
    .unwrap();
    s.apply_command(
        &Command::BindingsPassthrough {
            mode: ToggleMode::On,
        },
        None,
        false,
    )
    .unwrap();
    s.revision = 42;
    let layout_before = s.workspaces[&1]
        .tree
        .compute_layout(Rect::new(0, 0, 1920, 1080));

    let raw_json = serde_json::to_string(&s.to_checkpoint()).unwrap();
    let cp: stile::model::checkpoint::DesktopCheckpoint = serde_json::from_str(&raw_json).unwrap();

    let mut s2 = DesktopState::new("restarted", s.config.clone());
    s2.add_output(
        10,
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    s2.add_output(
        20,
        "DP-2".into(),
        Rect::new(1920, 0, 1280, 1024),
        Rect::new(1920, 0, 1280, 1024),
    );
    for id in ["t4", "flt2", "t3", "stashed", "t1", "t2"] {
        let app = if id == "stashed" {
            Some("google-chrome".into())
        } else {
            None
        };
        s2.add_window(id.into(), app, None, None);
    }
    s2.restore_checkpoint(cp).unwrap();
    common::check_invariants(&s2).unwrap();

    assert_eq!(s2.revision, 42);
    assert!(s2.passthrough);
    assert_eq!(s2.next_split_axis, Some(Axis::Vertical));
    assert_eq!(s2.focused_window.as_deref(), Some("t2"));
    assert!(s2.windows["stashed"].is_stashed());
    assert!(s2.windows["flt2"].is_floating());
    assert!(s2.windows["t4"].desired_fullscreen);
    assert_eq!(s2.windows["t4"].workspace(), s.windows["t4"].workspace());
    assert_eq!(
        s2.workspaces[&1]
            .tree
            .compute_layout(Rect::new(0, 0, 1920, 1080)),
        layout_before
    );
}

#[test]
fn checkpoint_restore_handles_drift_and_rejects_bad_version() {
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
    s.add_window("f1".into(), Some("google-chrome".into()), None, None);
    s.apply_command(
        &Command::Floats {
            mode: FloatsOp::Stash,
        },
        None,
        false,
    )
    .unwrap();
    s.apply_command(
        &Command::OutputFocus {
            direction: Direction::Right,
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("w2".into(), None, None, None);

    let mut cp = s.to_checkpoint();
    // Corrupt version must be rejected cleanly without mutating target state.
    let mut bad_target = setup_two_outputs();
    bad_target.add_window("stay".into(), None, None, None);
    let snap = bad_target.windows.clone();
    cp.version = 999;
    assert!(bad_target.restore_checkpoint(cp.clone()).is_err());
    assert_eq!(bad_target.windows, snap);
    cp.version = stile::model::checkpoint::CHECKPOINT_VERSION;

    // Restart with b and f1 gone, DP-2 gone, DP-3 added, and brand_new window mapped.
    let mut s2 = DesktopState::new("drifted", s.config.clone());
    s2.add_output(
        1,
        "DP-1".into(),
        Rect::new(0, 0, 1920, 1080),
        Rect::new(0, 0, 1920, 1080),
    );
    s2.add_output(
        3,
        "DP-3".into(),
        Rect::new(1920, 0, 1280, 1024),
        Rect::new(1920, 0, 1280, 1024),
    );
    for id in ["a", "c", "w2", "brand_new"] {
        s2.add_window(id.into(), None, None, None);
    }
    s2.restore_checkpoint(cp).unwrap();
    common::check_invariants(&s2).unwrap();

    assert!(s2.stash.is_empty());
    assert!(s2.windows.contains_key("brand_new"));
    assert_eq!(s2.windows["a"].workspace(), Some(1));
    assert_eq!(s2.windows["c"].workspace(), Some(1));
    assert_eq!(s2.workspaces[&2].evacuated_from.as_deref(), Some("DP-2"));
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
fn learning_a_stashed_parent_unlinks_the_previous_tile() {
    let mut s = setup_two_outputs();
    s.add_window("parent".into(), Some("google-chrome".into()), None, None);
    s.apply_command(
        &Command::Floats {
            mode: FloatsOp::Stash,
        },
        None,
        false,
    )
    .unwrap();
    s.add_window("child".into(), None, None, None);
    s.update_window_metadata("child", None, None, Some("parent".into()));
    assert_eq!(s.stash, ["parent", "child"]);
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
    assert_eq!(s.pending_warp.as_ref(), Some(&WarpGoal::OutputCenter(2)));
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
                    Axis::Horizontal
                } else {
                    Axis::Vertical
                };
                let _ = s.apply_command(&Command::SplitNext { axis }, None, false);
            }
            8 | 16 => {
                if let Some(ws_num) = s.focused_workspace_num() {
                    let mut leaves: Vec<String> = s.workspaces[&ws_num]
                        .tree
                        .leaves()
                        .into_iter()
                        .map(|(_, w)| w)
                        .collect();
                    if !leaves.is_empty() {
                        for i in (1..leaves.len()).rev() {
                            let j = (next_rand() as usize) % (i + 1);
                            leaves.swap(i, j);
                        }
                        let weights = [0.5, 1.0, 2.0];
                        let mut leaf_specs: Vec<TreeNodeSpec> = leaves
                            .into_iter()
                            .map(|w| TreeNodeSpec::Leaf {
                                window: w,
                                weight: Some(weights[(next_rand() as usize) % weights.len()]),
                            })
                            .collect();
                        let root = if leaf_specs.len() == 1 {
                            leaf_specs.pop().unwrap()
                        } else if leaf_specs.len() >= 3 && next_rand().is_multiple_of(2) {
                            let first = leaf_specs.remove(0);
                            TreeNodeSpec::Split {
                                axis: Axis::Horizontal,
                                children: vec![
                                    first,
                                    TreeNodeSpec::Split {
                                        axis: Axis::Vertical,
                                        children: leaf_specs,
                                        weight: Some(1.5),
                                    },
                                ],
                                weight: None,
                            }
                        } else {
                            let axis = if next_rand().is_multiple_of(2) {
                                Axis::Horizontal
                            } else {
                                Axis::Vertical
                            };
                            TreeNodeSpec::Split {
                                axis,
                                children: leaf_specs,
                                weight: None,
                            }
                        };
                        s.apply_command(
                            &Command::TreeSet {
                                workspace: Some(ws_num),
                                root,
                            },
                            None,
                            false,
                        )
                        .unwrap();
                    }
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
    assert_eq!(s.pending_warp.as_ref(), Some(&WarpGoal::FocusedWindow));
    let plan = s.compute_frame_plan();
    let t1_rect = plan.windows.iter().find(|w| w.window == "t1").unwrap().rect;
    assert_eq!(s.take_ready_warp_target(), Some(t1_rect.center()));

    // Visible floating window schedules warp to its float rect center.
    s.add_window("f1".into(), Some("google-chrome".into()), None, None);
    assert_eq!(s.pending_warp.as_ref(), Some(&WarpGoal::FocusedWindow));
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
