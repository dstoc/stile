use std::collections::{BTreeMap, BTreeSet};

use crate::command::{Axis, Rect};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u64);

#[derive(Debug, Clone, PartialEq)]
pub struct DividerSnapshot {
    pub parent: NodeId,
    pub after_child: NodeId,
    pub initial_w1: f64,
    pub initial_w2: f64,
    pub initial_sum_w: f64,
    pub parent_rect: Rect,
}

pub type WindowId = String;

#[derive(Debug, Clone, PartialEq)]
pub struct SplitChild {
    pub node: NodeId,
    pub weight: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Split {
        axis: Axis,
        children: Vec<SplitChild>,
    },
    Leaf {
        window: WindowId,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub kind: NodeKind,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SplitTree {
    pub root: Option<NodeId>,
    pub nodes: BTreeMap<NodeId, Node>,
}

impl SplitTree {
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    pub fn first_leaf(&self) -> Option<NodeId> {
        let mut cur = self.root?;
        loop {
            match &self.nodes.get(&cur)?.kind {
                NodeKind::Leaf { .. } => return Some(cur),
                NodeKind::Split { children, .. } => cur = children.first()?.node,
            }
        }
    }

    pub fn first_leaf_under(&self, start: NodeId) -> Option<NodeId> {
        let mut cur = start;
        loop {
            match &self.nodes.get(&cur)?.kind {
                NodeKind::Leaf { .. } => return Some(cur),
                NodeKind::Split { children, .. } => cur = children.first()?.node,
            }
        }
    }

    pub fn leaves(&self) -> Vec<(NodeId, WindowId)> {
        let mut out = Vec::new();
        if let Some(root) = self.root {
            self.collect_leaves(root, &mut out);
        }
        out
    }

    fn collect_leaves(&self, id: NodeId, out: &mut Vec<(NodeId, WindowId)>) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        match &node.kind {
            NodeKind::Leaf { window } => out.push((id, window.clone())),
            NodeKind::Split { children, .. } => {
                for ch in children {
                    self.collect_leaves(ch.node, out);
                }
            }
        }
    }

    pub fn is_ancestor(&self, ancestor: NodeId, mut desc: NodeId) -> bool {
        while let Some(node) = self.nodes.get(&desc) {
            if desc == ancestor {
                return true;
            }
            match node.parent {
                Some(p) => desc = p,
                None => return false,
            }
        }
        false
    }

    pub fn node_rects(&self, root_rect: Rect) -> BTreeMap<NodeId, Rect> {
        let mut rects = BTreeMap::new();
        if let Some(root) = self.root {
            self.fill_rects(root, root_rect, &mut rects);
        }
        rects
    }

    pub fn compute_layout(&self, root_rect: Rect) -> Vec<(WindowId, Rect)> {
        let rects = self.node_rects(root_rect);
        self.leaves()
            .into_iter()
            .filter_map(|(id, win)| rects.get(&id).copied().map(|r| (win, r)))
            .collect()
    }

    fn fill_rects(&self, id: NodeId, rect: Rect, out: &mut BTreeMap<NodeId, Rect>) {
        out.insert(id, rect);
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        if let NodeKind::Split { axis, children } = &node.kind {
            for (child_id, child_rect) in allocate_children(rect, *axis, children) {
                self.fill_rects(child_id, child_rect, out);
            }
        }
    }

    pub fn insert_root_leaf(&mut self, id: NodeId, window: WindowId) -> NodeId {
        assert!(self.root.is_none(), "insert_root_leaf on non-empty tree");
        self.root = Some(id);
        self.nodes.insert(
            id,
            Node {
                id,
                parent: None,
                kind: NodeKind::Leaf { window },
            },
        );
        id
    }

    /// Insert an already-created subtree `sub` (whose root is `sub_root`) beside `target`.
    /// If `target`'s parent exists with `parent.axis == axis` and `!force_new_split`,
    /// split `target`'s weight 50/50 in place; otherwise wrap `target` and `sub` in a new split.
    pub fn attach_subtree_beside(
        &mut self,
        target: NodeId,
        axis: Axis,
        after: bool,
        force_new_split: bool,
        mut sub: SplitTree,
        alloc_id: &mut impl FnMut() -> NodeId,
    ) -> Result<NodeId, String> {
        let sub_root = sub
            .root
            .ok_or_else(|| "cannot attach empty subtree".to_owned())?;
        if !self.nodes.contains_key(&target) {
            return Err("target node not in tree".into());
        }
        for id in sub.nodes.keys() {
            if self.nodes.contains_key(id) {
                return Err("subtree node id collision".into());
            }
        }
        if let Some(root_node) = sub.nodes.get_mut(&sub_root) {
            root_node.parent = None;
        }
        self.nodes.append(&mut sub.nodes);

        let target_parent = self.nodes[&target].parent;
        let can_reuse_parent = !force_new_split
            && target_parent.is_some_and(|pid| {
                matches!(
                    self.nodes.get(&pid).map(|n| &n.kind),
                    Some(NodeKind::Split { axis: pax, .. }) if *pax == axis
                )
            });

        if can_reuse_parent {
            let pid = target_parent.unwrap();
            self.nodes.get_mut(&sub_root).unwrap().parent = Some(pid);
            let NodeKind::Split { children, .. } = &mut self.nodes.get_mut(&pid).unwrap().kind
            else {
                unreachable!()
            };
            let idx = children
                .iter()
                .position(|c| c.node == target)
                .expect("parent child link missing");
            let w = children[idx].weight;
            let half = w * 0.5;
            children[idx].weight = half;
            let insert_idx = if after { idx + 1 } else { idx };
            children.insert(
                insert_idx,
                SplitChild {
                    node: sub_root,
                    weight: half,
                },
            );
            return Ok(sub_root);
        }

        let split_id = alloc_id();
        let children = if after {
            vec![
                SplitChild {
                    node: target,
                    weight: 1.0,
                },
                SplitChild {
                    node: sub_root,
                    weight: 1.0,
                },
            ]
        } else {
            vec![
                SplitChild {
                    node: sub_root,
                    weight: 1.0,
                },
                SplitChild {
                    node: target,
                    weight: 1.0,
                },
            ]
        };

        self.nodes.insert(
            split_id,
            Node {
                id: split_id,
                parent: target_parent,
                kind: NodeKind::Split { axis, children },
            },
        );
        self.nodes.get_mut(&target).unwrap().parent = Some(split_id);
        self.nodes.get_mut(&sub_root).unwrap().parent = Some(split_id);

        if let Some(pid) = target_parent {
            let NodeKind::Split { children, .. } = &mut self.nodes.get_mut(&pid).unwrap().kind
            else {
                unreachable!()
            };
            let slot = children
                .iter_mut()
                .find(|c| c.node == target)
                .expect("parent slot missing");
            slot.node = split_id;
        } else {
            self.root = Some(split_id);
        }
        Ok(sub_root)
    }

    /// Detach `node` and all of its descendants into an independent `SplitTree`,
    /// collapsing any single-child parent split left behind.
    /// Returns `(extracted_subtree, fallback_neighbor_or_parent)`.
    pub fn detach_subtree(&mut self, node: NodeId) -> Result<(SplitTree, Option<NodeId>), String> {
        let Some(parent_id) = self.nodes.get(&node).ok_or("node not in tree")?.parent else {
            let taken = std::mem::take(self);
            return Ok((taken, None));
        };

        let fallback = self.remove_child_and_collapse(parent_id, node);
        let mut extracted = SplitTree {
            root: Some(node),
            nodes: BTreeMap::new(),
        };
        self.move_subtree_nodes(node, &mut extracted.nodes);
        extracted.nodes.get_mut(&node).unwrap().parent = None;
        Ok((extracted, fallback))
    }

    fn move_subtree_nodes(&mut self, id: NodeId, out: &mut BTreeMap<NodeId, Node>) {
        if let Some(node) = self.nodes.remove(&id) {
            if let NodeKind::Split { children, .. } = &node.kind {
                for ch in children {
                    self.move_subtree_nodes(ch.node, out);
                }
            }
            out.insert(id, node);
        }
    }

    fn remove_child_and_collapse(&mut self, parent_id: NodeId, child: NodeId) -> Option<NodeId> {
        let grand_parent = self.nodes[&parent_id].parent;
        let NodeKind::Split { children, .. } = &mut self.nodes.get_mut(&parent_id).unwrap().kind
        else {
            unreachable!()
        };
        let pos = children
            .iter()
            .position(|c| c.node == child)
            .expect("child missing in parent");
        children.remove(pos);

        if children.len() >= 2 {
            let next_idx = pos.min(children.len() - 1);
            return Some(children[next_idx].node);
        }

        if children.is_empty() {
            self.nodes.remove(&parent_id);
            if let Some(gp) = grand_parent {
                return self.remove_child_and_collapse(gp, parent_id);
            }
            self.root = None;
            return None;
        }

        // Collapse single remaining child into parent's slot.
        let survivor = children[0].node;
        self.nodes.remove(&parent_id);
        self.nodes.get_mut(&survivor).unwrap().parent = grand_parent;
        if let Some(gp) = grand_parent {
            let NodeKind::Split { children, .. } = &mut self.nodes.get_mut(&gp).unwrap().kind
            else {
                unreachable!()
            };
            let slot = children
                .iter_mut()
                .find(|c| c.node == parent_id)
                .expect("grandparent slot missing");
            slot.node = survivor;
        } else {
            self.root = Some(survivor);
        }
        Some(survivor)
    }

    pub fn swap_nodes(&mut self, a: NodeId, b: NodeId) -> Result<(), String> {
        if a == b {
            return Ok(());
        }
        if !self.nodes.contains_key(&a) || !self.nodes.contains_key(&b) {
            return Err("cannot swap missing node".into());
        }
        if self.is_ancestor(a, b) || self.is_ancestor(b, a) {
            return Err("cannot swap an ancestor with its descendant".into());
        }
        let pa = self.nodes[&a].parent.ok_or("root cannot be swapped")?;
        let pb = self.nodes[&b].parent.ok_or("root cannot be swapped")?;

        if pa == pb {
            let NodeKind::Split { children, .. } = &mut self.nodes.get_mut(&pa).unwrap().kind
            else {
                unreachable!()
            };
            let ia = children.iter().position(|c| c.node == a).unwrap();
            let ib = children.iter().position(|c| c.node == b).unwrap();
            // Reordering siblings retains each child's weight.
            children.swap(ia, ib);
            return Ok(());
        }

        {
            let NodeKind::Split { children, .. } = &mut self.nodes.get_mut(&pa).unwrap().kind
            else {
                unreachable!()
            };
            children.iter_mut().find(|c| c.node == a).unwrap().node = b;
        }
        {
            let NodeKind::Split { children, .. } = &mut self.nodes.get_mut(&pb).unwrap().kind
            else {
                unreachable!()
            };
            children.iter_mut().find(|c| c.node == b).unwrap().node = a;
        }
        self.nodes.get_mut(&a).unwrap().parent = Some(pb);
        self.nodes.get_mut(&b).unwrap().parent = Some(pa);
        Ok(())
    }

    pub fn adjust_divider(
        &mut self,
        parent_id: NodeId,
        after_child: NodeId,
        delta_px: i32,
        parent_rect: Rect,
    ) -> Result<bool, String> {
        let Some(parent) = self.nodes.get_mut(&parent_id) else {
            return Err(format!("split node {} not found", parent_id.0));
        };
        let NodeKind::Split { axis, children } = &mut parent.kind else {
            return Err(format!("node {} is not a split", parent_id.0));
        };
        let idx = children
            .iter()
            .position(|c| c.node == after_child)
            .ok_or_else(|| {
                format!(
                    "node {} is not an immediate child of {}",
                    after_child.0, parent_id.0
                )
            })?;
        if idx + 1 >= children.len() {
            return Err("specified child has no following sibling divider".into());
        }

        let span = match axis {
            Axis::Horizontal => parent_rect.width,
            Axis::Vertical => parent_rect.height,
        };
        if span <= 0 {
            return Ok(false);
        }

        let sum_w: f64 = children.iter().map(|c| c.weight).sum();
        let w1 = children[idx].weight;
        let w2 = children[idx + 1].weight;
        let pair_w = w1 + w2;
        let min_w = (pair_w * 0.02).max(1e-6).min(pair_w * 0.45);
        let delta_w = (delta_px as f64) * sum_w / (span as f64);
        let new_w1 = (w1 + delta_w).clamp(min_w, pair_w - min_w);
        let new_w2 = pair_w - new_w1;

        if (new_w1 - w1).abs() < 1e-12 {
            return Ok(false);
        }
        children[idx].weight = new_w1;
        children[idx + 1].weight = new_w2;
        Ok(true)
    }

    pub fn set_divider_from_snapshot(
        &mut self,
        snap: &DividerSnapshot,
        delta_px: i32,
    ) -> Result<bool, String> {
        let Some(parent) = self.nodes.get_mut(&snap.parent) else {
            return Err("split node missing".into());
        };
        let NodeKind::Split { axis, children } = &mut parent.kind else {
            return Err("node is not a split".into());
        };
        let Some(idx) = children.iter().position(|c| c.node == snap.after_child) else {
            return Err("after_child missing".into());
        };
        if idx + 1 >= children.len() {
            return Err("following sibling missing".into());
        }
        let span = match axis {
            Axis::Horizontal => snap.parent_rect.width,
            Axis::Vertical => snap.parent_rect.height,
        };
        if span <= 0 {
            return Ok(false);
        }
        let pair_w = snap.initial_w1 + snap.initial_w2;
        let min_w = (pair_w * 0.02).max(1e-6).min(pair_w * 0.45);
        let delta_w = (delta_px as f64) * snap.initial_sum_w / (span as f64);
        let new_w1 = (snap.initial_w1 + delta_w).clamp(min_w, pair_w - min_w);
        let new_w2 = pair_w - new_w1;
        children[idx].weight = new_w1;
        children[idx + 1].weight = new_w2;
        Ok(true)
    }

    pub fn check_invariants(&self) -> Result<BTreeSet<WindowId>, String> {
        let mut seen_windows = BTreeSet::new();
        let Some(root) = self.root else {
            if !self.nodes.is_empty() {
                return Err("empty root with non-empty nodes map".into());
            }
            return Ok(seen_windows);
        };
        let mut visited = BTreeSet::new();
        self.check_node(root, None, &mut visited, &mut seen_windows)?;
        if visited.len() != self.nodes.len() {
            return Err("unreachable orphan nodes in SplitTree".into());
        }
        Ok(seen_windows)
    }

    fn check_node(
        &self,
        id: NodeId,
        expected_parent: Option<NodeId>,
        visited: &mut BTreeSet<NodeId>,
        seen_windows: &mut BTreeSet<WindowId>,
    ) -> Result<(), String> {
        if !visited.insert(id) {
            return Err(format!("cycle detected at node {}", id.0));
        }
        let node = self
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
                    self.check_node(ch.node, Some(id), visited, seen_windows)?;
                }
            }
        }
        Ok(())
    }
}

pub fn allocate_children(rect: Rect, axis: Axis, children: &[SplitChild]) -> Vec<(NodeId, Rect)> {
    if children.is_empty() {
        return Vec::new();
    }
    let total_px = match axis {
        Axis::Horizontal => rect.width.max(0),
        Axis::Vertical => rect.height.max(0),
    };
    let sum_w: f64 = children.iter().map(|c| c.weight).sum();

    let mut base: Vec<i32> = Vec::with_capacity(children.len());
    let mut fracs: Vec<(usize, f64)> = Vec::with_capacity(children.len());
    let mut used = 0i32;

    for (i, ch) in children.iter().enumerate() {
        let exact = if sum_w > 0.0 {
            (total_px as f64) * (ch.weight / sum_w)
        } else {
            0.0
        };
        let fl = exact.floor() as i32;
        used += fl;
        base.push(fl);
        fracs.push((i, exact - (fl as f64)));
    }

    let rem = (total_px - used).max(0) as usize;
    fracs.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for &(idx, _) in fracs.iter().take(rem) {
        base[idx] += 1;
    }

    let mut out = Vec::with_capacity(children.len());
    let mut cursor = match axis {
        Axis::Horizontal => rect.x,
        Axis::Vertical => rect.y,
    };
    for (ch, span) in children.iter().zip(base) {
        let r = match axis {
            Axis::Horizontal => Rect::new(cursor, rect.y, span, rect.height.max(0)),
            Axis::Vertical => Rect::new(rect.x, cursor, rect.width.max(0), span),
        };
        cursor += span;
        out.push((ch.node, r));
    }
    out
}
