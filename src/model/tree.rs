use std::collections::{BTreeMap, BTreeSet};

use crate::command::{Axis, Rect, TreeNodeSpec};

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
        self.root.and_then(|r| self.first_leaf_under(r))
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

    fn children_mut(&mut self, id: NodeId) -> &mut Vec<SplitChild> {
        match &mut self.nodes.get_mut(&id).unwrap().kind {
            NodeKind::Split { children, .. } => children,
            NodeKind::Leaf { .. } => unreachable!(),
        }
    }

    fn replace_slot(&mut self, parent: Option<NodeId>, old: NodeId, new: NodeId) {
        if let Some(pid) = parent {
            let slot = self
                .children_mut(pid)
                .iter_mut()
                .find(|c| c.node == old)
                .expect("parent slot missing");
            slot.node = new;
        } else {
            self.root = Some(new);
        }
    }

    /// Insert a new tiled leaf `(leaf_id, window)` beside `target`.
    /// If `target`'s parent exists with `parent.axis == axis` and `!force_new_split`,
    /// insert beside `target` with the average sibling weight (so all existing siblings yield
    /// space proportionally); otherwise wrap `target` and `leaf_id` in a new split.
    pub fn insert_leaf_beside(
        &mut self,
        target: NodeId,
        axis: Axis,
        after: bool,
        force_new_split: bool,
        (leaf_id, window): (NodeId, WindowId),
        alloc_id: &mut impl FnMut() -> NodeId,
    ) -> Result<NodeId, String> {
        if !self.nodes.contains_key(&target) {
            return Err("target node not in tree".into());
        }
        if self.nodes.contains_key(&leaf_id) {
            return Err("leaf node id already in tree".into());
        }
        self.nodes.insert(
            leaf_id,
            Node {
                id: leaf_id,
                parent: None,
                kind: NodeKind::Leaf { window },
            },
        );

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
            self.nodes.get_mut(&leaf_id).unwrap().parent = Some(pid);
            let children = self.children_mut(pid);
            let idx = children
                .iter()
                .position(|c| c.node == target)
                .expect("parent child link missing");
            let avg = children.iter().map(|c| c.weight).sum::<f64>() / (children.len() as f64);
            children.insert(
                if after { idx + 1 } else { idx },
                SplitChild {
                    node: leaf_id,
                    weight: avg,
                },
            );
            return Ok(leaf_id);
        }

        let split_id = alloc_id();
        let pair = if after {
            [target, leaf_id]
        } else {
            [leaf_id, target]
        };
        let children = pair
            .into_iter()
            .map(|node| SplitChild { node, weight: 1.0 })
            .collect();

        self.nodes.insert(
            split_id,
            Node {
                id: split_id,
                parent: target_parent,
                kind: NodeKind::Split { axis, children },
            },
        );
        self.nodes.get_mut(&target).unwrap().parent = Some(split_id);
        self.nodes.get_mut(&leaf_id).unwrap().parent = Some(split_id);
        self.replace_slot(target_parent, target, split_id);
        Ok(leaf_id)
    }

    /// Remove leaf `node` from the tree, collapsing any single-child parent split left behind.
    /// Returns `(window_id, fallback_neighbor_or_parent)`.
    pub fn remove_leaf(&mut self, node: NodeId) -> Result<(WindowId, Option<NodeId>), String> {
        let existing = self.nodes.get(&node).ok_or("node not in tree")?;
        if !matches!(existing.kind, NodeKind::Leaf { .. }) {
            return Err("node is not a leaf".into());
        }
        let fallback = if let Some(pid) = existing.parent {
            self.remove_child_and_collapse(pid, node)
        } else {
            self.root = None;
            None
        };
        let Some(Node {
            kind: NodeKind::Leaf { window },
            ..
        }) = self.nodes.remove(&node)
        else {
            unreachable!()
        };
        Ok((window, fallback))
    }

    fn remove_child_and_collapse(&mut self, parent_id: NodeId, child: NodeId) -> Option<NodeId> {
        let grand_parent = self.nodes[&parent_id].parent;
        let children = self.children_mut(parent_id);
        let pos = children
            .iter()
            .position(|c| c.node == child)
            .expect("child missing in parent");
        children.remove(pos);

        if children.len() >= 2 {
            return Some(children[pos.min(children.len() - 1)].node);
        }

        let survivor = children[0].node;
        self.nodes.remove(&parent_id);
        self.nodes.get_mut(&survivor).unwrap().parent = grand_parent;
        self.replace_slot(grand_parent, parent_id, survivor);
        Some(survivor)
    }

    pub fn swap_nodes(&mut self, a: NodeId, b: NodeId) -> Result<(), String> {
        if a == b {
            return Ok(());
        }
        let na = self.nodes.get(&a).ok_or("cannot swap missing node")?;
        let nb = self.nodes.get(&b).ok_or("cannot swap missing node")?;
        let pa = na.parent.ok_or("root cannot be swapped")?;
        let pb = nb.parent.ok_or("root cannot be swapped")?;
        let both_leaves =
            matches!(na.kind, NodeKind::Leaf { .. }) && matches!(nb.kind, NodeKind::Leaf { .. });

        if pa == pb {
            let children = self.children_mut(pa);
            let ia = children.iter().position(|c| c.node == a).unwrap();
            let ib = children.iter().position(|c| c.node == b).unwrap();
            // Reordering siblings retains each child's weight.
            children.swap(ia, ib);
            return Ok(());
        }

        if !both_leaves {
            return Err("cross-parent swap requires leaf nodes".into());
        }

        self.replace_slot(Some(pa), a, b);
        self.replace_slot(Some(pb), b, a);
        self.nodes.get_mut(&a).unwrap().parent = Some(pb);
        self.nodes.get_mut(&b).unwrap().parent = Some(pa);
        Ok(())
    }

    pub fn to_spec(&self) -> Option<TreeNodeSpec> {
        self.root.map(|r| self.node_to_spec(r, None))
    }

    fn node_to_spec(&self, id: NodeId, weight: Option<f64>) -> TreeNodeSpec {
        match &self.nodes[&id].kind {
            NodeKind::Leaf { window } => TreeNodeSpec::Leaf {
                window: window.clone(),
                weight,
            },
            NodeKind::Split { axis, children } => TreeNodeSpec::Split {
                axis: *axis,
                children: children
                    .iter()
                    .map(|ch| self.node_to_spec(ch.node, Some(ch.weight)))
                    .collect(),
                weight,
            },
        }
    }

    pub fn from_spec(
        spec: &TreeNodeSpec,
        leaf_ids: &BTreeMap<WindowId, NodeId>,
        ws_num: u32,
        known_window: impl Fn(&str) -> bool,
        alloc_id: &mut impl FnMut() -> NodeId,
    ) -> Result<Self, String> {
        struct Builder<'a, M, A> {
            tree: SplitTree,
            leaf_ids: &'a BTreeMap<WindowId, NodeId>,
            missing_err: M,
            seen: BTreeSet<WindowId>,
            alloc_id: A,
        }
        impl<M: Fn(&str) -> String, A: FnMut() -> NodeId> Builder<'_, M, A> {
            fn build(
                &mut self,
                spec: &TreeNodeSpec,
                parent: Option<NodeId>,
            ) -> Result<NodeId, String> {
                if let Some(w) = spec.weight()
                    && (!w.is_finite() || w <= 0.0)
                {
                    return Err(format!("invalid weight {w}: must be finite and > 0"));
                }
                let (id, kind) = match spec {
                    TreeNodeSpec::Leaf { window, .. } => {
                        if !self.seen.insert(window.clone()) {
                            return Err(format!("duplicate window '{window}' in tree"));
                        }
                        let &id = self
                            .leaf_ids
                            .get(window)
                            .ok_or_else(|| (self.missing_err)(window))?;
                        (
                            id,
                            NodeKind::Leaf {
                                window: window.clone(),
                            },
                        )
                    }
                    TreeNodeSpec::Split { axis, children, .. } => {
                        if children.len() < 2 {
                            return Err(format!(
                                "split must have at least 2 children (got {})",
                                children.len()
                            ));
                        }
                        let id = (self.alloc_id)();
                        let built = children
                            .iter()
                            .map(|ch| {
                                Ok(SplitChild {
                                    node: self.build(ch, Some(id))?,
                                    weight: ch.weight().unwrap_or(1.0),
                                })
                            })
                            .collect::<Result<Vec<_>, String>>()?;
                        (
                            id,
                            NodeKind::Split {
                                axis: *axis,
                                children: built,
                            },
                        )
                    }
                };
                self.tree.nodes.insert(id, Node { id, parent, kind });
                Ok(id)
            }
        }

        let mut b = Builder {
            tree: Self::default(),
            leaf_ids,
            missing_err: |w: &str| {
                if known_window(w) {
                    format!("window '{w}' is not tiled on workspace {ws_num}")
                } else {
                    format!("unknown window '{w}'")
                }
            },
            seen: BTreeSet::new(),
            alloc_id,
        };
        let root = b.build(spec, None)?;
        for w in leaf_ids.keys() {
            if !b.seen.contains(w) {
                return Err(format!(
                    "tiled window '{w}' on workspace {ws_num} is missing from tree"
                ));
            }
        }
        b.tree.root = Some(root);
        Ok(b.tree)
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
        if (new_w1 - children[idx].weight).abs() < 1e-12 {
            return Ok(false);
        }
        children[idx].weight = new_w1;
        children[idx + 1].weight = new_w2;
        Ok(true)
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
