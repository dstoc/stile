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

pub(crate) type ResizeSides = (bool, bool, bool, bool);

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
    Floating(Rect, Option<ResizeSides>),
    Reorder(NodeId, Point, Option<(DropTarget, Rect)>),
    Dividers([Option<DividerSnapshot>; 2]),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GrabEnd {
    Release,
    Cancel,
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

    pub fn update(&mut self, state: &mut DesktopState, dx: i32, dy: i32) -> Option<()> {
        if state.locked {
            return None;
        }
        let rec = state.windows.get_mut(&self.window)?;
        match (&mut self.gesture, &rec.placement) {
            (Gesture::Floating(initial, edges), Placement::Floating(..)) => {
                rec.float_rect = Some(drag_rect(*initial, *edges, dx, dy));
            }
            (Gesture::Reorder(source, start, target), Placement::Tiled(_, node))
                if source == node =>
            {
                let p = Point::new(start.x + dx, start.y + dy);
                *target = compute_drop_target(state, *source, p);
            }
            (Gesture::Dividers(captured), Placement::Tiled(..)) => {
                for (divider, delta) in captured.iter().zip([dx, dy]) {
                    if let Some(d) = divider {
                        state.layout.set_divider_from_snapshot(d, delta)?;
                    }
                }
            }
            _ => return None,
        }
        Some(())
    }

    pub fn end(self, state: &mut DesktopState, end: GrabEnd) -> Option<()> {
        if end == GrabEnd::Cancel {
            state.grab_active = false;
        }
        match (end, self.gesture) {
            (GrabEnd::Cancel, Gesture::Floating(initial, _)) => {
                state
                    .windows
                    .get_mut(&self.window)
                    .filter(|w| w.is_floating())?
                    .float_rect = Some(initial);
            }
            (GrabEnd::Cancel, Gesture::Dividers(axes)) => {
                for d in axes.iter().flatten() {
                    state.layout.restore_divider(d);
                }
            }
            (GrabEnd::Release, Gesture::Floating(initial, edges)) => {
                let rec = state
                    .windows
                    .get_mut(&self.window)
                    .filter(|w| w.is_floating())?;
                if let Some(dropped) = rec.float_rect.filter(|rect| *rect != initial) {
                    rec.placement_overridden = true;
                    if edges.is_none() {
                        state.finish_float_move(&self.window, initial, dropped);
                    }
                }
            }
            (GrabEnd::Release, Gesture::Reorder(source, _, Some((target, _)))) => {
                let Placement::Tiled(src, node) = state.windows.get(&self.window)?.placement else {
                    return None;
                };
                if node != source {
                    return None;
                }
                match target {
                    DropTarget::Tile(dst, anchor) => {
                        state.move_tile(&self.window, dst, Some(anchor))?;
                        if src != dst {
                            state.repair_focus_after_change();
                            state.prune_empty_workspaces();
                        }
                    }
                    DropTarget::EmptyOutput(id) => {
                        let dst = state.outputs.get(&id)?.visible_workspace;
                        if src != dst {
                            state.move_tile(&self.window, dst, None)?;
                        }
                        state.focused_output = Some(id);
                        state.focus_window_direct(&self.window);
                    }
                }
            }
            _ => return None,
        }
        Some(())
    }
}

pub fn begin_grab(
    state: &DesktopState,
    wid: &str,
    kind: GestureKind,
    pointer: Point,
    explicit_edges: Option<ResizeSides>,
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
            Gesture::Dividers(state.layout.dividers(node, usable, pointer)?)
        }
    };
    Some(ActiveGrab {
        window: wid.to_owned(),
        gesture,
    })
}

fn drag_rect(r: Rect, edges: Option<ResizeSides>, dx: i32, dy: i32) -> Rect {
    fn span(start: i32, size: i32, delta: i32, edges: Option<(bool, bool)>) -> (i32, i32) {
        match edges {
            None => (start + delta, size),
            Some((true, _)) => {
                let end = start + size;
                let pos = (start + delta).min(end - MIN_FLOAT_SIZE);
                (pos, end - pos)
            }
            Some((false, true)) => (start, (size + delta).max(MIN_FLOAT_SIZE)),
            Some((false, false)) => (start, size),
        }
    }
    let (x, w) = span(r.x, r.width, dx, edges.map(|(l, r, _, _)| (l, r)));
    let (y, h) = span(r.y, r.height, dy, edges.map(|(_, _, t, b)| (t, b)));
    Rect::new(x, y, w, h)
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
    let root = state.workspaces.get(&target_ws)?.tree;
    if root.is_none() {
        return Some((DropTarget::EmptyOutput(out.id), out.usable_rect));
    }
    let (node, _, rect) = state
        .layout
        .leaf_rects(root, out.usable_rect)
        .find(|(id, _, rect)| *id != source && rect.contains_point(p))?;
    let side = choose_drop_side(rect, p);
    let preview = side.map_or(rect, |(axis, after)| {
        let r = axis.orient(rect);
        let mid = r.width / 2;
        let (start, end) = if after { (mid, r.width) } else { (0, mid) };
        axis.orient(Rect::new(r.x + start, r.y, end - start, r.height))
    });
    let tile = TileDrop { node, side };
    Some((DropTarget::Tile(target_ws, tile), preview))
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
