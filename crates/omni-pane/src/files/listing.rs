use super::{HashSet, Path, PathBuf, name};
use objc2_foundation::NSString;
use omni_core::favorites::{RowSection, canonicalize, same_target};
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;

/// Favorite membership of one emitted path, judged against the favorites
/// set itself — never propagated from a parent section or ancestor row.
/// Canonical matching covers non-canonical spellings (symlink entries).
fn in_favorites(pins: &[PathBuf], path: &Path) -> bool {
    pins.iter().any(|p| same_target(p, path, &canonicalize))
}

/// Injectable filesystem listing seam (reused by #176 folder sizes).
pub(super) trait DirSource: Send + Sync {
    fn read_dir(&self, path: &Path, hidden: bool, details: bool) -> Result<Vec<Row>, String>;
}

/// Pure display label for the directory-tab Kind column. Does not reuse the
/// omni-core viewer classifier.
pub(super) fn kind_label(path: &Path, folder: bool) -> String {
    if folder {
        return "Folder".to_owned();
    }
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if !ext.is_empty() => ext.to_uppercase(),
        _ => "File".to_owned(),
    }
}

/// Max extensionless regular files content-sniffed per folder read; the rest
/// fall back to the generic "File" label.
const SNIFF_BUDGET_PER_READ: usize = 256;

/// Shared directory-tab row construction: zero-I/O extension Kind label plus
/// bounded content sniffing for extensionless regular files (`details` mode
/// only; the sidebar tree never sniffs).
fn row_from_entry(
    entry: std::fs::DirEntry,
    folder: bool,
    details: bool,
    sniff_budget: &mut usize,
) -> Row {
    let path = entry.path();
    let mut kind = kind_label(&path, folder);
    // Sniff only when the extension yields nothing: extension-bearing names
    // (including dotfiles with a secondary extension like `.env.local`) never
    // read bytes. Symlinks (incl. broken ones) are skipped via `is_file`.
    if details
        && !folder
        && kind == "File"
        && entry.file_type().is_ok_and(|t| t.is_file())
        && *sniff_budget > 0
    {
        *sniff_budget -= 1;
        kind = omni_core::viewer::sniff_file_kind(&path).to_owned();
    }
    let mut row = Row {
        path: path.clone(),
        folder,
        depth: 0,
        favorite: false,
        section: RowSection::Entry,
        missing: false,
        kind,
        size: String::new(),
        date: String::new(),
    };
    if details && let Ok(m) = entry.metadata() {
        if !folder {
            row.size = size(m.len())
        }
        let time = m.mtime();
        // localtime_r initializes the caller-owned tm on success.
        let mut tm = std::mem::MaybeUninit::uninit();
        if !unsafe { libc::localtime_r(&time, tm.as_mut_ptr()) }.is_null() {
            let t = unsafe { tm.assume_init() };
            row.date = format!(
                "{:04}-{:02}-{:02}  {:02}:{:02}",
                t.tm_year + 1900,
                t.tm_mon + 1,
                t.tm_mday,
                t.tm_hour,
                t.tm_min
            )
        }
    }
    row
}

/// Live directory-tab footer counts derived purely from the current visible
/// rows (no filesystem reads): total items (files + subfolders, header or
/// placeholder rows excluded) and how many of them are dot-prefixed hidden
/// entries. Hidden rows only appear in `rows` when hidden files are shown,
/// so the toggle state is already reflected in the input.
pub(super) fn directory_counts(rows: &[Row]) -> (usize, usize) {
    let mut items = 0usize;
    let mut hidden = 0usize;
    for row in rows {
        if row.section.is_header() {
            continue;
        }
        items += 1;
        if name(&row.path).starts_with('.') {
            hidden += 1;
        }
    }
    (items, hidden)
}

/// One directory read shared by the cached directory-source and the fallback
/// listing path: builds rows and natural-sorts them (folders first).
fn read_entries(
    path: &Path,
    hidden: bool,
    details: bool,
) -> Result<Vec<(objc2::rc::Retained<NSString>, Row)>, String> {
    let entries = std::fs::read_dir(path).map_err(|e| format!("{} · {e}", name(path)))?;
    let mut sniff_budget = SNIFF_BUDGET_PER_READ;
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let label = entry.file_name();
        if !hidden && label.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let folder = entry
            .file_type()
            .is_ok_and(|t| t.is_dir() || (t.is_symlink() && entry.path().is_dir()));
        let row = row_from_entry(entry, folder, details, &mut sniff_budget);
        rows.push((NSString::from_str(&label.to_string_lossy()), row));
    }
    rows.sort_by(|(a, x), (b, y)| {
        y.folder
            .cmp(&x.folder)
            .then_with(|| a.localizedStandardCompare(b).into())
    });
    Ok(rows)
}

/// Default OS filesystem implementation of [`DirSource`].
pub(super) struct FsDirSource;

impl DirSource for FsDirSource {
    fn read_dir(&self, path: &Path, hidden: bool, details: bool) -> Result<Vec<Row>, String> {
        Ok(read_entries(path, hidden, details)?
            .into_iter()
            .map(|(_, row)| row)
            .collect())
    }
}

/// Per-directory listing cache: stores direct children for currently expanded
/// directories (and the active directory tab) so expand, collapse, and targeted
/// watcher invalidations avoid re-reading untouched directories.
#[derive(Clone, Default)]
pub(super) struct ListingCache {
    entries: HashMap<PathBuf, Vec<Row>>,
}

impl ListingCache {
    pub fn invalidate(&mut self, dir: &Path) {
        self.entries.remove(dir);
    }

    pub fn invalidate_under(&mut self, prefix: &Path) {
        self.entries.retain(|k, _| !k.starts_with(prefix));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn remove(&mut self, dir: &Path) {
        self.entries.remove(dir);
    }

    #[cfg(test)]
    pub fn cached_len(&self) -> usize {
        self.entries.len()
    }

    pub fn load(
        &mut self,
        roots: &[PathBuf],
        pins: &[PathBuf],
        dir: Option<&Path>,
        expanded: &HashSet<PathBuf>,
        favorites_expanded: bool,
        hidden: bool,
        source: &dyn DirSource,
    ) -> Listing {
        let mut list = Listing::default();
        if let Some(dir) = dir {
            // Directory-tab mode keeps only its own directory entry.
            self.entries.retain(|k, _| k == dir);
            self.flatten_dir(
                dir,
                0,
                &HashSet::new(),
                hidden,
                true,
                pins,
                source,
                &mut list,
            );
        } else {
            // Keep memory proportional to expanded folders. Collapsing the
            // Favorites group changes no expansion set entry, so cached
            // listings survive untouched and collapse performs zero reads.
            self.entries.retain(|k, _| expanded.contains(k));
            list.rows.push(Row::header(RowSection::FavoritesHeader));
            if favorites_expanded {
                for p in pins {
                    // Missing-on-disk targets render dimmed and never
                    // expand; existence is judged here, without error text.
                    let missing = !p.exists();
                    let folder = p.is_dir();
                    list.rows
                        .push(Row::favorite_entry(p.clone(), folder, true, missing));
                    if folder && !missing && expanded.contains(p) {
                        self.flatten_dir(p, 1, expanded, hidden, false, pins, source, &mut list);
                    }
                }
            }
            if !roots.is_empty() {
                list.rows.push(Row::header(RowSection::WorkspaceDivider));
                for p in roots {
                    let mut root = Row::folder(p.clone(), false);
                    root.favorite = in_favorites(pins, p);
                    list.rows.push(root);
                    if expanded.contains(p) {
                        self.flatten_dir(p, 1, expanded, hidden, false, pins, source, &mut list);
                    }
                }
            }
        }
        list
    }

    #[allow(clippy::too_many_arguments)]
    fn flatten_dir(
        &mut self,
        path: &Path,
        depth: usize,
        expanded: &HashSet<PathBuf>,
        hidden: bool,
        details: bool,
        pins: &[PathBuf],
        source: &dyn DirSource,
        list: &mut Listing,
    ) {
        list.watched.insert(path.to_owned());
        if !self.entries.contains_key(path) {
            match source.read_dir(path, hidden, details) {
                Ok(rows) => {
                    self.entries.insert(path.to_owned(), rows);
                }
                Err(err) => {
                    list.error = Some(err);
                    return;
                }
            }
        }
        let children = self.entries[path].clone();
        for mut row in children {
            row.depth = depth;
            // Favorite membership is per emitted path against the favorites
            // set, never inherited from an ancestor: a child of a pinned
            // directory tab or workspace root only carries the star when it
            // is itself favorited.
            row.favorite = in_favorites(pins, &row.path);
            let recurse = (row.folder && expanded.contains(&row.path)).then(|| row.path.clone());
            list.rows.push(row);
            if let Some(child) = recurse {
                self.flatten_dir(
                    &child,
                    depth + 1,
                    expanded,
                    hidden,
                    false,
                    pins,
                    source,
                    list,
                );
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Row {
    pub path: PathBuf,
    pub depth: usize,
    pub folder: bool,
    pub favorite: bool,
    /// Which sidebar band this row belongs to; headers are non-selectable.
    pub section: RowSection,
    /// Missing on disk: render dimmed and never expand.
    pub missing: bool,
    pub kind: String,
    pub size: String,
    pub date: String,
}

impl Row {
    fn folder(path: PathBuf, favorite: bool) -> Self {
        Self {
            path,
            depth: 0,
            folder: true,
            favorite,
            section: if favorite {
                RowSection::Favorite
            } else {
                RowSection::Entry
            },
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            date: String::new(),
        }
    }

    /// A favorite entry: folders expand in place, files render without a
    /// chevron; missing targets are dimmed and non-expandable.
    fn favorite_entry(path: PathBuf, folder: bool, favorite: bool, missing: bool) -> Self {
        Self {
            folder,
            missing,
            ..Self::folder(path, favorite)
        }
    }

    /// A non-selectable section header row. The path is a display-only
    /// placeholder; clicks on headers dispatch to the group, not the path.
    fn header(section: RowSection) -> Self {
        Self {
            path: PathBuf::new(),
            depth: 0,
            folder: false,
            favorite: false,
            section,
            missing: false,
            kind: String::new(),
            size: String::new(),
            date: String::new(),
        }
    }
}

/// #329: the paths a multi-selection may cover, in visual order for the
/// active surface. Section headers are display-only rows with no real path
/// (the Favorites group header, the workspace divider); skipping them keeps
/// non-entry rows out of the selection model, so they can never highlight
/// or be selected. Placeholders and inline inputs never appear in `rows` at
/// all — the inline new-folder input is render-only.
pub(super) fn selectable_paths(rows: &[Row]) -> Vec<PathBuf> {
    rows.iter()
        .filter(|r| !r.section.is_header())
        .map(|r| r.path.clone())
        .collect()
}

#[derive(Default)]
pub(super) struct Listing {
    pub rows: Vec<Row>,
    pub watched: HashSet<PathBuf>,
    pub error: Option<String>,
}

impl Listing {
    pub fn load(
        roots: Vec<PathBuf>,
        pins: Vec<PathBuf>,
        dir: Option<PathBuf>,
        expanded: HashSet<PathBuf>,
        favorites_expanded: bool,
        hidden: bool,
    ) -> Self {
        let mut list = Self::default();
        if let Some(dir) = dir {
            list.read(&dir, 0, &HashSet::new(), hidden, true, &pins)
        } else {
            list.rows.push(Row::header(RowSection::FavoritesHeader));
            if favorites_expanded {
                for p in &pins {
                    let missing = !p.exists();
                    let folder = p.is_dir();
                    list.rows
                        .push(Row::favorite_entry(p.clone(), folder, true, missing));
                    if folder && !missing && expanded.contains(p) {
                        list.read(p, 1, &expanded, hidden, false, &pins)
                    }
                }
            }
            if !roots.is_empty() {
                list.rows.push(Row::header(RowSection::WorkspaceDivider));
                for p in &roots {
                    let mut root = Row::folder(p.clone(), false);
                    root.favorite = in_favorites(&pins, p);
                    list.rows.push(root);
                    if expanded.contains(p) {
                        list.read(p, 1, &expanded, hidden, false, &pins)
                    }
                }
            }
        }
        list
    }
    fn read(
        &mut self,
        path: &Path,
        depth: usize,
        expanded: &HashSet<PathBuf>,
        hidden: bool,
        details: bool,
        pins: &[PathBuf],
    ) {
        self.watched.insert(path.to_owned());
        let rows = match read_entries(path, hidden, details) {
            Ok(v) => v,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        for (_, mut row) in rows {
            row.depth = depth;
            row.favorite = in_favorites(pins, &row.path);
            let recurse = (row.folder && expanded.contains(&row.path)).then(|| row.path.clone());
            self.rows.push(row);
            if let Some(child) = recurse {
                self.read(&child, depth + 1, expanded, hidden, false, pins)
            }
        }
    }
}
fn size(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if n < 1000. || unit == "TB" {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{n:.1} {unit}")
            };
        }
        n /= 1000.;
    }
    unreachable!()
}
// #262 directory-tab content sniffing for extensionless files.
#[cfg(test)]
mod sniff_tests {
    use super::*;
    use std::path::PathBuf;

    const PNG_HEAD: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("omni-list-sniff-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn kinds(dir: &Path, details: bool) -> Vec<(String, String)> {
        FsDirSource
            .read_dir(dir, true, details)
            .unwrap()
            .into_iter()
            .map(|r| (name(&r.path), r.kind))
            .collect()
    }

    #[test]
    fn extensionless_files_sniff_by_content_in_details_mode_only() {
        let dir = scratch("content");
        std::fs::write(dir.join("image_noext"), PNG_HEAD).unwrap();
        std::fs::write(dir.join("script_noext"), "#!/bin/sh\necho hi\n").unwrap();
        std::fs::write(dir.join("plain_noext"), "plain text\n").unwrap();
        std::fs::write(dir.join("binary_noext"), b"ab\x00cd".as_slice()).unwrap();
        std::fs::write(dir.join("named.png"), PNG_HEAD).unwrap();
        std::fs::write(dir.join(".env.local"), "x=1\n").unwrap();

        let by_name = |rows: Vec<_>| rows.into_iter().collect::<HashMap<_, _>>();
        // Directory tab (details): content decides for extensionless names.
        let details = by_name(kinds(&dir, true));
        assert_eq!(details["image_noext"], "PNG");
        assert_eq!(details["script_noext"], "Script");
        assert_eq!(details["plain_noext"], "Text");
        assert_eq!(details["binary_noext"], "File");
        // Named and dotfiles with a secondary extension keep zero-I/O
        // extension labels; the Name column keeps every full filename.
        assert_eq!(details["named.png"], "PNG");
        assert_eq!(details[".env.local"], "LOCAL");
        assert!(details.contains_key("named.png"));

        // Sidebar tree (no details): no sniffing at all.
        let tree = by_name(kinds(&dir, false));
        assert_eq!(tree["image_noext"], "File");
        assert_eq!(tree["script_noext"], "File");
        assert_eq!(tree["named.png"], "PNG");
        assert_eq!(tree[".env.local"], "LOCAL");

        // Name invariant: every surface shows the full filename including
        // extension, and directory-tab kind labels never alter names.
        for rows in [kinds(&dir, true), kinds(&dir, false)] {
            for (name_shown, _) in rows {
                assert!(
                    [
                        "image_noext",
                        "script_noext",
                        "plain_noext",
                        "binary_noext",
                        "named.png",
                        ".env.local"
                    ]
                    .contains(&name_shown.as_str())
                );
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sniff_budget_caps_at_256_per_folder_read_and_cache_holds_kinds() {
        let dir = scratch("budget");
        // 260 extensionless scripts: the first 256 sniff, the rest fall back.
        for i in 0..260usize {
            std::fs::write(dir.join(format!("s{i:03}")), "#!/bin/sh\n").unwrap();
        }
        let scripts = FsDirSource
            .read_dir(&dir, true, true)
            .unwrap()
            .into_iter()
            .filter(|r| r.kind == "Script")
            .count();
        assert_eq!(scripts, SNIFF_BUDGET_PER_READ);
        let files = FsDirSource
            .read_dir(&dir, true, true)
            .unwrap()
            .into_iter()
            .filter(|r| r.name_shown_is_file_fallback())
            .count();
        assert_eq!(files, 4);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Helper placed on Row via the test module to express the "File" fallback
    // count without stringly-typed duplication in assertions.
    impl Row {
        fn name_shown_is_file_fallback(&self) -> bool {
            self.kind == "File"
        }
    }

    #[test]
    fn fallback_fallback_path_sniffs_extensionless_rows_too() {
        // The non-cached Listing::load path shares row construction.
        let dir = scratch("fallback");
        std::fs::write(dir.join("image_noext"), PNG_HEAD).unwrap();
        let list = Listing::load(
            vec![dir.clone()],
            vec![],
            Some(dir.clone()),
            HashSet::new(),
            true,
            true,
        );
        let row = list.rows.iter().find(|r| !r.folder).unwrap();
        assert_eq!(row.kind, "PNG");
        assert_eq!(name(&row.path), "image_noext");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn broken_symlink_and_folders_never_sniff() {
        let dir = scratch("nonregular");
        std::fs::create_dir(dir.join("sub")).unwrap();
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(dir.join("broken"));
            std::os::unix::fs::symlink(dir.join("missing"), dir.join("broken")).unwrap();
        }
        let rows: HashMap<String, String> = FsDirSource
            .read_dir(&dir, true, true)
            .unwrap()
            .into_iter()
            .map(|r| (name(&r.path), r.kind))
            .collect();
        assert_eq!(rows["sub"], "Folder");
        #[cfg(unix)]
        assert_eq!(rows["broken"], "File");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cache_invalidate_re_sniffs_modified_extensionless_file() {
        let dir = scratch("resniff");
        let file = dir.join("notes"); // extensionless
        std::fs::write(&file, b"").unwrap();
        let mut cache = ListingCache::default();
        // Directory-tab mode (Some(dir)) lists with details, so extensionless
        // rows are content-sniffed.
        let list = cache.load(
            &[],
            &[dir.clone()],
            Some(dir.as_path()),
            &HashSet::new(),
            true,
            false,
            &FsDirSource,
        );
        let row = list
            .rows
            .iter()
            .find(|r| r.section == RowSection::Entry && !r.folder)
            .unwrap();
        assert_eq!(name(&row.path), "notes");
        assert_eq!(row.kind, "File");

        // A stale cached row must not survive a content change: invalidation
        // forces the reload to re-sniff, flipping the empty file to text.
        cache.invalidate(&dir);
        std::fs::write(&file, "hello world\n").unwrap();
        let list = cache.load(
            &[],
            &[dir.clone()],
            Some(dir.as_path()),
            &HashSet::new(),
            true,
            false,
            &FsDirSource,
        );
        let row = list
            .rows
            .iter()
            .find(|r| r.section == RowSection::Entry && !r.folder)
            .unwrap();
        assert_eq!(row.kind, "Text");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn directory_counts_derive_from_visible_rows_without_io() {
    let row = |p: &str, section: RowSection, missing: bool| Row {
        path: PathBuf::from(p),
        depth: 0,
        folder: false,
        favorite: false,
        section,
        missing,
        kind: String::new(),
        size: String::new(),
        date: String::new(),
    };
    // Headers/placeholders never count; dot-prefixed entries count toward
    // both total and hidden when hidden files are shown.
    let rows = vec![
        row("/d", RowSection::FavoritesHeader, false),
        row("/d", RowSection::WorkspaceDivider, false),
        row("/d/a.txt", RowSection::Entry, false),
        row("/d/sub", RowSection::Entry, false),
        row("/d/.env", RowSection::Entry, false),
        row("/d/.gitignore", RowSection::Entry, false),
    ];
    assert_eq!(directory_counts(&rows), (4, 2));
    // Hidden files hidden: dot entries are absent from the visible rows.
    assert_eq!(directory_counts(&rows[2..4]), (2, 0));
    assert_eq!(directory_counts(&[]), (0, 0));
}

#[test]
fn lazy_tree_and_natural_sort() {
    let dir = std::env::temp_dir().join(format!("omni-list-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(dir.join("z")).unwrap();
    for f in ["file10", "file2", ".hidden"] {
        std::fs::write(dir.join(f), "").unwrap();
    }
    let load = |open, hidden| {
        Listing::load(
            vec![dir.clone()],
            vec![],
            None,
            if open {
                HashSet::from([dir.clone()])
            } else {
                HashSet::new()
            },
            true,
            hidden,
        )
    };
    // Two section headers (Favorites + workspace divider) always lead.
    assert_eq!(load(false, false).rows.len(), 3);
    assert_eq!(load(true, true).rows.len(), 7);
    assert_eq!(
        load(true, false)
            .rows
            .iter()
            .filter(|r| r.depth == 1)
            .map(|r| name(&r.path))
            .collect::<Vec<_>>(),
        ["z", "file2", "file10"]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "synthetic ~10k-tree timing harness for #172 baseline/after profiling"]
fn expand_profile_synthetic_10k_tree() {
    let dir = std::env::temp_dir().join(format!(
        "omni-list-prof-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    // 50 folders x 200 files = 10,000 entries.
    let mut expanded = HashSet::from([dir.clone()]);
    for i in 0..50usize {
        let sub = dir.join(format!("dir-{i:03}"));
        std::fs::create_dir(&sub).unwrap();
        for j in 0..200usize {
            std::fs::write(sub.join(format!("file-{j:03}.txt")), "").unwrap();
        }
        if i < 49 {
            expanded.insert(sub);
        }
    }
    let new_folder = dir.join("dir-049");

    // Warm full listing (49 folders already expanded).
    let t0 = std::time::Instant::now();
    let baseline = Listing::load(
        vec![dir.clone()],
        vec![],
        None,
        expanded.clone(),
        true,
        false,
    );
    let baseline_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // Expand the 50th folder via full reload (before path).
    expanded.insert(new_folder.clone());
    let t1 = std::time::Instant::now();
    let after_full = Listing::load(
        vec![dir.clone()],
        vec![],
        None,
        expanded.clone(),
        true,
        false,
    );
    let full_expand_ms = t1.elapsed().as_secs_f64() * 1000.0;

    // Warm cached listing (49 folders), then expand the 50th folder via ListingCache.
    let mut initial_expanded = expanded.clone();
    initial_expanded.remove(&new_folder);
    let mut cache = ListingCache::default();
    let _ = cache.load(
        std::slice::from_ref(&dir),
        &[],
        None,
        &initial_expanded,
        true,
        false,
        &FsDirSource,
    );
    let t2 = std::time::Instant::now();
    let after_cached = cache.load(
        std::slice::from_ref(&dir),
        &[],
        None,
        &expanded,
        true,
        false,
        &FsDirSource,
    );
    let cached_expand_ms = t2.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "PROFILE 10k tree: initial_rows={} ({baseline_ms:.2} ms), full_expand_rows={} ({full_expand_ms:.2} ms), cached_expand_rows={} ({cached_expand_ms:.2} ms)",
        baseline.rows.len(),
        after_full.rows.len(),
        after_cached.rows.len(),
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct CountingDirSource {
        data: HashMap<PathBuf, Result<Vec<Row>, String>>,
        calls: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl DirSource for CountingDirSource {
        fn read_dir(&self, path: &Path, _hidden: bool, _details: bool) -> Result<Vec<Row>, String> {
            self.calls.lock().unwrap().push(path.to_owned());
            self.data
                .get(path)
                .cloned()
                .unwrap_or_else(|| Ok(Vec::new()))
        }
    }

    fn folder_row(path: PathBuf) -> Row {
        Row {
            path,
            depth: 0,
            folder: true,
            favorite: false,
            section: omni_core::favorites::RowSection::Entry,
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            date: String::new(),
        }
    }

    #[test]
    fn kind_label_table() {
        let cases = [
            ("folder", true, "Folder"),
            ("photo.png", false, "PNG"),
            ("Cargo.toml", false, "TOML"),
            ("archive.tar.gz", false, "GZ"),
            (".gitignore", false, "File"),
            ("Makefile", false, "File"),
            ("notes.äöü", false, "ÄÖÜ"),
        ];
        for (name, folder, expected) in cases {
            assert_eq!(kind_label(Path::new(name), folder), expected, "{name}");
        }
    }

    #[test]
    fn expand_reads_only_new_dir_collapse_reads_none_and_invalidate_targets_one() {
        let root = PathBuf::from("/root");
        let a = root.join("a");
        let b = root.join("b");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut data = HashMap::new();
        data.insert(
            root.clone(),
            Ok(vec![folder_row(a.clone()), folder_row(b.clone())]),
        );
        data.insert(a.clone(), Ok(vec![folder_row(a.join("leaf"))]));
        data.insert(b.clone(), Ok(vec![folder_row(b.join("leaf"))]));
        let src = CountingDirSource {
            data,
            calls: calls.clone(),
        };

        let mut cache = ListingCache::default();
        let mut expanded = HashSet::from([root.clone(), a.clone()]);
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            true,
            false,
            &src,
        );
        assert_eq!(list.rows.len(), 6); // 2 headers + root + a + 2 kids
        assert_eq!(calls.lock().unwrap().len(), 2); // root + a

        // Expanding `b` reads ONLY `b` (exact count = 1 new read).
        calls.lock().unwrap().clear();
        expanded.insert(b.clone());
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            true,
            false,
            &src,
        );
        assert_eq!(list.rows.len(), 7); // headers + root + b + 2 kids
        assert_eq!(*calls.lock().unwrap(), vec![b.clone()]);

        // Collapsing `a` performs zero reads and drops `a`'s cache entry.
        calls.lock().unwrap().clear();
        expanded.remove(&a);
        cache.remove(&a);
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            true,
            false,
            &src,
        );
        assert_eq!(list.rows.len(), 6);
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(cache.cached_len(), 2); // root + b

        // Invalidating `b` re-reads ONLY `b`.
        calls.lock().unwrap().clear();
        cache.invalidate(&b);
        let _ = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            true,
            false,
            &src,
        );
        assert_eq!(*calls.lock().unwrap(), vec![b.clone()]);
    }
}

#[cfg(test)]
mod favorites_listing_tests {
    use super::*;
    use omni_core::favorites::{RowSection, same_target};
    use std::sync::Arc;
    use std::sync::Mutex;

    struct CountingDirSource {
        data: HashMap<PathBuf, Result<Vec<Row>, String>>,
        calls: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl DirSource for CountingDirSource {
        fn read_dir(&self, path: &Path, _hidden: bool, _details: bool) -> Result<Vec<Row>, String> {
            self.calls.lock().unwrap().push(path.to_owned());
            self.data
                .get(path)
                .cloned()
                .unwrap_or_else(|| Ok(Vec::new()))
        }
    }

    fn folder_row(path: PathBuf) -> Row {
        Row {
            path,
            depth: 0,
            folder: true,
            favorite: false,
            section: RowSection::Entry,
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            date: String::new(),
        }
    }

    fn fs_favorites(paths: &[PathBuf]) -> Vec<PathBuf> {
        // Real filesystem existence checks back the missing/missing flags.
        paths.to_vec()
    }

    fn source_for(dirs: &[PathBuf]) -> CountingDirSource {
        let mut data = HashMap::new();
        for d in dirs {
            data.insert(d.clone(), Ok(vec![]));
        }
        CountingDirSource {
            data,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Section ordering with roots and favorites: Favorites header leads
    /// (even when empty), entries follow, then a divider above roots.
    #[test]
    fn listing_emits_favorites_header_entries_then_workspace_divider() {
        let root = PathBuf::from("/roots");
        let src = source_for(&[root.clone()]);
        let mut cache = ListingCache::default();
        let list = cache.load(
            std::slice::from_ref(&root),
            fs_favorites(&[]).as_slice(),
            None,
            &HashSet::new(),
            true,
            false,
            &src,
        );
        let sections: Vec<RowSection> = list.rows.iter().map(|r| r.section).collect();
        assert_eq!(
            sections,
            vec![
                RowSection::FavoritesHeader,
                RowSection::WorkspaceDivider,
                RowSection::Entry
            ]
        );

        // An explicitly empty favorites list still shows the header, and a
        // collapsed group emits no favorite entries at all.
        let collapsed = cache.load(
            std::slice::from_ref(&root),
            fs_favorites(&[]).as_slice(),
            None,
            &HashSet::new(),
            false,
            false,
            &src,
        );
        let sections: Vec<RowSection> = collapsed.rows.iter().map(|r| r.section).collect();
        assert_eq!(
            sections,
            vec![
                RowSection::FavoritesHeader,
                RowSection::WorkspaceDivider,
                RowSection::Entry
            ]
        );
    }

    /// Collapsing the Favorites group performs zero directory reads and
    /// leaves cached root listings undisturbed; re-expanding reads only the
    /// newly visible favorite folder (lazy expansion).
    #[test]
    fn zero_read_collapse_and_lazy_favorite_expansion() {
        // The favorite must exist on disk: missing favorites never expand.
        let fav_dir = std::env::temp_dir().join(format!("omni-fav-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fav_dir);
        std::fs::create_dir_all(fav_dir.join("leaf")).unwrap();
        let root = PathBuf::from("/zroot");
        let mut data = HashMap::new();
        data.insert(root.clone(), Ok(vec![folder_row(root.join("kid"))]));
        data.insert(fav_dir.clone(), Ok(vec![folder_row(fav_dir.join("leaf"))]));
        data.insert(fav_dir.join("leaf"), Ok(vec![]));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let src = CountingDirSource {
            data,
            calls: calls.clone(),
        };
        let pins = fs_favorites(std::slice::from_ref(&fav_dir));
        let mut cache = ListingCache::default();

        // Group expanded, favorite folder collapsed: only the root is read;
        // the favorite appears as a row without any read (lazy expansion).
        let mut expanded = HashSet::from([root.clone()]);
        let list = cache.load(
            std::slice::from_ref(&root),
            &pins,
            None,
            &expanded,
            true,
            false,
            &src,
        );
        assert_eq!(*calls.lock().unwrap(), vec![root.clone()]);
        let favorite_rows = list
            .rows
            .iter()
            .filter(|r| r.section == RowSection::Favorite)
            .count();
        assert_eq!(favorite_rows, 1);

        // Collapse the group: zero reads, root's cached children stay.
        calls.lock().unwrap().clear();
        let list = cache.load(
            std::slice::from_ref(&root),
            &pins,
            None,
            &expanded,
            false,
            false,
            &src,
        );
        assert!(calls.lock().unwrap().is_empty());
        assert!(list.rows.iter().all(|r| r.section != RowSection::Favorite));
        assert_eq!(
            list.rows
                .iter()
                .filter(|r| r.section == RowSection::Entry)
                .count(),
            2 // root + kid, cache intact
        );

        // Expand the group AND the favorite folder: only the favorite is read.
        calls.lock().unwrap().clear();
        expanded.insert(fav_dir.clone());
        let list = cache.load(
            std::slice::from_ref(&root),
            &pins,
            None,
            &expanded,
            true,
            false,
            &src,
        );
        // Expanding the favorite reads the favorite itself; its leaf child
        // is only read when that child is expanded in turn.
        assert_eq!(*calls.lock().unwrap(), vec![fav_dir.clone()]);
        assert_eq!(list.rows.len(), 6); // 2 headers + divider + fav + leaf + root + kid
        let _ = std::fs::remove_dir_all(&fav_dir);
    }

    /// A path that is both a favorite and a root appears in both sections
    /// with distinct section identity; favorite membership is reflected on
    /// subtree rows inside an expanded root too.
    #[test]
    fn duplicate_path_appears_in_both_sections_with_section_identity() {
        let shared = PathBuf::from("/shared");
        let src = source_for(&[shared.clone()]);
        let mut cache = ListingCache::default();
        let expanded = HashSet::new();
        let list = cache.load(
            std::slice::from_ref(&shared),
            fs_favorites(std::slice::from_ref(&shared)).as_slice(),
            None,
            &expanded,
            true,
            false,
            &src,
        );
        let hits: Vec<&Row> = list
            .rows
            .iter()
            .filter(|r| same_target(&r.path, &shared, &|p| Some(p.to_path_buf())))
            .collect();
        assert_eq!(hits.len(), 2, "favorite + root rows for the same path");
        assert_eq!(hits[0].section, RowSection::Favorite);
        assert!(hits[0].favorite);
        assert_eq!(hits[1].section, RowSection::Entry);
        // Favorite membership is per-path against the favorites set: the
        // workspace-root instance carries the filled star too.
        assert!(hits[1].favorite);
    }

    /// Missing-on-disk favorites render dimmed (missing flag) and are never
    /// expanded — no read is attempted for them.
    #[test]
    fn missing_favorites_dim_and_never_expand() {
        let root = PathBuf::from("/mroot");
        let gone = PathBuf::from("/mroot-vanished");
        let src = source_for(&[root.clone()]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let src = CountingDirSource {
            data: HashMap::from([(root.clone(), Ok(vec![]))]),
            calls: calls.clone(),
        };
        let pins = vec![gone.clone()];
        let mut cache = ListingCache::default();
        let expanded = HashSet::from([gone.clone(), root.clone()]);
        let list = cache.load(
            std::slice::from_ref(&root),
            &pins,
            None,
            &expanded,
            true,
            false,
            &src,
        );
        let fav = list
            .rows
            .iter()
            .find(|r| r.section == RowSection::Favorite)
            .unwrap();
        assert!(fav.missing);
        assert!(!calls.lock().unwrap().contains(&gone));
    }

    /// The fallback (non-cached) Listing::load path emits the same sections.
    #[test]
    fn fallback_load_emits_the_same_section_order() {
        let root = PathBuf::from("/froot");
        let list = Listing::load(
            vec![root.clone()],
            vec![],
            None,
            HashSet::new(),
            true,
            false,
        );
        let sections: Vec<RowSection> = list.rows.iter().map(|r| r.section).collect();
        assert_eq!(
            sections,
            vec![
                RowSection::FavoritesHeader,
                RowSection::WorkspaceDivider,
                RowSection::Entry
            ]
        );
    }
}

#[test]
fn selectable_paths_skips_non_entry_rows_in_tree_order() {
    let row = |p: &str, section: RowSection| Row {
        path: PathBuf::from(p),
        depth: 0,
        folder: false,
        favorite: section == RowSection::Favorite,
        section,
        missing: false,
        kind: String::new(),
        size: String::new(),
        date: String::new(),
    };
    // A tree-ordered listing: favorites header, favorite entries, workspace
    // divider, then workspace entries.
    let rows = vec![
        row("", RowSection::FavoritesHeader),
        row("/pins/a", RowSection::Favorite),
        row("", RowSection::WorkspaceDivider),
        row("/ws/root", RowSection::Entry),
        row("/ws/root/child", RowSection::Entry),
    ];
    assert_eq!(
        selectable_paths(&rows),
        vec![
            PathBuf::from("/pins/a"),
            PathBuf::from("/ws/root"),
            PathBuf::from("/ws/root/child"),
        ],
        "headers never appear in the selectable set, so they can never highlight or be selected"
    );
    assert_eq!(selectable_paths(&[]), Vec::<PathBuf>::new());

    // #329: the pure selection model transitions over that tree-ordered
    // set — the same model directory tabs use.
    use omni_core::selection_model::SelectionModel;
    let selectable = selectable_paths(&rows);
    let mut m = SelectionModel::default();
    m.select_single(&selectable[0], &selectable);
    // ⇧-click spans the visible range across sections.
    m.extend_to(&selectable[2], &selectable);
    assert_eq!(
        m.ordered_selected(&selectable),
        selectable,
        "shift-click selects the inclusive tree-ordered range"
    );
    // ⌘-click toggles the first row off; the rest stay.
    m.toggle(&selectable[0], &selectable);
    assert_eq!(
        m.ordered_selected(&selectable),
        selectable[1..].to_vec(),
        "cmd-click removes exactly the clicked row"
    );
    // ⇧Up moves the primary up one row and re-extends from the fixed
    // anchor (/pins/a): the range spans anchor ..= moved primary.
    m.extend_step(-1, &selectable);
    assert_eq!(
        m.ordered_selected(&selectable),
        vec![selectable[0].clone(), selectable[1].clone()],
        "shift-arrow moves the primary and re-extends from the anchor"
    );
    // A vanished row prunes while survivors stay.
    let present = vec![selectable[1].clone(), selectable[2].clone()];
    m.retain_present(&present);
    assert_eq!(
        m.ordered_selected(&present),
        vec![selectable[1].clone()],
        "retain_present keeps only still-visible selections"
    );
    assert_eq!(
        m.primary(),
        Some(selectable[1].as_path()),
        "the primary is repaired onto a survivor"
    );
}
