use super::{Encoding, Mode, PAGE, Preview, Request, page};
use anyhow::{Result, ensure};
use flate2::read::MultiGzDecoder;
use serde::Serialize;
use std::{
    collections::HashSet,
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom},
    sync::atomic::{AtomicBool, Ordering},
};
use zip::ZipArchive;

const ENTRIES: usize = 2048;
const PACKED: u64 = 128 << 20;
const EXPANDED: u64 = 64 << 20;
const MEMBER: u64 = 8 << 20;

fn is_zip(head: &[u8]) -> bool {
    head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06")
}
fn is_tar(head: &[u8]) -> bool {
    head.get(257..262) == Some(b"ustar")
}
pub(super) fn recognized(head: &[u8]) -> bool {
    is_zip(head) || is_tar(head) || head.starts_with(&[0x1f, 0x8b])
}

// Never hand member names to the filesystem, even for safe entries. A selected
// file becomes a bounded byte snapshot for the normal new-file dialog.
fn safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1024
        && !name.contains([':', '\\'])
        && !name.chars().any(char::is_control)
        && name.split('/').count() <= 32
        && name
            .strip_suffix('/')
            .unwrap_or(name)
            .split('/')
            .all(|part| !matches!(part, ".." | ""))
}

#[derive(Serialize)]
struct Member {
    name: String,
    size: u64,
    packed: Option<u64>,
    method: String,
    encrypted: bool,
    regular: bool,
    unsafe_path: bool,
}
impl Member {
    fn enabled(&self) -> bool {
        !self.encrypted && self.regular && !self.unsafe_path && self.size <= MEMBER
    }
}

#[derive(Default)]
struct Index {
    entries: Vec<Member>,
    names: HashSet<String>,
    expanded: u64,
    selected: Option<Vec<u8>>,
}
impl Index {
    fn add(&mut self, entry: Member, selected: Option<&str>) -> Result<bool> {
        ensure!(
            self.entries.len() < ENTRIES,
            "Over {ENTRIES} archive entries"
        );
        ensure!(
            entry.size <= EXPANDED - self.expanded,
            "Archive exceeds 64 MiB expanded"
        );
        ensure!(
            entry.name.len() <= 4096 && self.names.insert(entry.name.clone()),
            "Oversized or duplicate member name"
        );
        self.expanded += entry.size;
        let pick = selected == Some(entry.name.as_str());
        ensure!(
            !pick || entry.enabled(),
            "Member is unsafe, encrypted, non-regular or over 8 MiB"
        );
        self.entries.push(entry);
        Ok(pick)
    }
    fn select(&mut self, reader: impl Read, size: u64) -> Result<()> {
        let mut bytes = Vec::new();
        reader.take(size + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 == size, "Member size mismatch");
        self.selected = Some(bytes);
        Ok(())
    }
}

// Bound central-directory allocation *before* ZipArchive builds its index.
// Classic, single-volume ZIP only. Reject ZIP64 and ambiguous trailers.
fn zip_count(file: &mut File) -> Result<usize> {
    let size = file.metadata()?.len();
    let len = size.min(65535 + 22);
    file.seek(SeekFrom::Start(size - len))?;
    let mut tail = vec![0; len as usize];
    file.read_exact(&mut tail)?;
    let pos = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or_else(|| anyhow::anyhow!("Missing ZIP trailer"))?;
    let e = &tail[pos..];
    ensure!(
        e.len() >= 22 && e[4..8] == [0; 4] && e[8..10] == e[10..12],
        "Invalid or multi-volume ZIP"
    );
    let entries = u16::from_le_bytes([e[10], e[11]]) as usize;
    let bytes = u32::from_le_bytes(e[12..16].try_into()?) as u64;
    let start = u32::from_le_bytes(e[16..20].try_into()?) as u64;
    ensure!(
        entries <= ENTRIES
            && bytes <= 4 << 20
            && start + bytes == size - len + pos as u64
            && e.len() == 22 + u16::from_le_bytes([e[20], e[21]]) as usize
            && (pos < 20 || &tail[pos - 20..pos - 16] != b"PK\x06\x07"),
        "ZIP64, ambiguous directory or archive over {ENTRIES} entries / 4 MiB directory"
    );
    file.rewind()?;
    Ok(entries)
}

fn zip_index(mut file: File, member: Option<&str>, cancelled: &AtomicBool) -> Result<Index> {
    let count = zip_count(&mut file)?;
    let mut zip = ZipArchive::new(file)?;
    ensure!(zip.len() == count, "Duplicate or inconsistent ZIP entries");
    let mut index = Index::default();
    for i in 0..count {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        let entry = zip.by_index_raw(i)?;
        let size = entry.size();
        let pick = index.add(
            Member {
                name: entry.name().to_owned(),
                size,
                packed: Some(entry.compressed_size()),
                method: format!("{:?}", entry.compression()),
                encrypted: entry.encrypted(),
                regular: entry.is_file()
                    && entry
                        .unix_mode()
                        .is_none_or(|mode| matches!(mode & 0o170000, 0 | 0o100000)),
                unsafe_path: !safe(entry.name()) || entry.enclosed_name().is_none(),
            },
            member,
        )?;
        drop(entry);
        if pick {
            index.select(zip.by_index(i)?, size)?;
        }
    }
    Ok(index)
}

fn tar_index(reader: impl Read, member: Option<&str>, cancelled: &AtomicBool) -> Result<Index> {
    let mut index = Index::default();
    let mut tar = tar::Archive::new(reader.take(EXPANDED + 1));
    for entry in tar.entries()? {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        let entry = entry?;
        let size = entry.size();
        let name = std::str::from_utf8(&entry.path_bytes())?.to_owned();
        let pick = index.add(
            Member {
                unsafe_path: !safe(&name),
                name,
                size,
                packed: None,
                method: "TAR".into(),
                encrypted: false,
                regular: entry.header().entry_type().is_file(),
            },
            member,
        )?;
        if pick {
            index.select(entry, size)?;
        }
    }
    // Also check trailing padding, gzip trailers and concatenated streams.
    let mut reader = tar.into_inner();
    std::io::copy(&mut reader, &mut std::io::sink())?;
    ensure!(reader.limit() > 0, "TAR stream exceeds 64 MiB");
    Ok(index)
}

fn gzip_index(
    file: File,
    member: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<(&'static str, Index)> {
    let mut decoder = MultiGzDecoder::new(file);
    let mut head = Vec::new();
    decoder.by_ref().take(512).read_to_end(&mut head)?;
    if is_tar(&head) {
        return Ok((
            "TGZ",
            tar_index(Cursor::new(head).chain(decoder), member, cancelled)?,
        ));
    }
    let mut bytes = head;
    decoder.take(MEMBER + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MEMBER, "Gzip member exceeds 8 MiB");
    let mut index = Index::default();
    if index.add(
        Member {
            name: "Gzip payload".into(),
            size: bytes.len() as u64,
            packed: None,
            method: "DEFLATE".into(),
            encrypted: false,
            regular: true,
            unsafe_path: false,
        },
        member,
    )? {
        index.selected = Some(bytes);
    }
    Ok(("Gzip", index))
}

pub(super) fn browse(
    extension: &str,
    mut file: File,
    head: &[u8],
    member: Option<String>,
    req: &Request,
    cancelled: &AtomicBool,
) -> Result<Preview> {
    let packed = file.metadata()?.len();
    ensure!(packed <= PACKED, "Archive exceeds 128 MiB on disk");
    file.rewind()?;
    let selected = member.as_deref();
    let (format, index) = if is_zip(head) {
        ("ZIP", zip_index(file, selected, cancelled)?)
    } else if is_tar(head) {
        ("TAR", tar_index(file, selected, cancelled)?)
    } else {
        ensure!(head.starts_with(&[0x1f, 0x8b]), "Archive type changed");
        gzip_index(file, selected, cancelled)?
    };
    let body = |name: &str| match extension {
        "odt" | "odp" => name == "content.xml",
        "pptx" => name
            .strip_prefix("ppt/slides/slide")
            .and_then(|s| s.strip_suffix(".xml"))
            .is_some_and(|n| n.parse::<usize>().is_ok()),
        "epub" => name.ends_with(".xhtml") || name.ends_with(".html"),
        _ => false,
    };
    let mut view = Preview {
        mode: Mode::Archive(member.clone()),
        metadata: vec![
            ("Container".into(), format.into()),
            ("Packed".into(), packed.to_string()),
            ("Expanded".into(), index.expanded.to_string()),
            (
                "Encrypted".into(),
                index
                    .entries
                    .iter()
                    .filter(|e| e.encrypted)
                    .count()
                    .to_string(),
            ),
            (
                "Unsafe paths".into(),
                index
                    .entries
                    .iter()
                    .filter(|e| e.unsafe_path)
                    .count()
                    .to_string(),
            ),
        ],
        ..Preview::default()
    };
    if let Some(name) = selected {
        let data = index
            .selected
            .ok_or_else(|| anyhow::anyhow!("Selected archive member disappeared"))?;
        let entry = index.entries.iter().find(|e| e.name == name).unwrap();
        let content = page(
            &mut Cursor::new(&data),
            entry.size,
            &data,
            Encoding::Auto,
            0,
            None,
        )?;
        view.summary = format!("{format} · 1 selected · {} bytes", entry.size);
        view.metadata.extend([
            ("Member".into(), name.into()),
            ("Method".into(), entry.method.clone()),
        ]);
        view.text = content.text;
        view.warning = Some(format!(
            "{name} · {}{}",
            content.summary,
            if entry.size > PAGE {
                " · preview only"
            } else {
                ""
            }
        ));
        if body(name)
            && let Ok(text) = document_text(&data)
        {
            view.summary = format!(
                "{} · {name} · {} words",
                extension.to_uppercase(),
                text.split_whitespace().count()
            );
            view.warning = Some("Text extraction · layout and embedded objects omitted".into());
            view.text = text.clone();
            view.output("Export text", "body.txt", text.into_bytes());
        }
        view.output("Extract copy", "member.bin", data);
    } else {
        let mut entries = index
            .entries
            .iter()
            .filter(|entry| entry.name.contains(&req.filter))
            .map(|entry| {
                let status = if entry.unsafe_path {
                    "Unsafe path"
                } else if entry.encrypted {
                    "Encrypted"
                } else if !entry.regular {
                    "Folder/link"
                } else if entry.size > MEMBER {
                    "Over 8 MiB"
                } else {
                    &entry.method
                };
                let label = format!(
                    "{} · {} B · {status}",
                    entry.name.escape_debug(),
                    entry.size
                );
                (
                    label,
                    if entry.enabled() {
                        entry.name.clone()
                    } else {
                        String::new()
                    },
                )
            })
            .collect::<Vec<_>>();
        view.summary = format!(
            "{format} · {} of {} entries · {} B expanded",
            entries.len(),
            index.entries.len(),
            index.expanded
        );
        let sections = entries.iter().filter(|(_, name)| body(name)).count();
        if sections > 0 {
            entries.sort_by_key(|(_, name)| {
                (
                    !body(name),
                    name.strip_prefix("ppt/slides/slide")
                        .and_then(|s| s.strip_suffix(".xml")?.parse::<usize>().ok())
                        .unwrap_or_default(),
                )
            });
            for (label, name) in &mut entries {
                if body(name) {
                    *label = format!("Read text · {name}");
                }
            }
            view.metadata
                .push(("Text sections".into(), sections.to_string()));
            view.summary = format!(
                "{} · {sections} text sections · {} entries",
                extension.to_uppercase(),
                entries.len()
            );
        }
        view.list(entries, req.offset);
        view.output(
            "Manifest",
            "manifest.json",
            serde_json::to_vec_pretty(&index.entries)?,
        );
    }
    Ok(view)
}

fn document_text(bytes: &[u8]) -> Result<String> {
    let source = std::str::from_utf8(bytes)?.replace("<!DOCTYPE html>", "");
    let doc = roxmltree::Document::parse_with_options(
        &source,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            ..Default::default()
        },
    )?;
    let mut text = String::new();
    for node in doc.descendants().filter(|n| n.is_text()) {
        if node
            .ancestors()
            .any(|p| matches!(p.tag_name().name(), "head" | "script" | "style"))
        {
            continue;
        }
        if let Some(t) = node.text().map(str::trim).filter(|t| !t.is_empty()) {
            text.push_str(t);
            text.push(
                if node.parent().is_some_and(|p| {
                    matches!(p.tag_name().name(), "p" | "h" | "t" | "h1" | "h2" | "li")
                }) {
                    '\n'
                } else {
                    ' '
                },
            );
        }
    }
    ensure!(!text.is_empty(), "No readable text");
    Ok(text)
}

#[test]
fn extracts_body_without_code() {
    let body=document_text(b"<!DOCTYPE html><html><head><title>Title</title></head><body><p>Hello</p><script>ignored</script></body></html>").unwrap();
    assert_eq!(body, "Hello\n");
}
