use indextree::Arena;
pub use indextree::NodeId;
use smallvec::SmallVec;

use crate::command::{Axis, Direction, Point, Rect, TreeKind, TreeNodeSpec};

pub type WindowId = String;
// Typical splits fit on the stack; wider layouts spill to a vector.
type Siblings<T> = SmallVec<[T; 4]>;

#[derive(Debug, Clone, PartialEq)]
pub struct DividerSnapshot {
    parent: NodeId,
    children: [NodeId; 2],
    weights: [f64; 2],
    total: f64,
    area: Rect,
}

// The arena owns child links. Only wire trees embed their children in the split.
pub type NodeKind = TreeKind<()>;

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub weight: f64,
    pub kind: NodeKind,
}

impl Node {
    pub fn window(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Leaf { window } => Some(window),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout(pub Arena<Node>);

impl Layout {
    fn add(&mut self, kind: NodeKind) -> NodeId {
        self.0.new_node(Node { weight: 1.0, kind })
    }
    pub(crate) fn leaf(&mut self, window: WindowId) -> NodeId {
        self.add(NodeKind::Leaf { window })
    }
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.0
            .get(id)
            .filter(|_| !id.is_removed(&self.0))
            .map(|node| node.get())
    }

    pub(crate) fn parent_axis(&self, id: NodeId) -> Option<Axis> {
        match self.0[self.0[id].parent()?].get().kind {
            NodeKind::Split { axis, .. } => Some(axis),
            _ => None,
        }
    }
    pub(crate) fn parent_axis_mut(&mut self, id: NodeId) -> Option<&mut Axis> {
        let parent = self.0[id].parent()?;
        match &mut self.0[parent].get_mut().kind {
            NodeKind::Split { axis, .. } => Some(axis),
            _ => None,
        }
    }

    pub(crate) fn first_leaf(&self, root: Option<NodeId>) -> Option<NodeId> {
        self.leaves(root).next().map(|(id, _)| id)
    }

    pub fn leaves(&self, root: Option<NodeId>) -> impl Iterator<Item = (NodeId, &str)> {
        root.into_iter()
            .flat_map(|r| r.descendants(&self.0))
            .filter_map(|n| Some((n, self.0[n].get().window()?)))
    }

    fn total_weight(&self, parent: NodeId) -> f64 {
        parent
            .children(&self.0)
            .map(|c| self.0[c].get().weight)
            .sum()
    }

    fn cells(&self, parent: NodeId, rect: Rect) -> Siblings<(NodeId, Rect)> {
        let NodeKind::Split { axis, .. } = self.0[parent].get().kind else {
            return SmallVec::new();
        };
        let bounds = axis.orient(rect);
        let span = bounds.width.max(0);
        let total = self.total_weight(parent);
        let mut shares: Siblings<_> = parent
            .children(&self.0)
            .map(|id| {
                let exact = f64::from(span) * (self.0[id].get().weight / total);
                (id, exact.floor() as i32, exact.fract())
            })
            .collect();
        let extra = (span - shares.iter().map(|s| s.1).sum::<i32>()).max(0);
        // Stable rounding gives tied pixels to the earlier child.
        if extra > 0 {
            let mut ranked: Siblings<_> = shares.iter_mut().collect();
            ranked.sort_by(|a, b| b.2.total_cmp(&a.2));
            for share in ranked.into_iter().take(extra as usize) {
                share.1 += 1;
            }
        }
        let mut offset = bounds.x;
        shares
            .into_iter()
            .map(|(slot, size, _)| {
                let cell = axis.orient(Rect::new(offset, bounds.y, size, bounds.height.max(0)));
                offset += size;
                (slot, cell)
            })
            .collect()
    }

    pub(crate) fn leaf_rects(
        &self,
        root: Option<NodeId>,
        area: Rect,
    ) -> impl Iterator<Item = (NodeId, &str, Rect)> {
        let mut pending: Vec<_> = root.into_iter().map(|r| (r, area)).collect();
        std::iter::from_fn(move || {
            while let Some((slot, rect)) = pending.pop() {
                let node = self.0[slot].get();
                if let Some(w) = node.window() {
                    return Some((slot, w, rect));
                }
                pending.extend(self.cells(slot, rect).into_iter().rev());
            }
            None
        })
    }

    pub fn compute_layout(&self, root: Option<NodeId>, area: Rect) -> Vec<(WindowId, Rect)> {
        self.leaf_rects(root, area)
            .map(|(_, w, r)| (w.to_owned(), r))
            .collect()
    }
    pub(crate) fn insert(
        &mut self,
        root: &mut Option<NodeId>,
        leaf: NodeId,
        anchor: Option<(NodeId, Axis)>,
        after: bool,
        force_split: bool,
    ) {
        self.0[leaf].get_mut().weight = 1.0;
        let Some((target, axis)) = anchor else {
            debug_assert!(root.is_none());
            *root = Some(leaf);
            return;
        };
        if !force_split && self.parent_axis(target) == Some(axis) {
            let parent = self.0[target].parent().unwrap();
            self.0[leaf].get_mut().weight =
                self.total_weight(parent) / parent.children(&self.0).count() as f64;
        } else {
            let split = self.add(NodeKind::Split { axis, children: () });
            self.0[split].get_mut().weight = self.0[target].get().weight;
            if *root == Some(target) {
                *root = Some(split);
            }
            target.insert_before(split, &mut self.0);
            split.append(target, &mut self.0);
            self.0[target].get_mut().weight = 1.0;
        }
        if after {
            target.insert_after(leaf, &mut self.0);
        } else {
            target.insert_before(leaf, &mut self.0);
        }
    }

    /// Detach without retiring the leaf's global handle, so it can move between workspaces.
    pub(crate) fn detach(&mut self, root: &mut Option<NodeId>, id: NodeId) -> Option<NodeId> {
        let Some(p) = self.0[id].parent() else {
            *root = None;
            return None;
        };
        let sibling = self.0[id]
            .next_sibling()
            .or(self.0[id].previous_sibling())
            .unwrap();
        id.detach(&mut self.0);
        if self.0[p].first_child() == self.0[p].last_child() {
            self.0[sibling].get_mut().weight = self.0[p].get().weight;
            if *root == Some(p) {
                *root = Some(sibling);
            }
            p.remove(&mut self.0);
        }
        Some(sibling)
    }

    pub(crate) fn remove_leaf(
        &mut self,
        root: &mut Option<NodeId>,
        id: NodeId,
    ) -> Option<WindowId> {
        let neighbor = self.detach(root, id);
        id.remove(&mut self.0);
        self.first_leaf(neighbor)
            .and_then(|n| self.0[n].get().window())
            .map(str::to_owned)
    }

    pub(crate) fn move_sibling(&mut self, id: NodeId, dir: Direction) -> Option<()> {
        if self.parent_axis(id)? != dir.axis() {
            return None;
        }
        if dir.is_positive() {
            self.0[id].next_sibling()?.insert_after(id, &mut self.0);
        } else {
            self.0[id]
                .previous_sibling()?
                .insert_before(id, &mut self.0);
        }
        Some(())
    }

    pub(crate) fn swap_leaves(&mut self, a: NodeId, b: NodeId) -> Option<()> {
        let parent = self.0[b].parent()?;
        let previous = self.0[b].previous_sibling();
        if self.0[a].parent() != Some(parent) {
            let weight = self.0[a].get().weight;
            self.0[a].get_mut().weight = self.0[b].get().weight;
            self.0[b].get_mut().weight = weight;
        }
        a.insert_before(b, &mut self.0);
        match previous {
            Some(p) if p != a => p.insert_after(a, &mut self.0),
            None => parent.prepend(a, &mut self.0),
            _ => {}
        }
        Some(())
    }

    pub fn to_spec(&self, root: Option<NodeId>) -> Option<TreeNodeSpec> {
        fn build(tree: &Layout, id: NodeId, root: bool) -> TreeNodeSpec {
            let node = tree.0[id].get();
            let weight = (!root).then_some(node.weight);
            let kind = match &node.kind {
                NodeKind::Leaf { window } => TreeKind::Leaf {
                    window: window.clone(),
                },
                NodeKind::Split { axis, .. } => TreeKind::Split {
                    axis: *axis,
                    children: id
                        .children(&tree.0)
                        .map(|id| build(tree, id, false))
                        .collect(),
                },
            };
            TreeNodeSpec::Weighted { kind, weight }
        }
        Some(build(self, root?, true))
    }

    /// Restore a saved tree, pruning missing windows and collapsing unary splits.
    /// A strict command first checks all weights and membership, then moves its existing leaves into the rebuilt tree here.
    pub(crate) fn build(
        &mut self,
        spec: TreeNodeSpec,
        claim: &mut impl FnMut(&mut Layout, WindowId) -> Option<NodeId>,
    ) -> Option<NodeId> {
        let TreeNodeSpec::Weighted { kind, weight } = spec;
        let weight = weight.filter(|w| w.is_finite() && *w > 0.0).unwrap_or(1.0);
        let id = match kind {
            TreeKind::Leaf { window } => claim(self, window)?,
            TreeKind::Split { axis, children } => {
                let mut children: Vec<_> = children
                    .into_iter()
                    .filter_map(|c| self.build(c, claim))
                    .collect();
                match children.len() {
                    0 => return None,
                    1 => children.pop().unwrap(),
                    _ => {
                        let split = self.add(NodeKind::Split { axis, children: () });
                        for c in children {
                            split.append(c, &mut self.0);
                        }
                        split
                    }
                }
            }
        };
        self.0[id].get_mut().weight = weight;
        Some(id)
    }

    pub(crate) fn dividers(
        &self,
        id: NodeId,
        area: Rect,
        p: Point,
    ) -> Option<[Option<DividerSnapshot>; 2]> {
        let mut path: Siblings<_> = id.ancestors(&self.0).map(|n| (n, area)).collect();
        for i in (1..path.len()).rev() {
            let (parent, rect) = path[i];
            let (child, bounds) = &mut path[i - 1];
            *bounds = self
                .cells(parent, rect)
                .into_iter()
                .find(|(n, _)| n == child)?
                .1;
        }
        // Search from the leaf outward for the first boundary on each selected side.
        let center = path.first()?.1.center();
        let capture = |axis, positive| {
            path.windows(2).find_map(|edge| {
                let (child, _) = edge[0];
                let (parent, area) = edge[1];
                if self.parent_axis(child)? != axis {
                    return None;
                }
                let preceding = if positive {
                    child
                } else {
                    self.0[child].previous_sibling()?
                };
                let next = self.0[preceding].next_sibling()?;
                Some(DividerSnapshot {
                    parent,
                    children: [preceding, next],
                    area,
                    weights: [self.0[preceding].get().weight, self.0[next].get().weight],
                    total: self.total_weight(parent),
                })
            })
        };
        let dividers = [
            capture(Axis::Horizontal, p.x >= center.x),
            capture(Axis::Vertical, p.y >= center.y),
        ];
        dividers.iter().any(Option::is_some).then_some(dividers)
    }

    pub(crate) fn set_divider_from_snapshot(
        &mut self,
        s: &DividerSnapshot,
        delta: i32,
    ) -> Option<()> {
        let [left, right] = s.children;
        self.node(left)?;
        if self.0[left].parent() != Some(s.parent) || self.0[left].next_sibling() != Some(right) {
            return None;
        }
        let span = self.parent_axis(left)?.orient(s.area).width;
        if span > 0 {
            let pair = s.weights[0] + s.weights[1];
            let min = (pair * 0.02).max(1e-6).min(pair * 0.45);
            let shift = f64::from(delta) * s.total / f64::from(span);
            let weight = (s.weights[0] + shift).clamp(min, pair - min);
            if (weight - self.0[left].get().weight).abs() >= 1e-12 {
                self.0[left].get_mut().weight = weight;
                self.0[right].get_mut().weight = pair - weight;
            }
        }
        Some(())
    }

    pub(crate) fn restore_divider(&mut self, s: &DividerSnapshot) {
        if self.set_divider_from_snapshot(s, 0).is_some() {
            return;
        }
        for (child, weight) in s.children.into_iter().zip(s.weights) {
            if self.node(child).is_some() && self.0[child].parent() == Some(s.parent) {
                self.0[child].get_mut().weight = weight;
            }
        }
    }
}
