use std::collections::{BTreeMap, BTreeSet};

use stile::model::tree::{NodeId, NodeKind, SplitTree, WindowId};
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

        let tree_wins = check_tree_invariants(&ws.tree)?;
        for wid in tree_wins {
            let rec = state
                .windows
                .get(&wid)
                .ok_or_else(|| format!("tree window '{wid}' missing from windows map"))?;
            match rec.placement {
                Placement::Tiled {
                    workspace,
                    node: nid,
                } if workspace == ws_num => {
                    if !ws.tree.nodes.contains_key(&nid) {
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
            if rec.placement != (Placement::Floating { workspace: ws_num }) {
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

    if let Some(snode) = state.selected_node {
        let fwin = state
            .focused_window
            .as_ref()
            .ok_or("selected_node is Some while focused_window is None")?;
        let rec = &state.windows[fwin];
        match rec.placement {
            Placement::Tiled { workspace, node } => {
                let ws = &state.workspaces[&workspace];
                if !ws.tree.is_ancestor(snode, node) {
                    return Err(
                        "selected_node is not an ancestor of (or equal to) focused_window".into(),
                    );
                }
            }
            _ => return Err("selected_node is Some while focused_window is not tiled".into()),
        }
    }

    Ok(())
}

fn check_tree_invariants(tree: &SplitTree) -> Result<BTreeSet<WindowId>, String> {
    let mut seen_windows = BTreeSet::new();
    let Some(root) = tree.root else {
        if !tree.nodes.is_empty() {
            return Err("empty root with non-empty nodes map".into());
        }
        return Ok(seen_windows);
    };
    let mut visited = BTreeSet::new();
    check_node(tree, root, None, &mut visited, &mut seen_windows)?;
    if visited.len() != tree.nodes.len() {
        return Err("unreachable orphan nodes in SplitTree".into());
    }
    Ok(seen_windows)
}

fn check_node(
    tree: &SplitTree,
    id: NodeId,
    expected_parent: Option<NodeId>,
    visited: &mut BTreeSet<NodeId>,
    seen_windows: &mut BTreeSet<WindowId>,
) -> Result<(), String> {
    if !visited.insert(id) {
        return Err(format!("cycle detected at node {}", id.0));
    }
    let node = tree
        .nodes
        .get(&id)
        .ok_or_else(|| format!("missing node {}", id.0))?;
    if node.id != id {
        return Err(format!("node key/id mismatch at {}", id.0));
    }
    if node.parent != expected_parent {
        return Err(format!("parent link mismatch at {}", id.0));
    }
    match &node.kind {
        NodeKind::Leaf { window } => {
            if !seen_windows.insert(window.clone()) {
                return Err(format!("duplicate window '{window}' in tree"));
            }
        }
        NodeKind::Split { children, .. } => {
            if children.len() < 2 {
                return Err(format!(
                    "split {} has {} children (expected >= 2)",
                    id.0,
                    children.len()
                ));
            }
            for ch in children {
                if !ch.weight.is_finite() || ch.weight <= 0.0 {
                    return Err(format!(
                        "invalid non-positive/non-finite weight on {}",
                        id.0
                    ));
                }
                check_node(tree, ch.node, Some(id), visited, seen_windows)?;
            }
        }
    }
    Ok(())
}
