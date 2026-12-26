//! Building new PDFs out of pages of existing ones (#576) with `lopdf`: the
//! one page copier behind Split and Merge. Only objects a copied page
//! actually uses are carried over, so a part of a large document stays small.
//! Outlines survive and are retargeted, and layers keep their visibility;
//! forms and tags do not.

mod layers;
mod outline;

pub use outline::Bookmark;

use std::collections::{HashMap, HashSet, VecDeque};

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};

/// Size and modification time, to notice a source edited behind our back.
pub type FileStamp = Option<(u64, Option<std::time::SystemTime>)>;

pub fn file_stamp(path: &std::path::Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

pub const UNREADABLE: &str = "Cannot read this PDF · try Repair PDF";
pub const PROTECTED: &str = "Protected PDF · it can't be split or merged";
/// Attributes a page may inherit from its ancestors.
const INHERITED: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

/// A parsed source document.
pub struct Source {
    doc: Document,
    pages: Vec<ObjectId>,
}

impl Source {
    pub fn load(bytes: &[u8]) -> Result<Self, String> {
        let doc = Document::load_mem(bytes).map_err(|_| UNREADABLE)?;
        if doc.is_encrypted() || doc.was_encrypted() {
            return Err(PROTECTED.into());
        }
        let pages: Vec<_> = doc.get_pages().into_values().collect();
        if pages.is_empty() {
            return Err("This PDF has no pages".into());
        }
        Ok(Self { doc, pages })
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// What this document has that a copy of its pages will not.
    pub fn losses(&self) -> Vec<&'static str> {
        let Ok(catalog) = self.doc.catalog() else {
            return Vec::new();
        };
        let form = catalog
            .get(b"AcroForm")
            .ok()
            .and_then(|f| resolve(&self.doc, f))
            .and_then(|f| f.as_dict().ok());
        let signed = form.is_some_and(|f| {
            f.get(b"SigFlags")
                .and_then(Object::as_i64)
                .is_ok_and(|n| n & 1 == 1)
        });
        [
            ("form fields", form.is_some()),
            ("signatures", signed),
            ("page labels", catalog.has(b"PageLabels")),
        ]
        .into_iter()
        .filter_map(|(name, lost)| lost.then_some(name))
        .collect()
    }

    /// The document outline, with zero-based page targets.
    pub fn outline(&self) -> Vec<Bookmark> {
        outline::read(&self.doc, &self.pages)
    }
}

/// A new document under construction.
pub struct Assembly {
    out: Document,
    root: ObjectId,
    pages: Vec<ObjectId>,
    outline: Vec<Bookmark>,
    layers: layers::Layers,
}

impl Default for Assembly {
    fn default() -> Self {
        let mut out = Document::with_version("1.7");
        let root = out.new_object_id();
        Self {
            out,
            root,
            pages: Vec::new(),
            outline: Vec::new(),
            layers: Default::default(),
        }
    }
}

impl Assembly {
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Append zero-based `pages` of `source`, in order; repeats are copied.
    /// The source outline follows the pages that survive, under one `wrap`
    /// entry when given.
    pub fn append(
        &mut self,
        source: &Source,
        pages: &[usize],
        wrap: Option<&str>,
    ) -> Result<(), String> {
        let first = self.pages.len();
        let mut map = HashMap::new();
        let mut targets = Vec::with_capacity(pages.len());
        // Zero-based source page to its first position in the output.
        let mut moved = HashMap::new();
        for &index in pages {
            let id = *source.pages.get(index).ok_or("A page is out of range")?;
            let new = self.out.new_object_id();
            map.entry(id).or_insert(new);
            moved.entry(index).or_insert(self.pages.len());
            targets.push((id, new));
            self.pages.push(new);
        }
        let skipped = tree_objects(&source.doc, &source.pages);
        let mut copier = Copier {
            from: &source.doc,
            out: &mut self.out,
            map,
            skipped,
            queue: VecDeque::new(),
        };
        for (id, new) in targets {
            let mut page = flat_page(&source.doc, id)?;
            prune_xobjects(&source.doc, id, &mut page);
            let mut copied = copier.dictionary(&page);
            copied.set("Parent", self.root);
            copier.out.objects.insert(new, Object::Dictionary(copied));
        }
        self.layers.append(&source.doc, &mut copier);
        copier.drain();
        let entries = outline::retarget(source.outline(), &moved);
        match wrap {
            Some(title) if !pages.is_empty() => self.outline.push(Bookmark {
                title: title.to_owned(),
                page: Some(first),
                children: entries,
            }),
            _ => self.outline.extend(entries),
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        if self.pages.is_empty() {
            return Err("No pages were selected".into());
        }
        let kids: Vec<Object> = self.pages.iter().map(|&id| id.into()).collect();
        let mut tree = Dictionary::new();
        tree.set("Type", Object::Name(b"Pages".to_vec()));
        tree.set("Count", kids.len() as i64);
        tree.set("Kids", kids);
        self.out.objects.insert(self.root, Object::Dictionary(tree));
        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", self.root);
        if let Some(outlines) = outline::write(&mut self.out, &self.pages, &self.outline) {
            catalog.set("Outlines", outlines);
        }
        if let Some(layers) = self.layers.finish() {
            catalog.set("OCProperties", layers);
        }
        let catalog = self.out.add_object(catalog);
        self.out.trailer.set("Root", catalog);
        self.out.compress();
        let mut bytes = Vec::new();
        self.out
            .save_to(&mut bytes)
            .map_err(|_| "Cannot write the PDF")?;
        Ok(bytes)
    }
}

/// `bytes` with its pages in a new `order` (old index per new position).
/// Page objects keep their identity, so bookmarks and links still land.
pub fn reorder(bytes: &[u8], order: &[usize]) -> Result<Vec<u8>, String> {
    let mut source = Source::load(bytes)?;
    let mut seen = vec![false; source.pages.len()];
    if order.len() != seen.len()
        || order
            .iter()
            .any(|&i| seen.get_mut(i).is_none_or(|s| std::mem::replace(s, true)))
    {
        return Err("The new page order does not match the document".into());
    }
    let doc = &mut source.doc;
    let root = doc
        .catalog()
        .and_then(|c| c.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|_| UNREADABLE)?;
    let mut flat = Vec::with_capacity(order.len());
    for &index in order {
        let id = source.pages[index];
        let mut page = flat_page(doc, id)?;
        page.set("Parent", root);
        flat.push((id, page));
    }
    let kids: Vec<Object> = flat.iter().map(|(id, _)| (*id).into()).collect();
    for (id, page) in flat {
        doc.objects.insert(id, Object::Dictionary(page));
    }
    let tree = doc.get_dictionary_mut(root).map_err(|_| UNREADABLE)?;
    tree.set("Count", kids.len() as i64);
    tree.set("Kids", kids);
    doc.prune_objects();
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|_| "Cannot write the reordered PDF")?;
    Ok(out)
}

/// Page and page-tree objects of a source; references to the ones not being
/// copied become null instead of dragging them along.
fn tree_objects(doc: &Document, pages: &[ObjectId]) -> HashSet<ObjectId> {
    let mut all: HashSet<ObjectId> = pages.iter().copied().collect();
    for &page in pages {
        let mut at = page;
        while let Ok(parent) = doc
            .get_dictionary(at)
            .and_then(|d| d.get(b"Parent"))
            .and_then(Object::as_reference)
        {
            if !all.insert(parent) {
                break;
            }
            at = parent;
        }
    }
    all
}

/// The page dictionary with inherited attributes filled in and no parent.
fn flat_page(doc: &Document, id: ObjectId) -> Result<Dictionary, String> {
    let mut page = doc.get_dictionary(id).map_err(|_| UNREADABLE)?.clone();
    let mut parent = page.get(b"Parent").and_then(Object::as_reference).ok();
    let mut seen = HashSet::new();
    while let Some(id) = parent.filter(|&id| seen.insert(id)) {
        let node = doc.get_dictionary(id).map_err(|_| UNREADABLE)?;
        for key in INHERITED {
            if !page.has(key)
                && let Ok(value) = node.get(key)
            {
                page.set(key, value.clone());
            }
        }
        parent = node.get(b"Parent").and_then(Object::as_reference).ok();
    }
    for key in [&b"Parent"[..], b"B", b"StructParents"] {
        page.remove(key);
    }
    Ok(page)
}

pub(crate) fn resolve<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    doc.dereference(object).ok().map(|(_, object)| object)
}

/// Documents often share one resource dictionary across every page. Keep only
/// the images and forms this page draws.
fn prune_xobjects(doc: &Document, id: ObjectId, page: &mut Dictionary) {
    let Some(resources) = page
        .get(b"Resources")
        .ok()
        .and_then(|r| resolve(doc, r))
        .and_then(|r| r.as_dict().ok())
    else {
        return;
    };
    let Some(xobjects) = resources
        .get(b"XObject")
        .ok()
        .and_then(|x| resolve(doc, x))
        .and_then(|x| x.as_dict().ok())
    else {
        return;
    };
    let content = doc.get_page_content(id);
    let mut used = HashSet::new();
    if drawn_names(doc, &content, xobjects, &mut used).is_none() {
        return;
    }
    let mut kept = Dictionary::new();
    for (name, value) in xobjects.iter() {
        if used.contains(name.as_slice()) {
            kept.set(name.clone(), value.clone());
        }
    }
    let mut resources = resources.clone();
    resources.set("XObject", kept);
    page.set("Resources", resources);
}

/// Names `content` draws, following forms that borrow the page's resources.
/// `None` when any of it cannot be decoded, so nothing may be dropped.
fn drawn_names(
    doc: &Document,
    content: &[u8],
    xobjects: &Dictionary,
    used: &mut HashSet<Vec<u8>>,
) -> Option<()> {
    for operation in Content::decode(content).ok()?.operations {
        if operation.operator != "Do" {
            continue;
        }
        let name = operation.operands.first()?.as_name().ok()?.to_vec();
        if !used.insert(name.clone()) {
            continue;
        }
        let Some(Object::Stream(form)) = xobjects.get(&name).ok().and_then(|x| resolve(doc, x))
        else {
            continue;
        };
        let is_form = form
            .dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .is_ok_and(|s| s == b"Form");
        if is_form && !form.dict.has(b"Resources") {
            let body = form.get_plain_content().ok()?;
            drawn_names(doc, &body, xobjects, used)?;
        }
    }
    Some(())
}

struct Copier<'a> {
    from: &'a Document,
    out: &'a mut Document,
    map: HashMap<ObjectId, ObjectId>,
    skipped: HashSet<ObjectId>,
    queue: VecDeque<(ObjectId, ObjectId)>,
}

impl Copier<'_> {
    fn object(&mut self, object: &Object) -> Object {
        match object {
            Object::Reference(id) => {
                if let Some(&new) = self.map.get(id) {
                    Object::Reference(new)
                } else if self.skipped.contains(id) || !self.from.objects.contains_key(id) {
                    Object::Null
                } else {
                    let new = self.out.new_object_id();
                    self.map.insert(*id, new);
                    self.queue.push_back((*id, new));
                    Object::Reference(new)
                }
            }
            Object::Array(items) => Object::Array(items.iter().map(|i| self.object(i)).collect()),
            Object::Dictionary(d) => Object::Dictionary(self.dictionary(d)),
            Object::Stream(stream) => {
                let mut copy = stream.clone();
                copy.dict = self.dictionary(&stream.dict);
                Object::Stream(copy)
            }
            other => other.clone(),
        }
    }

    fn dictionary(&mut self, dictionary: &Dictionary) -> Dictionary {
        let mut copy = Dictionary::new();
        for (key, value) in dictionary.iter() {
            // Named destinations live in the catalog, which is not copied.
            let explicit = matches!(key.as_slice(), b"Dest" | b"D")
                .then(|| outline::named(self.from, value))
                .flatten();
            let value = self.object(explicit.as_ref().unwrap_or(value));
            copy.set(key.clone(), value);
        }
        copy
    }

    fn drain(&mut self) {
        while let Some((old, new)) = self.queue.pop_front() {
            let from = self.from;
            if let Some(object) = from.objects.get(&old) {
                let copy = self.object(object);
                self.out.objects.insert(new, copy);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
