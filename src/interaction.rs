use crate::command::{Axis, Point, Rect};
use crate::model::navigation::TileDrop;
use crate::model::tree::{DividerSnapshot, NodeId, WindowId};
use crate::model::{DesktopState, OutputId, Placement};

const MIN_FLOAT_SIZE: i32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureKind {
    Move,
    Resize,
}

type Edges = (bool, bool, bool, bool);

#[derive(Debug, Clone, PartialEq, Eq)]
enum DropTarget {
    Tile(u32, TileDrop),
    EmptyOutput(OutputId),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActiveGrab {
    window: WindowId,
    gesture: Gesture,
}

#[derive(Debug, Clone, PartialEq)]
enum Gesture {
    Floating(Rect, Option<Edges>),
    Reorder(NodeId, Point, Option<(DropTarget, Rect)>),
    Dividers(u32, [Option<DividerSnapshot>; 2]),
}

impl ActiveGrab {
    pub fn target_window(&self) -> &str {
        &self.window
    }

    pub fn preview_rect(&self) -> Option<Rect> {
        match self.gesture {
            Gesture::Reorder(_, _, Some((_, rect))) => Some(rect),
            _ => None,
        }
    }
}

pub fn begin_grab(
    state: &DesktopState,
    wid: &str,
    kind: GestureKind,
    pointer: Point,
    explicit_edges: Option<Edges>,
) -> Option<ActiveGrab> {
    let rec = state.windows.get(wid)?;
    if state.locked || state.exclusive_layer_focus || rec.desired_fullscreen {
        return None;
    }
    let gesture = match rec.placement {
        Placement::Stashed => return None,
        Placement::Floating(..) => {
            let initial = rec.float_rect?;
            let edges = (kind == GestureKind::Resize).then(|| {
                explicit_edges.unwrap_or_else(|| {
                    let center = initial.center();
                    let left = pointer.x < center.x;
                    let top = pointer.y < center.y;
                    (left, !left, top, !top)
                })
            });
            Gesture::Floating(initial, edges)
        }
        Placement::Tiled(_, node) if kind == GestureKind::Move => {
            Gesture::Reorder(node, pointer, None)
        }
        Placement::Tiled(workspace, node) => {
            let ws = state.workspaces.get(&workspace)?;
            let usable = state.outputs.get(&ws.assigned_output?)?.usable_rect;
            Gesture::Dividers(workspace, ws.tree.dividers(node, usable, pointer)?)
        }
    };
    Some(ActiveGrab {
        window: wid.to_owned(),
        gesture,
    })
}

pub fn update_grab(state: &mut DesktopState, grab: &mut ActiveGrab, dx: i32, dy: i32) -> bool {
    if state.locked {
        return false;
    }
    let Some(rec) = state.windows.get_mut(&grab.window) else {
        return false;
    };
    match (&mut grab.gesture, &rec.placement) {
        (Gesture::Floating(initial, edges), Placement::Floating(..)) => {
            rec.float_rect = Some(drag_rect(*initial, *edges, dx, dy));
        }
        (Gesture::Reorder(source, start, target), Placement::Tiled(_, node)) if source == node => {
            let p = Point {
                x: start.x + dx,
                y: start.y + dy,
            };
            *target = compute_drop_target(state, *source, p);
        }
        (Gesture::Dividers(workspace, captured), Placement::Tiled(..)) => {
            let Some(ws) = state.workspaces.get_mut(workspace) else {
                return false;
            };
            return captured.iter().zip([dx, dy]).all(|(divider, delta)| {
                divider
                    .as_ref()
                    .is_none_or(|d| ws.tree.set_divider_from_snapshot(d, delta).is_some())
            });
        }
        _ => return false,
    }
    true
}

fn drag_rect(r: Rect, edges: Option<Edges>, dx: i32, dy: i32) -> Rect {
    let Some((left, right, top, bottom)) = edges else {
        return Rect {
            x: r.x + dx,
            y: r.y + dy,
            ..r
        };
    };
    fn resize(start: i32, size: i32, delta: i32, near: bool, far: bool) -> (i32, i32) {
        if near {
            let end = start + size;
            let new_start = (start + delta).min(end - MIN_FLOAT_SIZE);
            (new_start, end - new_start)
        } else if far {
            (start, (size + delta).max(MIN_FLOAT_SIZE))
        } else {
            (start, size)
        }
    }
    let (x, w) = resize(r.x, r.width, dx, left, right);
    let (y, h) = resize(r.y, r.height, dy, top, bottom);
    Rect::new(x, y, w, h)
}

pub fn finish_grab(state: &mut DesktopState, grab: ActiveGrab) -> bool {
    let Gesture::Reorder(source, _, Some((target, _))) = grab.gesture else {
        return false;
    };
    let Some(Placement::Tiled(workspace, node)) =
        state.windows.get(&grab.window).map(|r| &r.placement)
    else {
        return false;
    };
    let src = *workspace;
    if *node != source {
        return false;
    }
    let (dst, anchor) = match target {
        DropTarget::Tile(ws, tile) => (ws, Some(tile)),
        DropTarget::EmptyOutput(id) => {
            let Some(out) = state.outputs.get(&id) else {
                return false;
            };
            (out.visible_workspace, None)
        }
    };
    let Ok(changed) = state.move_tile(src, source, dst, anchor) else {
        return false;
    };
    if let DropTarget::EmptyOutput(id) = target {
        state.focused_output = Some(id);
        state.focus_window_direct(&grab.window);
        return true;
    }
    if changed && src != dst {
        state.repair_focus_after_change();
        state.prune_empty_workspaces();
    }
    changed
}

pub fn cancel_grab(state: &mut DesktopState, grab: ActiveGrab) {
    match grab.gesture {
        Gesture::Dividers(workspace, captured) => {
            if let Some(ws) = state.workspaces.get_mut(&workspace) {
                for d in captured.iter().flatten() {
                    let _ = ws.tree.set_divider_from_snapshot(d, 0);
                }
            }
        }
        Gesture::Floating(initial, _) => {
            if let Some(r) = state.windows.get_mut(&grab.window)
                && r.is_floating()
            {
                r.float_rect = Some(initial);
            }
        }
        Gesture::Reorder(..) => {}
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
        return Some((DropTarget::EmptyOutput(out.id), out.usable_rect));
    }
    let (target_node, _, rect) = tree
        .leaf_rects(out.usable_rect)
        .find(|(id, _, rect)| *id != source && rect.contains_point(p))?;
    let side = choose_drop_side(rect, p);
    let preview = side.map_or(rect, |(axis, after)| {
        let mut r = axis.orient(rect);
        let half = r.width / 2;
        if after {
            r.x += half;
            r.width -= half;
        } else {
            r.width = half;
        }
        axis.orient(r)
    });
    Some((
        DropTarget::Tile(
            target_ws,
            TileDrop {
                node: target_node,
                side,
            },
        ),
        preview,
    ))
}

fn choose_drop_side(rect: Rect, pointer: Point) -> Option<(Axis, bool)> {
    let rx = f64::from(pointer.x - rect.x) / f64::from(rect.width.max(1));
    let ry = f64::from(pointer.y - rect.y) / f64::from(rect.height.max(1));
    if (0.25..=0.75).contains(&rx) && (0.25..=0.75).contains(&ry) {
        return None;
    }
    let sides = [
        (rx, Axis::Horizontal, false),
        (1.0 - rx, Axis::Horizontal, true),
        (ry, Axis::Vertical, false),
        (1.0 - ry, Axis::Vertical, true),
    ];
    let nearest = rx.min(1.0 - rx).min(ry).min(1.0 - ry);
    sides
        .into_iter()
        .find(|(d, _, _)| (nearest - d).abs() < 1e-9)
        .map(|(_, axis, after)| (axis, after))
}
