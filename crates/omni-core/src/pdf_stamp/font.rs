//! Unicode text for stamps: a system TrueType face, shaped with rustybuzz and
//! embedded as a subset `Type0` font with a `ToUnicode` map.

use std::collections::BTreeMap;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use subsetter::GlyphRemapper;

/// What to install where the fonts do not come with the system.
const ALTERNATIVE: &str = if cfg!(target_os = "linux") {
    ", nor is a Liberation font in its place"
} else {
    ""
};
/// Covers scripts the styled faces lack.
const FALLBACK: &str = "Arial Unicode.ttf";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontFamily {
    #[default]
    Sans,
    Serif,
    Mono,
}

impl FontFamily {
    pub const ALL: [Self; 3] = [Self::Sans, Self::Serif, Self::Mono];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sans => "Sans",
            Self::Serif => "Serif",
            Self::Mono => "Mono",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontChoice {
    pub family: FontFamily,
    pub bold: bool,
    pub italic: bool,
}

impl FontChoice {
    fn file(self) -> String {
        let family = match self.family {
            FontFamily::Sans => "Arial",
            FontFamily::Serif => "Times New Roman",
            FontFamily::Mono => "Courier New",
        };
        let style = match (self.bold, self.italic) {
            (false, false) => "",
            (true, false) => " Bold",
            (false, true) => " Italic",
            (true, true) => " Bold Italic",
        };
        format!("{family}{style}.ttf")
    }
}

struct Face {
    file: String,
    data: Vec<u8>,
    id: ObjectId,
    glyphs: GlyphRemapper,
    /// New glyph id to the text it stands for.
    unicode: BTreeMap<u16, String>,
    /// New glyph id to advance in thousandths of the size.
    widths: BTreeMap<u16, i64>,
}

/// One shaped run, ready to draw.
pub struct Run {
    face: usize,
    /// Glyph id, x offset and y offset, in thousandths of the size.
    glyphs: Vec<(u16, f64, f64)>,
    /// In thousandths of the size.
    advance: f64,
    /// Ascender and descender, in thousandths of the size.
    ascent: f64,
    descent: f64,
}

impl Run {
    pub fn width(&self, size: f64) -> f64 {
        self.advance * size / 1000.
    }

    pub fn height(&self, size: f64) -> f64 {
        (self.ascent - self.descent) * size / 1000.
    }

    /// Operators drawing the run as one `TJ`, its box's bottom-left at the
    /// origin, so extraction reads it as one line at any page rotation.
    pub(crate) fn draw_joined(&self, fonts: &Fonts, size: f64) -> String {
        let widths = &fonts.0[self.face].widths;
        let mut ops = format!(
            "BT /{} {size:.3} Tf\n0 {:.3} Td [",
            fonts.name(self.face),
            -self.descent * size / 1000.
        );
        let mut pen = 0.;
        for &(glyph, dx, _) in &self.glyphs {
            if (pen - dx).abs() >= 0.5 {
                ops.push_str(&format!("{:.0}", pen - dx));
            }
            ops.push_str(&format!("<{glyph:04X}>"));
            pen = dx + widths.get(&glyph).copied().unwrap_or(0) as f64;
        }
        ops.push_str("] TJ\nET\n");
        ops
    }

    /// Operators drawing the run with its box's bottom-left at `(x, y)`.
    pub fn draw(&self, fonts: &Fonts, x: f64, y: f64, size: f64) -> String {
        let baseline = y - self.descent * size / 1000.;
        let mut ops = format!("BT /{} {size:.3} Tf\n", fonts.name(self.face));
        for &(glyph, dx, dy) in &self.glyphs {
            ops.push_str(&format!(
                "1 0 0 1 {:.3} {:.3} Tm <{glyph:04X}> Tj\n",
                x + dx * size / 1000.,
                baseline + dy * size / 1000.,
            ));
        }
        ops.push_str("ET\n");
        ops
    }
}

/// The faces one rewrite uses.
#[derive(Default)]
pub struct Fonts(Vec<Face>);

impl Fonts {
    fn name(&self, face: usize) -> String {
        // Named after its object, so a later rewrite of the same page never
        // takes over an earlier one's resource.
        format!("OmniF{}", self.0[face].id.0)
    }

    /// Resource names and objects for a page's `/Font` dictionary.
    pub fn resources(&self) -> Vec<(String, ObjectId)> {
        (0..self.0.len())
            .map(|i| (self.name(i), self.0[i].id))
            .collect()
    }

    fn face(&mut self, doc: &mut Document, file: &str) -> Result<usize, String> {
        if let Some(index) = self.0.iter().position(|f| f.file == file) {
            return Ok(index);
        }
        let data = crate::system_fonts::read(file)
            .ok_or_else(|| format!("The font {file} is not installed{ALTERNATIVE}"))?;
        self.0.push(Face {
            file: file.to_owned(),
            data,
            id: doc.new_object_id(),
            glyphs: GlyphRemapper::new(),
            unicode: BTreeMap::new(),
            widths: BTreeMap::new(),
        });
        Ok(self.0.len() - 1)
    }

    pub fn shape(
        &mut self,
        doc: &mut Document,
        choice: FontChoice,
        text: &str,
    ) -> Result<Run, String> {
        for file in [choice.file(), FALLBACK.to_owned()] {
            let index = self.face(doc, &file)?;
            if let Some(run) = shape_with(&mut self.0[index], index, text)? {
                return Ok(run);
            }
        }
        Err(format!("No installed font can draw “{text}”"))
    }

    /// Write every used face's subset into the document.
    pub fn embed(self, doc: &mut Document) -> Result<(), String> {
        for face in self.0 {
            embed_face(doc, face)?;
        }
        Ok(())
    }
}

/// `None` when the face lacks a glyph of `text`.
fn shape_with(face: &mut Face, index: usize, text: &str) -> Result<Option<Run>, String> {
    let shaper = rustybuzz::Face::from_slice(&face.data, 0).ok_or("Cannot read the font")?;
    let unit = 1000. / f64::from(shaper.units_per_em());
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.guess_segment_properties();
    let shaped = rustybuzz::shape(&shaper, &[], buffer);
    if shaped.glyph_infos().iter().any(|g| g.glyph_id == 0) {
        return Ok(None);
    }
    let mut starts: Vec<usize> = shaped
        .glyph_infos()
        .iter()
        .map(|g| g.cluster as usize)
        .collect();
    starts.sort_unstable();
    starts.dedup();
    let mut taken = std::collections::HashSet::new();
    let mut glyphs = Vec::new();
    let mut pen = 0.;
    for (info, position) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
        let old = u16::try_from(info.glyph_id).map_err(|_| "Unsupported font glyph")?;
        let new = face.glyphs.remap(old);
        let start = info.cluster as usize;
        if taken.insert(start) {
            let end = starts
                .iter()
                .copied()
                .find(|&s| s > start)
                .unwrap_or(text.len());
            face.unicode
                .entry(new)
                .or_insert_with(|| text[start..end].to_owned());
        }
        let advance = shaper
            .glyph_hor_advance(rustybuzz::ttf_parser::GlyphId(old))
            .unwrap_or(0);
        face.widths
            .insert(new, (f64::from(advance) * unit).round() as i64);
        glyphs.push((
            new,
            pen + f64::from(position.x_offset) * unit,
            f64::from(position.y_offset) * unit,
        ));
        pen += f64::from(position.x_advance) * unit;
    }
    Ok(Some(Run {
        face: index,
        glyphs,
        advance: pen,
        ascent: f64::from(shaper.ascender()) * unit,
        descent: f64::from(shaper.descender()) * unit,
    }))
}

fn compressed(doc: &mut Document, dict: Dictionary, content: Vec<u8>) -> ObjectId {
    let mut stream = Stream::new(dict, content);
    let _ = stream.compress();
    doc.add_object(stream)
}

fn embed_face(doc: &mut Document, face: Face) -> Result<(), String> {
    if face.widths.is_empty() {
        return Ok(());
    }
    let subset = subsetter::subset(&face.data, 0, &face.glyphs)
        .map_err(|_| format!("Cannot embed the font {}", face.file))?;
    let parsed =
        rustybuzz::ttf_parser::Face::parse(&face.data, 0).map_err(|_| "Cannot read the font")?;
    let unit = 1000. / f64::from(parsed.units_per_em());
    let scaled = |v: i16| Object::Integer((f64::from(v) * unit).round() as i64);
    let bbox = parsed.global_bounding_box();
    // A six-letter tag marks the font as a subset.
    let tag: String = (0..6u32)
        .map(|i| char::from(b'A' + ((face.id.0 as usize / 26usize.pow(i)) % 26) as u8))
        .collect();
    let base = format!(
        "{tag}+{}",
        face.file.trim_end_matches(".ttf").replace(' ', "")
    );
    let file = compressed(
        doc,
        dictionary! { "Length1" => subset.len() as i64 },
        subset,
    );
    let descriptor = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => base.as_str(),
        "Flags" => 4,
        "FontBBox" => vec![scaled(bbox.x_min), scaled(bbox.y_min), scaled(bbox.x_max), scaled(bbox.y_max)],
        "ItalicAngle" => 0,
        "Ascent" => scaled(parsed.ascender()),
        "Descent" => scaled(parsed.descender()),
        "CapHeight" => scaled(parsed.capital_height().unwrap_or_else(|| parsed.ascender())),
        "StemV" => 80,
        "FontFile2" => file,
    });
    let widths: Vec<Object> = face
        .widths
        .iter()
        .flat_map(|(&glyph, &width)| {
            [
                Object::Integer(glyph.into()),
                Object::Array(vec![width.into()]),
            ]
        })
        .collect();
    let descendant = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => base.as_str(),
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => descriptor,
        "W" => widths,
        "CIDToGIDMap" => "Identity",
    });
    let to_unicode = compressed(doc, Dictionary::new(), cmap(&face.unicode).into_bytes());
    doc.objects.insert(
        face.id,
        Object::Dictionary(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => base.as_str(),
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![descendant.into()],
            "ToUnicode" => to_unicode,
        }),
    );
    Ok(())
}

fn cmap(unicode: &BTreeMap<u16, String>) -> String {
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let entries: Vec<_> = unicode.iter().collect();
    for chunk in entries.chunks(100) {
        out.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (glyph, text) in chunk {
            let hex: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
            out.push_str(&format!("<{glyph:04X}> <{hex}>\n"));
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    out
}
