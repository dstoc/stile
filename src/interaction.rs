use crate::command::{Axis, DropEdge, Point, Rect};
use crate::model::tree::{DividerSnapshot, NodeId, NodeKind, SplitTree, WindowId};
use crate::model::{DesktopState, OutputId, Placement};

const MIN_FLOAT_SIZE: i32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureKind {
    Move,
    Resize,
}

/// How one axis of a floating window responds to a drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragAxis {
    Move,
    Start,
    End,
    Fixed,
}

impl DragAxis {
    fn resize(start: bool, end: bool) -> Self {
        if start {
            Self::Start
        } else if end {
            Self::End
        } else {
            Self::Fixed
        }
    }

    fn apply(self, start: i32, size: i32, delta: i32) -> (i32, i32) {
        match self {
            Self::Move => (start + delta, size),
            Self::Start => {
                let end = start + size;
                let new_start = (start + delta).min(end - MIN_FLOAT_SIZE);
                (new_start, end - new_start)
            }
            Self::End => (start, (size + delta).max(MIN_FLOAT_SIZE)),
            Self::Fixed => (start, size),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropTarget {
    Node {
        target_ws: u32,
        target_node: NodeId,
        edge: DropEdge,
    },
    EmptyOutput {
        output_id: OutputId,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ActiveGrab {
    Floating {
        window: WindowId,
        initial_rect: Rect,
        axes: [DragAxis; 2],
    },
    TiledDrag {
        window: WindowId,
        source_node: NodeId,
        start_pos: Point,
        drop_target: Option<DropTarget>,
        preview_rect: Option<Rect>,
    },
    TiledResize {
        window: WindowId,
        workspace: u32,
        dividers: [Option<DividerSnapshot>; 2],
    },
}

impl ActiveGrab {
    pub fn target_window(&self) -> &str {
        match self {
            Self::Floating { window, .. }
            | Self::TiledDrag { window, .. }
            | Self::TiledResize { window, .. } => window,
        }
    }

    pub fn preview_rect(&self) -> Option<Rect> {
        match self {
            Self::TiledDrag { preview_rect, .. } => *preview_rect,
            _ => None,
        }
    }
}

pub fn begin_grab(
    state: &DesktopState,
    wid: &str,
    kind: GestureKind,
    pointer: Point,
    explicit_edges: Option<(bool, bool, bool, bool)>,
) -> Option<ActiveGrab> {
    if state.locked || state.exclusive_layer_focus {
        return None;
    }
    let rec = state.windows.get(wid)?;
    if rec.desired_fullscreen {
        return None;
    }
    let window = wid.to_owned();
    match rec.placement {
        Placement::Stashed => None,
        Placement::Floating { .. } => {
            let rect = rec.float_rect?;
            let axes = match kind {
                GestureKind::Move => [DragAxis::Move; 2],
                GestureKind::Resize => match explicit_edges {
                    Some((left, right, top, bottom)) => {
                        [DragAxis::resize(left, right), DragAxis::resize(top, bottom)]
                    }
                    None => {
                        let center = rect.center();
                        [pointer.x < center.x, pointer.y < center.y].map(|start| {
                            if start {
                                DragAxis::Start
                            } else {
                                DragAxis::End
                            }
                        })
                    }
                },
            };
            Some(ActiveGrab::Floating {
                window,
                initial_rect: rect,
                axes,
            })
        }
        Placement::Tiled { node, .. } if kind == GestureKind::Move => Some(ActiveGrab::TiledDrag {
            window,
            source_node: node,
            start_pos: pointer,
            drop_target: None,
            preview_rect: None,
        }),
        Placement::Tiled { workspace, node } => {
            let ws = state.workspaces.get(&workspace)?;
            let usable = state.outputs.get(&ws.assigned_output?)?.usable_rect;
            let rects = ws.tree.node_rects(usable);
            let c = rects.get(&node)?.center();
            let capture = |axis, positive| capture_divider(&ws.tree, node, axis, positive, &rects);
            let dividers = [
                capture(Axis::Horizontal, pointer.x >= c.x),
                capture(Axis::Vertical, pointer.y >= c.y),
            ];
            dividers
                .iter()
                .any(Option::is_some)
                .then_some(ActiveGrab::TiledResize {
                    window,
                    workspace,
                    dividers,
                })
        }
    }
}

fn capture_divider(
    tree: &SplitTree,
    mut child: NodeId,
    target_axis: Axis,
    positive_side: bool,
    rects: &std::collections::BTreeMap<NodeId, Rect>,
) -> Option<DividerSnapshot> {
    while let Some(parent) = tree.node(child)?.parent {
        let NodeKind::Split { axis, children } = &tree.node(parent)?.kind else {
            return None;
        };
        if *axis == target_axis {
            let pos = children.iter().position(|c| c.node == child)?;
            let boundary = if positive_side { pos + 1 } else { pos };
            if boundary > 0 && boundary < children.len() {
                let first = &children[boundary - 1];
                return Some(DividerSnapshot {
                    parent,
                    after_child: first.node,
                    initial_w1: first.weight,
                    initial_w2: children[boundary].weight,
                    initial_sum_w: children.iter().map(|c| c.weight).sum(),
                    parent_rect: *rects.get(&parent)?,
                });
            }
        }
        child = parent;
    }
    None
}

pub fn update_grab(state: &mut DesktopState, grab: &mut ActiveGrab, dx: i32, dy: i32) -> bool {
    let Some(rec) = state.windows.get_mut(grab.target_window()) else {
        return false;
    };
    if state.locked {
        return false;
    }
    match grab {
        ActiveGrab::Floating {
            initial_rect: r,
            axes,
            ..
        } if rec.is_floating() => {
            let (x, w) = axes[0].apply(r.x, r.width, dx);
            let (y, h) = axes[1].apply(r.y, r.height, dy);
            rec.float_rect = Some(Rect::new(x, y, w, h));
            true
        }
        ActiveGrab::TiledDrag {
            source_node,
            start_pos,
            drop_target,
            preview_rect,
            ..
        } if matches!(rec.placement, Placement::Tiled { node, .. } if node == *source_node) => {
            let pointer = Point {
                x: start_pos.x + dx,
                y: start_pos.y + dy,
            };
            (*drop_target, *preview_rect) =
                compute_drop_target(state, *source_node, pointer).unzip();
            true
        }
        ActiveGrab::TiledResize {
            workspace,
            dividers,
            ..
        } if matches!(rec.placement, Placement::Tiled { .. }) => {
            let Some(ws) = state.workspaces.get_mut(workspace) else {
                return false;
            };
            for (divider, delta) in dividers.iter().zip([dx, dy]) {
                if let Some(snap) = divider
                    && ws.tree.set_divider_from_snapshot(snap, delta).is_err()
                {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

pub fn finish_grab(state: &mut DesktopState, grab: ActiveGrab) -> bool {
    let ActiveGrab::TiledDrag {
        window,
        source_node,
        drop_target: Some(target),
        ..
    } = grab
    else {
        return false;
    };
    let Some(Placement::Tiled { workspace, node }) =
        state.windows.get(&window).map(|r| &r.placement)
    else {
        return false;
    };
    if *node != source_node {
        return false;
    }
    match target {
        DropTarget::Node {
            target_ws,
            target_node,
            edge,
        } => {
            let src = *workspace;
            let changed = state
                .move_tile(src, source_node, target_ws, Some((target_node, edge)))
                .unwrap_or(false);
            if changed && src != target_ws {
                state.repair_focus_after_change();
                state.prune_empty_workspaces();
            }
            changed
        }
        DropTarget::EmptyOutput { output_id } => {
            let Some(out) = state.outputs.get(&output_id) else {
                return false;
            };
            if state
                .move_tile(*workspace, source_node, out.visible_workspace, None)
                .is_err()
            {
                return false;
            }
            state.focused_output = Some(output_id);
            state.focus_window_direct(&window);
            true
        }
    }
}

pub fn cancel_grab(state: &mut DesktopState, grab: ActiveGrab) {
    match grab {
        ActiveGrab::TiledResize {
            workspace,
            dividers,
            ..
        } => {
            if let Some(ws) = state.workspaces.get_mut(&workspace) {
                for divider in dividers.iter().flatten() {
                    let _ = ws.tree.set_divider_from_snapshot(divider, 0);
                }
            }
        }
        ActiveGrab::Floating {
            window,
            initial_rect,
            ..
        } => {
            if let Some(rec) = state.windows.get_mut(&window)
                && rec.is_floating()
            {
                rec.float_rect = Some(initial_rect);
            }
        }
        ActiveGrab::TiledDrag { .. } => {}
    }
    state.grab_active = false;
}

fn compute_drop_target(
    state: &DesktopState,
    source: NodeId,
    p: Point,
) -> Option<(DropTarget, Rect)> {
    let out = state
        .outputs
        .values()
        .find(|o| o.full_rect.contains_point(p))?;
    let target_ws = out.visible_workspace;
    let tree = &state.workspaces.get(&target_ws)?.tree;
    if tree.is_empty() {
        return Some((
            DropTarget::EmptyOutput { output_id: out.id },
            out.usable_rect,
        ));
    }
    let (target_node, _, rect) = tree
        .leaf_rects(out.usable_rect)
        .find(|(id, _, rect)| *id != source && rect.contains_point(p))?;
    let edge = choose_drop_edge(rect, p);
    Some((
        DropTarget::Node {
            target_ws,
            target_node,
            edge,
        },
        edge_preview_rect(rect, edge),
    ))
}

fn choose_drop_edge(r: Rect, p: Point) -> DropEdge {
    let w = r.width.max(1) as f64;
    let h = r.height.max(1) as f64;
    let rx = ((p.x - r.x) as f64) / w;
    let ry = ((p.y - r.y) as f64) / h;

    if (0.25..=0.75).contains(&rx) && (0.25..=0.75).contains(&ry) {
        return DropEdge::Center;
    }
    let dl = rx;
    let dr = 1.0 - rx;
    let dt = ry;
    let db = 1.0 - ry;
    let min_d = dl.min(dr).min(dt).min(db);
    if (min_d - dl).abs() < 1e-9 {
        DropEdge::Left
    } else if (min_d - dr).abs() < 1e-9 {
        DropEdge::Right
    } else if (min_d - dt).abs() < 1e-9 {
        DropEdge::Top
    } else {
        DropEdge::Bottom
    }
}

fn edge_preview_rect(r: Rect, edge: DropEdge) -> Rect {
    match edge {
        DropEdge::Center => r,
        DropEdge::Left => Rect::new(r.x, r.y, r.width / 2, r.height),
        DropEdge::Right => Rect::new(r.x + r.width / 2, r.y, r.width - r.width / 2, r.height),
        DropEdge::Top => Rect::new(r.x, r.y, r.width, r.height / 2),
        DropEdge::Bottom => Rect::new(r.x, r.y + r.height / 2, r.width, r.height - r.height / 2),
    }
}
