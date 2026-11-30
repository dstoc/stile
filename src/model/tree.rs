use std::collections::BTreeMap;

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

    pub(crate) fn parent_axis(&self, id: NodeId) -> Option<Axis> {
        match &self.node(self.node(id)?.parent?)?.kind {
            NodeKind::Split { axis, .. } => Some(*axis),
            _ => None,
        }
    }

    pub fn first_leaf(&self) -> Option<NodeId> {
        self.root.and_then(|r| self.first_leaf_under(r))
    }

    pub fn first_leaf_under(&self, mut id: NodeId) -> Option<NodeId> {
        loop {
            match &self.node(id)?.kind {
                NodeKind::Leaf { .. } => return Some(id),
                NodeKind::Split { children, .. } => id = children.first()?.node,
            }
        }
    }

    pub fn leaves(&self) -> Vec<(NodeId, WindowId)> {
        let mut leaves = Vec::new();
        let mut pending: Vec<_> = self.root.into_iter().collect();
        while let Some(id) = pending.pop() {
            match self.node(id).map(|n| &n.kind) {
                Some(NodeKind::Leaf { window }) => leaves.push((id, window.clone())),
                Some(NodeKind::Split { children, .. }) => {
                    pending.extend(children.iter().rev().map(|c| c.node))
                }
                None => continue,
            }
        }
        leaves
    }

    fn layout_nodes(&self, area: Rect) -> impl Iterator<Item = (NodeId, Rect)> {
        let mut pending: Vec<_> = self.root.into_iter().map(|id| (id, area)).collect();
        std::iter::from_fn(move || {
            let (id, rect) = pending.pop()?;
            if let Some(NodeKind::Split { axis, children }) = self.node(id).map(|n| &n.kind) {
                pending.extend(allocate_children(rect, *axis, children).into_iter().rev());
            }
            Some((id, rect))
        })
    }

    pub fn node_rects(&self, area: Rect) -> BTreeMap<NodeId, Rect> {
        self.layout_nodes(area).collect()
    }

    pub(crate) fn leaf_rects(&self, area: Rect) -> impl Iterator<Item = (NodeId, &str, Rect)> {
        self.layout_nodes(area)
            .filter_map(|(id, rect)| match &self.node(id)?.kind {
                NodeKind::Leaf { window } => Some((id, window.as_str(), rect)),
                NodeKind::Split { .. } => None,
            })
    }

    pub fn compute_layout(&self, area: Rect) -> Vec<(WindowId, Rect)> {
        self.leaf_rects(area)
            .map(|(_, w, r)| (w.to_owned(), r))
            .collect()
    }

    fn insert_node(&mut self, id: NodeId, parent: Option<NodeId>, kind: NodeKind) {
        self.nodes.insert(id, Node { id, parent, kind });
    }

    pub fn insert_root_leaf(&mut self, id: NodeId, window: WindowId) -> NodeId {
        assert!(self.root.is_none(), "insert_root_leaf on non-empty tree");
        self.root = Some(id);
        self.insert_node(id, None, NodeKind::Leaf { window });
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
            let children = self.children_mut(pid);
            let index = child_index(children, old);
            children[index].node = new;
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
        let target_parent = self.nodes[&target].parent;
        let parent = if let Some(pid) = target_parent
            && !force_new_split
            && self.parent_axis(target) == Some(axis)
        {
            let children = self.children_mut(pid);
            let idx = child_index(children, target) + usize::from(after);
            let weight = children.iter().map(|c| c.weight).sum::<f64>() / children.len() as f64;
            children.insert(
                idx,
                SplitChild {
                    node: leaf_id,
                    weight,
                },
            );
            pid
        } else {
            let pid = alloc_id();
            let pair = if after {
                [target, leaf_id]
            } else {
                [leaf_id, target]
            };
            let children = pair
                .into_iter()
                .map(|node| SplitChild { node, weight: 1.0 })
                .collect();
            self.insert_node(pid, target_parent, NodeKind::Split { axis, children });
            self.replace_slot(target_parent, target, pid);
            self.nodes.get_mut(&target).unwrap().parent = Some(pid);
            pid
        };
        self.insert_node(leaf_id, Some(parent), NodeKind::Leaf { window });
        Ok(leaf_id)
    }

    /// Remove leaf `node` from the tree, collapsing any single-child parent split left behind.
    /// Returns `(window_id, fallback_neighbor_or_parent)`.
    pub fn remove_leaf(&mut self, node: NodeId) -> Result<(WindowId, Option<NodeId>), String> {
        let entry = self.nodes.get_mut(&node).ok_or("node not in tree")?;
        let NodeKind::Leaf { window } = &mut entry.kind else {
            return Err("node is not a leaf".into());
        };
        let window = std::mem::take(window);
        let parent = entry.parent;
        self.nodes.remove(&node);
        let fallback = if let Some(parent) = parent {
            self.remove_child_and_collapse(parent, node)
        } else {
            self.root = None;
            None
        };
        Ok((window, fallback))
    }

    fn remove_child_and_collapse(&mut self, parent_id: NodeId, child: NodeId) -> Option<NodeId> {
        let grand_parent = self.nodes[&parent_id].parent;
        let children = self.children_mut(parent_id);
        let pos = child_index(children, child);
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
            let ia = child_index(children, a);
            let ib = child_index(children, b);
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
        let mut tree = Self::default();
        let mut remaining = leaf_ids.clone();
        let mut claim = |w: &str| {
            remaining.remove(w).ok_or_else(|| {
                if leaf_ids.contains_key(w) {
                    format!("duplicate window '{w}' in tree")
                } else if known_window(w) {
                    format!("window '{w}' is not tiled on workspace {ws_num}")
                } else {
                    format!("unknown window '{w}'")
                }
            })
        };
        tree.root = Some(tree.build_spec(spec, None, &mut claim, alloc_id)?);
        if let Some((w, _)) = remaining.first_key_value() {
            return Err(format!(
                "tiled window '{w}' on workspace {ws_num} is missing from tree"
            ));
        }
        Ok(tree)
    }

    fn build_spec(
        &mut self,
        spec: &TreeNodeSpec,
        parent: Option<NodeId>,
        claim: &mut impl FnMut(&str) -> Result<NodeId, String>,
        alloc: &mut impl FnMut() -> NodeId,
    ) -> Result<NodeId, String> {
        if let Some(w) = spec.weight()
            && (!w.is_finite() || w <= 0.0)
        {
            return Err(format!("invalid weight {w}: must be finite and > 0"));
        }
        let (id, kind) = match spec {
            TreeNodeSpec::Leaf { window, .. } => {
                let id = claim(window)?;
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
                let id = alloc();
                let mut built = Vec::with_capacity(children.len());
                for child in children {
                    built.push(SplitChild {
                        node: self.build_spec(child, Some(id), claim, alloc)?,
                        weight: child.weight().unwrap_or(1.0),
                    });
                }
                (
                    id,
                    NodeKind::Split {
                        axis: *axis,
                        children: built,
                    },
                )
            }
        };
        self.insert_node(id, parent, kind);
        Ok(id)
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

fn child_index(children: &[SplitChild], id: NodeId) -> usize {
    children
        .iter()
        .position(|c| c.node == id)
        .expect("parent child link missing")
}

pub fn allocate_children(rect: Rect, axis: Axis, children: &[SplitChild]) -> Vec<(NodeId, Rect)> {
    let (span, cross) = match axis {
        Axis::Horizontal => (rect.width.max(0), rect.height.max(0)),
        Axis::Vertical => (rect.height.max(0), rect.width.max(0)),
    };
    let total_weight: f64 = children.iter().map(|c| c.weight).sum();
    let (mut sizes, mut fractions): (Vec<i32>, Vec<_>) = children
        .iter()
        .enumerate()
        .map(|(index, c)| {
            let exact = if total_weight > 0.0 {
                f64::from(span) * (c.weight / total_weight)
            } else {
                0.0
            };
            let size = exact.floor() as i32;
            (size, (index, exact - f64::from(size)))
        })
        .unzip();
    // Stable sorting gives a tied remainder to the earlier child.
    let left = (span - sizes.iter().sum::<i32>()).max(0) as usize;
    fractions.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (index, _) in fractions.into_iter().take(left) {
        sizes[index] += 1;
    }
    let mut offset = 0;
    children
        .iter()
        .zip(sizes)
        .map(|(c, size)| {
            let cell = match axis {
                Axis::Horizontal => Rect::new(rect.x + offset, rect.y, size, cross),
                Axis::Vertical => Rect::new(rect.x, rect.y + offset, cross, size),
            };
            offset += size;
            (c.node, cell)
        })
        .collect()
}
