use super::*;

fn apply(state: &mut DesktopState, command: Command) -> Result<bool, String> {
    state.apply_command(&command, None, false)
}

fn stashed() -> DesktopState {
    let mut s = setup_two_outputs();
    for id in ["same-title-a", "parent", "same-title-b"] {
        s.add_window(
            id.into(),
            Some("google-chrome".into()),
            Some("Same title".into()),
            None,
        );
    }
    assert!(
        apply(
            &mut s,
            Command::Floats {
                mode: FloatsOp::Stash
            }
        )
        .unwrap()
    );
    s.add_window("dialog".into(), None, None, Some("parent".into()));
    s.add_window("child".into(), None, None, Some("dialog".into()));
    s.add_window("tile".into(), None, None, None);
    s
}

fn targeted(window: &str, instance: &str) -> Command {
    Command::RestoreFloat {
        window: window.into(),
        instance: Some(instance.into()),
    }
}

#[test]
fn restore_targets_exact_id_and_keeps_stashed_transient_family_together() {
    let mut s = stashed();
    apply(
        &mut s,
        Command::Workspace {
            target: WorkspaceTarget::Number(2),
        },
    )
    .unwrap();
    s.add_window("full".into(), None, None, None);
    s.set_window_fullscreen("full", ToggleMode::On).unwrap();

    assert!(apply(&mut s, targeted("dialog", "test-inst")).unwrap());
    assert_eq!(s.stash, ["same-title-a", "same-title-b"]);
    for id in ["parent", "dialog", "child"] {
        assert_eq!(s.windows[id].workspace(), Some(2));
        assert!(s.windows[id].is_floating());
    }
    assert_eq!(s.workspaces[&2].floats, ["parent", "dialog", "child"]);
    assert_eq!(
        s.compute_frame_plan().focused_window.as_deref(),
        Some("dialog")
    );
    assert!(!s.windows["full"].desired_fullscreen);
    assert!(apply(&mut s, targeted("same-title-a", "test-inst")).unwrap());
    assert_eq!(s.stash, ["same-title-b"]);
    assert_eq!(
        s.compute_frame_plan().focused_window.as_deref(),
        Some("same-title-a")
    );
    assert!(
        apply(
            &mut s,
            Command::Floats {
                mode: FloatsOp::Restore
            }
        )
        .unwrap()
    );
    assert!(s.stash.is_empty());
    assert_eq!(
        s.compute_frame_plan().focused_window.as_deref(),
        Some("same-title-b")
    );
    common::check_invariants(&s).unwrap();
}

#[test]
fn rejected_restore_leaves_stash_placement_and_focus_intact() {
    type Case<'a> = (fn(&mut DesktopState), &'a str, &'a str);
    let cases: &[Case<'_>] = &[
        (|_| {}, "missing", "test-inst"),
        (|_| {}, "tile", "test-inst"),
        (|_| {}, "dialog", "old-instance"),
        (|s| s.remove_window("dialog"), "dialog", "test-inst"),
        (|s| s.locked = true, "dialog", "test-inst"),
        (|s| s.exclusive_layer_focus = true, "dialog", "test-inst"),
        (|s| s.grab_active = true, "dialog", "test-inst"),
        (|s| s.focused_output = None, "dialog", "test-inst"),
    ];
    for (alter_state, target, instance) in cases {
        let mut s = stashed();
        alter_state(&mut s);
        let stash = s.stash.clone();
        let frame = s.compute_frame_plan();
        assert!(apply(&mut s, targeted(target, instance)).is_err());
        assert_eq!(s.stash, stash);
        assert_eq!(s.compute_frame_plan(), frame);
    }
}
