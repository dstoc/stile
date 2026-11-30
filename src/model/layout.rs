use super::WindowId;
use crate::command::{Axis, Rect};

#[derive(Debug, Clone, PartialEq)]
pub struct FlatLayout {
    pub tiles: Vec<WindowId>,
    pub axis: Axis,
    pub fraction: f64,
}

impl Default for FlatLayout {
    fn default() -> Self {
        Self {
            tiles: Vec::new(),
            axis: Axis::Horizontal,
            fraction: 0.5,
        }
    }
}

impl FlatLayout {
    pub fn set_fraction(&mut self, value: f64) {
        if value.is_finite() {
            self.fraction = value.clamp(0.05, 0.95);
        }
    }

    pub fn compute_layout(&self, area: Rect) -> Vec<(WindowId, Rect)> {
        let stack = self.tiles.len().saturating_sub(1);
        let (primary, cross) = match self.axis {
            Axis::Horizontal => (area.width, area.height),
            Axis::Vertical => (area.height, area.width),
        };
        let divider = if stack == 0 {
            primary
        } else {
            (f64::from(primary) * self.fraction).round() as i32
        };
        self.tiles
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let (start, end, offset, extent) = if i == 0 {
                    (0, cross, 0, divider)
                } else {
                    let boundary = |n: usize| (i64::from(cross) * n as i64 / stack as i64) as i32;
                    (boundary(i - 1), boundary(i), divider, primary - divider)
                };
                let rect = match self.axis {
                    Axis::Horizontal => {
                        Rect::new(area.x + offset, area.y + start, extent, end - start)
                    }
                    Axis::Vertical => {
                        Rect::new(area.x + start, area.y + offset, end - start, extent)
                    }
                };
                (id.clone(), rect)
            })
            .collect()
    }
}
