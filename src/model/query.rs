use serde_json::{Value, json};

use crate::command::QueryKind;
use crate::model::{DesiredWindowPresentation, DesktopState, OutputState, Placement};

#[derive(Debug, Clone, serde::Serialize)]
pub struct RuntimeCapabilities {
    #[serde(flatten)]
    pub versions: std::collections::BTreeMap<&'static str, u32>,
    #[serde(rename = "xwayland")]
    pub xwayland_enabled: bool,
    pub shortcuts_inhibit: bool,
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
        QueryKind::Tree | QueryKind::Workspaces => {
            let mut entries = Vec::new();
            for ws in state.workspaces.values() {
                let output = ws.assigned_output.and_then(|id| state.outputs.get(&id));
                let name = output.map(|o| &o.name);
                entries.push(if what == QueryKind::Tree {
                    json!({
                        "workspace": ws.number,
                        "output": name,
                        "root": state.layout.to_spec(ws.tree),
                        "floats": ws.floats,
                    })
                } else {
                    json!({
                        "number": ws.number,
                        "output": name,
                        "visible": output.is_some_and(|o| o.visible_workspace == ws.number),
                        "tiled_count": state.layout.leaves(ws.tree).count(),
                        "float_count": ws.floats.len(),
                        "focus_history": ws.focus_history,
                    })
                });
            }
            if what == QueryKind::Tree {
                json!({ "focused_window": state.focused_window, "workspaces": entries })
            } else {
                entries.into()
            }
        }
        QueryKind::Outputs => {
            let logical = |mut head: Value, out: Option<&OutputState>| {
                head["visible_workspace"] = json!(out.map(|o| o.visible_workspace));
                head["focused"] = json!(out.is_some_and(|o| Some(o.id) == state.focused_output));
                head["usable_rect"] = json!(out.map(|o| o.usable_rect));
                head
            };
            let physical = physical_outputs();
            if physical.is_empty() {
                state
                    .outputs
                    .values()
                    .map(|out| {
                        logical(
                            json!({"name": out.name, "enabled": true, "full_rect": out.full_rect}),
                            Some(out),
                        )
                    })
                    .collect()
            } else {
                physical
                    .into_iter()
                    .map(|head| {
                        let out = state.outputs.values().find(|o| head["name"] == o.name);
                        logical(head, out)
                    })
                    .collect()
            }
        }
        QueryKind::Floats => {
            let mut visible = Vec::new();
            for (out, ws) in state.visible_layouts() {
                for wid in &ws.floats {
                    visible
                        .push(json!({"window": wid, "workspace": ws.number, "output": out.name}));
                }
            }
            json!({ "visible": visible, "stashed": state.stash })
        }
        QueryKind::Config => view!(state.config.raw; version, keyboard, mouse, cursor, touchpad,
            window_rules, outputs; "mod": state.config.raw.mod_key),
        QueryKind::Capabilities => json!(caps),
    }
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
