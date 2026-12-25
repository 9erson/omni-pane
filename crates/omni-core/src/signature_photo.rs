//! A signature from a photo (#444): dark ink on light paper becomes the same
//! vector strokes a drawn signature has, so it is stored, placed and baked
//! the same way. Everything happens in memory; the photo is never written.

use image::{DynamicImage, GrayImage, ImageDecoder as _, ImageReader};

use crate::pdf_signature::{MAX_SIGNATURE_STROKES, MAX_STROKE_POINTS, SignatureContent};

/// Longest side traced; larger photos are scaled down first.
const TRACE_SIDE: u32 = 600;
/// How much darker than its surroundings a pixel must be to count as ink.
const INK_CONTRAST: u64 = 30;
/// Radius of the neighbourhood that stands for the paper around a pixel.
const PAPER_RADIUS: usize = 20;
/// Traced runs shorter than this many pixels are paper grain.
const MIN_RUN: usize = 6;

type Run = Vec<(usize, usize)>;

/// Trace the signature in `bytes`. `None` when the photo is unreadable or
/// shows no ink.
pub fn ink_from_photo(bytes: &[u8]) -> Option<SignatureContent> {
    let mut decoder = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut photo = DynamicImage::from_decoder(decoder).ok()?;
    photo.apply_orientation(orientation);
    if photo.width().max(photo.height()) > TRACE_SIDE {
        photo = photo.resize(
            TRACE_SIDE,
            TRACE_SIDE,
            image::imageops::FilterType::Triangle,
        );
    }
    let gray = photo.to_luma8();
    let (width, height) = (gray.width() as usize, gray.height() as usize);
    let mut ink = threshold(&gray);
    thin(&mut ink, width, height);
    let mut runs = trace(ink, width, height);
    runs.retain(|run| run.len() >= MIN_RUN);
    runs.sort_by_key(|run| std::cmp::Reverse(run.len()));
    runs.truncate(MAX_SIGNATURE_STROKES);

    let points = || runs.iter().flatten().copied();
    let min_x = points().map(|p| p.0).min()?;
    let max_x = points().map(|p| p.0).max()?;
    let min_y = points().map(|p| p.1).min()?;
    let max_y = points().map(|p| p.1).max()?;
    let margin = (max_x - min_x).max(max_y - min_y) as f64 * 0.02 + 1.;
    let span_x = (max_x - min_x) as f64 + 2. * margin;
    let span_y = (max_y - min_y) as f64 + 2. * margin;
    let strokes = runs
        .iter()
        .map(|run| {
            // Every third pixel keeps curves and drops pixel stair steps.
            let step = run.len().div_ceil(MAX_STROKE_POINTS - 1).max(3);
            run.iter()
                .step_by(step)
                .chain(run.last())
                .map(|&(x, y)| {
                    (
                        ((x - min_x) as f64 + margin) / span_x,
                        ((y - min_y) as f64 + margin) / span_y,
                    )
                })
                .collect()
        })
        .collect();
    Some(SignatureContent::Ink {
        strokes,
        aspect: span_x / span_y,
    })
}

/// Ink pixels: clearly darker than the local mean, so uneven lighting across
/// a phone photo does not read as ink.
fn threshold(gray: &GrayImage) -> Vec<bool> {
    let (width, height) = (gray.width() as usize, gray.height() as usize);
    // Summed-area table with a zero top row and left column.
    let mut sums = vec![0u64; (width + 1) * (height + 1)];
    for y in 0..height {
        let mut row = 0;
        for x in 0..width {
            row += u64::from(gray.as_raw()[y * width + x]);
            sums[(y + 1) * (width + 1) + x + 1] = sums[y * (width + 1) + x + 1] + row;
        }
    }
    let at = |x: usize, y: usize| sums[y * (width + 1) + x];
    (0..width * height)
        .map(|i| {
            let (x, y) = (i % width, i / width);
            let (left, top) = (
                x.saturating_sub(PAPER_RADIUS),
                y.saturating_sub(PAPER_RADIUS),
            );
            let (right, bottom) = (
                (x + PAPER_RADIUS + 1).min(width),
                (y + PAPER_RADIUS + 1).min(height),
            );
            let area = ((right - left) * (bottom - top)) as u64;
            let total = at(right, bottom) + at(left, top) - at(right, top) - at(left, bottom);
            (u64::from(gray.as_raw()[i]) + INK_CONTRAST) * area < total
        })
        .collect()
}

/// Zhang–Suen thinning: reduce ink to one-pixel centre lines.
fn thin(ink: &mut [bool], width: usize, height: usize) {
    if width < 3 || height < 3 {
        return;
    }
    loop {
        let mut changed = false;
        for pass in 0..2 {
            let mut remove = Vec::new();
            for y in 1..height - 1 {
                for x in 1..width - 1 {
                    let i = y * width + x;
                    if !ink[i] {
                        continue;
                    }
                    // Clockwise from north.
                    let p = [
                        ink[i - width],
                        ink[i - width + 1],
                        ink[i + 1],
                        ink[i + width + 1],
                        ink[i + width],
                        ink[i + width - 1],
                        ink[i - 1],
                        ink[i - width - 1],
                    ];
                    let neighbours = p.iter().filter(|on| **on).count();
                    let crossings = (0..8).filter(|&n| !p[n] && p[(n + 1) % 8]).count();
                    let open = if pass == 0 {
                        !(p[0] && p[2] && p[4]) && !(p[2] && p[4] && p[6])
                    } else {
                        !(p[0] && p[2] && p[6]) && !(p[0] && p[4] && p[6])
                    };
                    if (2..=6).contains(&neighbours) && crossings == 1 && open {
                        remove.push(i);
                    }
                }
            }
            changed |= !remove.is_empty();
            for i in remove {
                ink[i] = false;
            }
        }
        if !changed {
            return;
        }
    }
}

/// Walk the centre lines into runs, starting at loose ends first so an open
/// stroke stays in one piece.
fn trace(mut ink: Vec<bool>, width: usize, height: usize) -> Vec<Run> {
    let neighbours = |ink: &[bool], i: usize| {
        let (x, y) = ((i % width) as isize, (i / width) as isize);
        // Straight steps before diagonal ones, so corners are not skipped.
        [
            (1, 0),
            (0, 1),
            (-1, 0),
            (0, -1),
            (1, 1),
            (-1, 1),
            (-1, -1),
            (1, -1),
        ]
        .into_iter()
        .filter_map(|(dx, dy)| {
            let (x, y) = (x + dx, y + dy);
            (x >= 0 && y >= 0 && (x as usize) < width && (y as usize) < height)
                .then(|| y as usize * width + x as usize)
        })
        .filter(|&n| ink[n])
        .collect::<Vec<_>>()
    };
    let ends: Vec<usize> = (0..ink.len())
        .filter(|&i| ink[i] && neighbours(&ink, i).len() == 1)
        .collect();
    let mut runs = Vec::new();
    for start in ends.into_iter().chain(0..ink.len()) {
        if !ink[start] {
            continue;
        }
        let mut run = Vec::new();
        let mut at = Some(start);
        while let Some(i) = at {
            ink[i] = false;
            run.push((i % width, i / width));
            at = neighbours(&ink, i).first().copied();
        }
        runs.push(run);
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thick dark bar on paper whose brightness falls off to the right.
    fn photo(bar: bool) -> Vec<u8> {
        let image = GrayImage::from_fn(200, 100, |x, y| {
            let paper = 240 - (x / 2) as u8;
            let on = bar && (20..180).contains(&x) && (47..53).contains(&y);
            image::Luma([if on { 20 } else { paper }])
        });
        let mut bytes = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn a_photographed_stroke_becomes_one_wide_vector_line() {
        let Some(SignatureContent::Ink { strokes, aspect }) = ink_from_photo(&photo(true)) else {
            panic!("the bar is ink");
        };
        assert_eq!(strokes.len(), 1);
        assert!(aspect > 8., "wide and flat: {aspect}");
        let xs: Vec<f64> = strokes[0].iter().map(|p| p.0).collect();
        assert!(xs.iter().copied().fold(1., f64::min) < 0.1);
        assert!(xs.iter().copied().fold(0., f64::max) > 0.9);
    }

    #[test]
    fn unevenly_lit_blank_paper_and_junk_hold_no_signature() {
        assert_eq!(ink_from_photo(&photo(false)), None);
        assert_eq!(ink_from_photo(b"not a photo"), None);
    }
}
