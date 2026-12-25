//! Page-relative layout. "Visual" coordinates are what the reader sees: the
//! visible box after `/Rotate`, origin bottom-left, in points.

use crate::watermark::{Anchor, Placement};

/// Most repeats a tiled mosaic draws on one page.
const MAX_TILES: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageFrame {
    /// Visible box `[left, bottom, right, top]` in PDF user space.
    pub bounds: [f64; 4],
    /// Clockwise quarter turns of `/Rotate`.
    pub quarters: u8,
}

impl PageFrame {
    /// Width and height as displayed.
    pub fn visual_size(self) -> (f64, f64) {
        let [l, b, r, t] = self.bounds;
        if self.quarters % 2 == 0 {
            (r - l, t - b)
        } else {
            (t - b, r - l)
        }
    }

    /// The `cm` matrix taking visual coordinates to PDF user space.
    pub fn matrix(self) -> [f64; 6] {
        let [l, b, r, t] = self.bounds;
        match self.quarters % 4 {
            0 => [1., 0., 0., 1., l, b],
            1 => [0., 1., -1., 0., r, b],
            2 => [-1., 0., 0., -1., r, t],
            _ => [0., -1., 1., 0., l, t],
        }
    }

    /// A visual point in PDF user space.
    pub fn to_user(self, (x, y): (f64, f64)) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.matrix();
        (a * x + c * y + e, b * x + d * y + f)
    }
}

/// Where one repeat of a mark sits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    /// Centre of the mark, visual coordinates.
    pub center: (f64, f64),
}

/// The box a `size` mark covers once turned `degrees`.
fn turned((w, h): (f64, f64), degrees: f64) -> (f64, f64) {
    let (sin, cos) = degrees.to_radians().sin_cos();
    (w * cos.abs() + h * sin.abs(), w * sin.abs() + h * cos.abs())
}

/// Centres of a `size` mark, turned `degrees`, on a `page` of that size.
/// `margin` offsets anchored marks from the edges.
pub fn place(
    page: (f64, f64),
    size: (f64, f64),
    degrees: f64,
    placement: Placement,
    margin: f64,
) -> Vec<Placed> {
    let (width, height) = turned(size, degrees);
    match placement {
        Placement::Anchor(anchor) => {
            let index = Anchor::ALL.iter().position(|a| *a == anchor).unwrap_or(4);
            let along = |slot: usize, page: f64, mark: f64| match slot {
                0 => margin + mark / 2.,
                1 => page / 2.,
                _ => page - margin - mark / 2.,
            };
            let x = along(index % 3, page.0, width);
            // Rows run top to bottom; visual y runs bottom to top.
            let y = along(2 - index / 3, page.1, height);
            vec![Placed { center: (x, y) }]
        }
        Placement::Tile { spacing } => {
            let step = (
                (width + f64::from(spacing)).max(8.),
                (height + f64::from(spacing)).max(8.),
            );
            let mut placed = Vec::new();
            let mut y = page.1 - height / 2. - f64::from(spacing) / 2.;
            let mut shift = 0.;
            while y + height / 2. > 0. && placed.len() < MAX_TILES {
                let mut x = shift - step.0 + width / 2.;
                while x - width / 2. < page.0 && placed.len() < MAX_TILES {
                    if x + width / 2. > 0. {
                        placed.push(Placed { center: (x, y) });
                    }
                    x += step.0;
                }
                y -= step.1;
                shift = (shift + step.0 / 2.) % step.0;
            }
            placed
        }
    }
}
