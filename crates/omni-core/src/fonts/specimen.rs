//! Draws specimen text from a face's own outlines, so a previewed font is
//! never installed or registered with the system.

use image::{Rgba, RgbaImage};
use rustybuzz::ttf_parser::{GlyphId, OutlineBuilder};
use tiny_skia::{FillRule, Paint, Path, PathBuilder, Pixmap, Transform};

pub const DEFAULT_PREVIEW: &str = "The quick brown fox jumps over the lazy dog 0123456789";
pub const MAX_PREVIEW_CHARS: usize = 200;
/// Point sizes of the waterfall.
pub const SIZE_LADDER: [u32; 7] = [12, 18, 24, 32, 48, 64, 96];
/// Characters per character-set page: 8 rows of 12.
pub const CHARSET_PAGE: usize = 96;
const COLUMNS: usize = 12;
/// Device pixels per logical pixel.
const SCALE: f32 = 2.0;
const PADDING: f32 = 16.0;

pub fn charset_pages(characters: &[char]) -> usize {
    characters.len().div_ceil(CHARSET_PAGE).max(1)
}

#[derive(Default)]
struct Outline(PathBuilder);

impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

fn outline(face: &rustybuzz::Face<'_>, glyph: GlyphId) -> Option<Path> {
    let mut builder = Outline::default();
    face.outline_glyph(glyph, &mut builder)?;
    builder.0.finish()
}

/// Shape `text` and fill it with its baseline at `(x, y)` in device pixels.
fn draw(pixmap: &mut Pixmap, face: &rustybuzz::Face<'_>, text: &str, size: f32, x: f32, y: f32) {
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.guess_segment_properties();
    let shaped = rustybuzz::shape(face, &[], buffer);
    let scale = size / face.units_per_em() as f32;
    let mut paint = Paint::default();
    paint.set_color_rgba8(20, 20, 20, 255);
    paint.anti_alias = true;
    let (mut pen_x, mut pen_y) = (x, y);
    for (info, position) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
        if pen_x > pixmap.width() as f32 {
            break;
        }
        if let Some(path) = outline(face, GlyphId(info.glyph_id as u16)) {
            let place = Transform::from_row(
                scale,
                0.0,
                0.0,
                -scale,
                pen_x + position.x_offset as f32 * scale,
                pen_y - position.y_offset as f32 * scale,
            );
            pixmap.fill_path(&path, &paint, FillRule::Winding, place, None);
        }
        pen_x += position.x_advance as f32 * scale;
        pen_y -= position.y_advance as f32 * scale;
    }
}

fn canvas(width: f32, height: f32) -> Result<Pixmap, String> {
    let mut pixmap = Pixmap::new(width as u32, height as u32).ok_or("Cannot draw the specimen")?;
    pixmap.fill(tiny_skia::Color::WHITE);
    Ok(pixmap)
}

fn image(pixmap: &Pixmap) -> RgbaImage {
    // The canvas is opaque, so premultiplied and straight alpha agree.
    RgbaImage::from_fn(pixmap.width(), pixmap.height(), |x, y| {
        let pixel = pixmap.pixels()[(y * pixmap.width() + x) as usize];
        Rgba([pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()])
    })
}

fn face(sfnt: &[u8], index: u32) -> Result<rustybuzz::Face<'_>, String> {
    rustybuzz::Face::from_slice(sfnt, index).ok_or_else(|| "Invalid font".into())
}

/// `text` set at every size of the ladder, `width` logical pixels wide.
pub fn render_waterfall(
    sfnt: &[u8],
    index: u32,
    text: &str,
    width: u32,
) -> Result<RgbaImage, String> {
    let face = face(sfnt, index)?;
    let text: String = text.chars().take(MAX_PREVIEW_CHARS).collect();
    let text = if text.trim().is_empty() {
        DEFAULT_PREVIEW
    } else {
        &text
    };
    let line = |size: u32| size as f32 * 1.5;
    let height: f32 = SIZE_LADDER.iter().map(|&s| line(s)).sum::<f32>() + PADDING * 2.0;
    let mut pixmap = canvas(width as f32 * SCALE, height * SCALE)?;
    let mut top = PADDING;
    for size in SIZE_LADDER {
        draw(
            &mut pixmap,
            &face,
            text,
            size as f32 * SCALE,
            PADDING * SCALE,
            (top + size as f32 * 1.1) * SCALE,
        );
        top += line(size);
    }
    Ok(image(&pixmap))
}

/// One page of the character set as a grid.
pub fn render_charset(
    sfnt: &[u8],
    index: u32,
    characters: &[char],
    page: usize,
    width: u32,
) -> Result<RgbaImage, String> {
    let face = face(sfnt, index)?;
    let shown: Vec<char> = characters
        .chunks(CHARSET_PAGE)
        .nth(page)
        .unwrap_or_default()
        .to_vec();
    let cell = (width as f32 - PADDING * 2.0) / COLUMNS as f32;
    let rows = shown.len().div_ceil(COLUMNS).max(1);
    let mut pixmap = canvas(
        width as f32 * SCALE,
        (rows as f32 * cell + PADDING * 2.0) * SCALE,
    )?;
    let size = cell * 0.55 * SCALE;
    let scale = size / face.units_per_em() as f32;
    for (i, c) in shown.iter().enumerate() {
        let advance = face
            .glyph_index(*c)
            .and_then(|g| face.glyph_hor_advance(g))
            .unwrap_or(0) as f32
            * scale;
        let left = (PADDING + (i % COLUMNS) as f32 * cell) * SCALE;
        let top = (PADDING + (i / COLUMNS) as f32 * cell) * SCALE;
        draw(
            &mut pixmap,
            &face,
            &c.to_string(),
            size,
            left + (cell * SCALE - advance) / 2.0,
            top + cell * 0.7 * SCALE,
        );
    }
    Ok(image(&pixmap))
}
