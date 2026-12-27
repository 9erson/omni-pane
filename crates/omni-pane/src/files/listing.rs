use super::{HashSet, Path, PathBuf, name};
#[cfg(target_os = "macos")]
use objc2_foundation::NSString;
use omni_core::directory_columns::{ColumnSort, SortFields, compare_rows};
use omni_core::favorites::{RowSection, canonicalize};
use omni_core::sidebar::{Location, SidebarSection, Volume};
use std::collections::HashMap;

/// Favorite membership for one listing load: canonical favorite forms are
/// computed once instead of per row. The former per-row `in_favorites`
/// called `same_target` for every emitted row × every favorite, and each
/// miss ran `realpath` on both sides — tens of thousands of syscalls for a
/// 10,000-entry folder next to the three default favorites. Mirrors
/// `omni_core::favorites::same_target` exactly: raw equality first, then
/// canonical equality where both sides canonicalize successfully (missing
/// targets keep their stored-path identity and never match canonically).
struct FavoritesIndex {
    raw: Vec<PathBuf>,
    canon: Vec<Option<PathBuf>>,
}

impl FavoritesIndex {
    fn new(pins: &[PathBuf]) -> Self {
        Self {
            raw: pins.to_vec(),
            canon: pins.iter().map(|p| canonicalize(p)).collect(),
        }
    }

    /// `path_canon` is the caller's precomputed canonical form of `path`
    /// (`None` when canonicalization failed, matching `same_target`'s
    /// all-or-nothing canonical comparison).
    fn matches(&self, path: &Path, path_canon: Option<&Path>) -> bool {
        self.raw.iter().any(|p| p == path)
            || path_canon.is_some() && self.canon.iter().any(|c| c.as_deref() == path_canon)
    }
}

/// Canonical form of one read directory, from which child-entry canonical
/// paths are derived without `realpath` calls: a non-symlink directory
/// entry's realpath is exactly the parent's canonical path joined with the
/// entry name — readdir yields the on-disk spelling of the final component,
/// and the parent's canonical form already resolves every earlier component
/// (symlinks, `.`/`..`, case). Symlink entries and unreadable parents fall
/// back to per-path canonicalization with the same `None`-on-failure
/// contract as `omni_core::favorites::canonicalize`.
struct DirCanon {
    dir: Option<PathBuf>,
}

impl DirCanon {
    fn new(dir: &Path) -> Self {
        Self {
            dir: canonicalize(dir),
        }
    }

    fn child(&self, path: &Path) -> Option<PathBuf> {
        if let Some(dir) = &self.dir
            && let Some(name) = path.file_name()
            && let Ok(meta) = std::fs::symlink_metadata(path)
            && !meta.file_type().is_symlink()
        {
            return Some(dir.join(name));
        }
        canonicalize(path)
    }
}

/// Fast pure-Rust natural comparison matching `localizedStandardCompare` on
/// ASCII alphanumeric runs and identical punctuation separators. Returns
/// `None` whenever non-ASCII bytes, differing punctuation, or equal-value
/// digit runs with different leading zeros appear so the caller can defer
/// those rare pairs to Foundation's `NSString::localizedStandardCompare`.
fn natural_cmp_ascii_fast(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut ia, mut ib) = (0usize, 0usize);
    while ia < ab.len() && ib < bb.len() {
        let ca = ab[ia];
        let cb = bb[ib];
        if !ca.is_ascii() || !cb.is_ascii() {
            return None;
        }
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let sa = ia;
            while ia < ab.len() && ab[ia].is_ascii_digit() {
                ia += 1;
            }
            let sb = ib;
            while ib < bb.len() && bb[ib].is_ascii_digit() {
                ib += 1;
            }
            let mut ta = sa;
            while ta < ia && ab[ta] == b'0' {
                ta += 1;
            }
            let mut tb = sb;
            while tb < ib && bb[tb] == b'0' {
                tb += 1;
            }
            let ord = (ia - ta)
                .cmp(&(ib - tb))
                .then_with(|| ab[ta..ia].cmp(&bb[tb..ib]));
            if ord != std::cmp::Ordering::Equal {
                return Some(ord);
            }
            // Equal numeric value with different leading-zero counts: defer
            // to Foundation so Finder's tie-break matches exactly.
            if (ia - sa) != (ib - sb) {
                return None;
            }
            continue;
        }
        let la = ca.to_ascii_lowercase();
        let lb = cb.to_ascii_lowercase();
        if la == lb {
            ia += 1;
            ib += 1;
            continue;
        }
        if la.is_ascii_lowercase() && lb.is_ascii_lowercase() {
            return Some(la.cmp(&lb));
        }
        // Differing non-letters (punctuation vs letter/digit/punctuation):
        // defer to Foundation for exact locale collation order.
        return None;
    }
    Some(ab.len().cmp(&bb.len()))
}

/// Locale-aware natural comparison matching `compare_entries`, using
/// [`natural_cmp_ascii_fast`] to avoid `NSString` allocations and ObjC FFI
/// on the overwhelmingly common ASCII alphanumeric case.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    natural_cmp_ascii_fast(a, b)
        .unwrap_or_else(|| system_natural_cmp(&a.to_lowercase(), &b.to_lowercase()))
}

#[cfg(target_os = "macos")]
fn system_natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    NSString::from_str(a)
        .localizedStandardCompare(&NSString::from_str(b))
        .into()
}

/// Numbers by value, everything else by character without regard to case. It
/// agrees with [`natural_cmp_ascii_fast`] wherever that answers, which sorting
/// needs.
#[cfg(not(target_os = "macos"))]
fn system_natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    /// The digits at the start of `text` and what follows them.
    fn number(text: &str) -> (&str, &str) {
        text.split_at(
            text.find(|c: char| !c.is_ascii_digit())
                .unwrap_or(text.len()),
        )
    }
    let (folded_a, folded_b) = (a.to_lowercase(), b.to_lowercase());
    let (mut rest_a, mut rest_b) = (folded_a.as_str(), folded_b.as_str());
    let mut zeros = Ordering::Equal;
    loop {
        let ((digits_a, after_a), (digits_b, after_b)) = (number(rest_a), number(rest_b));
        if !digits_a.is_empty() && !digits_b.is_empty() {
            let (x, y) = (
                digits_a.trim_start_matches('0'),
                digits_b.trim_start_matches('0'),
            );
            let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if order != Ordering::Equal {
                return order;
            }
            zeros = zeros.then(digits_a.len().cmp(&digits_b.len()));
            (rest_a, rest_b) = (after_a, after_b);
            continue;
        }
        let (mut chars_a, mut chars_b) = (rest_a.chars(), rest_b.chars());
        match (chars_a.next(), chars_b.next()) {
            (Some(x), Some(y)) if x == y => {
                (rest_a, rest_b) = (chars_a.as_str(), chars_b.as_str());
            }
            (x, y) => return x.cmp(&y).then(zeros),
        }
    }
}

/// #266 unified deterministic entry comparator shared by the cached
/// directory source and the fallback listing reader: folders before files,
/// then locale-aware natural comparison applied to case-folded names
/// (Finder-style via `localizedStandardCompare` — comparing raw names is
/// intransitive for case-only siblings, so `PDF`/`pdf` could reorder across
/// refreshes), then an exact case-sensitive filename tie-breaker. Stored
/// paths keep the exact on-disk child entry casing — only the sort key is
/// folded, never the row.
pub(super) fn compare_entries(
    a: &str,
    a_folder: bool,
    b: &str,
    b_folder: bool,
) -> std::cmp::Ordering {
    b_folder
        .cmp(&a_folder)
        .then_with(|| natural_cmp(a, b))
        .then_with(|| a.cmp(b))
}

/// #503: order a directory tab's rows under its column sort. The rows of a
/// directory tab are one flat sibling list, so a plain sort is enough.
pub(super) fn sort_rows(rows: &mut [Row], sort: ColumnSort) {
    let fields = |row: &Row| SortFields {
        folder: row.folder,
        size: row.bytes,
        modified: row.modified,
        kind: "",
    };
    rows.sort_by(|a, b| {
        compare_rows(
            sort,
            SortFields {
                kind: &a.kind,
                ..fields(a)
            },
            SortFields {
                kind: &b.kind,
                ..fields(b)
            },
            |x, y| natural_cmp_ascii_fast(x, y).unwrap_or_else(|| system_natural_cmp(x, y)),
            || compare_entries(&name(&a.path), a.folder, &name(&b.path), b.folder),
        )
    });
}

/// Injectable filesystem listing seam (reused by #176 folder sizes).
pub(super) trait DirSource: Send + Sync {
    fn read_dir(&self, path: &Path, hidden: bool, details: bool) -> Result<Vec<Row>, String>;

    /// Whether a workspace root is gone from disk. A stat, never a read.
    fn is_missing(&self, _path: &Path) -> bool {
        false
    }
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
        band: omni_core::sidebar::SidebarSection::Workspace,
        label: None,
        section: RowSection::Entry,
        missing: false,
        kind,
        size: String::new(),
        bytes: None,
        modified: None,
        date: String::new(),
        placeholder: false,
        item_count: None,
    };
    if details && let Ok(m) = entry.metadata() {
        if !folder {
            row.size = size(m.len());
            row.bytes = Some(m.len());
        }
        let time = modified(&m);
        row.modified = time;
        row.date = time
            .and_then(crate::inspector::local_parts)
            .map_or_else(String::new, |t| {
                format!(
                    "{:04}-{:02}-{:02}  {:02}:{:02}",
                    t.tm_year + 1900,
                    t.tm_mon + 1,
                    t.tm_mday,
                    t.tm_hour,
                    t.tm_min
                )
            });
    }
    row
}

/// Seconds since 1970, also before it.
fn modified(meta: &std::fs::Metadata) -> Option<i64> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::MetadataExt::mtime(meta));
    #[cfg(windows)]
    meta.modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_secs()).ok())
}

/// Populate `size`, `bytes`, `modified`, `date`, and bounded sniffed `kind`
/// for rows originally read with `details = false`. Lets callers render sorted
/// names immediately from a single `read_dir` and hydrate metadata lazily in
/// the background without re-reading or re-sorting the directory.
pub(super) fn populate_row_details(rows: &mut [Row]) {
    let mut sniff_budget = SNIFF_BUDGET_PER_READ;
    for row in rows {
        if !is_entry(row) {
            continue;
        }
        let Ok(m) = std::fs::symlink_metadata(&row.path) else {
            continue;
        };
        if !row.folder && row.kind == "File" && m.file_type().is_file() && sniff_budget > 0 {
            sniff_budget -= 1;
            row.kind = omni_core::viewer::sniff_file_kind(&row.path).to_owned();
        }
        if !row.folder {
            row.size = size(m.len());
            row.bytes = Some(m.len());
        }
        let time = modified(&m);
        row.modified = time;
        row.date = time
            .and_then(crate::inspector::local_parts)
            .map_or_else(String::new, |t| {
                format!(
                    "{:04}-{:02}-{:02}  {:02}:{:02}",
                    t.tm_year + 1900,
                    t.tm_mon + 1,
                    t.tm_mday,
                    t.tm_hour,
                    t.tm_min
                )
            });
    }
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
        if !is_entry(row) {
            continue;
        }
        items += 1;
        if name(&row.path).starts_with('.') {
            hidden += 1;
        }
    }
    (items, hidden)
}

/// #265 row-kind discrimination: the single predicate every consumer uses
/// to tell interactive filesystem entries apart from non-interactive
/// `Empty` placeholder rows. Selection, keyboard navigation, the inline
/// new-folder slot, drag-and-drop, context menus, git dots, folder-size
/// population and item counts all route through this guard so placeholders
/// are uniformly inert.
pub(super) fn is_entry(row: &Row) -> bool {
    !row.section.is_header() && !row.placeholder
}

/// One directory read shared by the cached directory-source and the fallback
/// listing path: builds rows and natural-sorts them (folders first). Sorting
/// uses [`compare_entries`]'s pure-Rust ASCII natural fast path so typical
/// folders never allocate `NSString`s per entry or per comparison.
fn read_entries(path: &Path, hidden: bool, details: bool) -> Result<Vec<(String, Row)>, String> {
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
        rows.push((label.to_string_lossy().into_owned(), row));
    }
    rows.sort_by(|(la, ra), (lb, rb)| compare_entries(la, ra.folder, lb, rb.folder));
    Ok(rows)
}

/// The files of `dir` in listing order, honoring the hidden-files preference.
/// `keep` stays listed even when hidden, so a viewer showing a dotfile can
/// still step away from it.
pub(super) fn files_in_listing_order(dir: &Path, hidden: bool, keep: &Path) -> Vec<PathBuf> {
    read_entries(dir, true, false)
        .unwrap_or_default()
        .into_iter()
        .filter(|(label, row)| {
            !row.folder && (hidden || !label.starts_with('.') || row.path == keep)
        })
        .map(|(_, row)| row.path)
        .collect()
}

/// Default OS filesystem implementation of [`DirSource`].
pub(super) struct FsDirSource;

impl DirSource for FsDirSource {
    fn is_missing(&self, path: &Path) -> bool {
        !path.exists()
    }

    fn read_dir(&self, path: &Path, hidden: bool, details: bool) -> Result<Vec<Row>, String> {
        Ok(read_entries(path, hidden, details)?
            .into_iter()
            .map(|(_, row)| row)
            .collect())
    }
}

/// What the sidebar tree shows besides roots and favorites. Ignored by
/// directory tabs.
#[derive(Clone, Debug, Default)]
pub(super) struct SidebarSpec {
    /// Sections whose header is collapsed: the header renders, its rows don't.
    pub collapsed: HashSet<SidebarSection>,
    /// Fixed top-level places; the header is omitted when there are none.
    pub locations: Vec<Location>,
    /// Listed volumes, already ordered; same header rule as `locations`.
    pub volumes: Vec<Volume>,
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
        sidebar: &SidebarSpec,
        hidden: bool,
        source: &dyn DirSource,
    ) -> Listing {
        let favorites = FavoritesIndex::new(pins);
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
                &favorites,
                source,
                &mut list,
            );
        } else {
            // Keep memory proportional to expanded folders. Collapsing a
            // section changes no expansion set entry, so cached listings
            // survive untouched and collapse performs zero reads.
            self.entries.retain(|k, _| expanded.contains(k));
            let band = |list: &mut Listing, from: usize, band: SidebarSection| {
                for row in &mut list.rows[from..] {
                    row.band = band;
                }
            };
            list.rows.push(Row::header(RowSection::FavoritesHeader));
            if !sidebar.collapsed.contains(&SidebarSection::Favorites) {
                for p in pins {
                    // Missing-on-disk targets render dimmed and never
                    // expand; existence is judged here, without error text.
                    let missing = !p.exists();
                    let folder = p.is_dir();
                    list.rows
                        .push(Row::favorite_entry(p.clone(), folder, true, missing));
                    if folder && !missing && expanded.contains(p) {
                        let pushed = self.flatten_dir(
                            p, 1, expanded, hidden, false, &favorites, source, &mut list,
                        );
                        // #265: expanded empty favorite → `Empty` placeholder.
                        if pushed == 0 && list.error.is_none() {
                            list.rows.push(Row::placeholder(p, 1));
                        }
                    }
                }
            }
            band(&mut list, 0, SidebarSection::Favorites);
            if !roots.is_empty() {
                list.rows.push(Row::header(RowSection::WorkspaceHeader));
                let open = !sidebar.collapsed.contains(&SidebarSection::Workspace);
                for p in roots.iter().filter(|_| open) {
                    let mut root = Row::folder(p.clone(), false);
                    root.favorite = favorites.matches(p, canonicalize(p).as_deref());
                    // A root on an ejected volume stays, dimmed and closed.
                    root.missing = source.is_missing(p);
                    root.folder = !root.missing;
                    let open_root = root.folder && expanded.contains(p);
                    list.rows.push(root);
                    if open_root {
                        let pushed = self.flatten_dir(
                            p, 1, expanded, hidden, false, &favorites, source, &mut list,
                        );
                        // #265: expanded empty root → `Empty` placeholder.
                        if pushed == 0 && list.error.is_none() {
                            list.rows.push(Row::placeholder(p, 1));
                        }
                    }
                }
            }
            let fixed = [
                (
                    SidebarSection::Locations,
                    RowSection::LocationsHeader,
                    RowSection::Location,
                    sidebar
                        .locations
                        .iter()
                        .map(|l| (l.path.as_path(), l.label))
                        .collect::<Vec<_>>(),
                ),
                (
                    SidebarSection::Volumes,
                    RowSection::VolumesHeader,
                    RowSection::Volume,
                    sidebar
                        .volumes
                        .iter()
                        .map(|v| (v.path.as_path(), v.name.as_str()))
                        .collect(),
                ),
            ];
            for (section, header, row_section, places) in fixed {
                if places.is_empty() {
                    continue;
                }
                let from = list.rows.len();
                list.rows.push(Row::header(header));
                let open = !sidebar.collapsed.contains(&section);
                for (p, label) in places.into_iter().filter(|_| open) {
                    // A stat only: nothing is read until the row is expanded.
                    let missing = !p.exists();
                    let folder = p.is_dir();
                    let favorite = favorites.matches(p, canonicalize(p).as_deref());
                    list.rows.push(Row {
                        section: row_section,
                        label: Some(label.to_owned()),
                        folder,
                        missing,
                        ..Row::folder(p.to_owned(), favorite)
                    });
                    if folder && expanded.contains(p) {
                        let pushed = self.flatten_dir(
                            p, 1, expanded, hidden, false, &favorites, source, &mut list,
                        );
                        if pushed == 0 && list.error.is_none() {
                            list.rows.push(Row::placeholder(p, 1));
                        }
                    }
                }
                band(&mut list, from, section);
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
        favorites: &FavoritesIndex,
        source: &dyn DirSource,
        list: &mut Listing,
    ) -> usize {
        list.watched.insert(path.to_owned());
        if !self.entries.contains_key(path) {
            match source.read_dir(path, hidden, details) {
                Ok(rows) => {
                    self.entries.insert(path.to_owned(), rows);
                }
                Err(err) => {
                    list.error = Some(err);
                    return 0;
                }
            }
        }
        let children = self.entries[path].clone();
        // #267: zero-extra-read synchronous count from the cached child list.
        set_item_count(&mut list.rows, path, visible_child_count(&children, hidden));
        let dir_canon = DirCanon::new(path);
        let mut pushed = 0usize;
        for mut row in children {
            row.depth = depth;
            // Favorite membership is per emitted path against the favorites
            // set, never inherited from an ancestor: a child of a pinned
            // directory tab or workspace root only carries the star when it
            // is itself favorited.
            row.favorite = favorites.matches(&row.path, dir_canon.child(&row.path).as_deref());
            // The `is_empty` guard skips a pointless per-row hash of the
            // path: an empty expansion set can never recurse.
            let recurse = (!expanded.is_empty() && row.folder && expanded.contains(&row.path))
                .then(|| row.path.clone());
            list.rows.push(row);
            pushed += 1;
            if let Some(child) = recurse {
                let nested = self.flatten_dir(
                    &child,
                    depth + 1,
                    expanded,
                    hidden,
                    false,
                    favorites,
                    source,
                    list,
                );
                // #265: an expanded child with no visible children gets a
                // single `Empty` placeholder; a failed read never does.
                if nested == 0 && list.error.is_none() {
                    list.rows.push(Row::placeholder(&child, depth + 1));
                }
                pushed += nested;
            }
        }
        pushed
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
    /// The sidebar section the row renders under, which tells apart the
    /// copies of a shared expanded folder.
    pub band: SidebarSection,
    /// Display name when it isn't the file name.
    pub label: Option<String>,
    /// Missing on disk: render dimmed and never expand.
    pub missing: bool,
    pub kind: String,
    pub size: String,
    /// Raw sort keys (#503): byte size and modification time.
    pub bytes: Option<u64>,
    pub modified: Option<i64>,
    pub date: String,
    /// #265: a non-interactive `Empty` marker beneath an expanded folder
    /// with no visible children. Never selectable, never navigable.
    pub placeholder: bool,
    /// #267: direct visible item-count badge state for expanded folders.
    /// `None` for zero/unavailable counts so empty folders never show `0`.
    pub item_count: Option<ItemCount>,
}

impl Row {
    /// A missing root or fixed row can't be opened or previewed. Missing
    /// favorites keep their own long-standing behavior.
    pub fn unavailable(&self) -> bool {
        self.missing && !self.section.is_favorite()
    }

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
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: false,
            item_count: None,
        }
    }

    /// #265: the dimmed, muted, non-interactive `Empty` row emitted one
    /// level beneath an expanded folder with no visible children. The path
    /// carries the parent folder (display-only); `is_entry` rejects the
    /// row everywhere interaction is resolved.
    fn placeholder(parent: &Path, depth: usize) -> Self {
        Self {
            path: parent.to_owned(),
            depth,
            folder: false,
            favorite: false,
            section: RowSection::Entry,
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: String::new(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: true,
            item_count: None,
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
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: String::new(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: false,
            item_count: None,
        }
    }
}

/// #267: a folder row's direct visible item-count badge state. Zero visible
/// children map to `None` (no badge) so empty folders never display a `0`;
/// counts at or past [`ItemCount::CAP`] collapse into the capped state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemCount {
    Exact(usize),
    Overflow,
}

impl ItemCount {
    /// Counts at or above this cap render as `10,000+`.
    pub const CAP: usize = 10_000;

    /// Pure mapping from a direct visible child count to the badge state.
    pub fn from_visible(visible: usize) -> Option<Self> {
        match visible {
            0 => None,
            n if n >= Self::CAP => Some(Self::Overflow),
            n => Some(Self::Exact(n)),
        }
    }

    /// Display label: positive counts with thousands separators, the capped
    /// state as `10,000+`.
    pub fn label(&self) -> String {
        match self {
            Self::Exact(n) => format_count(*n),
            Self::Overflow => format!("{}+", format_count(Self::CAP)),
        }
    }
}

/// Thousands-separated decimal formatting for badge labels (`9999` →
/// `9,999`), GPUI-free.
fn format_count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, b) in digits.bytes().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Direct visible children that survive the live dotfiles toggle: the badge
/// must always match currently visible direct children, so a cache holding
/// dotfiles while they are hidden filters them out with zero extra reads.
fn visible_child_count(children: &[Row], hidden: bool) -> usize {
    children
        .iter()
        .filter(|r| hidden || !name(&r.path).starts_with('.'))
        .count()
}

/// #267: attach the item-count badge state to the folder row for `path` that
/// was just pushed (the most recent non-header, non-placeholder instance —
/// favorite and workspace instances are set by their own recursion).
fn set_item_count(rows: &mut [Row], path: &Path, visible: usize) {
    let count = ItemCount::from_visible(visible);
    for row in rows.iter_mut().rev() {
        if row.section.is_header() || row.placeholder {
            continue;
        }
        if row.path == *path {
            // Fixed top-level rows never carry a badge.
            if !row.section.is_fixed() {
                row.item_count = count;
            }
            return;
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
        .filter(|r| is_entry(r))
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
    /// Uncached fallback for a poisoned cache lock: the same section builder
    /// over an empty cache, so both load paths emit identical sections.
    pub fn load(
        roots: Vec<PathBuf>,
        pins: Vec<PathBuf>,
        dir: Option<PathBuf>,
        expanded: HashSet<PathBuf>,
        sidebar: &SidebarSpec,
        hidden: bool,
    ) -> Self {
        ListingCache::default().load(
            &roots,
            &pins,
            dir.as_deref(),
            &expanded,
            sidebar,
            hidden,
            &FsDirSource,
        )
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

    /// The fast comparison and the fallback answer for one list together, so
    /// a disagreement would make the order depend on the input.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn natural_order_is_total() {
        let names = [
            "a1", "a01", "a2", "a10", "a-1", "a_1", "a b", "ab", "ä2", "Z", "é", "10", "9", "", "a",
        ];
        for a in names {
            for b in names {
                assert_eq!(natural_cmp(a, b), natural_cmp(b, a).reverse(), "{a} {b}");
                if let Some(fast) = natural_cmp_ascii_fast(a, b) {
                    assert_eq!(fast, system_natural_cmp(a, b), "{a} {b}");
                }
                for c in names {
                    if natural_cmp(a, b).is_le() && natural_cmp(b, c).is_le() {
                        assert!(natural_cmp(a, c).is_le(), "{a} {b} {c}");
                    }
                }
            }
        }
        assert!(natural_cmp("a2", "a10").is_lt());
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
            &SidebarSpec::default(),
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
            &SidebarSpec::default(),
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
            &SidebarSpec::default(),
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

#[cfg(test)]
mod case_sibling_tests {
    use super::*;

    fn file_row(dir: &Path, name: &str) -> Row {
        Row {
            path: dir.join(name),
            depth: 0,
            folder: false,
            favorite: false,
            section: RowSection::Entry,
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: false,
            item_count: None,
        }
    }

    /// Case-only siblings tie in locale-aware natural comparison and are
    /// separated only by the exact case-sensitive tie-breaker, which orders
    /// uppercase before lowercase deterministically regardless of input order.
    #[test]
    fn case_only_siblings_get_deterministic_tiebreak() {
        let dir = Path::new("/d");
        let forward = compare_entries("PDF", false, "pdf", false);
        let reverse = compare_entries("pdf", false, "PDF", false);
        assert_eq!(forward, std::cmp::Ordering::Less);
        assert_eq!(reverse, std::cmp::Ordering::Greater);
        let _ = dir;
    }

    /// `PDF` vs `pdfs` differ in natural comparison itself (prefix wins) but
    /// both orders stay stable and the names are never folded together.
    #[test]
    fn case_prefix_siblings_order_naturally_and_stay_distinct() {
        assert_eq!(
            compare_entries("PDF", false, "pdfs", false),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_entries("pdfs", false, "PDF", false),
            std::cmp::Ordering::Greater
        );
    }

    /// Folders precede files before any name comparison, and exact
    /// case-sensitive bytes break natural ties.
    #[test]
    fn folders_before_files_then_exact_bytes() {
        assert_eq!(
            compare_entries("z", true, "a", false),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_entries("a", false, "z", true),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_entries("a", false, "a", false),
            std::cmp::Ordering::Equal
        );
        // Natural comparison is case-insensitive, so the exact tie-break
        // decides; equal exact names compare equal.
        assert_eq!(
            compare_entries("A", false, "a", false),
            std::cmp::Ordering::Less
        );
    }

    /// Through the injectable DirSource seam: sibling folders `PDF`, `pdf`
    /// and `pdfs` keep exact on-disk casing as distinct cached rows, each
    /// expands to its own children (case-sensitive expansion state), and the
    /// emitted order is deterministic across cache round-trips.
    #[test]
    fn cache_preserves_case_only_siblings_across_expansion() {
        struct SiblingSource;
        impl DirSource for SiblingSource {
            fn read_dir(
                &self,
                path: &Path,
                _hidden: bool,
                _details: bool,
            ) -> Result<Vec<Row>, String> {
                let base = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                Ok(match base {
                    "root" => {
                        let mut rows = vec![
                            file_row(path, "Report.pdf"),
                            Row {
                                folder: true,
                                kind: "Folder".to_owned(),
                                ..file_row(path, "pdf")
                            },
                            Row {
                                folder: true,
                                kind: "Folder".to_owned(),
                                ..file_row(path, "pdfs")
                            },
                            Row {
                                folder: true,
                                kind: "Folder".to_owned(),
                                ..file_row(path, "PDF")
                            },
                        ];
                        // Deliberately unsorted input, then ordered through
                        // the same shared comparator read_entries uses — a
                        // DirSource contract: rows arrive deterministically
                        // sorted with exact casing intact.
                        rows.reverse();
                        rows.sort_by(|x, y| {
                            compare_entries(&name(&x.path), x.folder, &name(&y.path), y.folder)
                        });
                        rows
                    }
                    "PDF" => vec![file_row(path, "upper.pdf")],
                    "pdf" => vec![file_row(path, "lower.pdf")],
                    "pdfs" => vec![file_row(path, "plural.pdf")],
                    _ => Vec::new(),
                })
            }
        }

        let root = PathBuf::from("/d/root");
        let pdf = root.join("PDF");
        let pdf_lower = root.join("pdf");
        let pdfs = root.join("pdfs");
        // Both case-only siblings expanded at once: expansion keys on exact
        // paths, so each sibling pulls its own distinct child.
        let expanded = HashSet::from([root.clone(), pdf.clone(), pdf_lower.clone()]);
        let mut cache = ListingCache::default();
        let list = cache.load(
            &[root.clone()],
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &SiblingSource,
        );
        let names: Vec<String> = list
            .rows
            .iter()
            .filter(|r| r.depth == 1)
            .map(|r| name(&r.path))
            .collect();
        assert_eq!(
            names,
            ["PDF", "pdf", "pdfs", "Report.pdf"].map(String::from),
            "folders first, natural order, exact tie-break: PDF before pdf"
        );
        // Exact casing survived the cache and flattening; each expanded
        // sibling emitted its own child.
        assert!(list.rows.iter().any(|r| r.path == pdf));
        assert!(list.rows.iter().any(|r| r.path == pdf_lower));
        assert_eq!(
            name(&list.rows.iter().find(|r| r.path == pdf).unwrap().path),
            "PDF"
        );
        let leaf = |dir: &Path| {
            name(
                &list
                    .rows
                    .iter()
                    .find(|r| r.depth == 2 && r.path.parent() == Some(dir))
                    .unwrap()
                    .path,
            )
        };
        assert_eq!(leaf(&pdf), "upper.pdf");
        assert_eq!(leaf(&pdf_lower), "lower.pdf");
        // `pdfs` was not expanded: it stays a childless distinct row.
        assert!(list.rows.iter().any(|r| r.path == pdfs && r.depth == 1));

        // A second load from the same cache yields the identical order.
        let again = cache.load(
            &[root.clone()],
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &SiblingSource,
        );
        let again_names: Vec<String> = again
            .rows
            .iter()
            .filter(|r| r.depth == 1)
            .map(|r| name(&r.path))
            .collect();
        assert_eq!(again_names, names);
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
        band: SidebarSection::Workspace,
        label: None,
        missing,
        kind: String::new(),
        size: String::new(),
        bytes: None,
        modified: None,
        date: String::new(),
        placeholder: false,
        item_count: None,
    };
    // Headers/placeholders never count; dot-prefixed entries count toward
    // both total and hidden when hidden files are shown.
    let rows = vec![
        row("/d", RowSection::FavoritesHeader, false),
        row("/d", RowSection::WorkspaceHeader, false),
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
            &SidebarSpec::default(),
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
        &SidebarSpec::default(),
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
        &SidebarSpec::default(),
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
        &SidebarSpec::default(),
        false,
        &FsDirSource,
    );
    let t2 = std::time::Instant::now();
    let after_cached = cache.load(
        std::slice::from_ref(&dir),
        &[],
        None,
        &expanded,
        &SidebarSpec::default(),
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
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: false,
            item_count: None,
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
            // #431 design, icon, GPU texture, and legacy raster formats keep
            // their uppercase-extension Kind labels.
            ("art.psd", false, "PSD"),
            ("icon.icns", false, "ICNS"),
            ("icon.ico", false, "ICO"),
            ("photo.tga", false, "TGA"),
            ("tex.ktx2", false, "KTX2"),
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
            &SidebarSpec::default(),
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
            &SidebarSpec::default(),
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
            &SidebarSpec::default(),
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
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert_eq!(*calls.lock().unwrap(), vec![b.clone()]);
    }
}

#[cfg(test)]
mod favorites_listing_tests {
    use super::*;
    use crate::files::volumes::VolumeSource as _;

    fn collapsed(sections: &[SidebarSection]) -> SidebarSpec {
        SidebarSpec {
            collapsed: sections.iter().copied().collect(),
            ..SidebarSpec::default()
        }
    }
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
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: false,
            item_count: None,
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
            &SidebarSpec::default(),
            false,
            &src,
        );
        let sections: Vec<RowSection> = list.rows.iter().map(|r| r.section).collect();
        assert_eq!(
            sections,
            vec![
                RowSection::FavoritesHeader,
                RowSection::WorkspaceHeader,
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
            &collapsed(&[SidebarSection::Favorites]),
            false,
            &src,
        );
        let sections: Vec<RowSection> = collapsed.rows.iter().map(|r| r.section).collect();
        assert_eq!(
            sections,
            vec![
                RowSection::FavoritesHeader,
                RowSection::WorkspaceHeader,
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
            &SidebarSpec::default(),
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
            &collapsed(&[SidebarSection::Favorites]),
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
            &SidebarSpec::default(),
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
            &SidebarSpec::default(),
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
        let _src = source_for(&[root.clone()]);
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
            &SidebarSpec::default(),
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

    /// Every section header collapses its own rows only, keeps folder
    /// expansion inside it and reads nothing when reopened.
    #[test]
    fn collapsing_a_section_hides_only_its_rows_and_reads_nothing() {
        let root = PathBuf::from("/croot");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let src = CountingDirSource {
            data: HashMap::from([(root.clone(), Ok(vec![folder_row(root.join("kid"))]))]),
            calls: calls.clone(),
        };
        let expanded = HashSet::from([root.clone()]);
        let pins = vec![PathBuf::from("/cfav")];
        let mut cache = ListingCache::default();
        let mut load = |spec: SidebarSpec| {
            cache
                .load(
                    std::slice::from_ref(&root),
                    &pins,
                    None,
                    &expanded,
                    &spec,
                    false,
                    &src,
                )
                .rows
                .iter()
                .map(|r| r.section)
                .collect::<Vec<_>>()
        };
        use RowSection::*;
        let open = vec![FavoritesHeader, Favorite, WorkspaceHeader, Entry, Entry];
        assert_eq!(load(SidebarSpec::default()), open);
        calls.lock().unwrap().clear();
        assert_eq!(
            load(collapsed(&[SidebarSection::Workspace])),
            vec![FavoritesHeader, Favorite, WorkspaceHeader]
        );
        assert_eq!(
            load(collapsed(&[SidebarSection::Favorites])),
            vec![FavoritesHeader, WorkspaceHeader, Entry, Entry]
        );
        assert_eq!(load(SidebarSpec::default()), open);
        assert!(calls.lock().unwrap().is_empty(), "toggling reads nothing");
    }

    #[test]
    fn locations_follow_workspace_dim_when_missing_and_read_only_when_expanded() {
        let home = std::env::temp_dir().join(format!("omni-loc-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("Desktop")).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let src = CountingDirSource {
            data: HashMap::from([(home.clone(), Ok(vec![folder_row(home.join("Desktop"))]))]),
            calls: calls.clone(),
        };
        let spec = SidebarSpec {
            locations: omni_core::sidebar::locations(&home),
            ..SidebarSpec::default()
        };
        let root = PathBuf::from("/lroot");
        let mut cache = ListingCache::default();
        let mut load = |spec: &SidebarSpec, expanded: &HashSet<PathBuf>| {
            cache
                .load(
                    std::slice::from_ref(&root),
                    &[],
                    None,
                    expanded,
                    spec,
                    false,
                    &src,
                )
                .rows
        };

        let rows = load(&spec, &HashSet::new());
        assert!(calls.lock().unwrap().is_empty(), "listing reads nothing");
        let places: Vec<_> = rows
            .iter()
            .skip_while(|r| r.section != RowSection::LocationsHeader)
            .skip(1)
            .map(|r| (r.label.clone().unwrap(), r.folder, r.missing))
            .collect();
        let row = |label: &str, folder, missing| (label.to_owned(), folder, missing);
        assert_eq!(
            places,
            [
                row("Home", true, false),
                #[cfg(not(windows))]
                row("/", true, false),
                row("Desktop", true, false),
                row("Documents", false, true),
                row("Downloads", false, true),
            ]
        );

        // Expanding Desktop elsewhere (under Home) still badges no top-row.
        let expanded = HashSet::from([home.clone(), home.join("Desktop")]);
        let rows = load(&spec, &expanded);
        assert!(
            rows.iter()
                .filter(|r| r.section == RowSection::Location)
                .all(|r| r.item_count.is_none())
        );
        assert!(!calls.lock().unwrap().contains(&home.join("Documents")));
        assert!(
            rows.iter()
                .any(|r| r.depth == 1 && r.band == SidebarSection::Locations)
        );

        let collapsed = SidebarSpec {
            collapsed: HashSet::from([SidebarSection::Locations]),
            ..spec
        };
        let rows = load(&collapsed, &expanded);
        assert_eq!(rows.last().unwrap().section, RowSection::LocationsHeader);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn volumes_come_last_on_both_load_paths_and_are_not_read() {
        let root = PathBuf::from("/vroot");
        let source = FakeVolumes(vec![("/", "Macintosh HD"), ("/Volumes/usb", "usb")]);
        let home = PathBuf::from("/vhome");
        let spec = SidebarSpec {
            locations: omni_core::sidebar::locations(&home),
            volumes: source.volumes(),
            ..SidebarSpec::default()
        };
        let calls = Arc::new(Mutex::new(Vec::new()));
        let src = CountingDirSource {
            data: HashMap::new(),
            calls: calls.clone(),
        };
        let cached = ListingCache::default().load(
            std::slice::from_ref(&root),
            &[],
            None,
            &HashSet::new(),
            &spec,
            false,
            &src,
        );
        let fallback = Listing::load(
            vec![root.clone()],
            vec![],
            None,
            HashSet::new(),
            &spec,
            false,
        );
        for list in [&cached, &fallback] {
            let headers: Vec<_> = list
                .rows
                .iter()
                .filter_map(|r| r.section.header())
                .collect();
            use SidebarSection::*;
            assert_eq!(headers, [Favorites, Workspace, Locations, Volumes]);
            let volumes: Vec<_> = list
                .rows
                .iter()
                .filter(|r| r.section == RowSection::Volume)
                .map(|r| r.label.as_deref().unwrap())
                .collect();
            assert_eq!(volumes, ["Macintosh HD", "usb"]);
        }
        assert!(calls.lock().unwrap().is_empty());
    }

    struct FakeVolumes(Vec<(&'static str, &'static str)>);

    impl crate::files::volumes::VolumeSource for FakeVolumes {
        fn volumes(&self) -> Vec<Volume> {
            self.0
                .iter()
                .map(|(path, name)| Volume {
                    path: path.into(),
                    name: (*name).into(),
                    hidden: false,
                })
                .collect()
        }
    }

    #[test]
    fn no_workspace_header_without_roots() {
        let list = Listing::load(
            vec![],
            vec![],
            None,
            HashSet::new(),
            &SidebarSpec::default(),
            false,
        );
        assert!(
            list.rows
                .iter()
                .all(|r| r.section != RowSection::WorkspaceHeader)
        );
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
            &SidebarSpec::default(),
            false,
        );
        let sections: Vec<RowSection> = list.rows.iter().map(|r| r.section).collect();
        assert_eq!(
            sections,
            vec![
                RowSection::FavoritesHeader,
                RowSection::WorkspaceHeader,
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
        band: SidebarSection::Workspace,
        label: None,
        missing: false,
        kind: String::new(),
        size: String::new(),
        bytes: None,
        modified: None,
        date: String::new(),
        placeholder: false,
        item_count: None,
    };
    // A tree-ordered listing: favorites header, favorite entries, workspace
    // divider, then workspace entries.
    let rows = vec![
        row("", RowSection::FavoritesHeader),
        row("/pins/a", RowSection::Favorite),
        row("", RowSection::WorkspaceHeader),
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

#[cfg(test)]
mod item_count_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn item_count_formatting_omits_zero_and_caps_at_10k() {
        assert_eq!(ItemCount::from_visible(0), None);
        assert_eq!(ItemCount::from_visible(40), Some(ItemCount::Exact(40)));
        assert_eq!(
            ItemCount::from_visible(9_999),
            Some(ItemCount::Exact(9_999))
        );
        assert_eq!(
            ItemCount::from_visible(10_000),
            Some(ItemCount::Overflow),
            "the cap boundary collapses into the 10,000+ state"
        );
        assert_eq!(ItemCount::from_visible(50_000), Some(ItemCount::Overflow));
        assert_eq!(
            ItemCount::from_visible(usize::MAX),
            Some(ItemCount::Overflow)
        );
        // Labels: positive counts formatted with separators, cap as 10,000+.
        assert_eq!(ItemCount::Exact(40).label(), "40");
        assert_eq!(ItemCount::Exact(9_999).label(), "9,999");
        assert_eq!(ItemCount::Exact(1_234_567).label(), "1,234,567");
        assert_eq!(ItemCount::Overflow.label(), "10,000+");
    }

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

    fn row(path: PathBuf, folder: bool) -> Row {
        Row {
            path,
            depth: 0,
            folder,
            favorite: false,
            section: RowSection::Entry,
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: String::new(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: false,
            item_count: None,
        }
    }

    /// Expanded folders get their exact direct visible count synchronously
    /// from the cached child list with zero extra reads, and dotfiles toggles
    /// update the badge immediately to match currently visible children.
    #[test]
    fn cached_expanded_folder_counts_synchronously_and_tracks_dotfile_toggle() {
        let root = PathBuf::from("/ic-root");
        let sub = root.join("pdfs");
        let mut data = HashMap::new();
        // 40 visible children plus one dotfile the cache holds.
        let mut kids = (0..40usize)
            .map(|i| row(root.join("pdfs").join(format!("f{i}")), false))
            .collect::<Vec<_>>();
        kids.push(row(sub.join(".env"), false));
        data.insert(root.clone(), Ok(vec![row(sub.clone(), true)]));
        data.insert(sub.clone(), Ok(kids));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let src = CountingDirSource {
            data,
            calls: calls.clone(),
        };
        let mut cache = ListingCache::default();

        let expanded = HashSet::from([root.clone(), sub.clone()]);
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            true,
            &src,
        );
        let badge = |l: &Listing, p: &Path| {
            l.rows
                .iter()
                .find(|r| !r.section.is_header() && r.path == *p)
                .unwrap()
                .item_count
        };
        assert_eq!(badge(&list, &sub), Some(ItemCount::Exact(41)));
        assert_eq!(badge(&list, &root), Some(ItemCount::Exact(1)));

        // Re-serve the same listing from cache: zero extra reads, same badge.
        calls.lock().unwrap().clear();
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            true,
            &src,
        );
        assert!(
            calls.lock().unwrap().is_empty(),
            "zero extra filesystem reads"
        );
        assert_eq!(badge(&list, &sub), Some(ItemCount::Exact(41)));

        // Hide dotfiles: the badge updates immediately from the same cache
        // (41 → 40) without re-reading anything — the folder stays expanded.
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(badge(&list, &sub), Some(ItemCount::Exact(40)));
    }

    /// An unreadable folder leaves the count unset (no badge), and empty
    /// folders never display a `0` badge.
    #[test]
    fn failed_reads_and_empty_folders_omit_the_badge() {
        let root = PathBuf::from("/ic-err");
        let bad = root.join("locked");
        let empty = root.join("vacant");
        let mut data = HashMap::new();
        data.insert(
            root.clone(),
            Ok(vec![row(bad.clone(), true), row(empty.clone(), true)]),
        );
        data.insert(bad.clone(), Err("locked · denied".to_owned()));
        data.insert(empty.clone(), Ok(vec![]));
        let src = CountingDirSource {
            data,
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut cache = ListingCache::default();
        let expanded = HashSet::from([root.clone()]);
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        let badge = |p: &Path| {
            list.rows
                .iter()
                .find(|r| !r.section.is_header() && r.path == *p)
                .unwrap()
                .item_count
        };
        assert_eq!(badge(&bad), None, "read error leaves the count unset");
        assert_eq!(badge(&empty), None, "zero visible children never show 0");
    }

    /// The fallback (non-cached) reader populates the same synchronous count,
    /// honoring the live dotfiles toggle, with zero placeholder-badge leaks.
    #[test]
    fn fallback_reader_populates_counts_from_visible_children() {
        let dir = std::env::temp_dir().join(format!("omni-ic-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let sub = dir.join("pdfs");
        std::fs::create_dir(&sub).unwrap();
        for i in 0..3usize {
            std::fs::write(sub.join(format!("f{i}")), "").unwrap();
        }
        std::fs::write(sub.join(".hidden"), "").unwrap();

        let load = |hidden| {
            Listing::load(
                vec![dir.clone()],
                vec![],
                None,
                HashSet::from([dir.clone(), sub.clone()]),
                &SidebarSpec::default(),
                hidden,
            )
        };
        let badge = |l: &Listing, p: &Path| {
            l.rows
                .iter()
                .find(|r| !r.section.is_header() && !r.placeholder && r.path == *p)
                .unwrap()
                .item_count
        };
        assert_eq!(badge(&load(true), &sub), Some(ItemCount::Exact(4)));
        assert_eq!(badge(&load(false), &sub), Some(ItemCount::Exact(3)));
        assert_eq!(badge(&load(true), &dir), Some(ItemCount::Exact(1)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod empty_placeholder_tests {
    use super::*;
    use omni_core::favorites::RowSection;
    use std::sync::{Arc, Mutex};

    struct CountingDirSource {
        data: HashMap<PathBuf, Result<Vec<Row>, String>>,
        calls: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl DirSource for CountingDirSource {
        fn read_dir(&self, path: &Path, hidden: bool, _details: bool) -> Result<Vec<Row>, String> {
            self.calls.lock().unwrap().push(path.to_owned());
            let rows = self
                .data
                .get(path)
                .cloned()
                .unwrap_or_else(|| Ok(Vec::new()))?;
            // Model the production dotfile filter so the hidden toggle is
            // observable through the fake.
            Ok(rows
                .into_iter()
                .filter(|r| hidden || !name(&r.path).starts_with('.'))
                .collect())
        }
    }

    fn folder_row(path: PathBuf) -> Row {
        Row {
            path,
            depth: 0,
            folder: true,
            favorite: false,
            section: RowSection::Entry,
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: false,
            item_count: None,
        }
    }

    fn placeholders<'a>(rows: &'a [Row]) -> Vec<&'a Row> {
        rows.iter().filter(|r| r.placeholder).collect()
    }

    /// Expanding an empty (or dotfiles-only-hidden) folder emits exactly one
    /// dimmed, non-entry `Empty` row one level beneath the folder, while a
    /// following sibling stays at the parent's depth.
    #[test]
    fn empty_expanded_folder_emits_single_placeholder_before_next_sibling() {
        let root = PathBuf::from("/ep-root");
        let empty = root.join("empty-sub");
        let sib = root.join("sib");
        let mut data = HashMap::new();
        data.insert(
            root.clone(),
            Ok(vec![folder_row(empty.clone()), folder_row(sib.clone())]),
        );
        data.insert(empty.clone(), Ok(vec![]));
        data.insert(sib.clone(), Ok(vec![folder_row(sib.join("kid.txt"))]));
        let src = CountingDirSource {
            data,
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let expanded = HashSet::from([root.clone(), empty.clone(), sib.clone()]);
        let mut cache = ListingCache::default();
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        let ph = placeholders(&list.rows);
        assert_eq!(ph.len(), 1, "one placeholder per empty expanded folder");
        assert_eq!(ph[0].depth, 2, "one level beneath the empty folder");
        assert_eq!(ph[0].path, empty, "placeholder carries the parent path");
        assert!(!ph[0].folder);
        assert_eq!(ph[0].section, RowSection::Entry);
        assert!(is_entry(ph[0]) == false, "placeholder is not an entry");

        // Sibling ordering: the placeholder sits between the empty folder
        // and the next sibling, which stays at the parent's depth (1).
        let empty_idx = list.rows.iter().position(|r| r.path == empty).unwrap();
        let ph_idx = list.rows.iter().position(|r| r.placeholder).unwrap();
        let sib_idx = list.rows.iter().position(|r| r.path == sib).unwrap();
        assert!(empty_idx < ph_idx && ph_idx < sib_idx);
        assert_eq!(list.rows[sib_idx].depth, 1);
        assert_eq!(list.rows[ph_idx].depth, list.rows[empty_idx].depth + 1);
    }

    /// Collapsing an expanded empty folder removes its placeholder, prunes
    /// the cache entry, and performs zero filesystem reads.
    #[test]
    fn collapse_prunes_cache_with_zero_reads_and_no_placeholder() {
        let root = PathBuf::from("/ep-collapse");
        let empty = root.join("leaf");
        let mut data = HashMap::new();
        data.insert(root.clone(), Ok(vec![folder_row(empty.clone())]));
        data.insert(empty.clone(), Ok(vec![]));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let src = CountingDirSource {
            data,
            calls: calls.clone(),
        };
        let mut expanded = HashSet::from([root.clone()]);
        let mut cache = ListingCache::default();
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert!(
            placeholders(&list.rows).is_empty(),
            "collapsed empty folder shows none"
        );

        // Expansion reads exactly root + leaf and emits the placeholder.
        expanded.insert(empty.clone());
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert_eq!(placeholders(&list.rows).len(), 1);
        assert_eq!(*calls.lock().unwrap(), vec![root.clone(), empty.clone()]);
        assert_eq!(cache.cached_len(), 2);

        // Collapse: zero reads, cache entry pruned, placeholder gone.
        calls.lock().unwrap().clear();
        expanded.remove(&empty);
        cache.remove(&empty);
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert!(calls.lock().unwrap().is_empty());
        assert!(placeholders(&list.rows).is_empty());
        assert_eq!(cache.cached_len(), 1);
    }

    /// A folder holding only dotfiles shows the placeholder when dotfiles
    /// are hidden, and flips to real child rows (no placeholder) when the
    /// toggle reveals them. (The view clears the listing cache on toggle.)
    #[test]
    fn dotfiles_toggle_transitions_placeholder_both_ways() {
        let root = PathBuf::from("/ep-dot");
        let sub = root.join("sub");
        let mut data = HashMap::new();
        data.insert(root.clone(), Ok(vec![folder_row(sub.clone())]));
        data.insert(sub.clone(), Ok(vec![folder_row(sub.join(".env"))]));
        let src = CountingDirSource {
            data,
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let expanded = HashSet::from([root.clone(), sub.clone()]);
        let mut cache = ListingCache::default();
        // Dotfiles hidden: the expanded folder counts as empty.
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert_eq!(placeholders(&list.rows).len(), 1);
        // Dotfiles shown: real child row, no placeholder (cache cleared by
        // the toggle, modeled here with a fresh cache).
        let mut cache = ListingCache::default();
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            true,
            &src,
        );
        assert!(placeholders(&list.rows).is_empty());
        assert!(list.rows.iter().any(|r| name(&r.path) == ".env"));
        // Toggling back off: placeholder returns.
        let mut cache = ListingCache::default();
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert_eq!(placeholders(&list.rows).len(), 1);
    }

    /// Directory tabs never receive placeholder rows: an empty directory
    /// keeps strictly zero rows and a zero item count.
    #[test]
    fn directory_tab_never_emits_placeholder_rows() {
        let dir = PathBuf::from("/ep-tab");
        let src = CountingDirSource {
            data: HashMap::from([(dir.clone(), Ok(vec![]))]),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut cache = ListingCache::default();
        let list = cache.load(
            &[],
            &[],
            Some(dir.as_path()),
            &HashSet::new(),
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert!(
            list.rows.is_empty(),
            "no placeholder row in a directory tab"
        );
        assert!(list.error.is_none());
        assert_eq!(directory_counts(&list.rows), (0, 0));
        assert!(list.rows.iter().all(is_entry));
    }

    /// A failed directory read preserves the error and never emits an
    /// `Empty` placeholder — neither for the failed folder itself nor for
    /// its ancestors.
    #[test]
    fn read_error_preserved_and_never_placeholder() {
        let root = PathBuf::from("/ep-err");
        let gone = root.join("gone");
        let mut data = HashMap::new();
        data.insert(root.clone(), Ok(vec![folder_row(gone.clone())]));
        data.insert(gone.clone(), Err("gone-dir · Not found".to_owned()));
        let src = CountingDirSource {
            data,
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let expanded = HashSet::from([root.clone(), gone.clone()]);
        let mut cache = ListingCache::default();
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            &SidebarSpec::default(),
            false,
            &src,
        );
        assert!(list.error.is_some(), "error reporting intact");
        assert!(placeholders(&list.rows).is_empty());
    }

    /// The entry-only predicate keeps placeholders out of the selection set
    /// and the footer counts.
    #[test]
    fn entry_predicate_rejects_placeholders_in_selection_and_counts() {
        let ph = Row::placeholder(&PathBuf::from("/ep-parent"), 1);
        assert!(!is_entry(&ph));
        let real = folder_row(PathBuf::from("/ep-parent/kid"));
        assert!(is_entry(&real));
        let rows = vec![ph, real];
        assert_eq!(
            selectable_paths(&rows),
            vec![PathBuf::from("/ep-parent/kid")]
        );
        assert_eq!(directory_counts(&rows), (1, 0));
    }
}
