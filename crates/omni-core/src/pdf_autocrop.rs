//! Auto-Crop Whitespace Margins (#597): the ink bounds of a page raster and
//! the crop box they imply.

use crate::pdf_edit::{CropBox, CropSelection};

/// Channel values at least this light count as blank paper.
const PAPER: u8 = 245;

/// The inked area of a four-byte-per-pixel raster as normalized
/// `[(left, top), (right, bottom)]`, or `None` for a blank page. Transparent
/// pixels are paper. One pixel of slack keeps antialiased edges.
pub fn ink_bounds(pixels: &[u8], width: usize, height: usize) -> Option<[(f64, f64); 2]> {
    let (mut l, mut t, mut r, mut b) = (width, height, 0, 0);
    for (y, row) in pixels
        .chunks_exact(width.max(1) * 4)
        .take(height)
        .enumerate()
    {
        for (x, p) in row.chunks_exact(4).enumerate() {
            if p[3] > 8 && p[..3].iter().any(|&c| c < PAPER) {
                (l, t) = (l.min(x), t.min(y));
                (r, b) = (r.max(x + 1), b.max(y + 1));
            }
        }
    }
    (l < r && t < b).then(|| {
        let x = |v: usize| v.min(width) as f64 / width as f64;
        let y = |v: usize| v.min(height) as f64 / height as f64;
        [
            (x(l.saturating_sub(1)), y(t.saturating_sub(1))),
            (x(r + 1), y(b + 1)),
        ]
    })
}

/// The `/CropBox` around `ink` (normalized on the displayed page), grown by
/// `padding` points and kept inside what showed before.
pub fn crop_around(ink: [(f64, f64); 2], visible: CropBox, quarters: u8, padding: f64) -> CropBox {
    let (l, b, r, t) = CropSelection::from_corners(ink)
        .bounds(visible, quarters)
        .points();
    CropBox::new((l - padding, b - padding, r + padding, t + padding))
        .and_then(|grown| grown.clipped(visible))
        .unwrap_or(visible)
}

/// A padding such as `12`, `12 pt` or `5 mm`, in points.
pub fn parse_padding(input: &str) -> Result<f64, String> {
    let text = input.trim().to_ascii_lowercase();
    let (number, unit) = match text.strip_suffix("mm") {
        Some(n) => (n, 72. / 25.4),
        None => (text.strip_suffix("pt").unwrap_or(&text), 1.),
    };
    number
        .trim()
        .parse::<f64>()
        .ok()
        .map(|n| n * unit)
        .filter(|p| (0.0..=720.).contains(p))
        .ok_or_else(|| "Enter a padding such as 12 pt or 5 mm".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ink_pads_without_leaving_the_page_and_follows_rotation() {
        let mut pixels = vec![255u8; 10 * 10 * 4];
        assert_eq!(ink_bounds(&pixels, 10, 10), None);
        pixels[(2 * 10 + 3) * 4] = 0;
        let ink = ink_bounds(&pixels, 10, 10).unwrap();
        assert_eq!(ink, [(0.2, 0.1), (0.5, 0.4)]);
        let page = CropBox::new((0., 0., 100., 200.)).unwrap();
        assert_eq!(
            crop_around(ink, page, 0, 0.).points(),
            (20., 120., 50., 180.)
        );
        assert_eq!(
            crop_around(ink, page, 0, 30.).points(),
            (0., 90., 80., 200.)
        );
        // Turned a quarter, the displayed top edge is the page's left edge.
        assert_eq!(
            crop_around(ink, page, 1, 0.).points(),
            (10., 40., 40., 100.)
        );
        assert_eq!(parse_padding("25.4 mm"), Ok(72.));
        assert!(parse_padding("-1").is_err());
    }
}
