use super::setup_two_outputs;
use serde_json::{Value, json};
use stile::cli::SessionMode;
use stile::command::{Command, FloatsOp, QueryKind, Rect};
use stile::model::DesktopState;
use stile::model::query::{RuntimeCapabilities, query_state_json};

fn query(state: &DesktopState, kind: QueryKind, heads: Vec<Value>) -> Value {
    let caps = RuntimeCapabilities {
        versions: [("river_window_manager_v1", 6)].into(),
        xwayland_enabled: false,
        shortcuts_inhibit: false,
        targeted_float_restore: true,
        session_mode: SessionMode::Nested,
    };
    query_state_json(state, kind, &caps, || heads)
}

#[test]
fn output_queries_join_by_name_and_fall_back_to_logical_outputs() {
    let state = setup_two_outputs();
    let logical = query(&state, QueryKind::Outputs, vec![]);
    assert_eq!(
        logical[0],
        json!({
            "name":"DP-1", "full_rect": Rect::new(0,0,1920,1080),
            "usable_rect": Rect::new(0,0,1920,1080), "enabled":true,
            "focused":true, "visible_workspace":1,
        })
    );
    let rows = query(
        &state,
        QueryKind::Outputs,
        vec![
            json!({"name":"DP-2", "scale":1.5}),
            json!({"name":"unmanaged", "enabled":false}),
        ],
    );
    assert_eq!(
        rows,
        json!([
            {"name":"DP-2","scale":1.5,"focused":false,"visible_workspace":2,"usable_rect":Rect::new(1920,0,1280,1024)},
            {"name":"unmanaged","enabled":false,"focused":false,"visible_workspace":null,"usable_rect":null}
        ])
    );
}

#[test]
fn queries_follow_transients_through_stash_restore_and_workspace_move() {
    let mut s = setup_two_outputs();
    let q = |s: &DesktopState, kind| query(s, kind, vec![]);
    assert_eq!(
        q(&s, QueryKind::Focused),
        json!({"workspace":1,"output":"DP-1","window":null})
    );
    s.add_window("parent".into(), None, None, None);
    s.add_window("dialog".into(), None, None, Some("parent".into()));
    let floats = q(&s, QueryKind::Floats);
    assert_eq!(
        floats,
        json!({"visible":[{"window":"dialog","output":"DP-1","workspace":1}],"stashed":[]})
    );
    let ws = &q(&s, QueryKind::Workspaces)[0];
    assert_eq!(ws["tiled_count"], 1);
    assert_eq!(ws["float_count"], 1);
    assert!(
        s.apply_command(
            &Command::Floats {
                mode: FloatsOp::Stash
            },
            None,
            false
        )
        .unwrap()
    );
    assert_eq!(
        q(&s, QueryKind::Floats),
        json!({"visible":[],"stashed":["dialog"]})
    );
    let windows = q(&s, QueryKind::Windows);
    assert_eq!(windows[0]["id"], "dialog");
    assert_eq!(windows[0]["placement"], "stashed");
    assert_eq!(windows[0]["workspace"], Value::Null);
    assert_eq!(windows[0]["visible"], false);
    assert_eq!(windows[1]["placement"], "tiled");
    assert!(
        s.apply_command(
            &Command::Floats {
                mode: FloatsOp::Restore
            },
            None,
            false
        )
        .unwrap()
    );
    assert!(
        s.apply_command(
            &Command::WorkspaceMoveToOutput {
                output: Some("DP-2".into()),
                direction: None
            },
            None,
            false
        )
        .unwrap()
    );
    let focused = q(&s, QueryKind::Focused);
    assert_eq!(focused["output"], "DP-2");
    assert_eq!(focused["window"]["id"], "dialog");
    let tree = q(&s, QueryKind::Tree);
    let ws = tree["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["workspace"] == 1)
        .unwrap();
    assert_eq!(ws["root"]["window"], "parent");
    assert_eq!(ws["floats"], json!(["dialog"]));
    assert_eq!(ws["output"], "DP-2");
}
