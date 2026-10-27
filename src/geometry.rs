//! Stage coordinates are logical; document coordinates are image pixels.
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn from_points(a: Point, b: Point) -> Self {
        Self {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            width: (a.x - b.x).abs(),
            height: (a.y - b.y).abs(),
        }
    }

    pub fn contains(self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.x + self.width && p.y < self.y + self.height
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        (right > x && bottom > y).then_some(Self {
            x,
            y,
            width: right - x,
            height: bottom - y,
        })
    }

    pub fn to_pixels(
        self,
        origin: Point,
        scale: f64,
        width: u32,
        height: u32,
    ) -> Option<(u32, u32, u32, u32)> {
        if !scale.is_finite()
            || scale <= 0.0
            || ![self.x, self.y, self.width, self.height, origin.x, origin.y]
                .iter()
                .all(|v| v.is_finite())
        {
            return None;
        }
        let left = ((self.x - origin.x) * scale)
            .round()
            .clamp(0.0, width as f64) as u32;
        let top = ((self.y - origin.y) * scale)
            .round()
            .clamp(0.0, height as f64) as u32;
        let right = ((self.x + self.width - origin.x) * scale)
            .round()
            .clamp(0.0, width as f64) as u32;
        let bottom = ((self.y + self.height - origin.y) * scale)
            .round()
            .clamp(0.0, height as f64) as u32;
        (right > left && bottom > top).then_some((
            left,
            top,
            right.saturating_sub(left),
            bottom.saturating_sub(top),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_scale_rounds_edges_without_losing_a_pixel() {
        let rect = Rect {
            x: -99.4,
            y: 0.0,
            width: 60.0,
            height: 60.0,
        };
        assert_eq!(
            rect.to_pixels(Point { x: -100.0, y: 0.0 }, 5.0 / 3.0, 400, 200),
            Some((1, 0, 100, 100))
        );
    }
    #[test]
    fn rejects_invalid_or_empty_crops() {
        assert_eq!(
            Rect::default().to_pixels(Point::default(), 1.0, 10, 10),
            None
        );
        assert_eq!(
            Rect {
                width: 1.0,
                height: 1.0,
                ..Rect::default()
            }
            .to_pixels(Point::default(), f64::NAN, 10, 10),
            None
        );
    }
}
