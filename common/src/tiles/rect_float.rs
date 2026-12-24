use crate::tiles::Area;

#[derive(Clone, Copy, Debug)]
pub struct RectFloat {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl RectFloat {
    pub fn new(rect: &Area) -> Self {
        Self {
            x: f64::from(rect.x),
            y: f64::from(rect.y),
            height: f64::from(rect.height),
            width: f64::from(rect.width),
        }
    }
    pub fn round(&self) -> Area {
        let rounded_x = self.x.round();
        let rounded_y = self.y.round();
        let mut rect = Area {
            x: rounded_x as u16,
            y: rounded_y as u16,
            width: ((self.x - rounded_x) + self.width).round() as u16,
            height: ((self.y - rounded_y) + self.height).round() as u16,
        };

        // fix rounding errors
        if (self.x + self.width).round() as u16 > rect.x + rect.width {
            rect.width += 1;
        }
        if (self.y + self.height).round() as u16 > rect.y + rect.height {
            rect.height += 1;
        }
        rect
    }
}

/// Proofs run by the Kani model checker (`make verify`).
#[cfg(kani)]
mod proofs {
    use super::RectFloat;

    /// A rectangle inside what a `u16` can name rounds to cells inside it too: no edge past the
    /// last, no sum that wraps, and each far edge the float's own to the nearest cell — which is
    /// what keeps neighbours that share an edge from overlapping or parting. Over every edge to
    /// a 256th of a cell; at any `f64` the solver did not finish, and `properties` samples them.
    #[kani::proof]
    fn rounding_keeps_the_far_edges() {
        let (x, width): (u32, u32) = (kani::any(), kani::any());
        kani::assume(x < 1 << 24 && width < 1 << 24 && x + width <= 65_535 << 8);
        let (x, width) = (f64::from(x) / 256.0, f64::from(width) / 256.0);
        // The two axes are the same arithmetic on their own fields: one is enough.
        let rect = RectFloat {
            x,
            y: 0.0,
            width,
            height: 0.0,
        }
        .round();
        assert!(rect.x == x.round() as u16);
        assert!(rect.x + rect.width == (x + width).round() as u16);
    }
}
