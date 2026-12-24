//! GPUI-free Favorites state and local JSON persistence (#269).
//!
//! The store file keeps its historical bare-array-of-paths JSON format so
//! favorites saved by earlier builds load unchanged. Loading degrades
//! backward-compatibly: an absent or malformed file seeds the default
//! locations (Desktop, Documents, Downloads) while an explicitly saved empty
//! list stays empty. Saves are atomic (temp file + rename in the same
//! directory) inside the existing Application Support favorites store.
//!
//! The module also carries the sidebar section model shared with the
//! listing: section-tagged rows make the section headers non-selectable, and [`next_selectable_index`] is the pure
//! keyboard-navigation helper that skips them.

use crate::sidebar::SidebarSection;
use std::path::{Path, PathBuf};

/// First-launch seed locations, resolved under the user's home directory.
pub const DEFAULT_LOCATION_NAMES: [&str; 3] = ["Desktop", "Documents", "Downloads"];

pub fn default_paths(home_dir: &Path) -> Vec<PathBuf> {
    DEFAULT_LOCATION_NAMES
        .map(|name| home_dir.join(name))
        .to_vec()
}

/// Injectable canonicalization for path-identity matching: two paths match
/// when they are literally equal (stored-path fallback) or their
/// canonicalizations are equal. A failed canonicalization never matches.
pub fn same_target(a: &Path, b: &Path, canonical: &dyn Fn(&Path) -> Option<PathBuf>) -> bool {
    if a == b {
        return true;
    }
    match (canonical(a), canonical(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Production canonicalization: resolve symlinks; failures simply do not
/// match (missing targets keep their stored-path identity).
pub fn canonicalize(path: &Path) -> Option<PathBuf> {
    path.canonicalize().ok()
}

/// Ordered, deduplicated favorite paths (files and folders).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Favorites(#[serde(default)] Vec<PathBuf>);

impl Favorites {
    pub fn from_paths(paths: Vec<PathBuf>) -> Self {
        Self(paths)
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.0
    }

    /// Parse persisted favorites: `None` (absent file) or malformed JSON
    /// seed the default locations; an explicit empty list stays empty.
    pub fn parse(bytes: Option<&[u8]>, home_dir: &Path) -> Self {
        match bytes {
            Some(bytes) => {
                serde_json::from_slice(bytes).unwrap_or_else(|_| Self(default_paths(home_dir)))
            }
            None => Self(default_paths(home_dir)),
        }
    }

    pub fn load(path: &Path, home_dir: &Path) -> Self {
        Self::parse(std::fs::read(path).ok().as_deref(), home_dir)
    }

    pub fn to_json(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(self)
    }

    /// Atomically save to `path`: temp file + rename in the same directory,
    /// so a failed save never leaves a partial favorites file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut temp = dir.join(
            path.file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("favorites")),
        );
        temp.set_extension("tmp");
        std::fs::write(&temp, self.to_json()?)?;
        std::fs::rename(&temp, path)?;
        Ok(())
    }

    /// Insertion-order position of `path` under canonicalized matching.
    fn position(&self, path: &Path) -> Option<usize> {
        self.0
            .iter()
            .position(|stored| same_target(stored, path, &canonicalize))
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.position(path).is_some()
    }

    /// Toggle membership with dedupe, preserving insertion order for kept
    /// entries. Returns the new membership state.
    pub fn toggle(&mut self, path: &Path) -> bool {
        if let Some(at) = self.position(path) {
            self.0.remove(at);
            false
        } else {
            self.0.push(path.to_owned());
            true
        }
    }

    /// Move `source` to sit at `dest`'s position (favorite-to-favorite drag
    /// reorder). Unknown endpoints are a no-op.
    pub fn reorder(&mut self, source: &Path, dest: &Path) {
        let (Some(from), Some(to)) = (self.position(source), self.position(dest)) else {
            return;
        };
        let favorite = self.0.remove(from);
        self.0.insert(to, favorite);
    }

    /// Rewrite every stored path under `old` to live under `new` (a moved
    /// or renamed favorite and its subtree stay favorites). Descendance is
    /// judged canonically, so a favorite stored under a non-canonical
    /// spelling of `old` (e.g. a Location-bar symlink entry) is rewritten
    /// onto its `new`-side equivalent.
    pub fn rename_prefix(&mut self, old: &Path, new: &Path) {
        let canon_old = canonicalize(old);
        let suffix_under = |path: &Path| -> Option<PathBuf> {
            if let Ok(suffix) = path.strip_prefix(old) {
                return Some(suffix.to_path_buf());
            }
            if let (Some(c_old), Some(c_path)) = (canon_old.as_ref(), canonicalize(path)) {
                if let Ok(suffix) = c_path.strip_prefix(c_old) {
                    return Some(suffix.to_path_buf());
                }
            }
            None
        };
        for path in &mut self.0 {
            if let Some(suffix) = suffix_under(path) {
                *path = if suffix.as_os_str().is_empty() {
                    new.to_path_buf()
                } else {
                    new.join(suffix)
                };
            }
        }
    }
}

/// Which sidebar band a listing row belongs to. Header bands are
/// non-selectable and skipped by keyboard navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowSection {
    /// The collapsible Favorites group header.
    FavoritesHeader,
    /// An entry inside the Favorites group (file or folder).
    Favorite,
    /// The header above workspace roots; emitted only when roots exist.
    WorkspaceHeader,
    /// A workspace root row or a child inside an expanded tree.
    Entry,
    /// The Locations header.
    LocationsHeader,
    /// A fixed top-level Locations row. Its children are [`Self::Entry`].
    Location,
}

impl RowSection {
    pub fn is_header(self) -> bool {
        self.header().is_some()
    }

    /// The section this row is the header of, `None` for entry rows.
    pub fn header(self) -> Option<SidebarSection> {
        match self {
            Self::FavoritesHeader => Some(SidebarSection::Favorites),
            Self::WorkspaceHeader => Some(SidebarSection::Workspace),
            Self::LocationsHeader => Some(SidebarSection::Locations),
            Self::Favorite | Self::Entry | Self::Location => None,
        }
    }

    /// A fixed top-level row (#571): it can't be renamed, trashed, moved,
    /// cut or dragged.
    pub fn is_fixed(self) -> bool {
        matches!(self, Self::Location)
    }

    /// Whether a row of this section can take part in favorites drag-to-reorder
    /// (#271). Only rows emitted inside the Favorites group qualify; a
    /// workspace row that merely carries the star (inside an expanded
    /// favorited folder) does not, so dragging it onto a favorite folder
    /// still transfers into the folder rather than reordering.
    pub fn is_favorite(self) -> bool {
        matches!(self, Self::Favorite)
    }
}

/// Keyboard navigation steps over the selectable rows only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavMove {
    First,
    Last,
    Up,
    Down,
}

/// The next selectable index for `mv`, skipping non-selectable rows
/// (section headers). `from` is the current index, if any. Returns `None`
/// when no row qualifies (e.g. only headers exist, or Up from the top).
pub fn next_selectable_index(
    selectable: &dyn Fn(usize) -> bool,
    len: usize,
    from: Option<usize>,
    mv: NavMove,
) -> Option<usize> {
    let mut candidates: Box<dyn Iterator<Item = usize>> = match mv {
        NavMove::First => Box::new(0..len),
        NavMove::Last => Box::new((0..len).rev()),
        NavMove::Down => Box::new(from.map_or(0, |i| i + 1)..len),
        NavMove::Up => Box::new((0..from.unwrap_or(0)).rev()),
    };
    candidates.find(|&i| selectable(i))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omni-favorites-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn paths(v: &[&str]) -> Vec<PathBuf> {
        v.iter().map(PathBuf::from).collect()
    }

    // --- Loading semantics ---

    #[test]
    fn absent_file_seeds_desktop_documents_downloads() {
        let home = temp_dir("seed-home");
        let favorites = Favorites::load(&home.join("nope/favorites.json"), &home);
        assert_eq!(favorites.paths(), default_paths(&home));
        assert_eq!(
            favorites.paths(),
            paths(&[
                &home.join("Desktop").display().to_string(),
                &home.join("Documents").display().to_string(),
                &home.join("Downloads").display().to_string(),
            ])
        );
    }

    #[test]
    fn explicit_empty_list_stays_empty_and_valid_lists_reload_in_order() {
        let home = temp_dir("empty-home");
        let file = temp_dir("store").join("favorites.json");
        Favorites::from_paths(vec![]).save(&file).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"[]".to_vec());
        assert!(Favorites::load(&file, &home).paths().is_empty());

        Favorites::from_paths(paths(&["/a/z", "/a/m", "/b"]))
            .save(&file)
            .unwrap();
        assert_eq!(
            Favorites::load(&file, &home).paths(),
            paths(&["/a/z", "/a/m", "/b"])
        );
    }

    #[test]
    fn malformed_json_degrades_to_defaults() {
        let home = temp_dir("bad-home");
        for broken in ["not json at all", "{\"paths\": \"~/Doc", "[1, 2, true]"] {
            let favorites = Favorites::parse(Some(broken.as_bytes()), &home);
            assert_eq!(favorites, Favorites::from_paths(default_paths(&home)));
        }
    }

    #[test]
    fn save_is_atomic_and_never_leaves_temp_residue() {
        let dir = temp_dir("atomic");
        let file = dir.join("favorites.json");
        Favorites::from_paths(paths(&["/one"])).save(&file).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        Favorites::from_paths(paths(&["/one", "/two"]))
            .save(&file)
            .unwrap();
        assert_eq!(
            Favorites::load(&file, &dir).paths(),
            paths(&["/one", "/two"])
        );
    }

    // --- Canonicalized matching with stored-path fallback ---

    #[test]
    fn same_target_matches_by_canonicalization_and_stored_path_fallback() {
        let canon = |p: &Path| {
            // /link/** is a symlink spelling of /real/**; everything else
            // fails like a missing path would.
            if let Ok(s) = p.strip_prefix("/link") {
                Some(PathBuf::from("/real").join(s))
            } else if p.starts_with("/real") {
                Some(p.to_path_buf())
            } else {
                None
            }
        };
        assert!(same_target(
            Path::new("/real/a"),
            Path::new("/link/a"),
            &canon
        ));
        assert!(same_target(
            Path::new("/link/a"),
            Path::new("/link/a"),
            &canon
        ));
        assert!(!same_target(
            Path::new("/gone/a"),
            Path::new("/gone/b"),
            &canon
        ));
        assert!(!same_target(
            Path::new("/real/a"),
            Path::new("/real/b"),
            &canon
        ));
    }

    #[test]
    fn toggle_dedupes_by_canonical_path_and_preserves_order() {
        let dir = temp_dir("toggle");
        let work = dir.join("work");
        fs::create_dir(&work).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&work, dir.join("work-link")).unwrap();
        let mut favorites = Favorites::from_paths(vec![work.clone()]);
        // Same directory via a symlink spelling is a toggle-off.
        assert!(!favorites.toggle(&dir.join("work-link")));
        assert_eq!(favorites.paths(), paths(&[]));
        // Re-adding appends at the end.
        assert!(favorites.toggle(&work));
        assert!(favorites.toggle(Path::new("/other")));
        assert_eq!(
            favorites.paths(),
            vec![work.clone(), PathBuf::from("/other")]
        );
        assert!(favorites.contains(&work));
        assert!(!favorites.contains(Path::new("/missing")));
    }

    #[test]
    fn reorder_moves_source_to_dest_position_and_unknown_is_noop() {
        let mut favorites = Favorites::from_paths(paths(&["/a", "/b", "/c"]));
        favorites.reorder(Path::new("/c"), Path::new("/a"));
        assert_eq!(favorites.paths(), paths(&["/c", "/a", "/b"]));
        favorites.reorder(Path::new("/nope"), Path::new("/a"));
        assert_eq!(favorites.paths(), paths(&["/c", "/a", "/b"]));
    }

    #[test]
    fn reorder_onto_itself_or_unknown_dest_is_noop() {
        // #271: invalid reorders leave the list unchanged without error.
        let mut favorites = Favorites::from_paths(paths(&["/a", "/b", "/c"]));
        favorites.reorder(Path::new("/b"), Path::new("/b"));
        assert_eq!(favorites.paths(), paths(&["/a", "/b", "/c"]));
        favorites.reorder(Path::new("/b"), Path::new("/missing"));
        assert_eq!(favorites.paths(), paths(&["/a", "/b", "/c"]));
    }

    #[test]
    fn rename_prefix_rewrites_subtree_and_keeps_others() {
        let mut favorites = Favorites::from_paths(paths(&["/old", "/old/sub/note.md", "/keep"]));
        favorites.rename_prefix(Path::new("/old"), Path::new("/new"));
        assert_eq!(
            favorites.paths(),
            paths(&["/new", "/new/sub/note.md", "/keep"])
        );
    }

    #[test]
    fn rename_prefix_matches_non_canonical_spellings_of_old() {
        // A favorite entered via a symlink spelling of the renamed folder
        // still follows the move (#239 fix pass): canonical descendance,
        // not just the literal prefix.
        let dir = temp_dir("rename-link");
        let real = dir.join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("note.md"), "").unwrap();
        let link = dir.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let mut favorites =
            Favorites::from_paths(vec![link.join("note.md"), PathBuf::from("/elsewhere")]);
        let new_real = dir.join("renamed");
        favorites.rename_prefix(&real, &new_real);
        fs::rename(&real, &new_real).unwrap();
        assert_eq!(
            favorites.paths(),
            vec![
                // The symlink-spelled favorite rewrites onto the new-side
                // equivalent, not a dangling old-spelling path.
                new_real.join("note.md"),
                PathBuf::from("/elsewhere"),
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round_trip_preserves_paths_and_files_and_folders_alike() {
        let dir = temp_dir("roundtrip");
        let file = dir.join("favorites.json");
        let mut favorites = Favorites::from_paths(paths(&["/dir-favorite", "/file.txt"]));
        favorites.toggle(Path::new("/extra"));
        favorites.save(&file).unwrap();
        let reloaded = Favorites::load(&file, &dir);
        assert_eq!(reloaded, favorites);
    }

    // --- Section model and keyboard navigation ---

    #[test]
    fn headers_are_non_selectable_and_entries_are_selectable() {
        assert!(RowSection::FavoritesHeader.is_header());
        assert!(RowSection::WorkspaceHeader.is_header());
        assert!(!RowSection::Favorite.is_header());
        assert!(!RowSection::Entry.is_header());
    }

    #[test]
    fn only_favorite_section_rows_reorder() {
        // #271: drag-to-reorder origin/target eligibility is section-aware.
        assert!(RowSection::Favorite.is_favorite());
        assert!(!RowSection::Entry.is_favorite());
        assert!(!RowSection::FavoritesHeader.is_favorite());
        assert!(!RowSection::WorkspaceHeader.is_favorite());
    }

    fn selectable_rows() -> Vec<bool> {
        // header, entry, entry, divider, entry
        vec![false, true, true, false, true]
    }

    #[test]
    fn keyboard_nav_skips_headers() {
        let rows = selectable_rows();
        let selectable = |i: usize| rows[i];
        assert_eq!(
            next_selectable_index(&selectable, 5, None, NavMove::First),
            Some(1)
        );
        assert_eq!(
            next_selectable_index(&selectable, 5, None, NavMove::Last),
            Some(4)
        );
        // Down from the second entry skips the divider.
        assert_eq!(
            next_selectable_index(&selectable, 5, Some(2), NavMove::Down),
            Some(4)
        );
        // Up from the last entry skips the divider.
        assert_eq!(
            next_selectable_index(&selectable, 5, Some(4), NavMove::Up),
            Some(2)
        );
        // Up from the first entry lands nowhere.
        assert_eq!(
            next_selectable_index(&selectable, 5, Some(1), NavMove::Up),
            None
        );
        // Down from the last entry lands nowhere.
        assert_eq!(
            next_selectable_index(&selectable, 5, Some(4), NavMove::Down),
            None
        );
        // No current selection: Down starts at the first selectable row.
        assert_eq!(
            next_selectable_index(&selectable, 5, None, NavMove::Down),
            Some(1)
        );
        // All-header listing never selects.
        let only_headers = |_: usize| false;
        assert_eq!(
            next_selectable_index(&only_headers, 3, None, NavMove::Down),
            None
        );
    }
}
