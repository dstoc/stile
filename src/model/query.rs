use serde_json::{Value, json};

use crate::command::QueryKind;
use crate::model::{DesktopState, Placement, WindowRecord};

#[derive(Debug, Clone, Default)]
pub struct RuntimeCapabilities {
    pub river_wm_version: u32,
    pub xkb_bindings_version: u32,
    pub layer_shell_version: u32,
    pub xwayland_enabled: bool,
    pub shortcuts_inhibit_available: bool,
}

pub fn query_state_json(
    state: &DesktopState,
    what: QueryKind,
    caps: &RuntimeCapabilities,
) -> Value {
    let plan = state.compute_frame_plan();
    let allocs: std::collections::BTreeMap<_, _> =
        plan.windows.iter().map(|p| (p.window.clone(), p)).collect();

    match what {
        QueryKind::State => json!({
            "instance": state.instance_id,
            "revision": state.revision,
            "locked": state.locked,
            "passthrough": state.passthrough,
            "exclusive_layer_focus": state.exclusive_layer_focus,
            "active_modifiers": state.active_modifiers,
            "mod_mask": state.config.mod_mask,
            "focused_output": state.focused_output.and_then(|id| state.outputs.get(&id)).map(|o| &o.name),
            "focused_workspace": state.focused_workspace_num(),
            "focused_window": state.focused_window,
            "window_count": state.windows.len(),
            "stash_count": state.stash.len(),
        }),
        QueryKind::Windows => Value::Array(
            state
                .windows
                .values()
                .map(|w| window_json(w, allocs.get(&w.id).copied(), state))
                .collect(),
        ),
        QueryKind::Workspaces => Value::Array(
            state
                .workspaces
                .values()
                .map(|ws| {
                    let output_name = ws
                        .assigned_output
                        .and_then(|oid| state.outputs.get(&oid))
                        .map(|o| o.name.clone());
                    let visible = ws
                        .assigned_output
                        .and_then(|oid| state.outputs.get(&oid))
                        .is_some_and(|o| o.visible_workspace == ws.number);
                    json!({
                        "number": ws.number,
                        "output": output_name,
                        "visible": visible,
                        "tiled_count": ws.layout.tiles.len(),
                        "float_count": ws.floats.len(),
                        "focus_history": ws.focus_history,
                    })
                })
                .collect(),
        ),
        QueryKind::Outputs => Value::Array(
            state
                .outputs
                .values()
                .map(|o| {
                    json!({
                        "name": o.name,
                        "enabled": true,
                        "visible_workspace": o.visible_workspace,
                        "focused": state.focused_output == Some(o.id),
                        "full_rect": o.full_rect,
                        "usable_rect": o.usable_rect,
                    })
                })
                .collect(),
        ),
        QueryKind::Layout => {
            let layouts: Vec<Value> = state
                .workspaces
                .values()
                .map(|ws| {
                    json!({
                        "workspace": ws.number,
                        "output": ws.assigned_output.and_then(|oid| state.outputs.get(&oid)).map(|o| &o.name),
                        "tiles": ws.layout.tiles, "axis": ws.layout.axis, "fraction": ws.layout.fraction,
                        "floats": ws.floats,
                    })
                })
                .collect();
            json!({
                "focused_window": state.focused_window,
                "workspaces": layouts,
            })
        }
        QueryKind::Focused => {
            let fwin = state
                .focused_window
                .as_ref()
                .and_then(|id| state.windows.get(id));
            json!({
                "output": state.focused_output.and_then(|id| state.outputs.get(&id)).map(|o| &o.name),
                "workspace": state.focused_workspace_num(),
                "window": fwin.map(|w| window_json(w, allocs.get(&w.id).copied(), state)),
            })
        }
        QueryKind::Floats => {
            let visible_floats: Vec<Value> = state
                .outputs
                .values()
                .flat_map(|out| {
                    state.workspaces[&out.visible_workspace]
                        .floats
                        .iter()
                        .map(move |wid| json!({"window": wid, "workspace": out.visible_workspace, "output": out.name}))
                })
                .collect();
            json!({
                "visible": visible_floats,
                "stashed": state.stash,
            })
        }
        QueryKind::Config => json!({
            "version": state.config.raw.version,
            "mod": state.config.raw.mod_key,
            "keyboard": state.config.raw.keyboard,
            "mouse": state.config.raw.mouse,
            "cursor": state.config.raw.cursor,
            "window_rules": state.config.raw.window_rules,
        }),
        QueryKind::Capabilities => json!({
            "layout_kind": "master_stack",
            "river_window_manager_v1": caps.river_wm_version,
            "river_xkb_bindings_v1": caps.xkb_bindings_version,
            "river_layer_shell_v1": caps.layer_shell_version,
            "xwayland": caps.xwayland_enabled,
            "shortcuts_inhibit": caps.shortcuts_inhibit_available,
        }),
    }
}

fn window_json(
    w: &WindowRecord,
    pres: Option<&crate::model::DesiredWindowPresentation>,
    state: &DesktopState,
) -> Value {
    let placement_kind = match w.placement {
        Placement::Tiled { .. } => "tiled",
        Placement::Floating { .. } => "floating",
        Placement::Stashed => "stashed",
    };
    json!({
        "id": w.id,
        "app_id": w.app_id,
        "title": w.title,
        "parent": w.parent,
        "workspace": w.workspace(),
        "placement": placement_kind,
        "focused": state.focused_window.as_ref() == Some(&w.id),
        "visible": pres.is_some_and(|p| p.visible),
        "requested_rect": pres.map(|p| p.rect),
        "observed_dimensions": w.observed_dimensions.map(|(width, height)| json!({ "width": width, "height": height })),
        "float_rect": w.float_rect,
        "fullscreen": w.desired_fullscreen,
        "native_fullscreen": pres.is_some_and(|p| p.native_fullscreen_output.is_some()),
    })
}
