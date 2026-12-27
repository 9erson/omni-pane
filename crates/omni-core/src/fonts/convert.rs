//! SFNT <-> WOFF <-> WOFF2 wrapping, EOT, and the optional engine steps.

use super::{FontContainer, MAX_FONT_BYTES, container, read};
use crate::convert::{FormatId, OptionSchema, OptionValue, OptionValues, ValidationError};
use crate::tools::{ToolId, ToolLimits, ToolRegistry};
use std::borrow::Cow;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

const INVALID: &str = "Invalid font";

fn be16(bytes: &[u8], at: usize) -> Result<u16, String> {
    bytes
        .get(at..at + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .ok_or_else(|| INVALID.into())
}

fn be32(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| INVALID.into())
}

fn round4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

fn woff1_tables_size(bytes: &[u8]) -> Result<u64, String> {
    let count = usize::from(be16(bytes, 12)?);
    (0..count).try_fold(0u64, |total, i| {
        Ok(total + u64::from(be32(bytes, 44 + i * 20 + 12)?))
    })
}

/// The SFNT inside `bytes`: itself for TTF/OTF/TTC, unwrapped for WOFF/WOFF2.
pub fn to_sfnt(bytes: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    let kind = container(bytes).ok_or("Not a font file")?;
    if !matches!(kind, FontContainer::Woff | FontContainer::Woff2) {
        return Ok(Cow::Borrowed(bytes));
    }
    // Both headers declare the unpacked size at the same offset.
    // WOFF1 inflates every table to its own declared size, whatever the total.
    let tables = match kind {
        FontContainer::Woff => woff1_tables_size(bytes)?,
        _ => 0,
    };
    if u64::from(be32(bytes, 16)?).max(tables) > MAX_FONT_BYTES {
        return Err("This web font expands to more than 64 MB".into());
    }
    // The decoder reads untrusted offsets; a panic is just a bad file.
    let decoded = crate::crash::caught(std::panic::catch_unwind(|| match kind {
        FontContainer::Woff => wuff::decompress_woff1(bytes),
        _ => wuff::decompress_woff2(bytes),
    }))
    .map_err(|_| INVALID)?
    .map_err(|_| format!("Invalid {} data", kind.label()))?;
    if decoded.len() as u64 > MAX_FONT_BYTES {
        return Err("This web font expands to more than 64 MB".into());
    }
    Ok(Cow::Owned(decoded))
}

/// `(tag, checksum, data)` for each table of a single-face SFNT, in tag order.
pub fn sfnt_tables(sfnt: &[u8]) -> Result<Vec<([u8; 4], u32, &[u8])>, String> {
    if !matches!(
        container(sfnt),
        Some(FontContainer::TrueType | FontContainer::OpenTypeCff)
    ) {
        return Err("Font collections cannot be converted; extract one face first".into());
    }
    let count = usize::from(be16(sfnt, 4)?);
    let mut tables = Vec::with_capacity(count.min(256));
    let mut total = 0u64;
    for i in 0..count {
        let at = 12 + i * 16;
        let tag = be32(sfnt, at)?.to_be_bytes();
        let checksum = be32(sfnt, at + 4)?;
        let offset = be32(sfnt, at + 8)? as usize;
        let length = be32(sfnt, at + 12)? as usize;
        let data = offset
            .checked_add(length)
            .and_then(|end| sfnt.get(offset..end))
            .ok_or(INVALID)?;
        total += length as u64;
        // Overlapping entries must not multiply the output.
        if total > MAX_FONT_BYTES {
            return Err(INVALID.into());
        }
        tables.push((tag, checksum, data));
    }
    if tables.is_empty() {
        return Err(INVALID.into());
    }
    tables.sort_by_key(|t| t.0);
    Ok(tables)
}

fn sfnt_size(tables: &[([u8; 4], u32, &[u8])]) -> u32 {
    (12 + tables.len() * 16 + tables.iter().map(|t| round4(t.2.len())).sum::<usize>()) as u32
}

fn head_revision(tables: &[([u8; 4], u32, &[u8])]) -> [u8; 4] {
    tables
        .iter()
        .find(|t| &t.0 == b"head")
        .and_then(|t| t.2.get(4..8))
        .map_or([0; 4], |b| [b[0], b[1], b[2], b[3]])
}

fn encode_woff(sfnt: &[u8]) -> Result<Vec<u8>, String> {
    let tables = sfnt_tables(sfnt)?;
    let mut directory = Vec::new();
    let mut body = Vec::new();
    let start = 44 + tables.len() * 20;
    for &(tag, checksum, data) in &tables {
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        zlib.write_all(data).map_err(|e| e.to_string())?;
        let packed = zlib.finish().map_err(|e| e.to_string())?;
        // The format stores a table as-is when compression does not help.
        let stored = if packed.len() < data.len() {
            packed.as_slice()
        } else {
            data
        };
        directory.extend(tag);
        for value in [
            (start + body.len()) as u32,
            stored.len() as u32,
            data.len() as u32,
            checksum,
        ] {
            directory.extend(value.to_be_bytes());
        }
        body.extend_from_slice(stored);
        body.resize(round4(body.len()), 0);
    }
    let mut out = b"wOFF".to_vec();
    out.extend_from_slice(&sfnt[..4]);
    out.extend(((start + body.len()) as u32).to_be_bytes());
    out.extend((tables.len() as u16).to_be_bytes());
    out.extend([0, 0]);
    out.extend(sfnt_size(&tables).to_be_bytes());
    out.extend(head_revision(&tables));
    out.extend([0; 20]); // no metadata or private block
    out.extend(directory);
    out.extend(body);
    Ok(out)
}

/// The WOFF2 specification's table of one-byte tag codes.
const KNOWN_TAGS: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm",
    b"glyf", b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern",
    b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC",
    b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar",
    b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty",
    b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat",
    b"Gloc", b"Feat", b"Sill",
];

fn base128(out: &mut Vec<u8>, value: u32) {
    let digits = (1..5).find(|&n| value < 1 << (7 * n)).unwrap_or(5);
    for i in (0..digits).rev() {
        let byte = ((value >> (7 * i)) & 0x7F) as u8;
        out.push(if i > 0 { byte | 0x80 } else { byte });
    }
}

/// WOFF2 with every table stored untransformed, so it unwraps to the same
/// bytes.
fn encode_woff2(sfnt: &[u8]) -> Result<Vec<u8>, String> {
    let mut tables = sfnt_tables(sfnt)?;
    // `loca` directly follows `glyf`, as the format asks.
    if let Some(at) = tables.iter().position(|t| &t.0 == b"loca") {
        let loca = tables.remove(at);
        let after = tables.iter().position(|t| &t.0 == b"glyf");
        tables.insert(after.map_or(at, |i| i + 1), loca);
    }
    let mut directory = Vec::new();
    let mut plain = Vec::new();
    for &(tag, _, data) in &tables {
        let index = KNOWN_TAGS.iter().position(|&known| known == &tag);
        // Version 3 is the null transform for glyf and loca; 0 for the rest.
        let version: u8 = if matches!(&tag, b"glyf" | b"loca") {
            3
        } else {
            0
        };
        directory.push((version << 6) | index.unwrap_or(63) as u8);
        if index.is_none() {
            directory.extend(tag);
        }
        base128(&mut directory, data.len() as u32);
        plain.extend_from_slice(data);
    }
    let mut packed = Vec::new();
    {
        // Quality 9: close to the smallest output at a fraction of the time.
        let mut writer = brotli::CompressorWriter::new(&mut packed, 4096, 9, 22);
        writer.write_all(&plain).map_err(|e| e.to_string())?;
    }
    let length = round4(48 + directory.len() + packed.len());
    let mut out = b"wOF2".to_vec();
    out.extend_from_slice(&sfnt[..4]);
    out.extend((length as u32).to_be_bytes());
    out.extend((tables.len() as u16).to_be_bytes());
    out.extend([0, 0]);
    out.extend(sfnt_size(&tables).to_be_bytes());
    out.extend((packed.len() as u32).to_be_bytes());
    out.extend(head_revision(&tables));
    out.extend([0; 20]);
    out.extend(directory);
    out.extend(packed);
    out.resize(length, 0);
    Ok(out)
}

/// An Embedded OpenType (version 2.1, uncompressed) wrapper around a
/// TrueType-outline SFNT.
pub fn encode_eot(sfnt: &[u8]) -> Result<Vec<u8>, String> {
    if container(sfnt) != Some(FontContainer::TrueType) {
        return Err("EOT needs TrueType outlines".into());
    }
    let tables = sfnt_tables(sfnt)?;
    let table = |tag: &[u8; 4]| tables.iter().find(|t| &t.0 == tag).map_or(&[][..], |t| t.2);
    let os2 = table(b"OS/2");
    let at = |i: usize| be32(os2, i).unwrap_or(0);
    let weight = u32::from(be16(os2, 4).unwrap_or(400));
    let italic = be16(os2, 62).unwrap_or(0) & 1;
    let fs_type = be16(os2, 8).unwrap_or(0);
    let panose: [u8; 10] = os2
        .get(32..42)
        .and_then(|b| b.try_into().ok())
        .unwrap_or_default();
    let face = ttf_parser::Face::parse(sfnt, 0).map_err(|_| INVALID)?;
    let name = |id| super::info::name(&face, id).unwrap_or_default();

    let mut body = Vec::new();
    body.extend((sfnt.len() as u32).to_le_bytes());
    body.extend(0x0002_0001u32.to_le_bytes());
    body.extend(0u32.to_le_bytes()); // flags
    body.extend(panose);
    body.extend([1, u8::from(italic == 1)]); // DEFAULT_CHARSET, italic
    body.extend(weight.to_le_bytes());
    body.extend(fs_type.to_le_bytes());
    body.extend(0x504Cu16.to_le_bytes());
    // Unicode ranges, code page ranges, then the head checksum adjustment.
    for value in [at(42), at(46), at(50), at(54), at(78), at(82)] {
        body.extend(value.to_le_bytes());
    }
    body.extend(be32(table(b"head"), 8).unwrap_or(0).to_le_bytes());
    body.extend([0; 16]);
    use ttf_parser::name_id as id;
    for text in [
        name(id::FAMILY),
        name(id::SUBFAMILY),
        name(id::VERSION),
        name(id::FULL_NAME),
        String::new(), // root string: not bound to a site
    ] {
        body.extend([0, 0]);
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        body.extend((utf16.len() as u16).to_le_bytes());
        body.extend(utf16);
    }
    body.extend_from_slice(sfnt);
    let mut out = ((body.len() + 4) as u32).to_le_bytes().to_vec();
    out.extend(body);
    Ok(out)
}

/// Wrap or unwrap without touching the tables. The outline kind must already
/// match a `.ttf` or `.otf` target.
pub fn convert(bytes: &[u8], target: FormatId) -> Result<Vec<u8>, String> {
    let sfnt = to_sfnt(bytes)?;
    wrap(&sfnt, target)
}

fn wrap(sfnt: &[u8], target: FormatId) -> Result<Vec<u8>, String> {
    // Also rejects collections.
    sfnt_tables(sfnt)?;
    let outlines = container(sfnt);
    match target {
        FormatId::Woff => encode_woff(sfnt),
        FormatId::Woff2 => encode_woff2(sfnt),
        FormatId::Eot => encode_eot(sfnt),
        FormatId::Ttf if outlines == Some(FontContainer::TrueType) => Ok(sfnt.to_vec()),
        FormatId::Otf if outlines == Some(FontContainer::OpenTypeCff) => Ok(sfnt.to_vec()),
        FormatId::Ttf => Err("This font has CFF outlines; save it as OTF".into()),
        FormatId::Otf => Err("This font has TrueType outlines; save it as TTF".into()),
        _ => Err(format!("{} is not a font format", target.label())),
    }
}

/// Unicode-range presets offered by the subsetting routes.
pub const SUBSET_CHOICES: &[(&str, &str)] = &[
    ("latin", "Latin"),
    ("basic", "Basic Latin (ASCII)"),
    ("latin-ext", "Latin Extended"),
    ("custom", "Custom Ranges"),
];
const LATIN: &str = "U+0000-00FF,U+0131,U+0152-0153,U+02BB-02BC,U+02C6,U+02DA,U+02DC,\
                     U+2000-206F,U+20AC,U+2122,U+2191,U+2193,U+2212,U+2215,U+FEFF,U+FFFD";

/// Parse `U+0020-007E, U+20AC` into inclusive code point ranges.
pub fn parse_unicode_ranges(text: &str) -> Result<Vec<(u32, u32)>, String> {
    let mut ranges = Vec::new();
    for part in text.split(',').map(str::trim) {
        let bad = || format!("'{part}' is not a Unicode range like U+0020-007E");
        let hex = part
            .strip_prefix("U+")
            .or_else(|| part.strip_prefix("u+"))
            .ok_or_else(bad)?;
        let (start, end) = hex.split_once('-').unwrap_or((hex, hex));
        let point = |s: &str| {
            (!s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(s, 16).ok())
                .flatten()
                .filter(|&v| v <= 0x10FFFF)
        };
        match (point(start), point(end)) {
            (Some(a), Some(b)) if a <= b => ranges.push((a, b)),
            _ => return Err(bad()),
        }
    }
    Ok(ranges)
}

/// The `--unicodes` argument for a subsetting route, or `None` when the
/// values ask for no subsetting.
pub fn subset_unicodes(values: &OptionValues) -> Result<Option<String>, String> {
    let Some(choice) = values.get("subset").and_then(OptionValue::as_choice) else {
        return Ok(None);
    };
    let ranges = match choice {
        "basic" => "U+0020-007E".to_owned(),
        "latin" => LATIN.to_owned(),
        "latin-ext" => format!("{LATIN},U+0100-024F,U+0259,U+1E00-1EFF,U+2C60-2C7F,U+A720-A7FF"),
        _ => values
            .get("unicodes")
            .and_then(OptionValue::as_text)
            .unwrap_or_default()
            .to_owned(),
    };
    let parsed = parse_unicode_ranges(&ranges)?;
    Ok(Some(
        parsed
            .iter()
            .map(|(a, b)| format!("U+{a:04X}-{b:04X}"))
            .collect::<Vec<_>>()
            .join(","),
    ))
}

/// Custom ranges that do not parse block the form.
pub fn bounds_errors(schema: &OptionSchema, values: &OptionValues) -> Vec<ValidationError> {
    let custom = values.get("subset").and_then(OptionValue::as_choice) == Some("custom");
    if !custom || !schema.fields.iter().any(|f| f.key == "unicodes") {
        return Vec::new();
    }
    match subset_unicodes(values) {
        Ok(_) => Vec::new(),
        Err(message) => vec![ValidationError {
            key: "unicodes",
            message,
        }],
    }
}

const LIMITS: ToolLimits = ToolLimits {
    timeout: Duration::from_secs(120),
    max_output_bytes: MAX_FONT_BYTES,
};

/// Convert the font at `source` into the not yet existing `staged` file,
/// running engines only for subsetting, outline changes and EOT. `staged`
/// must sit in a private stage folder.
pub fn convert_file(
    tools: &ToolRegistry,
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &OptionValues,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let bytes = read(source)?;
    let mut sfnt = to_sfnt(&bytes)?.into_owned();
    sfnt_tables(&sfnt)?;
    let folder = staged.parent().ok_or("Missing staging folder")?;
    let extension = |sfnt: &[u8]| match container(sfnt) {
        Some(FontContainer::OpenTypeCff) => "otf",
        _ => "ttf",
    };
    // Run one engine over the current SFNT and take its output as the new one.
    let step = |sfnt: &[u8], id: ToolId, out: &str, args: &dyn Fn(&Path, &Path) -> Vec<String>| {
        let input = folder.join(format!("font-in.{}", extension(sfnt)));
        let output = folder.join(out);
        std::fs::write(&input, sfnt).map_err(|e| e.to_string())?;
        let mut command = tools.command(id).map_err(|e| e.to_string())?;
        for arg in args(&input, &output) {
            command = command.arg(arg);
        }
        command
            .output(&output)
            .run(&LIMITS, cancelled)
            .map_err(|e| e.to_string())?;
        let made = read(&output)?;
        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);
        sfnt_tables(&made)?;
        Ok::<_, String>(made)
    };
    let text = |p: &Path| p.to_string_lossy().into_owned();

    if let Some(unicodes) = subset_unicodes(values)? {
        let out = format!("font-subset.{}", extension(&sfnt));
        sfnt = step(&sfnt, ToolId::PyFtSubset, &out, &|input, output| {
            vec![
                text(input),
                format!("--unicodes={unicodes}"),
                format!("--output-file={}", text(output)),
                "--layout-features=*".into(),
            ]
        })?;
    }
    let outlines = container(&sfnt);
    let wanted = match target {
        FormatId::Ttf | FormatId::Eot if outlines == Some(FontContainer::OpenTypeCff) => {
            Some("ttf")
        }
        FormatId::Otf if outlines == Some(FontContainer::TrueType) => Some("otf"),
        _ => None,
    };
    // Without FontForge a built-in unwrap says which format the font can be.
    if let Some(wanted) = wanted
        && tools.command(ToolId::FontForge).is_ok()
    {
        let out = format!("font-outlines.{wanted}");
        sfnt = step(&sfnt, ToolId::FontForge, &out, &|input, output| {
            // Arguments reach the script as $1 and $2, never as code.
            vec![
                "-lang=ff".into(),
                "-c".into(),
                "Open($1); Generate($2)".into(),
                text(input),
                text(output),
            ]
        })?;
    }
    if cancelled() {
        return Err("Cancelled".into());
    }
    std::fs::write(staged, wrap(&sfnt, target)?).map_err(|e| e.to_string())
}
