use std::collections::BTreeMap;

use crate::command::{Axis, Direction, Point, Rect, TreeNodeSpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u64);

#[derive(Debug, Clone, PartialEq)]
pub struct DividerSnapshot {
    // A resize usually updates the same split for every pointer event.
    path: Vec<usize>,
    child_index: usize,
    pub parent: NodeId,
    pub after_child: NodeId,
    pub initial_w1: f64,
    pub initial_w2: f64,
    pub initial_sum_w: f64,
    pub parent_rect: Rect,
}

pub type WindowId = String;

#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Leaf(WindowId),
    Split(Axis, Vec<Node>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: NodeId,
    pub weight: f64,
    pub kind: NodeKind,
}

impl Node {
    fn leaf(id: NodeId, window: WindowId) -> Self {
        Self {
            id,
            weight: 1.0,
            kind: NodeKind::Leaf(window),
        }
    }

    pub fn window(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Leaf(w) => Some(w),
            NodeKind::Split(..) => None,
        }
    }

    fn children(&self) -> &[Node] {
        match &self.kind {
            NodeKind::Leaf(_) => &[],
            NodeKind::Split(_, children) => children,
        }
    }

    fn split_mut(&mut self) -> (&mut Axis, &mut Vec<Node>) {
        match &mut self.kind {
            NodeKind::Split(axis, children) => (axis, children),
            NodeKind::Leaf(_) => unreachable!("path must descend through a split"),
        }
    }

    /// On the return path, record the child indices that reached this ID.
    fn find(&self, id: NodeId, path: &mut Vec<usize>) -> bool {
        if self.id == id {
            return true;
        }
        for (index, child) in self.children().iter().enumerate() {
            if child.find(id, path) {
                path.push(index);
                return true;
            }
        }
        false
    }

    fn at(&self, path: &[usize]) -> &Self {
        path.iter().fold(self, |node, &i| &node.children()[i])
    }

    fn get_mut(&mut self, path: &[usize]) -> Option<&mut Self> {
        path.iter().try_fold(self, |node, &i| match &mut node.kind {
            NodeKind::Split(_, children) => children.get_mut(i),
            NodeKind::Leaf(_) => None,
        })
    }

    fn at_mut(&mut self, path: &[usize]) -> &mut Self {
        self.get_mut(path).expect("path resolved against this tree")
    }

    fn first_leaf(&self) -> &Self {
        self.children().first().map_or(self, Self::first_leaf)
    }

    fn leaves(&self, out: &mut Vec<(NodeId, WindowId)>) {
        match &self.kind {
            NodeKind::Leaf(w) => out.push((self.id, w.clone())),
            NodeKind::Split(_, children) => children.iter().for_each(|n| n.leaves(out)),
        }
    }

    fn to_spec(&self, root: bool) -> TreeNodeSpec {
        let weight = (!root).then_some(self.weight);
        match &self.kind {
            NodeKind::Leaf(w) => TreeNodeSpec::Leaf {
                window: w.clone(),
                weight,
            },
            NodeKind::Split(axis, children) => TreeNodeSpec::Split {
                axis: *axis,
                children: children.iter().map(|n| n.to_spec(false)).collect(),
                weight,
            },
        }
    }

    fn build_spec(
        spec: &TreeNodeSpec,
        claim: &mut impl FnMut(&str) -> Result<NodeId, String>,
        alloc: &mut impl FnMut() -> NodeId,
    ) -> Result<Self, String> {
        let weight = spec.weight().unwrap_or(1.0);
        if !weight.is_finite() || weight <= 0.0 {
            return Err(format!("invalid weight {weight}: must be finite and > 0"));
        }
        let (id, kind) = match spec {
            TreeNodeSpec::Leaf { window, .. } => (claim(window)?, NodeKind::Leaf(window.clone())),
            TreeNodeSpec::Split { axis, children, .. } => {
                if children.len() < 2 {
                    return Err(format!(
                        "split must have at least 2 children (got {})",
                        children.len()
                    ));
                }
                let id = alloc();
                let nodes = children
                    .iter()
                    .map(|s| Self::build_spec(s, claim, alloc))
                    .collect::<Result<_, _>>()?;
                (id, NodeKind::Split(*axis, nodes))
            }
        };
        Ok(Self { id, weight, kind })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SplitTree {
    pub root: Option<Node>,
}

impl SplitTree {
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    fn path(&self, id: NodeId) -> Option<Vec<usize>> {
        let mut path = Vec::new();
        if !self.root.as_ref()?.find(id, &mut path) {
            return None;
        }
        path.reverse();
        Some(path)
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        Some(self.root.as_ref()?.at(&self.path(id)?))
    }

    pub(crate) fn parent_axis(&self, id: NodeId) -> Option<Axis> {
        let mut path = self.path(id)?;
        path.pop()?;
        match self.root.as_ref()?.at(&path).kind {
            NodeKind::Split(axis, _) => Some(axis),
            NodeKind::Leaf(_) => None,
        }
    }

    pub(crate) fn parent_axis_mut(&mut self, id: NodeId) -> Option<&mut Axis> {
        let mut path = self.path(id)?;
        path.pop()?;
        Some(self.root.as_mut()?.at_mut(&path).split_mut().0)
    }

    pub fn first_leaf(&self) -> Option<NodeId> {
        Some(self.root.as_ref()?.first_leaf().id)
    }

    pub fn first_leaf_under(&self, id: NodeId) -> Option<NodeId> {
        Some(self.node(id)?.first_leaf().id)
    }

    pub fn leaves(&self) -> Vec<(NodeId, WindowId)> {
        let mut leaves = Vec::new();
        if let Some(root) = &self.root {
            root.leaves(&mut leaves);
        }
        leaves
    }

    pub(crate) fn leaf_rects(&self, area: Rect) -> impl Iterator<Item = (NodeId, &str, Rect)> {
        let mut pending: Vec<_> = self.root.iter().map(|n| (n, area)).collect();
        std::iter::from_fn(move || {
            while let Some((node, rect)) = pending.pop() {
                match &node.kind {
                    NodeKind::Leaf(w) => return Some((node.id, w.as_str(), rect)),
                    NodeKind::Split(axis, children) => {
                        pending.extend(allocate_children(rect, *axis, children).into_iter().rev())
                    }
                }
            }
            None
        })
    }

    pub fn compute_layout(&self, area: Rect) -> Vec<(WindowId, Rect)> {
        self.leaf_rects(area)
            .map(|(_, w, r)| (w.to_owned(), r))
            .collect()
    }

    pub fn insert_root_leaf(&mut self, id: NodeId, window: WindowId) -> NodeId {
        assert!(self.root.is_none(), "insert_root_leaf on non-empty tree");
        self.root = Some(Node::leaf(id, window));
        id
    }

    pub fn insert_leaf_beside(
        &mut self,
        target: NodeId,
        axis: Axis,
        after: bool,
        force_new_split: bool,
        (leaf_id, window): (NodeId, WindowId),
        alloc_id: &mut impl FnMut() -> NodeId,
    ) -> Result<NodeId, String> {
        let mut path = self.path(target).ok_or("target node not in tree")?;
        if self.node(leaf_id).is_some() {
            return Err("leaf node id already in tree".into());
        }
        let mut leaf = Node::leaf(leaf_id, window);
        let root = self.root.as_mut().unwrap();
        let target = if let Some(i) = path.pop() {
            let (parent_axis, siblings) = root.at_mut(&path).split_mut();
            if *parent_axis == axis && !force_new_split {
                leaf.weight =
                    siblings.iter().map(|n| n.weight).sum::<f64>() / siblings.len() as f64;
                siblings.insert(i + usize::from(after), leaf);
                return Ok(leaf_id);
            }
            &mut siblings[i]
        } else {
            root
        };
        let split = Node {
            id: alloc_id(),
            weight: target.weight,
            kind: NodeKind::Split(axis, Vec::new()),
        };
        let mut prior = std::mem::replace(target, split);
        prior.weight = 1.0;
        target
            .split_mut()
            .1
            .extend(if after { [prior, leaf] } else { [leaf, prior] });
        Ok(leaf_id)
    }

    pub fn remove_leaf(&mut self, id: NodeId) -> Result<(WindowId, Option<NodeId>), String> {
        let mut path = self.path(id).ok_or("node not in tree")?;
        let root = self.root.as_mut().unwrap();
        if root.at(&path).window().is_none() {
            return Err("node is not a leaf".into());
        }
        let (removed, neighbor) = if let Some(i) = path.pop() {
            let parent = root.at_mut(&path);
            let children = parent.split_mut().1;
            let removed = children.remove(i);
            let neighbor = children[i.min(children.len() - 1)].id;
            if children.len() == 1 {
                let mut survivor = children.pop().unwrap();
                survivor.weight = parent.weight;
                *parent = survivor;
            }
            (removed, Some(neighbor))
        } else {
            (self.root.take().unwrap(), None)
        };
        let NodeKind::Leaf(window) = removed.kind else {
            unreachable!()
        };
        Ok((window, neighbor))
    }

    pub(crate) fn move_sibling(&mut self, id: NodeId, dir: Direction) -> bool {
        let Some(mut path) = self.path(id) else {
            return false;
        };
        let Some(i) = path.pop() else {
            return false;
        };
        let (axis, children) = self.root.as_mut().unwrap().at_mut(&path).split_mut();
        if *axis != dir.axis() {
            return false;
        }
        let j = if dir.is_positive() {
            i + 1
        } else {
            i.wrapping_sub(1)
        };
        if j >= children.len() {
            return false;
        }
        children.swap(i, j);
        true
    }

    pub fn swap_nodes(&mut self, a: NodeId, b: NodeId) -> Result<(), String> {
        if a == b {
            return Ok(());
        }
        let pa = self.path(a).ok_or("cannot swap missing node")?;
        let pb = self.path(b).ok_or("cannot swap missing node")?;
        let (&ia, parent_a) = pa.split_last().ok_or("root cannot be swapped")?;
        let (&ib, parent_b) = pb.split_last().ok_or("root cannot be swapped")?;
        let root = self.root.as_mut().unwrap();
        if parent_a == parent_b {
            root.at_mut(parent_a).split_mut().1.swap(ia, ib);
        } else {
            // Cross-parent leaf exchanges keep each slot's weight.
            let error = "cross-parent swap requires leaf nodes";
            let replacement = root.at(&pb).window().ok_or(error)?.to_owned();
            let left = root.at_mut(&pa);
            let NodeKind::Leaf(window) = &mut left.kind else {
                return Err(error.into());
            };
            let prior = std::mem::replace(window, replacement);
            left.id = b;
            let right = root.at_mut(&pb);
            right.id = a;
            right.kind = NodeKind::Leaf(prior);
        }
        Ok(())
    }

    pub fn to_spec(&self) -> Option<TreeNodeSpec> {
        Some(self.root.as_ref()?.to_spec(true))
    }

    pub fn from_spec(
        spec: &TreeNodeSpec,
        leaf_ids: &BTreeMap<WindowId, NodeId>,
        ws_num: u32,
        known_window: impl Fn(&str) -> bool,
        alloc_id: &mut impl FnMut() -> NodeId,
    ) -> Result<Self, String> {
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
        let root = Node::build_spec(spec, &mut claim, alloc_id)?;
        if let Some((w, _)) = remaining.first_key_value() {
            return Err(format!(
                "tiled window '{w}' on workspace {ws_num} is missing from tree"
            ));
        }
        Ok(Self { root: Some(root) })
    }

    pub(crate) fn dividers(
        &self,
        id: NodeId,
        mut area: Rect,
        p: Point,
    ) -> Option<[Option<DividerSnapshot>; 2]> {
        let mut node = self.root.as_ref()?;
        let mut ancestors = Vec::new();
        let path = self.path(id)?;
        for &i in &path {
            let NodeKind::Split(axis, siblings) = &node.kind else {
                return None;
            };
            ancestors.push((node.id, *axis, siblings, i, area));
            (node, area) = allocate_children(area, *axis, siblings)[i];
        }
        let center = area.center();
        let mut dividers = [None, None];
        for (depth, (parent, axis, siblings, i, rect)) in ancestors.into_iter().enumerate().rev() {
            let (slot, positive) = match axis {
                Axis::Horizontal => (0, p.x >= center.x),
                Axis::Vertical => (1, p.y >= center.y),
            };
            let boundary = i + usize::from(positive);
            if dividers[slot].is_none() && boundary > 0 && boundary < siblings.len() {
                let first = &siblings[boundary - 1];
                dividers[slot] = Some(DividerSnapshot {
                    path: path[..depth].to_vec(),
                    child_index: boundary - 1,
                    parent,
                    after_child: first.id,
                    initial_w1: first.weight,
                    initial_w2: siblings[boundary].weight,
                    initial_sum_w: siblings.iter().map(|c| c.weight).sum(),
                    parent_rect: rect,
                });
            }
        }
        dividers.iter().any(Option::is_some).then_some(dividers)
    }

    pub fn set_divider_from_snapshot(
        &mut self,
        snap: &DividerSnapshot,
        delta_px: i32,
    ) -> Result<bool, String> {
        let root = self.root.as_mut().ok_or("split node missing")?;
        if let Some(node) = root.get_mut(&snap.path)
            && node.id == snap.parent
        {
            return snap.apply(node, delta_px);
        }
        // A concurrent edit can shift a surviving split to a different child slot.
        let path = self.path(snap.parent).ok_or("split node missing")?;
        snap.apply(self.root.as_mut().unwrap().at_mut(&path), delta_px)
    }
}

impl DividerSnapshot {
    fn apply(&self, node: &mut Node, delta_px: i32) -> Result<bool, String> {
        let NodeKind::Split(axis, children) = &mut node.kind else {
            return Err("node is not a split".into());
        };
        let idx = if children
            .get(self.child_index)
            .is_some_and(|n| n.id == self.after_child)
        {
            self.child_index
        } else {
            children
                .iter()
                .position(|c| c.id == self.after_child)
                .ok_or("after_child missing")?
        };
        if idx + 1 >= children.len() {
            return Err("following sibling missing".into());
        }
        let span = match axis {
            Axis::Horizontal => self.parent_rect.width,
            Axis::Vertical => self.parent_rect.height,
        };
        if span <= 0 {
            return Ok(false);
        }
        let pair_w = self.initial_w1 + self.initial_w2;
        let min_w = (pair_w * 0.02).max(1e-6).min(pair_w * 0.45);
        let delta_w = (delta_px as f64) * self.initial_sum_w / (span as f64);
        let new_w1 = (self.initial_w1 + delta_w).clamp(min_w, pair_w - min_w);
        let new_w2 = pair_w - new_w1;
        if (new_w1 - children[idx].weight).abs() < 1e-12 {
            return Ok(false);
        }
        children[idx].weight = new_w1;
        children[idx + 1].weight = new_w2;
        Ok(true)
    }
}

fn allocate_children(rect: Rect, axis: Axis, children: &[Node]) -> Vec<(&Node, Rect)> {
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
            (c, cell)
        })
        .collect()
}
