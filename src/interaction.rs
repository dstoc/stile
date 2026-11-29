use crate::command::{Axis, DropEdge, Point, Rect};
use crate::model::tree::{DividerSnapshot, NodeId, NodeKind, WindowId};
use crate::model::{DesktopState, OutputId, Placement};

const MIN_FLOAT_SIZE: i32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureKind {
    Move,
    Resize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CapturedDivider {
    pub workspace: u32,
    pub snap: DividerSnapshot,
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
    FloatMove {
        window: WindowId,
        initial_rect: Rect,
    },
    FloatResize {
        window: WindowId,
        initial_rect: Rect,
        resize_left: bool,
        resize_right: bool,
        resize_top: bool,
        resize_bottom: bool,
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
        horiz: Option<CapturedDivider>,
        vert: Option<CapturedDivider>,
    },
}

impl ActiveGrab {
    pub fn target_window(&self) -> &str {
        match self {
            Self::FloatMove { window, .. }
            | Self::FloatResize { window, .. }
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
    let ws_num = rec.workspace()?;
    if rec.desired_fullscreen {
        return None;
    }

    if rec.is_floating() {
        let rect = rec.float_rect?;
        return Some(match kind {
            GestureKind::Move => ActiveGrab::FloatMove {
                window: wid.to_owned(),
                initial_rect: rect,
            },
            GestureKind::Resize => {
                let (resize_left, resize_right, resize_top, resize_bottom) = explicit_edges
                    .unwrap_or_else(|| {
                        let c = rect.center();
                        (
                            pointer.x < c.x,
                            pointer.x >= c.x,
                            pointer.y < c.y,
                            pointer.y >= c.y,
                        )
                    });
                ActiveGrab::FloatResize {
                    window: wid.to_owned(),
                    initial_rect: rect,
                    resize_left,
                    resize_right,
                    resize_top,
                    resize_bottom,
                }
            }
        });
    }

    let Placement::Tiled { node, .. } = rec.placement else {
        return None;
    };

    match kind {
        GestureKind::Move => Some(ActiveGrab::TiledDrag {
            window: wid.to_owned(),
            source_node: node,
            start_pos: pointer,
            drop_target: None,
            preview_rect: None,
        }),
        GestureKind::Resize => {
            let ws = state.workspaces.get(&ws_num)?;
            let oid = ws.assigned_output?;
            let usable = state.outputs.get(&oid)?.usable_rect;
            let rects = ws.tree.node_rects(usable);
            let win_rect = rects.get(&node).copied()?;
            let c = win_rect.center();
            let horiz = capture_divider(
                state,
                ws_num,
                node,
                Axis::Horizontal,
                pointer.x >= c.x,
                &rects,
            );
            let vert = capture_divider(
                state,
                ws_num,
                node,
                Axis::Vertical,
                pointer.y >= c.y,
                &rects,
            );
            if horiz.is_none() && vert.is_none() {
                return None;
            }
            Some(ActiveGrab::TiledResize {
                window: wid.to_owned(),
                horiz,
                vert,
            })
        }
    }
}

fn capture_divider(
    state: &DesktopState,
    ws_num: u32,
    start_node: NodeId,
    target_axis: Axis,
    positive_side: bool,
    rects: &std::collections::BTreeMap<NodeId, Rect>,
) -> Option<CapturedDivider> {
    let tree = &state.workspaces.get(&ws_num)?.tree;
    let mut cur = start_node;
    while let Some(pid) = tree.node(cur).and_then(|n| n.parent) {
        if let NodeKind::Split { axis, children } = &tree.nodes.get(&pid)?.kind
            && *axis == target_axis
            && let Some(pos) = children.iter().position(|c| c.node == cur)
        {
            let after_idx = if positive_side {
                (pos + 1 < children.len()).then_some(pos)
            } else {
                pos.checked_sub(1)
            };
            if let Some(idx) = after_idx {
                let sum_w: f64 = children.iter().map(|c| c.weight).sum();
                let parent_rect = rects.get(&pid).copied()?;
                return Some(CapturedDivider {
                    workspace: ws_num,
                    snap: DividerSnapshot {
                        parent: pid,
                        after_child: children[idx].node,
                        initial_w1: children[idx].weight,
                        initial_w2: children[idx + 1].weight,
                        initial_sum_w: sum_w,
                        parent_rect,
                    },
                });
            }
        }
        cur = pid;
    }
    None
}

pub fn update_grab(state: &mut DesktopState, grab: &mut ActiveGrab, dx: i32, dy: i32) -> bool {
    let target_wid = grab.target_window().to_owned();
    let Some(rec) = state.windows.get(&target_wid) else {
        return false;
    };
    if rec.is_stashed() || state.locked {
        return false;
    }

    match grab {
        ActiveGrab::FloatMove {
            window,
            initial_rect,
        } => {
            if !state.windows[window].is_floating() {
                return false;
            }
            let r = Rect::new(
                initial_rect.x + dx,
                initial_rect.y + dy,
                initial_rect.width,
                initial_rect.height,
            );
            state.windows.get_mut(window).unwrap().float_rect = Some(r);
            true
        }
        ActiveGrab::FloatResize {
            window,
            initial_rect,
            resize_left,
            resize_right,
            resize_top,
            resize_bottom,
        } => {
            if !state.windows[window].is_floating() {
                return false;
            }
            let mut x = initial_rect.x;
            let mut y = initial_rect.y;
            let mut w = initial_rect.width;
            let mut h = initial_rect.height;

            if *resize_left {
                let nx = (initial_rect.x + dx).min(initial_rect.right() - MIN_FLOAT_SIZE);
                w = initial_rect.right() - nx;
                x = nx;
            } else if *resize_right {
                w = (initial_rect.width + dx).max(MIN_FLOAT_SIZE);
            }
            if *resize_top {
                let ny = (initial_rect.y + dy).min(initial_rect.bottom() - MIN_FLOAT_SIZE);
                h = initial_rect.bottom() - ny;
                y = ny;
            } else if *resize_bottom {
                h = (initial_rect.height + dy).max(MIN_FLOAT_SIZE);
            }

            state.windows.get_mut(window).unwrap().float_rect = Some(Rect::new(x, y, w, h));
            true
        }
        ActiveGrab::TiledDrag {
            source_node,
            start_pos,
            drop_target,
            preview_rect,
            ..
        } => {
            if !matches!(state.windows[&target_wid].placement, Placement::Tiled { node, .. } if node == *source_node)
            {
                return false;
            }
            let p = Point {
                x: start_pos.x + dx,
                y: start_pos.y + dy,
            };
            let (dt, pr) = compute_drop_target(state, *source_node, p);
            *drop_target = dt;
            *preview_rect = pr;
            true
        }
        ActiveGrab::TiledResize { horiz, vert, .. } => {
            if !matches!(
                state.windows[&target_wid].placement,
                Placement::Tiled { .. }
            ) {
                return false;
            }
            if let Some(h) = horiz {
                let Some(ws) = state.workspaces.get_mut(&h.workspace) else {
                    return false;
                };
                if ws.tree.set_divider_from_snapshot(&h.snap, dx).is_err() {
                    return false;
                }
            }
            if let Some(v) = vert {
                let Some(ws) = state.workspaces.get_mut(&v.workspace) else {
                    return false;
                };
                if ws.tree.set_divider_from_snapshot(&v.snap, dy).is_err() {
                    return false;
                }
            }
            true
        }
    }
}

pub fn finish_grab(state: &mut DesktopState, grab: ActiveGrab) -> bool {
    match grab {
        ActiveGrab::TiledDrag {
            window,
            source_node,
            drop_target: Some(dt),
            ..
        } => {
            let Some(rec) = state.windows.get(&window) else {
                return false;
            };
            let Placement::Tiled {
                workspace: src_ws,
                node,
            } = rec.placement
            else {
                return false;
            };
            if node != source_node {
                return false;
            }
            match dt {
                DropTarget::Node {
                    target_ws,
                    target_node,
                    edge,
                } => state
                    .place_leaf_beside(src_ws, source_node, target_ws, target_node, edge)
                    .unwrap_or(false),
                DropTarget::EmptyOutput { output_id } => {
                    let Some(out) = state.outputs.get(&output_id) else {
                        return false;
                    };
                    let dest_ws = out.visible_workspace;
                    if state
                        .move_tiled_leaf_to_workspace(src_ws, source_node, dest_ws)
                        .is_ok()
                    {
                        state.focused_output = Some(output_id);
                        state.focus_window_direct(&window);
                        true
                    } else {
                        false
                    }
                }
            }
        }
        _ => false,
    }
}

pub fn cancel_grab(state: &mut DesktopState, grab: ActiveGrab) {
    if let ActiveGrab::TiledResize { horiz, vert, .. } = grab {
        for div in [horiz, vert].into_iter().flatten() {
            if let Some(ws) = state.workspaces.get_mut(&div.workspace) {
                let _ = ws.tree.set_divider_from_snapshot(&div.snap, 0);
            }
        }
    } else if let ActiveGrab::FloatMove {
        window,
        initial_rect,
    }
    | ActiveGrab::FloatResize {
        window,
        initial_rect,
        ..
    } = grab
        && let Some(rec) = state.windows.get_mut(&window)
        && rec.is_floating()
    {
        rec.float_rect = Some(initial_rect);
    }
    state.grab_active = false;
}

fn compute_drop_target(
    state: &DesktopState,
    source_node: NodeId,
    p: Point,
) -> (Option<DropTarget>, Option<Rect>) {
    let Some(out) = state
        .outputs
        .values()
        .find(|o| o.full_rect.contains_point(p))
    else {
        return (None, None);
    };
    let target_ws = out.visible_workspace;
    let Some(ws) = state.workspaces.get(&target_ws) else {
        return (None, None);
    };
    if ws.tree.is_empty() {
        return (
            Some(DropTarget::EmptyOutput { output_id: out.id }),
            Some(out.usable_rect),
        );
    }

    let rects = ws.tree.node_rects(out.usable_rect);
    for (nid, _) in ws.tree.leaves() {
        if nid == source_node {
            continue;
        }
        let Some(&r) = rects.get(&nid) else {
            continue;
        };
        if r.contains_point(p) {
            let edge = choose_drop_edge(r, p);
            let preview = edge_preview_rect(r, edge);
            return (
                Some(DropTarget::Node {
                    target_ws,
                    target_node: nid,
                    edge,
                }),
                Some(preview),
            );
        }
    }
    (None, None)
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
