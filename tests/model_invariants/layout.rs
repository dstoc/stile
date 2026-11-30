use super::{common, setup_two_outputs};
use stile::command::TreeKind;
use stile::command::{Axis, Command, Direction, Rect, ToggleMode, TreeNodeSpec, WorkspaceTarget};
use stile::model::DesktopState;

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
    );
    let rects: std::collections::BTreeMap<_, _> = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080))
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
    let spec = s.layout.to_spec(s.workspaces[&1].tree).unwrap();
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
    );

    // Reorganize into H[V[c(1), a(2)] (default weight 1.0), b(3.0)] => 25% / 75% horizontally.
    let next = TreeNodeSpec::Weighted {
        weight: None,
        kind: TreeKind::Split {
            axis: Axis::Horizontal,
            children: vec![
                TreeNodeSpec::Weighted {
                    weight: None,
                    kind: TreeKind::Split {
                        axis: Axis::Vertical,
                        children: vec![
                            TreeNodeSpec::Weighted {
                                weight: Some(1.0),
                                kind: TreeKind::Leaf { window: "c".into() },
                            },
                            TreeNodeSpec::Weighted {
                                weight: Some(2.0),
                                kind: TreeKind::Leaf { window: "a".into() },
                            },
                        ],
                    },
                },
                TreeNodeSpec::Weighted {
                    weight: Some(3.0),
                    kind: TreeKind::Leaf { window: "b".into() },
                },
            ],
        },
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
    );
    common::check_invariants(&s).unwrap();

    let rects: std::collections::BTreeMap<_, _> = s
        .layout
        .compute_layout(s.workspaces[&1].tree, Rect::new(0, 0, 1920, 1080))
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

    let before = (s.workspaces[&1].tree, s.layout.clone());
    let leaf = |w: &str, weight: Option<f64>| TreeNodeSpec::Weighted {
        weight,
        kind: TreeKind::Leaf { window: w.into() },
    };
    let split = |children: Vec<TreeNodeSpec>, weight: Option<f64>| TreeNodeSpec::Weighted {
        weight,
        kind: TreeKind::Split {
            axis: Axis::Horizontal,
            children,
        },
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
        assert_eq!((s.workspaces[&1].tree, s.layout.clone()), before);
    }
    assert!(s.set_workspace_tree(Some(99), &leaf("a", None)).is_err());
    assert_eq!((s.workspaces[&1].tree, s.layout.clone()), before);
    common::check_invariants(&s).unwrap();
}

#[test]
fn same_axis_insertion_distributes_space_and_reverses_on_close() {
    let mut s = setup_two_outputs();
    s.add_window("a".into(), None, None, None);
    s.add_window("b".into(), None, None, None);
    s.add_window("c".into(), None, None, None);

    let area = Rect::new(0, 0, 1920, 1080);
    let rects = s.layout.compute_layout(s.workspaces[&1].tree, area);
    assert_eq!(rects.len(), 3);
    for (_, r) in &rects {
        assert_eq!(r.width, 640);
    }

    // Remove c and set custom 70% / 30% weights on [a, b].
    s.remove_window("c");
    s.apply_command(
        &Command::TreeSet {
            workspace: Some(1),
            root: TreeNodeSpec::Weighted {
                weight: None,
                kind: TreeKind::Split {
                    axis: Axis::Horizontal,
                    children: vec![
                        TreeNodeSpec::Weighted {
                            weight: Some(7.0),
                            kind: TreeKind::Leaf { window: "a".into() },
                        },
                        TreeNodeSpec::Weighted {
                            weight: Some(3.0),
                            kind: TreeKind::Leaf { window: "b".into() },
                        },
                    ],
                },
            },
        },
        None,
        false,
    )
    .unwrap();

    let by_win = |st: &DesktopState| -> std::collections::BTreeMap<_, _> {
        st.layout
            .compute_layout(st.workspaces[&1].tree, area)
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
fn split_command_rotates_the_focused_tiles_without_changing_their_order() {
    use stile::command::SplitOp;
    let mut s = setup_two_outputs();
    s.add_window("a".into(), None, None, None);
    s.add_window("b".into(), None, None, None);
    let tiles = |state: &DesktopState| {
        state
            .layout
            .compute_layout(state.workspaces[&1].tree, state.outputs[&1].usable_rect)
    };
    let horizontal = tiles(&s);
    let vertical = Command::Split {
        axis: SplitOp::Vertical,
    };
    assert!(s.apply_command(&vertical, None, false).unwrap());
    assert_eq!(
        tiles(&s),
        vec![
            ("a".into(), Rect::new(0, 0, 1920, 540)),
            ("b".into(), Rect::new(0, 540, 1920, 540))
        ]
    );
    assert!(!s.apply_command(&vertical, None, false).unwrap());
    s.apply_command(
        &Command::Split {
            axis: SplitOp::Toggle,
        },
        None,
        false,
    )
    .unwrap();
    assert_eq!(tiles(&s), horizontal);
}

#[test]
fn geometry_override_rejects_tiles_and_updates_a_float_only_once() {
    let mut s = setup_two_outputs();
    let rect = Rect::new(15, 30, 450, 300);
    let cmd = Command::WindowGeometry {
        window: "a".into(),
        rect,
    };
    s.add_window("a".into(), None, None, None);
    assert_eq!(
        s.apply_command(&cmd, None, false).unwrap_err(),
        "window geometry override is only valid for floating windows"
    );
    s.apply_command(
        &Command::Floating {
            mode: ToggleMode::On,
            window: Some("a".into()),
        },
        None,
        false,
    )
    .unwrap();
    assert!(s.apply_command(&cmd, None, false).unwrap());
    assert_eq!(s.compute_frame_plan().windows[0].rect, rect);
    assert!(!s.apply_command(&cmd, None, false).unwrap());
}
