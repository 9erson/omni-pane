//! Document properties inside ZIP packages: OOXML `docProps/core.xml`, ODF
//! `meta.xml` and the EPUB package document. Only that part is rewritten, and
//! only the named elements within it; every other member is copied still
//! compressed and compared afterwards.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::edit::{EditField, FieldEdit, MetadataPatch};
use crate::xml_tree::{NodeId, XmlTree, escape};

const PART_BYTES: u64 = 4 * 1024 * 1024;

const CP: &str = "http://schemas.openxmlformats.org/package/2006/metadata/core-properties";
const EP: &str = "http://schemas.openxmlformats.org/officeDocument/2006/extended-properties";
const DC: &str = "http://purl.org/dc/elements/1.1/";
const OFFICE: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";
const META: &str = "urn:oasis:names:tc:opendocument:xmlns:meta:1.0";
const OPF: &str = "http://www.idpf.org/2007/opf";

/// Members whose presence means an edit would break a signature.
const SIGNATURES: [&str; 3] = [
    "_xmlsignatures/",
    "META-INF/documentsignatures.xml",
    "META-INF/signatures.xml",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageKind {
    Ooxml,
    OpenDocument,
    Epub,
}

/// Where one field lives in a part.
#[derive(Clone, Copy)]
struct Element {
    namespace: &'static str,
    prefix: &'static str,
    local: &'static str,
    /// One element per value, split at this character.
    split: Option<char>,
}

const fn element(
    namespace: &'static str,
    prefix: &'static str,
    local: &'static str,
    split: Option<char>,
) -> Option<Element> {
    Some(Element {
        namespace,
        prefix,
        local,
        split,
    })
}

impl PackageKind {
    pub(super) fn of(extension: &str) -> Option<Self> {
        match extension {
            "docx" | "xlsx" | "pptx" => Some(Self::Ooxml),
            "odt" | "ods" | "odp" => Some(Self::OpenDocument),
            "epub" => Some(Self::Epub),
            _ => None,
        }
    }

    pub(super) fn fields(self) -> &'static [EditField] {
        use EditField::*;
        match self {
            Self::Ooxml | Self::OpenDocument => &[
                Title,
                Subject,
                Author,
                Keywords,
                Description,
                LastModifiedBy,
                Language,
            ],
            Self::Epub => &[
                Title,
                Author,
                Publisher,
                Description,
                Keywords,
                Copyright,
                Language,
            ],
        }
    }

    pub(super) fn validate(self, field: EditField, edit: &FieldEdit) -> Result<(), String> {
        if self == Self::Epub
            && matches!(field, EditField::Title | EditField::Language)
            && *edit == FieldEdit::Clear
        {
            return Err("EPUB requires a title and a language; they can't be emptied".into());
        }
        if let FieldEdit::Set(text) = edit
            && text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err("Text holds control characters XML cannot store".into());
        }
        Ok(())
    }

    fn element(self, field: EditField) -> Option<Element> {
        use EditField::*;
        match (self, field) {
            (_, Title) => element(DC, "dc", "title", None),
            (_, Subject) => element(DC, "dc", "subject", None),
            (_, Description) => element(DC, "dc", "description", None),
            (_, Language) => element(DC, "dc", "language", None),
            (Self::Ooxml, Author) => element(DC, "dc", "creator", None),
            (Self::Ooxml, Keywords) => element(CP, "cp", "keywords", None),
            (Self::Ooxml, LastModifiedBy) => element(CP, "cp", "lastModifiedBy", None),
            (Self::OpenDocument, Author) => element(META, "meta", "initial-creator", None),
            (Self::OpenDocument, Keywords) => element(META, "meta", "keyword", Some(',')),
            (Self::OpenDocument, LastModifiedBy) => element(DC, "dc", "creator", None),
            (Self::Epub, Author) => element(DC, "dc", "creator", Some(';')),
            (Self::Epub, Keywords) => element(DC, "dc", "subject", Some(',')),
            (Self::Epub, Publisher) => element(DC, "dc", "publisher", None),
            (Self::Epub, Copyright) => element(DC, "dc", "rights", None),
            _ => None,
        }
    }

    /// The element of `tree` holding the fields.
    fn container(self, tree: &XmlTree) -> Result<NodeId, String> {
        let root = tree.root();
        match self {
            Self::Ooxml => tree.is(root, CP, "coreProperties").then_some(root),
            Self::OpenDocument => tree.child(root, OFFICE, "meta"),
            Self::Epub => tree.child(root, OPF, "metadata"),
        }
        .ok_or_else(|| "The package's metadata has an unexpected shape".into())
    }

    /// The part holding the fields.
    fn part_name(self, archive: &mut ZipArchive<File>) -> Result<String, String> {
        match self {
            Self::Ooxml => Ok("docProps/core.xml".into()),
            Self::OpenDocument => Ok("meta.xml".into()),
            Self::Epub => {
                let container = part(archive, "META-INF/container.xml")?;
                roxmltree::Document::parse(&container)
                    .map_err(|e| format!("Invalid container.xml: {e}"))?
                    .descendants()
                    .find(|n| n.tag_name().name() == "rootfile")
                    .and_then(|n| n.attribute("full-path"))
                    .map(str::to_owned)
                    .ok_or_else(|| "The EPUB names no package document".into())
            }
        }
    }
}

fn open(path: &Path) -> Result<ZipArchive<File>, String> {
    let file = File::open(path).map_err(|e| format!("Unable to read the file: {e}"))?;
    ZipArchive::new(file).map_err(|e| format!("Invalid package: {e}"))
}

fn part(archive: &mut ZipArchive<File>, name: &str) -> Result<String, String> {
    let entry = archive.by_name(name).map_err(|e| match e {
        zip::result::ZipError::FileNotFound => format!("The package has no {name}"),
        e => format!("Unreadable {name}: {e}"),
    })?;
    let mut text = String::new();
    entry
        .take(PART_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("Unreadable {name}: {e}"))?;
    if text.len() as u64 > PART_BYTES {
        return Err(format!("{name} is too large"));
    }
    Ok(text)
}

fn parse(xml: &str) -> Result<XmlTree, String> {
    XmlTree::parse(xml).map_err(|e| format!("Invalid XML: {e}"))
}

/// The text of an element, entities resolved.
fn text_of(tree: &XmlTree, node: NodeId) -> String {
    let mut markup = String::new();
    for child in tree.children(node) {
        markup.push_str(&tree.outer(*child));
    }
    roxmltree::Document::parse(&format!("<t>{markup}</t>"))
        .ok()
        .map(|doc| {
            doc.root_element()
                .descendants()
                .filter(|n| n.is_text())
                .filter_map(|n| n.text())
                .collect::<String>()
        })
        .unwrap_or(markup)
}

fn matching(tree: &XmlTree, container: NodeId, at: Element) -> Vec<NodeId> {
    tree.elements(container)
        .filter(|node| tree.is(*node, at.namespace, at.local))
        .collect()
}

fn values(xml: &str, kind: PackageKind) -> Result<BTreeMap<EditField, String>, String> {
    let tree = parse(xml)?;
    let container = kind.container(&tree)?;
    let mut out = BTreeMap::new();
    for field in kind.fields() {
        let Some(at) = kind.element(*field) else {
            continue;
        };
        let separator = match at.split {
            Some(';') => "; ",
            _ => ", ",
        };
        let text = matching(&tree, container, at)
            .into_iter()
            .map(|node| text_of(&tree, node).trim().to_owned())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(separator);
        if !text.is_empty() {
            out.insert(*field, text);
        }
    }
    Ok(out)
}

pub(super) fn read(path: &Path, kind: PackageKind) -> Result<BTreeMap<EditField, String>, String> {
    let mut archive = open(path)?;
    let name = kind.part_name(&mut archive)?;
    values(&part(&mut archive, &name)?, kind)
}

/// The prefix the part already binds to `namespace`, on the root or the
/// container.
fn bound(tree: &XmlTree, container: NodeId, namespace: &str) -> Option<String> {
    [tree.root(), container].into_iter().find_map(|node| {
        tree.attr_names(node).into_iter().find_map(|name| {
            let prefix = name.strip_prefix("xmlns:")?;
            (tree.attr(node, &name).as_deref() == Some(namespace)).then(|| prefix.to_owned())
        })
    })
}

fn set_text(tree: &mut XmlTree, node: NodeId, text: &str) -> Result<(), String> {
    let child = tree
        .fragment_one(&escape(text))
        .map_err(|e| format!("Unable to write the value: {e}"))?;
    tree.clear(node);
    tree.append(node, child);
    Ok(())
}

fn new_element(
    tree: &mut XmlTree,
    container: NodeId,
    at: Element,
    text: &str,
) -> Result<NodeId, String> {
    let root = tree.root();
    let (prefix, declare) = match bound(tree, container, at.namespace) {
        Some(prefix) => {
            let on_root = tree
                .attr(root, &format!("xmlns:{prefix}"))
                .is_some_and(|ns| ns == at.namespace);
            (prefix, !on_root)
        }
        None => (at.prefix.to_owned(), true),
    };
    let declaration = match declare {
        true => format!(" xmlns:{prefix}=\"{}\"", at.namespace),
        false => String::new(),
    };
    let name = format!("{prefix}:{}", at.local);
    tree.fragment_one(&format!("<{name}{declaration}>{}</{name}>", escape(text)))
        .map_err(|e| format!("Unable to add the field: {e}"))
}

/// Remove `node`, and any EPUB `meta` that refines it.
fn remove(tree: &mut XmlTree, container: NodeId, node: NodeId) {
    if let Some(id) = tree.attr(node, "id") {
        let target = format!("#{id}");
        let refining: Vec<_> = tree
            .elements(container)
            .filter(|n| tree.attr(*n, "refines").as_deref() == Some(target.as_str()))
            .collect();
        for meta in refining {
            tree.detach(meta);
        }
    }
    tree.detach(node);
}

fn apply(
    tree: &mut XmlTree,
    container: NodeId,
    at: Element,
    edit: &FieldEdit,
) -> Result<(), String> {
    let wanted: Vec<&str> = match edit {
        FieldEdit::Clear => Vec::new(),
        FieldEdit::Set(text) => match at.split {
            Some(split) => text
                .split(split)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .collect(),
            None => vec![text],
        },
    };
    let existing = matching(tree, container, at);
    let mut last = None;
    for (index, value) in wanted.iter().enumerate() {
        last = Some(match existing.get(index) {
            // Reused so attributes such as `id` and `xsi:type` stay.
            Some(node) => {
                set_text(tree, *node, value)?;
                *node
            }
            None => {
                let node = new_element(tree, container, at, value)?;
                match last {
                    Some(previous) => tree.insert_after(previous, node),
                    None => tree.append(container, node),
                }
                node
            }
        });
    }
    for node in existing.into_iter().skip(wanted.len()) {
        remove(tree, container, node);
    }
    Ok(())
}

/// Drop every personal property, keeping what the format requires.
fn strip(tree: &mut XmlTree, container: NodeId, kind: PackageKind) {
    const EPUB: [&str; 8] = [
        "creator",
        "contributor",
        "publisher",
        "description",
        "subject",
        "rights",
        "date",
        "source",
    ];
    let doomed: Vec<_> = tree
        .elements(container)
        .filter(|node| match kind {
            PackageKind::Ooxml => true,
            PackageKind::OpenDocument => !tree.is(*node, META, "document-statistic"),
            PackageKind::Epub => EPUB.iter().any(|local| tree.is(*node, DC, local)),
        })
        .collect();
    for node in doomed {
        remove(tree, container, node);
    }
}

fn patched_part(xml: &str, kind: PackageKind, patch: &MetadataPatch) -> Result<String, String> {
    let mut tree = parse(xml)?;
    let container = kind.container(&tree)?;
    if patch.strip.is_some() {
        strip(&mut tree, container, kind);
    }
    for (field, edit) in &patch.fields {
        let at = kind.element(*field).ok_or("Unsupported field")?;
        apply(&mut tree, container, at, edit)?;
    }
    Ok(tree.serialize())
}

/// OOXML keeps the company and manager names beside the core properties.
fn patched_app(xml: &str) -> Result<String, String> {
    let mut tree = parse(xml)?;
    let root = tree.root();
    let doomed: Vec<_> = tree
        .elements(root)
        .filter(|n| tree.is(*n, EP, "Company") || tree.is(*n, EP, "Manager"))
        .collect();
    for node in doomed {
        tree.detach(node);
    }
    Ok(tree.serialize())
}

/// OOXML custom properties hold client, author and matter names.
fn emptied(xml: &str) -> Result<String, String> {
    let mut tree = parse(xml)?;
    let root = tree.root();
    let doomed: Vec<_> = tree.elements(root).collect();
    for node in doomed {
        tree.detach(node);
    }
    Ok(tree.serialize())
}

/// A preview picture of the first page, which a strip removes whole.
fn is_thumbnail(kind: PackageKind, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    match kind {
        PackageKind::Ooxml => name.starts_with("docprops/thumbnail."),
        PackageKind::OpenDocument => name.starts_with("thumbnails/"),
        PackageKind::Epub => false,
    }
}

/// `xml` without the root's entries naming a thumbnail in `attribute`.
fn unlisted(xml: &str, kind: PackageKind, attribute: &str) -> Result<String, String> {
    let mut tree = parse(xml)?;
    let root = tree.root();
    let doomed: Vec<_> = tree
        .elements(root)
        .filter(|node| {
            tree.attr_names(*node).iter().any(|name| {
                name.rsplit(':').next() == Some(attribute)
                    && tree
                        .attr(*node, name)
                        .is_some_and(|v| is_thumbnail(kind, v.trim_start_matches('/')))
            })
        })
        .collect();
    for node in doomed {
        tree.detach(node);
    }
    Ok(tree.serialize())
}

/// Overwrite `staged` with `source`'s package, its metadata parts patched.
pub(super) fn patch_package(
    source: &Path,
    staged: &Path,
    kind: PackageKind,
    patch: &MetadataPatch,
) -> Result<(), String> {
    let mut archive = open(source)?;
    if archive
        .file_names()
        .any(|name| SIGNATURES.iter().any(|s| name.starts_with(s)))
    {
        return Err(
            "This document is digitally signed; editing it would break the signature".into(),
        );
    }
    let name = kind.part_name(&mut archive)?;
    let mut parts = BTreeMap::new();
    let xml = part(&mut archive, &name)?;
    parts.insert(name.clone(), patched_part(&xml, kind, patch)?);
    let mut removed = BTreeSet::new();
    if patch.strip.is_some() {
        removed = archive
            .file_names()
            .filter(|name| is_thumbnail(kind, name))
            .map(str::to_owned)
            .collect();
        type Rewrite = fn(&str, PackageKind) -> Result<String, String>;
        let rewrites: &[(&str, Rewrite)] = match kind {
            PackageKind::Ooxml => &[
                ("docProps/app.xml", |xml, _| patched_app(xml)),
                ("docProps/custom.xml", |xml, _| emptied(xml)),
                ("_rels/.rels", |xml, kind| unlisted(xml, kind, "Target")),
                ("[Content_Types].xml", |xml, kind| {
                    unlisted(xml, kind, "PartName")
                }),
            ],
            PackageKind::OpenDocument => &[("META-INF/manifest.xml", |xml, kind| {
                unlisted(xml, kind, "full-path")
            })],
            PackageKind::Epub => &[],
        };
        for (name, rewrite) in rewrites {
            // The package lists change only when a thumbnail goes.
            let listing = !name.starts_with("docProps/");
            if (listing && removed.is_empty()) || archive.index_for_name(name).is_none() {
                continue;
            }
            let xml = part(&mut archive, name)?;
            parts.insert((*name).to_owned(), rewrite(&xml, kind)?);
        }
    }

    let failed = |e: &dyn std::fmt::Display| format!("Unable to write the package: {e}");
    let file = File::create(staged).map_err(|e| failed(&e))?;
    let mut writer = ZipWriter::new(file);
    writer.set_raw_comment(archive.comment().into());
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(|e| failed(&e))?;
        if removed.contains(entry.name()) {
            continue;
        }
        match parts.get(entry.name()) {
            Some(xml) => {
                let mut options =
                    SimpleFileOptions::default().compression_method(entry.compression());
                if let Some(time) = entry.last_modified() {
                    options = options.last_modified_time(time);
                }
                writer
                    .start_file(entry.name(), options)
                    .map_err(|e| failed(&e))?;
                writer.write_all(xml.as_bytes()).map_err(|e| failed(&e))?;
            }
            None => writer.raw_copy_file(entry).map_err(|e| failed(&e))?,
        }
    }
    writer.finish().map_err(|e| failed(&e))?;
    verify(&mut archive, staged, &parts, &removed)
}

/// Every member in order: patched parts hold what was written, the rest the
/// source's compressed bytes.
fn verify(
    source: &mut ZipArchive<File>,
    staged: &Path,
    parts: &BTreeMap<String, String>,
    removed: &BTreeSet<String>,
) -> Result<(), String> {
    const BROKEN: &str = "The written package did not match the source; nothing was saved";
    let mut written = open(staged)?;
    if written.len() + removed.len() != source.len() {
        return Err(BROKEN.into());
    }
    let mut at = 0;
    for index in 0..source.len() {
        let name = source
            .by_index_raw(index)
            .map_err(|e| e.to_string())?
            .name()
            .to_owned();
        if removed.contains(&name) {
            continue;
        }
        let written_at = at;
        at += 1;
        if let Some(xml) = parts.get(&name) {
            if part(&mut written, &name)? != *xml {
                return Err(BROKEN.into());
            }
            continue;
        }
        let mut before = source.by_index_raw(index).map_err(|e| e.to_string())?;
        let mut after = written
            .by_index_raw(written_at)
            .map_err(|e| e.to_string())?;
        if before.name() != after.name()
            || before.crc32() != after.crc32()
            || !same_bytes(&mut before, &mut after)?
        {
            return Err(BROKEN.into());
        }
    }
    Ok(())
}

fn same_bytes(a: &mut impl Read, b: &mut impl Read) -> Result<bool, String> {
    let (mut left, mut right) = (Vec::new(), Vec::new());
    loop {
        left.clear();
        right.clear();
        let n = a
            .take(64 * 1024)
            .read_to_end(&mut left)
            .map_err(|e| e.to_string())?;
        b.take(64 * 1024)
            .read_to_end(&mut right)
            .map_err(|e| e.to_string())?;
        if left != right {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}
