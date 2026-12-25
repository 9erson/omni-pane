//! Read-only face metadata.

use super::{FontContainer, container, to_sfnt};
use ttf_parser::{Face, name_id};

#[derive(Clone, Debug, PartialEq)]
pub struct FontAxis {
    pub tag: String,
    pub min: f32,
    pub default: f32,
    pub max: f32,
}

/// What the viewer and Inspector show for one face.
#[derive(Clone, Debug, PartialEq)]
pub struct FontInfo {
    pub container: FontContainer,
    pub faces: u32,
    pub family: String,
    pub style: String,
    pub weight: u16,
    pub version: String,
    pub copyright: String,
    pub license: String,
    pub license_url: String,
    pub designer: String,
    pub glyphs: u16,
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    /// OpenType layout feature tags from GSUB and GPOS, sorted.
    pub features: Vec<String>,
    pub axes: Vec<FontAxis>,
    /// Mapped Unicode code points, sorted.
    pub characters: Vec<char>,
}

/// One name record, preferring the English Unicode entry.
pub(super) fn name(face: &Face<'_>, id: u16) -> Option<String> {
    let mut fallback = None;
    for record in face.names() {
        if record.name_id != id {
            continue;
        }
        let Some(text) = record.to_string().filter(|t| !t.is_empty()) else {
            continue;
        };
        if record.language() == ttf_parser::Language::English_UnitedStates {
            return Some(text);
        }
        fallback.get_or_insert(text);
    }
    fallback
}

/// Inspect face `index` of the font in `bytes`.
pub fn inspect(bytes: &[u8], index: u32) -> Result<FontInfo, String> {
    let container = container(bytes).ok_or("Not a font file")?;
    let sfnt = to_sfnt(bytes)?;
    let faces = ttf_parser::fonts_in_collection(&sfnt).unwrap_or(1);
    let face = Face::parse(&sfnt, index).map_err(|e| format!("Invalid font: {e}"))?;
    let pick = |ids: &[u16]| {
        ids.iter()
            .find_map(|&id| name(&face, id))
            .unwrap_or_default()
    };
    let mut features: Vec<String> = [face.tables().gsub, face.tables().gpos]
        .into_iter()
        .flatten()
        .flat_map(|table| table.features.into_iter())
        .map(|feature| feature.tag.to_string())
        .collect();
    features.sort();
    features.dedup();
    let axes = face
        .variation_axes()
        .into_iter()
        .map(|a| FontAxis {
            tag: a.tag.to_string(),
            min: a.min_value,
            default: a.def_value,
            max: a.max_value,
        })
        .collect();
    let mut characters = Vec::new();
    if let Some(cmap) = face.tables().cmap {
        for table in cmap.subtables {
            if !table.is_unicode() {
                continue;
            }
            table.codepoints(|point| {
                // A hostile cmap may repeat ranges; there are only this many
                // code points to list.
                if characters.len() < 0x22_0000
                    && let Some(c) = char::from_u32(point)
                    && !c.is_control()
                    && table.glyph_index(point).is_some_and(|g| g.0 != 0)
                {
                    characters.push(c);
                }
            });
        }
    }
    characters.sort_unstable();
    characters.dedup();
    Ok(FontInfo {
        container,
        faces,
        family: pick(&[name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY]),
        style: pick(&[name_id::TYPOGRAPHIC_SUBFAMILY, name_id::SUBFAMILY]),
        weight: face.weight().to_number(),
        version: pick(&[name_id::VERSION]),
        copyright: pick(&[name_id::COPYRIGHT_NOTICE]),
        license: pick(&[name_id::LICENSE]),
        license_url: pick(&[name_id::LICENSE_URL]),
        designer: pick(&[name_id::DESIGNER]),
        glyphs: face.number_of_glyphs(),
        units_per_em: face.units_per_em(),
        ascender: face.ascender(),
        descender: face.descender(),
        features,
        axes,
        characters,
    })
}

impl FontInfo {
    /// Labelled rows for the Inspector; absent values are omitted.
    pub fn rows(&self) -> Vec<(String, String)> {
        let axes = self
            .axes
            .iter()
            .map(|a| format!("{} {}–{} (default {})", a.tag, a.min, a.max, a.default))
            .collect::<Vec<_>>()
            .join(", ");
        let faces = if self.faces > 1 {
            self.faces.to_string()
        } else {
            String::new()
        };
        [
            ("Format", self.container.label().to_owned()),
            ("Family", self.family.clone()),
            ("Style", self.style.clone()),
            ("Weight", self.weight.to_string()),
            ("Version", self.version.clone()),
            ("Designer", self.designer.clone()),
            ("Copyright", self.copyright.clone()),
            ("License", self.license.clone()),
            ("License URL", self.license_url.clone()),
            ("Faces", faces),
            ("Glyphs", self.glyphs.to_string()),
            ("Characters", self.characters.len().to_string()),
            ("Units per em", self.units_per_em.to_string()),
            ("Ascender", self.ascender.to_string()),
            ("Descender", self.descender.to_string()),
            ("Features", self.features.join(", ")),
            ("Variable axes", axes),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(label, value)| (label.to_owned(), value))
        .collect()
    }
}
