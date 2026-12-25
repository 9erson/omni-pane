//! Recognizing score files and getting their MusicXML text.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};
use crate::pager::archive::is_zip;

/// Largest MusicXML document read, unpacked.
pub const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
/// How far to look for the root element past comments and a DOCTYPE.
const HEAD_BYTES: u64 = 64 * 1024;
const MAX_CONTAINER_BYTES: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 4_000;
const TOO_LARGE: &str = "The score is over 64 MB";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScoreFormat {
    /// Plain MusicXML text.
    MusicXml,
    /// The compressed `.mxl` package.
    Mxl,
}

impl ScoreFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::MusicXml => "MusicXML",
            Self::Mxl => "MXL",
        }
    }
}

/// The score format of `path`, by name and content, or `None` for anything
/// that is not a score.
///
/// `.xml` and `.mxl` need a score inside. `.musicxml` also opens as a score
/// when it is too damaged to have a root element, so its problems are shown;
/// a blank one stays an ordinary text file.
pub fn detect(path: &Path) -> Option<ScoreFormat> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "musicxml" | "xml" | "mxl") {
        return None;
    }
    let mut head = Vec::new();
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    file.take(HEAD_BYTES).read_to_end(&mut head).ok()?;
    if is_zip(&head) {
        let packed = ext != "xml" && packed_head(path).is_some_and(|h| is_score(&h));
        return packed.then_some(ScoreFormat::Mxl);
    }
    is_score_text(&ext, &decode(&head)).then_some(ScoreFormat::MusicXml)
}

fn is_score_text(ext: &str, text: &str) -> bool {
    match root_name(text) {
        Some(root) => is_score_root(root),
        None => ext == "musicxml" && !text.trim().is_empty() && !text.contains('\0'),
    }
}

/// Whether files of this name can hold MusicXML as plain text, which the
/// editor can change. An `.mxl` package never does.
pub fn has_source_name(path: &Path) -> bool {
    source_extension(path).is_some()
}

fn source_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    matches!(ext.as_str(), "musicxml" | "xml").then_some(ext)
}

/// [`detect`] for text in memory, such as an unsaved draft of `path`. Cheap
/// enough to ask on every frame.
pub fn is_source(path: &Path, text: &str) -> bool {
    let head = &text[..text.floor_char_boundary(text.len().min(HEAD_BYTES as usize))];
    source_extension(path).is_some_and(|ext| is_score_text(&ext, head))
}

/// Write the score inside a package as `<name>.musicxml` beside it, numbered
/// when that name is taken. The package stays as it is.
pub fn extract_job(package: PathBuf) -> Job {
    Job::new(
        JobKind::ArchiveExtract,
        ConcurrencyClass::CpuBounded,
        "Extract to .musicxml",
        vec![package],
        |ctx, package| {
            let text = source_of(package)?;
            ctx.check()?;
            let wanted = package.with_extension("musicxml");
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file("score.musicxml");
            std::fs::write(&staged, text).map_err(|e| e.to_string())?;
            ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
            Ok(())
        },
    )
}

fn is_score_root(name: &str) -> bool {
    matches!(name, "score-partwise" | "score-timewise")
}

fn is_score(head: &[u8]) -> bool {
    root_name(&decode(head)).is_some_and(is_score_root)
}

/// The name of the first element, skipping what may come before it.
fn root_name(text: &str) -> Option<&str> {
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        let after = rest.strip_prefix('<')?;
        rest = if after.starts_with('?') {
            after.split_once("?>")?.1
        } else if let Some(comment) = after.strip_prefix("!--") {
            comment.split_once("-->")?.1
        } else if after.starts_with('!') {
            after_doctype(after)?
        } else {
            let end = after.find(|c: char| c.is_whitespace() || matches!(c, '>' | '/'))?;
            return (end > 0).then(|| &after[..end]);
        }
        .trim_start();
    }
}

/// What follows a DOCTYPE, whose internal subset may hold `>` of its own.
fn after_doctype(text: &str) -> Option<&str> {
    let (mut depth, mut quote) = (0u32, None);
    for (at, c) in text.char_indices() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '[') => depth += 1,
            (None, ']') => depth = depth.saturating_sub(1),
            (None, '>') if depth == 0 => return Some(&text[at + 1..]),
            _ => {}
        }
    }
    None
}

/// The MusicXML text of a plain or packed score file, as UTF-8.
pub fn source_of(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut magic = Vec::new();
    (&mut file)
        .take(4)
        .read_to_end(&mut magic)
        .map_err(|e| e.to_string())?;
    let bytes = if is_zip(&magic) {
        packed(path, MAX_SOURCE_BYTES)?
    } else {
        let mut bytes = magic;
        file.take(MAX_SOURCE_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        bytes
    };
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(TOO_LARGE.into());
    }
    Ok(decode(&bytes))
}

fn packed_head(path: &Path) -> Option<Vec<u8>> {
    packed(path, HEAD_BYTES).ok()
}

/// Up to one byte past `limit` of the score inside an `.mxl` package.
fn packed(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    if zip.len() > MAX_ENTRIES {
        return Err("The package holds too many files".into());
    }
    let listed = zip
        .by_name("META-INF/container.xml")
        .ok()
        .and_then(|entry| {
            let mut bytes = Vec::new();
            entry
                .take(MAX_CONTAINER_BYTES)
                .read_to_end(&mut bytes)
                .ok()?;
            root_file(&decode(&bytes))
        })
        .filter(|name| zip.index_for_name(name).is_some());
    // Some writers leave the container out or point it at nothing.
    let name = listed
        .or_else(|| {
            let mut names: Vec<_> = zip.file_names().filter(|n| is_member(n)).collect();
            names.sort_by_key(|n| (n.matches('/').count(), n.to_string()));
            names.first().map(|n| n.to_string())
        })
        .ok_or("There is no score in this package")?;
    let entry = zip.by_name(&name).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    entry
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn is_member(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".musicxml") || lower.ends_with(".xml"))
        && !lower.starts_with("meta-inf/")
        && !lower.starts_with("__macosx/")
}

/// The score named by `META-INF/container.xml`: the first root file that is
/// MusicXML, by its media type or by having none.
fn root_file(container: &str) -> Option<String> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: !super::read::declares_entities(container),
        nodes_limit: 10_000,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(container, options).ok()?;
    doc.descendants()
        .filter(|node| node.tag_name().name() == "rootfile")
        .find(|node| {
            node.attribute("media-type").is_none_or(|kind| {
                kind.contains("musicxml") && !kind.contains("compressed")
                    || kind == "text/xml"
                    || kind == "application/xml"
            })
        })
        .and_then(|node| node.attribute("full-path"))
        .map(|name| name.trim_start_matches('/').to_owned())
}

/// Text in the encoding its byte order mark or XML declaration names. The
/// declaration of a converted text then says UTF-8, which it now is.
fn decode(bytes: &[u8]) -> String {
    use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE};
    let declared = || {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).into_owned();
        let declaration = head.split_once("?>")?.0.to_owned();
        let label = declaration.split_once("encoding")?.1;
        let label = label.trim_start_matches([' ', '=', '"', '\'']);
        Encoding::for_label(label.split(['"', '\'']).next()?.as_bytes())
    };
    let encoding = match bytes {
        [b'<', 0, ..] => UTF_16LE,
        [0, b'<', ..] => UTF_16BE,
        _ => declared().unwrap_or(UTF_8),
    };
    // `decode` lets a byte order mark overrule the guess and removes it.
    let (text, used, _) = encoding.decode(bytes);
    let mut text = text.into_owned();
    if used != UTF_8
        && let Some(end) = text.find("?>")
        && text.starts_with("<?xml")
    {
        text.replace_range(..end, "<?xml version=\"1.0\" encoding=\"UTF-8\"");
    }
    text
}
