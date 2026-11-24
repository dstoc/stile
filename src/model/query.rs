use serde_json::{Value, json};

use crate::command::{Axis, OutputTransform, QueryKind};
use crate::model::tree::{NodeId, NodeKind, SplitTree};
use crate::model::{DesktopState, Placement, WindowRecord};

#[derive(Debug, Clone, Default)]
pub struct RuntimeCapabilities {
    pub river_wm_version: u32,
    pub xkb_bindings_version: u32,
    pub layer_shell_version: u32,
    pub input_manager_version: u32,
    pub xkb_config_version: u32,
    pub libinput_config_version: u32,
    pub output_manager_version: u32,
    pub output_power_version: u32,
    pub xwayland_enabled: bool,
    pub logind_lid_available: bool,
    pub logind_lid_detail: String,
    pub shortcuts_inhibit_available: bool,
    pub session_mode: String,
}

#[derive(Debug, Clone, Default)]
pub struct EffectiveOutputInfo {
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub power_on: bool,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: Option<OutputTransform>,
    pub adaptive_sync: bool,
    pub modes: Vec<(i32, i32, i32)>,
}

pub fn query_state_json(
    state: &DesktopState,
    what: QueryKind,
    caps: &RuntimeCapabilities,
    eff_outputs: &[EffectiveOutputInfo],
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
            "selected_node": state.selected_node.map(|n| n.0),
            "next_split_axis": state.next_split_axis,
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
                        "tiled_count": ws.tree.leaves().len(),
                        "float_count": ws.floats.len(),
                        "focus_history": ws.focus_history,
                    })
                })
                .collect(),
        ),
        QueryKind::Outputs => {
            if !eff_outputs.is_empty() {
                Value::Array(
                    eff_outputs
                        .iter()
                        .map(|eo| {
                            let logical = state.outputs.values().find(|o| o.name == eo.name);
                            json!({
                                "name": eo.name,
                                "description": eo.description,
                                "enabled": eo.enabled,
                                "power_on": eo.power_on,
                                "visible_workspace": logical.map(|o| o.visible_workspace),
                                "focused": logical.is_some_and(|o| state.focused_output == Some(o.id)),
                                "position": [eo.x, eo.y],
                                "mode": { "width": eo.width, "height": eo.height, "refresh_mhz": eo.refresh_mhz },
                                "scale": eo.scale,
                                "transform": eo.transform,
                                "adaptive_sync": eo.adaptive_sync,
                                "usable_rect": logical.map(|o| o.usable_rect),
                                "modes": eo.modes.iter().map(|&(w, h, r)| json!({
                                    "width": w, "height": h, "refresh_mhz": r
                                })).collect::<Vec<_>>(),
                            })
                        })
                        .collect(),
                )
            } else {
                Value::Array(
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
                )
            }
        }
        QueryKind::Tree => {
            let ws_trees: Vec<Value> = state
                .workspaces
                .values()
                .map(|ws| {
                    json!({
                        "workspace": ws.number,
                        "output": ws.assigned_output.and_then(|oid| state.outputs.get(&oid)).map(|o| &o.name),
                        "root": ws.tree.root.map(|r| tree_node_json(&ws.tree, r)),
                        "floats": ws.floats,
                    })
                })
                .collect();
            json!({
                "selected_node": state.selected_node.map(|n| n.0),
                "focused_window": state.focused_window,
                "workspaces": ws_trees,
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
                "selected_node": state.selected_node.map(|n| n.0),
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
            "touchpad": state.config.raw.touchpad,
            "window_rules": state.config.raw.window_rules,
            "outputs": state.config.raw.outputs,
        }),
        QueryKind::Capabilities => json!({
            "river_window_manager_v1": caps.river_wm_version,
            "river_xkb_bindings_v1": caps.xkb_bindings_version,
            "river_layer_shell_v1": caps.layer_shell_version,
            "river_input_manager_v1": caps.input_manager_version,
            "river_xkb_config_v1": caps.xkb_config_version,
            "river_libinput_config_v1": caps.libinput_config_version,
            "zwlr_output_manager_v1": caps.output_manager_version,
            "zwlr_output_power_manager_v1": caps.output_power_version,
            "xwayland": caps.xwayland_enabled,
            "logind_lid": caps.logind_lid_available,
            "logind_lid_detail": caps.logind_lid_detail,
            "shortcuts_inhibit": caps.shortcuts_inhibit_available,
            "session_mode": caps.session_mode,
        }),
    }
}

fn window_json(
    w: &WindowRecord,
    pres: Option<&crate::model::DesiredWindowPresentation>,
    state: &DesktopState,
) -> Value {
    let (placement_kind, node_id) = match w.placement {
        Placement::Tiled { node, .. } => ("tiled", Some(node.0)),
        Placement::Floating { .. } => ("floating", None),
        Placement::Stashed => ("stashed", None),
    };
    json!({
        "id": w.id,
        "app_id": w.app_id,
        "title": w.title,
        "parent": w.parent,
        "workspace": w.workspace(),
        "placement": placement_kind,
        "node": node_id,
        "focused": state.focused_window.as_ref() == Some(&w.id),
        "selected": node_id.is_some_and(|nid| state.selected_node == Some(NodeId(nid))),
        "visible": pres.is_some_and(|p| p.visible),
        "requested_rect": pres.map(|p| p.rect),
        "observed_dimensions": w.observed_dimensions.map(|(width, height)| json!({ "width": width, "height": height })),
        "float_rect": w.float_rect,
        "fullscreen": w.desired_fullscreen,
        "native_fullscreen": pres.is_some_and(|p| p.native_fullscreen_output.is_some()),
    })
}

fn tree_node_json(tree: &SplitTree, id: NodeId) -> Value {
    let Some(node) = tree.nodes.get(&id) else {
        return Value::Null;
    };
    match &node.kind {
        NodeKind::Leaf { window } => json!({
            "id": id.0,
            "type": "leaf",
            "window": window,
        }),
        NodeKind::Split { axis, children } => json!({
            "id": id.0,
            "type": "split",
            "axis": match axis { Axis::Horizontal => "horizontal", Axis::Vertical => "vertical" },
            "children": children.iter().map(|ch| json!({
                "weight": ch.weight,
                "node": tree_node_json(tree, ch.node),
            })).collect::<Vec<_>>(),
        }),
    }
}
