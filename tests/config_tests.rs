use stile::command::TreeKind;
use stile::command::{
    Axis, Command, IPC_PROTOCOL_VERSION, RequestEnvelope, TreeNodeSpec, WorkspaceTarget,
};
use stile::config::{
    BTN_LEFT, BTN_RIGHT, MOD_MOD4, MOD_SHIFT, parse_and_validate, parse_key_chord,
};

#[test]
fn validates_proposal_excerpt_without_custom_hyper() {
    let toml = r#"
version = 1
mod = "Super"

[keyboard]
warp = true
xkb_options = "ctrl:nocaps"

[mouse]
focus_follows_mouse = true
move = "Mod+LeftButton"
resize = "Mod+RightButton"

[cursor]
theme = "Adwaita"
size = 24

[touchpad]
tap = true
natural_scroll = true
tap_button_map = "lrm"
click_method = "clickfinger"
clickfinger_button_map = "lrm"

[session]
exec = [
    ["systemctl", "--user", "start", "richclipd.service"],
]
exec_always = [
    ["sh", "-c", "exec \"$HOME/.config/stile/display.sh\""],
]

[bindings.press]
"Mod+h" = { command = { op = "focus", direction = "left" }, repeat = true }
"Mod+Shift+h" = { command = { op = "move", direction = "left" }, repeat = true }
"Mod+s" = { command = { op = "split", axis = "toggle" } }
"Mod+Shift+Space" = { command = { op = "floating", mode = "toggle" } }
"Mod+Space" = { command = { op = "focus_layer", layer = "other" } }
"Mod+minus" = { command = { op = "floats", mode = "toggle" } }
"Mod+plus" = { command = { op = "outputs_swap_workspaces" } }
"Mod+bracketright" = { command = { op = "workspace", target = "next-on-output" } }
"Mod+bracketleft" = { command = { op = "workspace", target = "prev-on-output" } }
"Mod+Shift+bracketright" = { command = { op = "move_to_workspace", target = "next-on-output" } }
"Mod+Shift+bracketleft" = { command = { op = "move_to_workspace", target = "prev-on-output" } }
"Mod+Ctrl+Shift+Up" = { command = { op = "workspace_move_to_output", direction = "up" } }
"Mod+Shift+Escape" = { command = { op = "bindings_passthrough", mode = "toggle" }, warp = false }
"Mod+Return" = { command = { op = "spawn", argv = ["kitty"] }, warp = false }
"Mod+equal" = { command = { op = "spawn", argv = ["ut", "start"] }, warp = false }
"Mod+3" = { command = { op = "workspace", target = 3 } }

[bindings.release]
"Mod+l" = { command = { op = "spawn", argv = ["killall", "-USR1", "swayidle"] }, warp = false }
"Mod+equal" = { command = { op = "spawn", argv = ["ut", "stop"] }, warp = false, cleanup = true }

[[window_rules]]
app_id = "google-chrome"
floating = true
"#;

    let cfg = parse_and_validate(toml).expect("valid config should pass");
    assert_eq!(cfg.mod_mask, MOD_MOD4);
    assert!(!cfg.raw.cursor.warp_on_new_window);
    assert_eq!(cfg.move_binding.button, BTN_LEFT);
    assert_eq!(cfg.resize_binding.button, BTN_RIGHT);
    assert!(cfg.compiled_keymap.is_some());

    let space_chord = parse_key_chord("Mod+Shift+Space", cfg.mod_mask).unwrap();
    assert_eq!(space_chord.modifiers, MOD_MOD4 | MOD_SHIFT);
    assert!(cfg.bindings[&space_chord].press.as_ref().unwrap().warp);

    let ws3_chord = parse_key_chord("Mod+3", cfg.mod_mask).unwrap();
    let ws3 = cfg.bindings[&ws3_chord].press.as_ref().unwrap();
    assert_eq!(
        ws3.command,
        Command::Workspace {
            target: WorkspaceTarget::Number(3)
        }
    );
    assert_eq!(cfg.bindings.values().filter(|b| b.passthrough).count(), 1);
}

#[test]
fn resolves_paired_aliases_and_explicit_or_inferred_passthrough() {
    let actions = r#"
[bindings.press]
"Mod+a" = { command = { op = "bindings_passthrough", mode = "on" } }
"Mod+b" = { command = { op = "bindings_passthrough", mode = "off" } }
[bindings.release]
"Super+a" = { command = { op = "spawn", argv = ["true"] }, cleanup = true }
"#;
    for (setting, expected) in [
        ("", vec!["Mod+a", "Mod+b"]),
        (r#"passthrough_chord = "Mod+F12""#, vec!["Mod+F12"]),
    ] {
        let cfg =
            parse_and_validate(&format!("version = 1\n[bindings]\n{setting}\n{actions}")).unwrap();
        let chord = |key| parse_key_chord(key, cfg.mod_mask).unwrap();
        let a = &cfg.bindings[&chord("Mod+a")];
        assert!(a.press.is_some() && a.release.as_ref().unwrap().cleanup);
        let active: Vec<_> = cfg
            .bindings
            .iter()
            .filter(|(_, b)| b.passthrough)
            .map(|(c, _)| c.clone())
            .collect();
        assert_eq!(active, expected.into_iter().map(chord).collect::<Vec<_>>());
    }
}

#[test]
fn rejects_unknown_fields_and_invalid_version() {
    assert!(parse_and_validate("version = 2\n").is_err());
    assert!(parse_and_validate("version = 1\nunknown_field = true\n").is_err());
    assert!(
        parse_and_validate(
            "version = 1\n[bindings.press]\n\"Mod+x\" = { command = { op = \"split\", bogus = 1 } }\n"
        )
        .is_err()
    );
}

#[test]
fn rejects_duplicate_normalized_chords_and_bad_keysyms() {
    let dup = r#"
version = 1
[bindings.press]
"Mod+Shift+h" = { command = { op = "split", axis = "toggle" } }
"Shift+Super+h" = { command = { op = "focus", direction = "left" } }
"#;
    assert!(parse_and_validate(dup).is_err());

    let bad_sym = r#"
version = 1
[bindings.press]
"Mod+DefinitelyNotAKeysym" = { command = { op = "split", axis = "toggle" } }
"#;
    assert!(parse_and_validate(bad_sym).is_err());
}

#[test]
fn rejects_unpaired_cleanup_and_bad_xkb_options() {
    let unpaired = r#"
version = 1
[bindings.release]
"Mod+equal" = { command = { op = "spawn", argv = ["ut", "stop"] }, cleanup = true }
"#;
    assert!(parse_and_validate(unpaired).is_err());

    let bad_xkb = r#"
version = 1
[keyboard]
xkb_layout = "not_a_real_layout_xyz"
"#;
    assert!(parse_and_validate(bad_xkb).is_err());
}

#[test]
fn ipc_request_envelope_rejects_unknown_fields() {
    let good = r#"{"version":1,"id":7,"command":{"op":"focus","direction":"left"},"warp":true}"#;
    let req: RequestEnvelope = serde_json::from_str(good).unwrap();
    assert_eq!(req.version, IPC_PROTOCOL_VERSION);

    let bad = r#"{"version":1,"id":7,"command":{"op":"focus","direction":"left"},"extra":1}"#;
    assert!(serde_json::from_str::<RequestEnvelope>(bad).is_err());
}

#[test]
fn parses_cursor_warp_on_new_window_option() {
    let cfg = parse_and_validate("version = 1\n[cursor]\nwarp_on_new_window = true\n").unwrap();
    assert!(cfg.raw.cursor.warp_on_new_window);
}

#[test]
fn tree_set_deserializes_weights_and_rejects_unknown_or_mixed_fields() {
    let good = r#"{"version":1,"id":8,"command":{"op":"tree_set","workspace":2,"root":{"axis":"horizontal","children":[{"window":"w1","weight":2},{"axis":"vertical","weight":0.5,"children":[{"window":"w2"},{"window":"w3"}]}]}}}"#;
    let req: RequestEnvelope = serde_json::from_str(good).unwrap();
    assert_eq!(
        req.command,
        Command::TreeSet {
            workspace: Some(2),
            root: TreeNodeSpec::Weighted {
                weight: None,
                kind: TreeKind::Split {
                    axis: Axis::Horizontal,
                    children: vec![
                        TreeNodeSpec::Weighted {
                            weight: Some(2.0),
                            kind: TreeKind::Leaf {
                                window: "w1".into()
                            }
                        },
                        TreeNodeSpec::Weighted {
                            weight: Some(0.5),
                            kind: TreeKind::Split {
                                axis: Axis::Vertical,
                                children: vec![
                                    TreeNodeSpec::Weighted {
                                        weight: None,
                                        kind: TreeKind::Leaf {
                                            window: "w2".into()
                                        }
                                    },
                                    TreeNodeSpec::Weighted {
                                        weight: None,
                                        kind: TreeKind::Leaf {
                                            window: "w3".into()
                                        }
                                    },
                                ]
                            }
                        },
                    ]
                }
            },
        }
    );

    let unknown_field =
        r#"{"version":1,"id":9,"command":{"op":"tree_set","root":{"window":"w1","bogus":1}}}"#;
    assert!(serde_json::from_str::<RequestEnvelope>(unknown_field).is_err());

    let mixed_leaf_and_split = r#"{"version":1,"id":10,"command":{"op":"tree_set","root":{"window":"w1","axis":"horizontal","children":[]}}}"#;
    assert!(serde_json::from_str::<RequestEnvelope>(mixed_leaf_and_split).is_err());

    let r1: RequestEnvelope =
        serde_json::from_str(r#"{"version":1,"id":11,"command":{"op":"restart"}}"#).unwrap();
    assert_eq!(r1.command, Command::Restart { binary: None });
    let r2: RequestEnvelope = serde_json::from_str(
        r#"{"version":1,"id":12,"command":{"op":"restart","binary":"/usr/bin/stile"}}"#,
    )
    .unwrap();
    assert_eq!(
        r2.command,
        Command::Restart {
            binary: Some("/usr/bin/stile".into()),
        }
    );
}

#[test]
fn malformed_tree_shapes_return_the_uniform_protocol_error() {
    for raw in [
        "null",
        r#"{"window":"b","axis":"vertical","children":[]}"#,
        r#"{"axis":"horizontal","children":[{"window":"a","extra":1}]}"#,
        r#"{"window":"a","weight":1,"weight":2}"#,
    ] {
        let error = serde_json::from_str::<TreeNodeSpec>(raw).unwrap_err();
        assert_eq!(
            error.to_string(),
            "data did not match any variant of untagged enum TreeNodeSpec"
        );
    }
}

#[test]
fn wait_for_modifiers_is_opt_in_for_non_cleanup_release_chords() {
    let parse = |phase, chord, options| {
        parse_and_validate(&format!(
            "version = 1\n[bindings.{phase}]\n'{chord}' = {{ command = {{ op = 'spawn', argv = ['true'] }}{options} }}"
        ))
    };
    for (options, wait) in [("", false), (", wait_for_modifiers = true", true)] {
        let cfg = parse("release", "Mod+l", options).unwrap();
        let chord = parse_key_chord("Mod+l", cfg.mod_mask).unwrap();
        assert_eq!(
            cfg.bindings[&chord]
                .release
                .as_ref()
                .unwrap()
                .wait_for_modifiers,
            wait
        );
    }
    for (phase, chord, options, reason) in [
        (
            "press",
            "Mod+l",
            ", wait_for_modifiers = true",
            "only valid on release",
        ),
        (
            "release",
            "l",
            ", wait_for_modifiers = true",
            "requires a chord with modifiers",
        ),
        (
            "release",
            "Mod+l",
            ", wait_for_modifiers = true, cleanup = true",
            "cannot delay a cleanup",
        ),
        (
            "release",
            "Mod+Shift+Escape",
            ", wait_for_modifiers = true",
            "passthrough recovery",
        ),
    ] {
        assert!(parse(phase, chord, options).unwrap_err().contains(reason));
    }
}
