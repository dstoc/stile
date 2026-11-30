use indextree::Arena;
pub use indextree::NodeId;
use smallvec::SmallVec;

use crate::command::{Axis, Direction, Point, Rect, TreeNodeSpec};

pub type WindowId = String;
// Typical splits fit on the stack; wider layouts spill to a vector.
type Siblings<T> = SmallVec<[T; 4]>;

#[derive(Debug, Clone, PartialEq)]
pub struct DividerSnapshot {
    parent: NodeId,
    preceding: NodeId,
    weights: [f64; 2],
    total: f64,
    area: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Leaf(WindowId),
    Split(Axis),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub weight: f64,
    pub kind: NodeKind,
}

impl Node {
    pub fn window(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Leaf(w) => Some(w),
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
        self.add(NodeKind::Leaf(window))
    }
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.0
            .get(id)
            .filter(|_| !id.is_removed(&self.0))
            .map(|node| node.get())
    }

    pub(crate) fn parent_axis(&self, id: NodeId) -> Option<Axis> {
        match self.0[self.0[id].parent()?].get().kind {
            NodeKind::Split(axis) => Some(axis),
            _ => None,
        }
    }
    pub(crate) fn parent_axis_mut(&mut self, id: NodeId) -> Option<&mut Axis> {
        let parent = self.0[id].parent()?;
        match &mut self.0[parent].get_mut().kind {
            NodeKind::Split(axis) => Some(axis),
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

    fn cells(&self, parent: NodeId, rect: Rect) -> Siblings<(NodeId, Rect)> {
        let NodeKind::Split(axis) = self.0[parent].get().kind else {
            return SmallVec::new();
        };
        let bounds = axis.orient(rect);
        let span = bounds.width.max(0);
        let children = parent.children(&self.0);
        let total: f64 = children.clone().map(|c| self.0[c].get().weight).sum();
        let (mut sizes, mut fractions): (Siblings<i32>, Siblings<(usize, f64)>) = children
            .clone()
            .enumerate()
            .map(|(i, child)| {
                let exact = f64::from(span) * (self.0[child].get().weight / total);
                let size = exact.floor() as i32;
                (size, (i, exact - f64::from(size)))
            })
            .unzip();
        // Stable rounding gives tied pixels to the earlier child.
        fractions.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (i, _) in fractions
            .into_iter()
            .take((span - sizes.iter().sum::<i32>()).max(0) as usize)
        {
            sizes[i] += 1;
        }
        let mut offset = bounds.x;
        children
            .zip(sizes)
            .map(|(slot, size)| {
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
            let children = self.0[target].parent().unwrap().children(&self.0);
            self.0[leaf].get_mut().weight = children
                .clone()
                .map(|c| self.0[c].get().weight)
                .sum::<f64>()
                / children.count() as f64;
        } else {
            let split = self.add(NodeKind::Split(axis));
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
            match &node.kind {
                NodeKind::Leaf(w) => TreeNodeSpec::Leaf {
                    window: w.clone(),
                    weight,
                },
                NodeKind::Split(axis) => TreeNodeSpec::Split {
                    axis: *axis,
                    weight,
                    children: id
                        .children(&tree.0)
                        .map(|id| build(tree, id, false))
                        .collect(),
                },
            }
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
        let weight = spec
            .weight()
            .filter(|w| w.is_finite() && *w > 0.0)
            .unwrap_or(1.0);
        let id = match spec {
            TreeNodeSpec::Leaf { window, .. } => claim(self, window)?,
            TreeNodeSpec::Split { axis, children, .. } => {
                let mut children: Vec<_> = children
                    .into_iter()
                    .filter_map(|c| self.build(c, claim))
                    .collect();
                match children.len() {
                    0 => return None,
                    1 => children.pop().unwrap(),
                    _ => {
                        let split = self.add(NodeKind::Split(axis));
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
        mut area: Rect,
        p: Point,
    ) -> Option<[Option<DividerSnapshot>; 2]> {
        let path: Vec<_> = id.ancestors(&self.0).collect();
        let mut parents = Vec::new();
        for edge in path.windows(2).rev() {
            let (child, parent) = (edge[0], edge[1]);
            parents.push((child, parent, area));
            area = self
                .cells(parent, area)
                .into_iter()
                .find(|(s, _)| *s == child)?
                .1;
        }
        let center = area.center();
        let mut dividers = [None, None];
        for (child, parent, area) in parents.into_iter().rev() {
            let NodeKind::Split(axis) = self.0[parent].get().kind else {
                return None;
            };
            let (index, positive) = match axis {
                Axis::Horizontal => (0, p.x >= center.x),
                Axis::Vertical => (1, p.y >= center.y),
            };
            let first = if positive {
                Some(child)
            } else {
                self.0[child].previous_sibling()
            };
            if dividers[index].is_none()
                && let Some(first) = first
                && let Some(second) = self.0[first].next_sibling()
            {
                let left = self.0[first].get();
                dividers[index] = Some(DividerSnapshot {
                    parent,
                    preceding: first,
                    weights: [left.weight, self.0[second].get().weight],
                    total: parent
                        .children(&self.0)
                        .map(|c| self.0[c].get().weight)
                        .sum(),
                    area,
                });
            }
        }
        dividers.iter().any(Option::is_some).then_some(dividers)
    }

    pub(crate) fn set_divider_from_snapshot(
        &mut self,
        s: &DividerSnapshot,
        delta: i32,
    ) -> Option<()> {
        let left = s.preceding;
        self.node(left)?;
        let right = self.0[left].next_sibling()?;
        if self.0[left].parent() != Some(s.parent) {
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
}
