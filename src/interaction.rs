use crate::command::{Axis, Point, Rect};
use crate::model::{DesktopState, Placement, WindowId};

const MIN_FLOAT_SIZE: i32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureKind {
    Move,
    Resize,
}

/// How one axis of a floating window responds to a drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragAxis {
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

#[derive(Debug, Clone, PartialEq)]
struct DropTarget {
    workspace: u32,
    before: Option<WindowId>,
    preview: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActiveGrab {
    window: WindowId,
    motion: Motion,
}

#[derive(Debug, Clone, PartialEq)]
enum Motion {
    Floating {
        initial: Rect,
        axes: [DragAxis; 2],
    },
    Reorder {
        start: Point,
        target: Option<DropTarget>,
    },
    Divider {
        workspace: u32,
        axis: Axis,
        fraction: f64,
        span: i32,
    },
}

impl ActiveGrab {
    pub fn target_window(&self) -> &str {
        &self.window
    }
    pub fn preview_rect(&self) -> Option<Rect> {
        match &self.motion {
            Motion::Reorder { target, .. } => target.as_ref().map(|t| t.preview),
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
    let rec = state.windows.get(wid)?;
    if state.locked || state.exclusive_layer_focus || rec.desired_fullscreen {
        return None;
    }
    let motion = match rec.placement {
        Placement::Stashed => return None,
        Placement::Floating { .. } => {
            let initial = rec.float_rect?;
            let axes = match (kind, explicit_edges) {
                (GestureKind::Move, _) => [DragAxis::Move; 2],
                (GestureKind::Resize, Some((l, r, t, b))) => {
                    [DragAxis::resize(l, r), DragAxis::resize(t, b)]
                }
                (GestureKind::Resize, None) => {
                    let center = initial.center();
                    [pointer.x < center.x, pointer.y < center.y].map(|start| {
                        if start {
                            DragAxis::Start
                        } else {
                            DragAxis::End
                        }
                    })
                }
            };
            Motion::Floating { initial, axes }
        }
        Placement::Tiled { .. } if kind == GestureKind::Move => Motion::Reorder {
            start: pointer,
            target: None,
        },
        Placement::Tiled { workspace } => {
            let ws = state.workspaces.get(&workspace)?;
            let usable = state.outputs.get(&ws.assigned_output?)?.usable_rect;
            let axis = ws.layout.axis;
            let span = match axis {
                Axis::Horizontal => usable.width,
                Axis::Vertical => usable.height,
            };
            if ws.layout.tiles.len() < 2 || span <= 0 {
                return None;
            }
            Motion::Divider {
                workspace,
                axis,
                fraction: ws.layout.fraction,
                span,
            }
        }
    };
    Some(ActiveGrab {
        window: wid.to_owned(),
        motion,
    })
}

pub fn update_grab(state: &mut DesktopState, grab: &mut ActiveGrab, dx: i32, dy: i32) -> bool {
    if state.locked {
        return false;
    }
    let Some(rec) = state.windows.get_mut(&grab.window) else {
        return false;
    };
    match (&mut grab.motion, &rec.placement) {
        (Motion::Floating { initial: r, axes }, Placement::Floating { .. }) => {
            let (x, w) = axes[0].apply(r.x, r.width, dx);
            let (y, h) = axes[1].apply(r.y, r.height, dy);
            rec.float_rect = Some(Rect::new(x, y, w, h));
        }
        (Motion::Reorder { start, target }, Placement::Tiled { .. }) => {
            let p = Point {
                x: start.x + dx,
                y: start.y + dy,
            };
            *target = drop_target(state, &grab.window, p);
        }
        (
            Motion::Divider {
                workspace,
                axis,
                fraction,
                span,
            },
            Placement::Tiled { workspace: current },
        ) if workspace == current => {
            let Some(ws) = state.workspaces.get_mut(workspace) else {
                return false;
            };
            if ws.layout.axis != *axis || ws.layout.tiles.len() < 2 {
                return false;
            }
            let delta = match axis {
                Axis::Horizontal => dx,
                Axis::Vertical => dy,
            };
            ws.layout
                .set_fraction(*fraction + f64::from(delta) / f64::from(*span));
        }
        _ => return false,
    }
    true
}

pub fn finish_grab(state: &mut DesktopState, grab: ActiveGrab) -> bool {
    let Motion::Reorder {
        target: Some(t), ..
    } = grab.motion
    else {
        return false;
    };
    if state.locked || !state.visible_workspaces().contains(&t.workspace) {
        return false;
    }
    let changed = state
        .place_tile(&grab.window, t.workspace, t.before.as_deref())
        .unwrap_or(false);
    if changed {
        state.focus_window_direct(&grab.window);
    }
    changed
}

pub fn cancel_grab(state: &mut DesktopState, grab: ActiveGrab) {
    match grab.motion {
        Motion::Floating { initial, .. } => {
            if let Some(rec) = state.windows.get_mut(&grab.window)
                && rec.is_floating()
            {
                rec.float_rect = Some(initial);
            }
        }
        Motion::Divider {
            workspace,
            axis,
            fraction,
            ..
        } => {
            if let Some(ws) = state.workspaces.get_mut(&workspace)
                && ws.layout.axis == axis
            {
                ws.layout.set_fraction(fraction);
            }
        }
        Motion::Reorder { .. } => {}
    }
    state.grab_active = false;
}

fn drop_target(state: &DesktopState, window: &str, p: Point) -> Option<DropTarget> {
    let out = state
        .outputs
        .values()
        .find(|o| o.full_rect.contains_point(p))?;
    let workspace = out.visible_workspace;
    let mut layout = state.workspaces.get(&workspace)?.layout.clone();
    let mut before = None;
    if !layout.tiles.is_empty() {
        let cells = layout.compute_layout(out.usable_rect);
        let pos = cells
            .iter()
            .position(|(wid, r)| wid != window && r.contains_point(p))?;
        let center = cells[pos].1.center();
        let stack_cell = pos > 0 && cells.len() > 2;
        let axis = if stack_cell {
            layout.axis.toggled()
        } else {
            layout.axis
        };
        let after = match axis {
            Axis::Horizontal => p.x >= center.x,
            Axis::Vertical => p.y >= center.y,
        };
        before = layout
            .tiles
            .iter()
            .skip(pos + usize::from(after))
            .find(|w| **w != window)
            .cloned();
    }
    layout.tiles.retain(|w| w != window);
    let insert = before
        .as_ref()
        .and_then(|w| layout.tiles.iter().position(|t| t == w))
        .unwrap_or(layout.tiles.len());
    layout.tiles.insert(insert, window.to_owned());
    let preview = layout
        .compute_layout(out.usable_rect)
        .into_iter()
        .find(|(w, _)| w == window)?
        .1;
    Some(DropTarget {
        workspace,
        before,
        preview,
    })
}
