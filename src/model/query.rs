use serde_json::{Value, json};

use crate::command::QueryKind;
use crate::model::{DesiredWindowPresentation, DesktopState, Placement};

#[derive(Debug, Clone, serde::Serialize)]
pub struct RuntimeCapabilities {
    #[serde(flatten)]
    pub versions: std::collections::BTreeMap<&'static str, u32>,
    #[serde(rename = "xwayland")]
    pub xwayland_enabled: bool,
    pub shortcuts_inhibit: bool,
    pub targeted_float_restore: bool,
    pub session_mode: crate::cli::SessionMode,
}

// Project named public fields directly, then add computed fields or wire aliases.
macro_rules! view {
    ($record:expr; $($field:ident),*; $($extra:tt)*) => {{
        let record = &$record;
        json!({ $((stringify!($field)): record.$field,)* $($extra)* })
    }};
}

pub fn query_state_json(
    state: &DesktopState,
    what: QueryKind,
    caps: &RuntimeCapabilities,
    physical_outputs: impl FnOnce() -> Vec<Value>,
) -> Value {
    let output_name = |id| state.outputs.get(&id).map(|o| &o.name);
    let focused_output = state.focused_output.and_then(output_name);
    match what {
        QueryKind::State => view!(state; revision, locked, passthrough, exclusive_layer_focus,
            active_modifiers, focused_window, next_split_axis;
            "instance": state.instance_id,
            "mod_mask": state.config.mod_mask,
            "focused_output": focused_output,
            "focused_workspace": state.focused_workspace_num(),
            "window_count": state.windows.len(),
            "stash_count": state.stash.len()
        ),
        QueryKind::Windows | QueryKind::Focused => {
            let mut frames = state.compute_frame_plan().windows;
            if what == QueryKind::Focused {
                let focused = frames
                    .iter()
                    .find(|p| Some(&p.window) == state.focused_window.as_ref());
                json!({
                    "output": focused_output,
                    "workspace": state.focused_workspace_num(),
                    "window": focused.map(|p| window_json(state, p)),
                })
            } else {
                frames.sort_unstable_by(|a, b| a.window.cmp(&b.window));
                frames.iter().map(|p| window_json(state, p)).collect()
            }
        }
        QueryKind::Workspaces => workspace_rows(state, true),
        QueryKind::Tree => {
            let entries: Vec<_> = state
                .workspaces
                .iter()
                .map(|(&number, ws)| {
                    json!({
                        "workspace": number,
                        "output": ws.assigned_output.and_then(output_name),
                        "root": state.layout.to_spec(ws.tree),
                        "floats": ws.floats,
                    })
                })
                .collect();
            json!({ "focused_window": state.focused_window, "workspaces": entries })
        }
        QueryKind::Outputs => {
            let mut heads = physical_outputs();
            if heads.is_empty() {
                return state
                    .outputs
                    .values()
                    .map(|out| {
                        view!(out; name, full_rect, usable_rect, visible_workspace;
                        "enabled": true, "focused": Some(out.id) == state.focused_output)
                    })
                    .collect();
            }
            for head in &mut heads {
                let out = state.outputs.values().find(|o| head["name"] == o.name);
                head["visible_workspace"] = json!(out.map(|o| o.visible_workspace));
                head["focused"] = json!(out.is_some_and(|o| Some(o.id) == state.focused_output));
                head["usable_rect"] = json!(out.map(|o| o.usable_rect));
            }
            heads.into()
        }
        QueryKind::Floats => {
            let mut visible = Vec::new();
            for (out, ws) in state.visible_layouts() {
                for wid in &ws.floats {
                    visible
                        .push(json!({"window": wid, "workspace": out.visible_workspace, "output": out.name}));
                }
            }
            json!({ "visible": visible, "stashed": state.stash })
        }
        QueryKind::Config => view!(state.config.raw; version, keyboard, mouse, cursor, touchpad,
            window_rules, outputs; "mod": state.config.raw.mod_key),
        QueryKind::Capabilities => json!(caps),
    }
}

pub(crate) fn workspace_rows(state: &DesktopState, details: bool) -> Value {
    state
        .workspaces
        .iter()
        .map(|(&number, ws)| {
            let out = ws.assigned_output.and_then(|id| state.outputs.get(&id));
            let mut row = json!({
                "number": number, "output": out.map(|o| &o.name),
                "visible": out.is_some_and(|o| o.visible_workspace == number),
            });
            if details {
                row["tiled_count"] = state.layout.leaves(ws.tree).count().into();
                row["float_count"] = ws.floats.len().into();
                row["focus_history"] = json!(ws.focus_history);
            }
            row
        })
        .collect()
}

fn window_json(state: &DesktopState, p: &DesiredWindowPresentation) -> Value {
    let w = &state.windows[&p.window];
    let placement_kind = match w.placement {
        Placement::Tiled(..) => "tiled",
        Placement::Floating(..) => "floating",
        Placement::Stashed => "stashed",
    };
    view!(w; id, app_id, title, parent, float_rect;
        "workspace": w.workspace(),
        "placement": placement_kind,
        "focused": state.focused_window.as_ref() == Some(&w.id),
        "visible": p.visible,
        "requested_rect": p.rect,
        "observed_dimensions": w.observed_dimensions.map(|(width, height)| json!({ "width": width, "height": height })),
        "fullscreen": w.desired_fullscreen,
        "native_fullscreen": p.native_fullscreen_output.is_some()
    )
}
