use std::collections::{BTreeMap, BTreeSet};

use stile::model::tree::{Layout, Node, NodeId, NodeKind, WindowId};
use stile::model::{DesktopState, Placement};

pub fn check_invariants(state: &DesktopState) -> Result<(), String> {
    let mut owned_location_count: BTreeMap<WindowId, usize> = BTreeMap::new();
    let mut visible_ws_per_output: BTreeMap<u32, usize> = BTreeMap::new();

    for out in state.outputs.values() {
        if !state.workspaces.contains_key(&out.visible_workspace) {
            return Err(format!(
                "output '{}' references missing visible workspace {}",
                out.name, out.visible_workspace
            ));
        }
        *visible_ws_per_output
            .entry(out.visible_workspace)
            .or_default() += 1;
    }
    for (ws_num, count) in visible_ws_per_output {
        if count > 1 {
            return Err(format!("workspace {ws_num} visible on {count} outputs"));
        }
    }

    if let Some(fout) = state.focused_output
        && !state.outputs.contains_key(&fout)
    {
        return Err(format!("focused_output {fout} does not exist"));
    }
    if state.focused_output.is_none() && !state.outputs.is_empty() {
        return Err("outputs exist but focused_output is None".into());
    }

    let mut nodes = BTreeSet::new();
    for (&ws_num, ws) in &state.workspaces {
        if ws.number != ws_num {
            return Err(format!("workspace key/number mismatch at {ws_num}"));
        }
        if let Some(oid) = ws.assigned_output {
            if !state.outputs.contains_key(&oid) {
                return Err(format!(
                    "workspace {ws_num} assigned to missing output {oid}"
                ));
            }
        } else if !state.outputs.is_empty() {
            return Err(format!(
                "workspace {ws_num} is unassigned while outputs exist"
            ));
        }

        let tree_wins = check_tree_invariants(&state.layout, ws.tree, &mut nodes)?;
        for wid in tree_wins {
            let rec = state
                .windows
                .get(&wid)
                .ok_or_else(|| format!("tree window '{wid}' missing from windows map"))?;
            match rec.placement {
                Placement::Tiled(workspace, nid) if workspace == ws_num => {
                    if state.layout.node(nid).and_then(Node::window) != Some(&wid) {
                        return Err(format!("tiled window '{wid}' node missing in tree"));
                    }
                }
                _ => return Err(format!("placement mismatch for tree window '{wid}'")),
            }
            *owned_location_count.entry(wid).or_default() += 1;
        }

        let mut ws_floats = BTreeSet::new();
        for wid in &ws.floats {
            if !ws_floats.insert(wid.clone()) {
                return Err(format!("duplicate float '{wid}' in workspace {ws_num}"));
            }
            let rec = state
                .windows
                .get(wid)
                .ok_or_else(|| format!("float '{wid}' missing from windows map"))?;
            if rec.placement != (Placement::Floating(ws_num)) {
                return Err(format!("placement mismatch for float '{wid}'"));
            }
            *owned_location_count.entry(wid.clone()).or_default() += 1;
        }

        for wid in &ws.focus_history {
            let rec = state
                .windows
                .get(wid)
                .ok_or_else(|| format!("stale focus_history window '{wid}'"))?;
            if rec.workspace() != Some(ws_num) {
                return Err(format!("focus_history '{wid}' not on workspace {ws_num}"));
            }
        }
    }

    if nodes.len() != state.layout.0.iter().filter(|n| !n.is_removed()).count() {
        return Err("orphan nodes in shared layout".into());
    }
    let mut stashed_seen = BTreeSet::new();
    for wid in &state.stash {
        if !stashed_seen.insert(wid.clone()) {
            return Err(format!("duplicate window '{wid}' in stash"));
        }
        let rec = state
            .windows
            .get(wid)
            .ok_or_else(|| format!("stashed '{wid}' missing from windows map"))?;
        if rec.placement != Placement::Stashed {
            return Err(format!("placement mismatch for stashed '{wid}'"));
        }
        *owned_location_count.entry(wid.clone()).or_default() += 1;
    }

    for wid in state.windows.keys() {
        let count = owned_location_count.get(wid).copied().unwrap_or(0);
        if count != 1 {
            return Err(format!(
                "window '{wid}' has {count} ownership locations (expected 1)"
            ));
        }
    }

    if let Some(fwin) = &state.focused_window {
        let rec = state
            .windows
            .get(fwin)
            .ok_or_else(|| format!("focused_window '{fwin}' does not exist"))?;
        let Some(ws_num) = rec.workspace() else {
            return Err(format!("focused_window '{fwin}' is stashed"));
        };
        let vis = state.visible_workspaces();
        if !vis.contains(&ws_num) {
            return Err(format!(
                "focused_window '{fwin}' is on non-visible workspace {ws_num}"
            ));
        }
    }

    Ok(())
}

fn check_tree_invariants(
    layout: &Layout,
    root: Option<NodeId>,
    seen: &mut BTreeSet<NodeId>,
) -> Result<BTreeSet<WindowId>, String> {
    let mut windows = BTreeSet::new();
    if root.is_some_and(|id| layout.0[id].parent().is_some()) {
        return Err("workspace root has a parent".into());
    }
    for id in root.into_iter().flat_map(|r| r.descendants(&layout.0)) {
        let node = layout.node(id).ok_or("removed handle")?;
        if !seen.insert(id) {
            return Err("node reachable twice".into());
        }
        if !node.weight.is_finite() || node.weight <= 0.0 {
            return Err("invalid node weight".into());
        }
        let children = id.children(&layout.0).count();
        match &node.kind {
            NodeKind::Leaf(w) if children != 0 || !windows.insert(w.clone()) => {
                return Err("invalid or duplicate leaf".into());
            }
            NodeKind::Split(_) if children < 2 => return Err("split requires two children".into()),
            _ => {}
        }
    }
    Ok(windows)
}
