//! Embedding the simple fonts a document only names. Widths come from the
//! embedded program; a substitute whose metrics differ is refused.

use std::path::Path;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use super::{FontResolver, name_of, resolve};

/// Fonts whose glyphs `StandardEncoding` places above ASCII, and the two ASCII
/// codes where it differs from `WinAnsiEncoding`.
const STANDARD: &[(u8, &str, char)] = &[
    (39, "quoteright", '’'),
    (96, "quoteleft", '‘'),
    (161, "exclamdown", '¡'),
    (162, "cent", '¢'),
    (163, "sterling", '£'),
    (164, "fraction", '⁄'),
    (165, "yen", '¥'),
    (166, "florin", 'ƒ'),
    (167, "section", '§'),
    (168, "currency", '¤'),
    (169, "quotesingle", '\''),
    (170, "quotedblleft", '“'),
    (171, "guillemotleft", '«'),
    (172, "guilsinglleft", '‹'),
    (173, "guilsinglright", '›'),
    (174, "fi", 'ﬁ'),
    (175, "fl", 'ﬂ'),
    (177, "endash", '–'),
    (178, "dagger", '†'),
    (179, "daggerdbl", '‡'),
    (180, "periodcentered", '·'),
    (182, "paragraph", '¶'),
    (183, "bullet", '•'),
    (184, "quotesinglbase", '‚'),
    (185, "quotedblbase", '„'),
    (186, "quotedblright", '”'),
    (187, "guillemotright", '»'),
    (188, "ellipsis", '…'),
    (189, "perthousand", '‰'),
    (191, "questiondown", '¿'),
    (208, "emdash", '—'),
    (225, "AE", 'Æ'),
    (227, "ordfeminine", 'ª'),
    (233, "Oslash", 'Ø'),
    (234, "OE", 'Œ'),
    (235, "ordmasculine", 'º'),
    (241, "ae", 'æ'),
    (245, "dotlessi", 'ı'),
    (249, "oslash", 'ø'),
    (250, "oe", 'œ'),
    (251, "germandbls", 'ß'),
];

fn win_ansi(code: u8) -> Option<char> {
    const HIGH: &str = "€\0‚ƒ„…†‡ˆ‰Š‹Œ\0Ž\0\0‘’“”•–—˜™š›œ\0žŸ";
    match code {
        32..=126 | 160..=255 => Some(char::from(code)),
        128..=159 => HIGH
            .chars()
            .nth(usize::from(code - 128))
            .filter(|&c| c != '\0'),
        _ => None,
    }
}

fn named(name: &[u8]) -> Option<char> {
    if let [c] = name {
        return Some(char::from(*c));
    }
    if name == b"space" {
        return Some(' ');
    }
    STANDARD
        .iter()
        .find(|(_, n, _)| n.as_bytes() == name)
        .map(|&(_, _, c)| c)
}

/// The family and style a base font name asks for.
fn request(base: &str) -> (String, bool, bool) {
    let base = base.split_once('+').map_or(base, |(_, rest)| rest);
    let lower: String = base
        .to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let bold = lower.contains("bold");
    let italic = lower.contains("italic") || lower.contains("oblique");
    let mut family = lower;
    for word in [
        "bold", "italic", "oblique", "regular", "roman", "psmt", "mt",
    ] {
        family = family.replace(word, "");
    }
    family = family.trim_end_matches("ps").to_owned();
    (family, bold, italic)
}

/// Metric-compatible faces macOS ships for the standard PDF families, else a
/// file named exactly like the font.
pub fn system_font(base: &str) -> Option<(String, Vec<u8>)> {
    let (family, bold, italic) = request(base);
    let known = match family.as_str() {
        "helvetica" | "arial" => Some("Arial"),
        "times" | "timesnew" => Some("Times New Roman"),
        "courier" | "couriernew" => Some("Courier New"),
        _ => None,
    };
    let file = match known {
        Some(face) => {
            let style = match (bold, italic) {
                (true, true) => " Bold Italic",
                (true, false) => " Bold",
                (false, true) => " Italic",
                (false, false) => "",
            };
            format!("{face}{style}")
        }
        None => {
            let base = base.split_once('+').map_or(base, |(_, rest)| rest);
            base.replace(['-', ','], " ").replace('/', "")
        }
    };
    ["/System/Library/Fonts/Supplemental", "/Library/Fonts"]
        .iter()
        .find_map(|dir| std::fs::read(Path::new(dir).join(format!("{file}.ttf"))).ok())
        .map(|bytes| (known.map_or(file.clone(), str::to_owned), bytes))
}

fn descriptor<'a>(doc: &'a Document, font: &'a Dictionary) -> Option<&'a Dictionary> {
    resolve(doc, font.get(b"FontDescriptor").ok()?)
        .as_dict()
        .ok()
}

/// Whether the font program travels with the document. A `Type0` font is as
/// embedded as its descendant, which is checked itself.
pub(super) fn embedded(doc: &Document, font: &Dictionary) -> bool {
    matches!(name_of(font, b"Subtype"), Some(b"Type0" | b"Type3"))
        || descriptor(doc, font).is_some_and(|d| {
            [&b"FontFile"[..], b"FontFile2", b"FontFile3"]
                .iter()
                .any(|key| d.has(key))
        })
}

pub(super) fn is_font(dict: &Dictionary) -> bool {
    name_of(dict, b"Type") == Some(b"Font")
}

/// Characters by code under the font's encoding, with the differences from
/// `WinAnsiEncoding` to write.
type Codes = (Vec<Option<char>>, Vec<Object>);

fn encoding(doc: &Document, font: &Dictionary) -> Result<Codes, String> {
    let entry = font.get(b"Encoding").ok().map(|e| resolve(doc, e));
    let (base, differences) = match entry {
        None => (None, None),
        Some(Object::Name(name)) => (Some(name.as_slice()), None),
        Some(Object::Dictionary(d)) => (
            name_of(d, b"BaseEncoding"),
            d.get(b"Differences")
                .ok()
                .and_then(|v| resolve(doc, v).as_array().ok()),
        ),
        Some(_) => return Err("an unreadable encoding".into()),
    };
    let mut codes: Vec<Option<char>> = (0..=255).map(win_ansi).collect();
    let mut changed = std::collections::BTreeMap::new();
    match base {
        Some(b"WinAnsiEncoding") => {}
        None | Some(b"StandardEncoding") => {
            for code in &mut codes[127..] {
                *code = None;
            }
            for &(code, name, c) in STANDARD {
                codes[usize::from(code)] = Some(c);
                changed.insert(code, name.as_bytes().to_vec());
            }
        }
        Some(_) => return Err("an encoding other than WinAnsi or Standard".into()),
    }
    let mut at = 0u8;
    for item in differences.into_iter().flatten() {
        match item {
            Object::Integer(code) => at = u8::try_from(*code).map_err(|_| "a bad encoding")?,
            Object::Name(name) => {
                codes[usize::from(at)] = Some(named(name).ok_or("a custom encoding")?);
                changed.insert(at, name.clone());
                at = at.saturating_add(1);
            }
            _ => {}
        }
    }
    let differences = changed
        .into_iter()
        .flat_map(|(code, name)| [Object::Integer(code.into()), Object::Name(name)])
        .collect();
    Ok((codes, differences))
}

/// Swap one named-only font for an embedded TrueType face.
fn replace(
    doc: &mut Document,
    id: ObjectId,
    resolver: &FontResolver<'_>,
) -> Result<String, String> {
    let font = doc.get_dictionary(id).map_err(|e| e.to_string())?.clone();
    let base =
        String::from_utf8_lossy(name_of(&font, b"BaseFont").unwrap_or(b"unnamed")).into_owned();
    let fail = |why: &str| format!("Cannot embed {base}: {why}");
    if !matches!(
        name_of(&font, b"Subtype"),
        Some(b"Type1" | b"TrueType" | b"MMType1")
    ) {
        return Err(fail(
            "only simple Type 1 and TrueType fonts can be substituted",
        ));
    }
    let symbolic = descriptor(doc, &font)
        .and_then(|d| d.get(b"Flags").and_then(Object::as_i64).ok())
        .is_some_and(|flags| flags & 4 != 0);
    if symbolic || base.contains("Symbol") || base.contains("Dingbats") {
        return Err(fail("it is a symbol font"));
    }
    let (family, bytes) = resolver(&base).ok_or_else(|| fail("no matching font on this Mac"))?;
    let face =
        ttf_parser::Face::parse(&bytes, 0).map_err(|_| fail("the system font is unreadable"))?;
    // fsType 2: the licence forbids embedding.
    if face
        .tables()
        .os2
        .is_some_and(|os2| os2.permissions() == Some(ttf_parser::Permissions::Restricted))
    {
        return Err(fail("its licence forbids embedding"));
    }
    let (codes, differences) =
        encoding(doc, &font).map_err(|why| fail(&format!("it uses {why}")))?;
    let scale = 1000.0 / f32::from(face.units_per_em());
    let units = |v: f32| (v * scale).round() as i64;
    let first = font.get(b"FirstChar").and_then(Object::as_i64).unwrap_or(0);
    let old: Option<Vec<f32>> = font
        .get(b"Widths")
        .ok()
        .and_then(|w| resolve(doc, w).as_array().ok())
        .map(|w| {
            w.iter()
                .map(|v| resolve(doc, v).as_float().unwrap_or(0.0))
                .collect()
        });
    let widths: Vec<i64> = (32..=255u16)
        .map(|code| {
            codes[usize::from(code)]
                .and_then(|c| face.glyph_index(c))
                .and_then(|g| face.glyph_hor_advance(g))
                .map_or(0, |w| units(f32::from(w)))
        })
        .collect();
    let differ = old.iter().flatten().enumerate().any(|(i, &was)| {
        let code = first + i as i64;
        was > 0.0
            && (32..=255).contains(&code)
            && (widths[(code - 32) as usize] > 0)
            && (widths[(code - 32) as usize] as f32 - was).abs() > 10.0
    });
    if differ {
        return Err(fail("no installed font has the same metrics"));
    }
    let style = request(&base);
    let postscript = format!(
        "{}{}{}",
        family.replace(' ', ""),
        if style.1 { "-Bold" } else { "" },
        if style.2 { "Italic" } else { "" }
    );
    let mut program = Stream::new(
        dictionary! { "Length1" => bytes.len() as i64 },
        bytes.clone(),
    );
    program.compress().map_err(|e| e.to_string())?;
    let program = doc.add_object(program);
    let bbox = face.global_bounding_box();
    let flags = 32 | i64::from(face.is_monospaced()) | (i64::from(style.2) << 6);
    let descriptor = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => postscript.as_str(),
        "Flags" => flags,
        "FontBBox" => [bbox.x_min, bbox.y_min, bbox.x_max, bbox.y_max]
            .map(|v| Object::Integer(units(f32::from(v))))
            .to_vec(),
        "ItalicAngle" => face.italic_angle(),
        "Ascent" => units(f32::from(face.ascender())),
        "Descent" => units(f32::from(face.descender())),
        "CapHeight" => units(f32::from(face.capital_height().unwrap_or(face.ascender()))),
        "StemV" => if style.1 { 120 } else { 80 },
        "FontFile2" => program,
    });
    let encoding: Object = if differences.is_empty() {
        "WinAnsiEncoding".into()
    } else {
        dictionary! {
            "Type" => "Encoding",
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => differences,
        }
        .into()
    };
    let mut new = dictionary! {
        "Type" => "Font",
        "Subtype" => "TrueType",
        "BaseFont" => postscript.as_str(),
        "FirstChar" => 32,
        "LastChar" => 255,
        "Widths" => widths.into_iter().map(Object::Integer).collect::<Vec<_>>(),
        "FontDescriptor" => descriptor,
        "Encoding" => encoding,
    };
    if let Ok(unicode) = font.get(b"ToUnicode") {
        new.set("ToUnicode", unicode.clone());
    }
    doc.objects.insert(id, new.into());
    let shown = base.split_once('+').map_or(base.as_str(), |(_, rest)| rest);
    Ok(format!("{shown} (from {family})"))
}

/// Embed every font that needs it, or name all that cannot be.
pub(super) fn embed(
    doc: &mut Document,
    resolver: &FontResolver<'_>,
) -> Result<Vec<String>, String> {
    let missing: Vec<ObjectId> = doc
        .objects
        .iter()
        .filter_map(|(id, object)| {
            let dict = object.as_dict().ok()?;
            (is_font(dict) && !embedded(doc, dict)).then_some(*id)
        })
        .collect();
    let (mut done, mut failures) = (Vec::new(), Vec::new());
    for id in missing {
        match replace(doc, id, resolver) {
            Ok(name) => done.push(name),
            Err(reason) => failures.push(reason),
        }
    }
    // CIDFontType2 must say how CIDs map to glyphs; subset lists are optional
    // and must be exact when present.
    for object in doc.objects.values_mut() {
        if let Object::Dictionary(dict) = object {
            if name_of(dict, b"Subtype") == Some(b"CIDFontType2") && !dict.has(b"CIDToGIDMap") {
                dict.set("CIDToGIDMap", "Identity");
            }
            dict.remove(b"CIDSet");
            dict.remove(b"CharSet");
        }
    }
    if failures.is_empty() {
        done.sort();
        done.dedup();
        Ok(done)
    } else {
        failures.sort();
        failures.dedup();
        Err(failures.join("; "))
    }
}
