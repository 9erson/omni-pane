//! What each file family contributes to a [`MetadataDocument`].

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use roxmltree::Node;

use super::MetadataDocument;
use crate::tools::{ToolId, ToolLimits, ToolRegistry};

/// Largest image or PDF parsed in memory.
const WHOLE_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest XML part read out of a package.
const PART_BYTES: u64 = 4 * 1024 * 1024;
/// Most bytes walked while counting a TAR archive's members.
const TAR_BYTES: u64 = 512 * 1024 * 1024;

const VIDEO: &[&str] = &[
    "mp4", "mov", "m4v", "mkv", "webm", "avi", "flv", "wmv", "mpg", "mpeg", "3gp", "ts",
];

pub(super) fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO.iter().any(|v| e.eq_ignore_ascii_case(v)))
}

pub(super) fn category(extension: &str) -> &'static str {
    match extension {
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "tif" | "tiff" | "gif" | "heic" | "heif"
        | "avif" | "ico" | "icns" | "jp2" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "raf"
        | "orf" | "rw2" => "Image",
        "svg" | "eps" | "ps" | "ai" | "wmf" | "emf" => "Vector",
        "wav" | "flac" | "mp3" | "m4a" | "m4b" | "m4r" | "aac" | "opus" | "ogg" | "oga" | "aif"
        | "aiff" | "caf" | "wma" | "ac3" | "amr" => "Audio",
        e if VIDEO.contains(&e) => "Video",
        "pdf" | "docx" | "doc" | "odt" | "rtf" | "pages" => "Document",
        "xlsx" | "xls" | "ods" | "csv" | "tsv" | "numbers" => "Spreadsheet",
        "pptx" | "ppt" | "odp" | "key" => "Presentation",
        "epub" | "mobi" | "azw3" => "E-book",
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" => "Archive",
        "ttf" | "otf" | "ttc" | "woff" | "woff2" => "Font",
        "glb" | "gltf" | "obj" | "stl" | "ply" | "usd" | "usda" | "usdc" | "usdz" | "step"
        | "stp" | "iges" | "igs" | "fbx" | "dae" | "3mf" | "dxf" | "dwg" => "3D / CAD",
        _ => "Other",
    }
}

pub(super) fn read_into(
    doc: &mut MetadataDocument,
    path: &Path,
    engines: Option<&ToolRegistry>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let outcome = read_native(doc, path, engines, cancelled);
    // Formats only ExifTool writes are read deeply with it too (#651).
    if matches!(
        super::EditTarget::of(path),
        Some(super::EditTarget::External { .. })
    ) && let Some(registry) = engines
        && let Err(reason) = super::exiftool::describe(doc, path, registry, cancelled)
    {
        doc.warnings.push(reason);
    }
    outcome
}

fn read_native(
    doc: &mut MetadataDocument,
    path: &Path,
    engines: Option<&ToolRegistry>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let extension = doc.file.extension.clone();
    match extension.as_str() {
        "docx" | "xlsx" | "pptx" => office(doc, path),
        "odt" | "ods" | "odp" => open_document(doc, path),
        "epub" => epub(doc, path),
        "pdf" => pdf(doc, path),
        "zip" | "7z" | "tar" | "gz" | "tgz" => archive(doc, path, cancelled),
        "ttf" | "otf" | "ttc" => font(doc, path),
        _ => match doc.file.category {
            "Image" => image(doc, path),
            "Audio" => audio(doc, path),
            "Video" => video(doc, path, engines, cancelled),
            "3D / CAD" => model(doc, path),
            _ => Ok(()),
        },
    }
}

fn whole(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(WHOLE_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > WHOLE_FILE_BYTES {
        return Err("Too large to inspect".into());
    }
    Ok(bytes)
}

fn image(doc: &mut MetadataDocument, path: &Path) -> Result<(), String> {
    let bytes = whole(path)?;
    if let Some((width, height)) = crate::media_transforms::source_dimensions(path) {
        doc.fact("width", width);
        doc.fact("height", height);
    }
    // The first row after a header belongs to that header's group; rows
    // before any header land in the group opened by the previous line
    // (the reader's index is one past the header it followed).
    let mut last_group: Option<usize> = None;
    for (name, value) in crate::metadata_groups::group_rows(&bytes) {
        if value.is_empty() {
            doc.groups.push(super::Group {
                name,
                entries: Vec::new(),
            });
            last_group = Some(doc.groups.len() - 1);
        } else if let Some(group) = last_group.and_then(|i| doc.groups.get_mut(i)) {
            group.entries.push(super::Entry { name, value });
        }
    }
    let find = |doc: &MetadataDocument, group: &str, name: &str| {
        let entry = doc
            .groups
            .iter()
            .filter(|g| g.name == group)
            .flat_map(|g| &g.entries)
            .find(|e| e.name == name)?;
        // EXIF text displays quoted.
        Some(entry.value.trim_matches('"').to_owned())
    };
    // XMP first, then IPTC, then EXIF.
    for (field, group, name) in [
        ("Title", "XMP", "Title"),
        ("Title", "IPTC", "Object name"),
        ("Author", "XMP", "Creator"),
        ("Author", "IPTC", "Byline"),
        ("Author", "TIFF", "Artist"),
        ("Description", "XMP", "Description"),
        ("Description", "IPTC", "Caption"),
        ("Description", "TIFF", "ImageDescription"),
        ("Copyright", "XMP", "Copyright"),
        ("Copyright", "IPTC", "Copyright notice"),
        ("Copyright", "TIFF", "Copyright"),
        ("CreatorTool", "XMP", "Creator tool"),
        ("CreatorTool", "TIFF", "Software"),
        ("CreatedDate", "EXIF", "DateTimeOriginal"),
        ("CreatedDate", "XMP", "Created"),
    ] {
        if let Some(value) = find(doc, group, name) {
            doc.field(field, value);
        }
    }
    doc.field(
        "Keywords",
        crate::image_keywords::read_keywords(&bytes).join(", "),
    );
    let camera: Vec<String> = ["Make", "Model"]
        .iter()
        .filter_map(|name| find(doc, "TIFF", name))
        .collect();
    if !camera.is_empty() {
        doc.fact("camera", camera.join(" "));
    }
    if let Some(at) = crate::image_location::position(&bytes) {
        doc.field(
            "GpsCoordinates",
            format!("{:.6}, {:.6}", at.latitude, at.longitude),
        );
    }
    Ok(())
}

/// Tags and stream properties `lofty` reads from audio and MP4 containers.
fn audio(doc: &mut MetadataDocument, path: &Path) -> Result<(), String> {
    use lofty::file::{AudioFile as _, TaggedFileExt as _};
    let file = lofty::read_from_path(path).map_err(|e| format!("Unreadable tags: {e}"))?;
    let properties = file.properties();
    let duration = properties.duration().as_secs_f64();
    if duration > 0.0 {
        doc.fact("duration_seconds", format!("{duration:.3}"));
    }
    for (name, value) in [
        ("sample_rate_hz", properties.sample_rate()),
        ("channels", properties.channels().map(u32::from)),
        ("bitrate_kbps", properties.audio_bitrate()),
    ] {
        if let Some(value) = value {
            doc.fact(name, value);
        }
    }
    let mut rows = Vec::new();
    for tag in file.tags() {
        for item in tag.items() {
            if let Some(text) = item.value().text() {
                rows.push((format!("{:?}", item.key()), text.to_owned()));
            }
        }
    }
    for (field, key) in [
        ("Title", "TrackTitle"),
        ("Author", "TrackArtist"),
        ("Album", "AlbumTitle"),
        ("Track", "TrackNumber"),
        ("Comment", "Comment"),
        ("Description", "Description"),
        ("Copyright", "CopyrightMessage"),
        ("CreatedDate", "RecordingDate"),
        ("CreatorTool", "EncoderSoftware"),
        ("Language", "Language"),
    ] {
        if let Some((_, value)) = rows.iter().find(|(name, _)| name == key) {
            doc.field(field, value);
        }
    }
    doc.group("Tags", rows);
    Ok(())
}

fn video(
    doc: &mut MetadataDocument,
    path: &Path,
    engines: Option<&ToolRegistry>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    if let Some(ms) = crate::video_convert::duration_ms(path) {
        doc.fact("duration_seconds", format!("{:.3}", ms as f64 / 1000.0));
    }
    let tagged =
        matches!(doc.file.extension.as_str(), "mp4" | "m4v" | "mov") && audio(doc, path).is_ok();
    let Some(registry) = engines else {
        doc.warnings.push(if tagged {
            "Streams not inspected: FFprobe is unavailable".into()
        } else {
            "Streams and tags not inspected: FFprobe is unavailable".into()
        });
        return Ok(());
    };
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let limits = ToolLimits {
        timeout: Duration::from_secs(60),
        max_output_bytes: 8 * 1024 * 1024,
    };
    let output = registry
        .command(ToolId::Ffprobe)
        .map_err(|e| e.to_string())?
        .args(["-print_format", "json", "-show_format", "-show_streams"])
        .arg("-i")
        .arg(&path)
        .run(&limits, cancelled)
        .map_err(|e| e.to_string())?;
    probed(doc, &output.stdout)
}

fn probed(doc: &mut MetadataDocument, json: &[u8]) -> Result<(), String> {
    let info = crate::video_convert::probe::parse(json)?;
    if let Some(ms) = info.duration_ms {
        doc.fact("duration_seconds", format!("{:.3}", ms as f64 / 1000.0));
    }
    let mut codecs = Vec::new();
    for stream in &info.streams {
        if stream.attached_pic {
            continue;
        }
        codecs.push(stream.codec.clone());
        if stream.width > 0 && !doc.technical.contains_key("width") {
            doc.fact("width", stream.width);
            doc.fact("height", stream.height);
        }
    }
    if !codecs.is_empty() {
        doc.fact("codec", codecs.join(", "));
    }
    let root: serde_json::Value = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let rows: Vec<(String, String)> = root["format"]["tags"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect();
    for (field, key) in [
        ("Title", "title"),
        ("Author", "artist"),
        ("Album", "album"),
        ("Comment", "comment"),
        ("Description", "description"),
        ("Copyright", "copyright"),
        ("CreatedDate", "creation_time"),
        ("CreatorTool", "encoder"),
    ] {
        if let Some((_, value)) = rows.iter().find(|(name, _)| name.eq_ignore_ascii_case(key)) {
            doc.field(field, value);
        }
    }
    doc.group("Container", rows);
    Ok(())
}

fn pdf(doc: &mut MetadataDocument, path: &Path) -> Result<(), String> {
    use lopdf::Object;
    let pdf = lopdf::Document::load_mem(&whole(path)?).map_err(|e| format!("Invalid PDF: {e}"))?;
    doc.fact("pdf_version", &pdf.version);
    if pdf.is_encrypted() {
        return Err("Encrypted PDF: properties not read".into());
    }
    doc.fact("pages", pdf.get_pages().len());
    let resolve = |object: &Object| pdf.dereference(object).ok().map(|(_, o)| o.clone());
    if let Some(info) = pdf
        .trailer
        .get(b"Info")
        .ok()
        .and_then(resolve)
        .and_then(|o| o.as_dict().ok().cloned())
    {
        let text = |key: &[u8]| {
            info.get(key)
                .ok()
                .and_then(resolve)
                .and_then(|o| lopdf::decode_text_string(&o).ok())
        };
        for (field, key) in [
            ("Title", &b"Title"[..]),
            ("Author", b"Author"),
            ("Subject", b"Subject"),
            ("Keywords", b"Keywords"),
            ("CreatorTool", b"Creator"),
            ("CreatedDate", b"CreationDate"),
            ("ModifiedDate", b"ModDate"),
        ] {
            if let Some(value) = text(key) {
                doc.field(field, value);
            }
        }
        if let Some(producer) = text(b"Producer") {
            doc.fact("producer", producer);
        }
    }
    let packet = pdf
        .catalog()
        .ok()
        .and_then(|c| c.get(b"Metadata").ok())
        .and_then(resolve)
        .and_then(|o| {
            let stream = o.as_stream().ok()?;
            Some(
                stream
                    .decompressed_content()
                    .unwrap_or_else(|_| stream.content.clone()),
            )
        });
    if let Some(packet) = packet {
        let rows = crate::xmp::fields(&packet);
        for (label, value) in &rows {
            let field = match *label {
                "Creator" => "Author",
                "Creator tool" => "CreatorTool",
                "Created" => "CreatedDate",
                other => other,
            };
            doc.field(field, value);
        }
        doc.group("XMP", rows.into_iter().map(|(l, v)| (l.to_owned(), v)));
    }
    Ok(())
}

type Package = zip::ZipArchive<File>;

fn package(path: &Path) -> Result<Package, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    zip::ZipArchive::new(file).map_err(|e| format!("Invalid package: {e}"))
}

/// A UTF-8 XML part, or `None` when the package has none.
pub(super) fn part(package: &mut Package, name: &str) -> Result<Option<String>, String> {
    let entry = match package.by_name(name) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(format!("Unreadable {name}: {e}")),
    };
    let mut text = String::new();
    entry
        .take(PART_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("Unreadable {name}: {e}"))?;
    if text.len() as u64 > PART_BYTES {
        return Err(format!("{name} is too large"));
    }
    Ok(Some(text))
}

/// Every element carrying only text, by local name.
fn leaves(xml: &str) -> Result<Vec<(String, String)>, String> {
    let document = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("Invalid XML: {e}"))?;
    Ok(document
        .descendants()
        .filter(Node::is_element)
        .filter(|n| !n.children().any(|c| c.is_element()))
        .filter_map(|n| {
            let text = n.text()?.trim();
            (!text.is_empty()).then(|| (n.tag_name().name().to_owned(), text.to_owned()))
        })
        .collect())
}

fn apply(doc: &mut MetadataDocument, rows: &[(String, String)], names: &[(&str, &str)]) {
    for (field, name) in names {
        // Repeated elements, such as keywords, read as one list.
        let values: Vec<&str> = rows
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect();
        doc.field(field, values.join(", "));
    }
}

fn office(doc: &mut MetadataDocument, path: &Path) -> Result<(), String> {
    let mut package = package(path)?;
    if let Some(xml) = part(&mut package, "docProps/core.xml")? {
        let rows = leaves(&xml)?;
        apply(
            doc,
            &rows,
            &[
                ("Title", "title"),
                ("Author", "creator"),
                ("Subject", "subject"),
                ("Description", "description"),
                ("Keywords", "keywords"),
                ("Language", "language"),
                ("CreatedDate", "created"),
                ("ModifiedDate", "modified"),
            ],
        );
        doc.group("Core properties", rows);
    }
    if let Some(xml) = part(&mut package, "docProps/app.xml")? {
        let rows = leaves(&xml)?;
        apply(doc, &rows, &[("CreatorTool", "Application")]);
        for (name, key) in [("pages", "Pages"), ("words", "Words"), ("slides", "Slides")] {
            if let Some((_, value)) = rows.iter().find(|(n, _)| n == key) {
                doc.fact(name, value);
            }
        }
        doc.group("Application properties", rows);
    }
    Ok(())
}

fn open_document(doc: &mut MetadataDocument, path: &Path) -> Result<(), String> {
    let Some(xml) = part(&mut package(path)?, "meta.xml")? else {
        return Ok(());
    };
    let rows = leaves(&xml)?;
    apply(
        doc,
        &rows,
        &[
            ("Title", "title"),
            ("Author", "initial-creator"),
            ("Author", "creator"),
            ("Subject", "subject"),
            ("Description", "description"),
            ("Keywords", "keyword"),
            ("Language", "language"),
            ("CreatedDate", "creation-date"),
            ("ModifiedDate", "date"),
            ("CreatorTool", "generator"),
        ],
    );
    doc.group("Document properties", rows);
    Ok(())
}

fn epub(doc: &mut MetadataDocument, path: &Path) -> Result<(), String> {
    let mut package = package(path)?;
    let container = part(&mut package, "META-INF/container.xml")?.ok_or("Missing container.xml")?;
    let opf = roxmltree::Document::parse(&container)
        .map_err(|e| format!("Invalid XML: {e}"))?
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(str::to_owned)
        .ok_or("Missing package document")?;
    let xml = part(&mut package, &opf)?.ok_or("Missing package document")?;
    let rows = leaves(&xml)?;
    apply(
        doc,
        &rows,
        &[
            ("Title", "title"),
            ("Author", "creator"),
            ("Subject", "subject"),
            ("Description", "description"),
            ("Language", "language"),
            ("Copyright", "rights"),
            ("CreatedDate", "date"),
        ],
    );
    doc.group("Package metadata", rows);
    Ok(())
}

fn archive(
    doc: &mut MetadataDocument,
    path: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let invalid = |e: &dyn std::fmt::Display| format!("Unreadable archive: {e}");
    let file = File::open(path).map_err(|e| invalid(&e))?;
    let (entries, bytes) = match doc.file.extension.as_str() {
        "zip" => {
            let mut zip = zip::ZipArchive::new(file).map_err(|e| invalid(&e))?;
            let mut bytes = 0u64;
            for index in 0..zip.len() {
                let entry = zip.by_index_raw(index).map_err(|e| invalid(&e))?;
                bytes = bytes.saturating_add(entry.size());
            }
            (zip.len(), bytes)
        }
        "7z" => {
            let reader = sevenz_rust2::ArchiveReader::new_with_memory_limit(
                file,
                sevenz_rust2::Password::empty(),
                128 * 1024,
            )
            .map_err(|e| invalid(&e))?;
            let files = &reader.archive().files;
            let bytes = files.iter().map(|f| f.size()).sum();
            (files.len(), bytes)
        }
        extension => {
            let tarred = extension != "gz"
                || Path::new(&doc.file.name)
                    .file_stem()
                    .is_some_and(|s| s.to_string_lossy().ends_with(".tar"));
            if !tarred {
                return Ok(());
            }
            let source: Box<dyn Read> = if extension == "tar" {
                Box::new(file)
            } else {
                Box::new(flate2::read::GzDecoder::new(file))
            };
            let mut tar = tar::Archive::new(source.take(TAR_BYTES));
            let (mut count, mut bytes) = (0, 0u64);
            for entry in tar.entries().map_err(|e| invalid(&e))? {
                if cancelled() {
                    return Err("Cancelled".into());
                }
                let entry = entry.map_err(|e| invalid(&e))?;
                count += 1;
                bytes = bytes.saturating_add(entry.size());
            }
            (count, bytes)
        }
    };
    doc.fact("entries", entries);
    doc.fact("uncompressed_bytes", bytes);
    Ok(())
}

fn font(doc: &mut MetadataDocument, path: &Path) -> Result<(), String> {
    use ttf_parser::name_id;
    let bytes = whole(path)?;
    let face = ttf_parser::Face::parse(&bytes, 0).map_err(|e| format!("Invalid font: {e}"))?;
    doc.fact("glyphs", face.number_of_glyphs());
    if let Some(faces) = ttf_parser::fonts_in_collection(&bytes) {
        doc.fact("faces", faces);
    }
    let mut rows = Vec::new();
    for (label, id) in [
        ("Family", name_id::FAMILY),
        ("Style", name_id::SUBFAMILY),
        ("Full name", name_id::FULL_NAME),
        ("Version", name_id::VERSION),
        ("Designer", name_id::DESIGNER),
        ("Manufacturer", name_id::MANUFACTURER),
        ("Copyright", name_id::COPYRIGHT_NOTICE),
        ("License", name_id::LICENSE),
    ] {
        let value = face
            .names()
            .into_iter()
            .filter(|name| name.name_id == id)
            .find_map(|name| name.to_string());
        if let Some(value) = value {
            rows.push((label.to_owned(), value));
        }
    }
    for (field, label) in [
        ("Title", "Full name"),
        ("Author", "Designer"),
        ("Copyright", "Copyright"),
    ] {
        if let Some((_, value)) = rows.iter().find(|(l, _)| l == label) {
            doc.field(field, value);
        }
    }
    doc.group("Font names", rows);
    Ok(())
}

fn model(doc: &mut MetadataDocument, path: &Path) -> Result<(), String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(16 * 1024 * 1024).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    // Formats the inspector does not parse report their file facts alone.
    if crate::model3d::detect(path, Some(&bytes)).is_none() {
        return Ok(());
    }
    let metadata = crate::model3d::inspect(path, &bytes, doc.file.bytes)?;
    doc.field("Author", metadata.author.as_deref().unwrap_or_default());
    doc.field("CreatorTool", metadata.tool.as_deref().unwrap_or_default());
    doc.group("3D model", metadata.rows());
    Ok(())
}
