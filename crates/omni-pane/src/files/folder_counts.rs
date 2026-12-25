//! GPUI-free, in-memory folder item-count cache with bounded walks for
//! collapsed sidebar folders and directory-tab subfolder rows (#268). The
//! synchronous #267 path counts expanded folders during listing; this cache
//! background-fills every remaining selectable folder row with bounded
//! caching and mtime-plus-size revalidation. Never persisted.

use super::listing::{ItemCount, Row};
use crate::file_watch::Stamp;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

pub(super) const MAX_ENTRIES: usize = 512;

/// Injectable counting source so tests use fakes instead of touching disk.
pub(super) trait CountSource: Send + Sync {
    /// The mtime-plus-size watch stamp used for zero-read revalidation.
    fn stamp(&self, dir: &Path) -> Stamp;
    /// Badge state for the direct visible entries: dot-prefixed names count
    /// only when `hidden` is set. `Err` for unreadable (or vanished)
    /// folders; `Ok(None)` for folders with zero visible children.
    fn count_visible(&self, dir: &Path, hidden: bool) -> Result<Option<ItemCount>, ()>;
}

/// Shared iteration walk: count direct entries, stopping immediately once
/// the cap is exceeded so huge directories never stall the background work.
pub(super) fn count_direct<I: Iterator<Item = Result<String, ()>>>(
    entries: I,
    hidden: bool,
) -> Result<Option<ItemCount>, ()> {
    let mut visible = 0usize;
    for entry in entries {
        let name = entry?;
        if !hidden && name.starts_with('.') {
            continue;
        }
        visible += 1;
        if visible >= ItemCount::CAP {
            return Ok(ItemCount::from_visible(visible));
        }
    }
    Ok(ItemCount::from_visible(visible))
}

/// Production `std::fs` implementation of [`CountSource`].
pub(super) struct FsCountSource;

impl CountSource for FsCountSource {
    fn stamp(&self, dir: &Path) -> Stamp {
        let meta = std::fs::metadata(dir).ok();
        meta.as_ref().map(Stamp::from_metadata).unwrap_or_default()
    }

    fn count_visible(&self, dir: &Path, hidden: bool) -> Result<Option<ItemCount>, ()> {
        let entries = std::fs::read_dir(dir).map_err(|_| ())?;
        count_direct(
            entries.map(|entry| {
                entry
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .map_err(|_| ())
            }),
            hidden,
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct CachedCount {
    stamp: Stamp,
    count: Option<ItemCount>,
}

/// Cache key: folder path plus hidden-files mode, so toggling dotfiles keys
/// a distinct entry instead of serving a count for the wrong visibility.
type CountKey = (PathBuf, bool);

/// Bounded in-memory folder item-count cache keyed by folder path and
/// hidden-files mode, with oldest-first eviction past 512 entries and
/// mtime-plus-size stamp revalidation so unchanged directories perform zero
/// extra reads.
#[derive(Default)]
pub(super) struct FolderCounts {
    entries: HashMap<CountKey, CachedCount>,
    order: VecDeque<CountKey>,
}

impl FolderCounts {
    fn get_valid(&self, folder: &Path, hidden: bool, current_stamp: Stamp) -> Option<CachedCount> {
        let entry = self.entries.get(&(folder.to_owned(), hidden))?;
        (entry.stamp == current_stamp).then_some(*entry)
    }

    fn insert(&mut self, folder: PathBuf, hidden: bool, stamp: Stamp, count: Option<ItemCount>) {
        let key = (folder, hidden);
        if self.entries.contains_key(&key) {
            self.entries.insert(key, CachedCount { stamp, count });
            return;
        }
        while self.entries.len() >= MAX_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, CachedCount { stamp, count });
    }

    /// Return the cached count when its stamp still matches; otherwise count
    /// through `source` and store the fresh value. `None` (no badge) is
    /// cached too, so empty and unreadable folders do not re-read forever.
    pub(super) fn get_or_compute(
        &mut self,
        folder: &Path,
        hidden: bool,
        source: &dyn CountSource,
    ) -> Option<ItemCount> {
        let stamp = source.stamp(folder);
        if let Some(cached) = self.get_valid(folder, hidden, stamp) {
            return cached.count;
        }
        let count = source.count_visible(folder, hidden).ok().flatten();
        self.insert(folder.to_owned(), hidden, stamp, count);
        count
    }

    /// Drop both hidden-mode entries for `path` (watcher ticks and internal
    /// file operations).
    pub(super) fn invalidate(&mut self, path: &Path) {
        for key in [(path.to_owned(), true), (path.to_owned(), false)] {
            if self.entries.remove(&key).is_some() {
                self.order.retain(|k| *k != key);
            }
        }
    }

    /// Drop every entry under `prefix` (a moved, trashed, or ejected ancestor).
    pub(super) fn invalidate_under(&mut self, prefix: &Path) {
        self.entries
            .retain(|(path, _), _| !path.starts_with(prefix));
        self.order.retain(|(path, _)| !path.starts_with(prefix));
    }

    /// Drop everything (hidden-files toggle, manual refresh).
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, path: &Path) -> bool {
        self.entries.keys().any(|(p, _)| p == path)
    }
}

/// Merge a completed folder count onto matching selectable folder rows in
/// `rows`. Returns `true` when at least one row was updated; missing rows,
/// file rows, header rows and empty-placeholder rows are ignored so stale
/// results never resurrect anything.
pub(super) fn apply_folder_count(rows: &mut [Row], folder: &Path, count: ItemCount) -> bool {
    let mut updated = false;
    for row in rows.iter_mut().rev() {
        if row.folder
            && !row.missing
            && !row.section.is_header()
            && !row.section.is_fixed()
            && !row.placeholder
            && row.path == folder
        {
            row.item_count = Some(count);
            updated = true;
        }
    }
    updated
}

/// Pure scheduling filter (#268): which folder rows still need a background
/// count — selectable, present-on-disk folders (collapsed sidebar folders,
/// roots, favorites, directory-tab subfolder rows) without one already.
pub(super) fn folders_needing_counts(rows: &[Row]) -> Vec<PathBuf> {
    rows.iter()
        .filter(|r| {
            r.folder
                && !r.missing
                && !r.section.is_header()
                // Counting reads the folder; fixed rows wait to be expanded.
                && !r.section.is_fixed()
                && !r.placeholder
                && r.item_count.is_none()
        })
        .map(|r| r.path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::favorites::RowSection;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, UNIX_EPOCH};

    struct FakeSource {
        stamps: Mutex<HashMap<PathBuf, Stamp>>,
        entries: HashMap<PathBuf, Vec<String>>,
        calls: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl FakeSource {
        fn new(entries: HashMap<PathBuf, Vec<String>>) -> Self {
            Self {
                stamps: Mutex::new(HashMap::new()),
                entries,
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn set_stamp(&self, path: &Path, secs: u64, len: u64) {
            let stamp = Stamp::synthetic(Some(UNIX_EPOCH + Duration::from_secs(secs)), len);
            self.stamps.lock().unwrap().insert(path.to_owned(), stamp);
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }

        fn clear_calls(&self) {
            self.calls.lock().unwrap().clear();
        }
    }

    impl CountSource for FakeSource {
        fn stamp(&self, dir: &Path) -> Stamp {
            self.stamps
                .lock()
                .unwrap()
                .get(dir)
                .copied()
                .unwrap_or_else(|| Stamp::synthetic(Some(UNIX_EPOCH), 0))
        }

        fn count_visible(&self, dir: &Path, hidden: bool) -> Result<Option<ItemCount>, ()> {
            self.calls.lock().unwrap().push(dir.to_owned());
            let names = self.entries.get(dir).ok_or(())?;
            count_direct(names.iter().cloned().map(Ok), hidden)
        }
    }

    #[test]
    fn cold_count_reads_once_repeat_unchanged_stamp_reads_zero_changed_recounts_only_that_folder() {
        let a = PathBuf::from("/root/a");
        let b = PathBuf::from("/root/b");
        let mut entries = HashMap::new();
        entries.insert(a.clone(), vec!["x".to_owned(), "y".to_owned()]);
        entries.insert(b.clone(), vec!["z".to_owned()]);
        let src = FakeSource::new(entries);
        src.set_stamp(&a, 1, 1);
        src.set_stamp(&b, 1, 1);

        let mut cache = FolderCounts::default();
        assert_eq!(
            cache.get_or_compute(&a, false, &src),
            Some(ItemCount::Exact(2))
        );
        assert_eq!(
            cache.get_or_compute(&b, false, &src),
            Some(ItemCount::Exact(1))
        );
        assert_eq!(src.call_count(), 2);

        // Unchanged stamps: zero extra reads.
        src.clear_calls();
        assert_eq!(
            cache.get_or_compute(&a, false, &src),
            Some(ItemCount::Exact(2))
        );
        assert_eq!(src.call_count(), 0);

        // A changed stamp recounts only the changed folder.
        src.set_stamp(&a, 2, 1);
        assert_eq!(
            cache.get_or_compute(&a, false, &src),
            Some(ItemCount::Exact(2))
        );
        assert_eq!(src.call_count(), 1);
    }

    #[test]
    fn hidden_mode_keys_distinct_entries_with_distinct_counts() {
        let d = PathBuf::from("/mixed");
        let mut entries = HashMap::new();
        entries.insert(
            d.clone(),
            vec!["a".to_owned(), ".env".to_owned(), ".git".to_owned()],
        );
        let src = FakeSource::new(entries);
        src.set_stamp(&d, 1, 1);
        let mut cache = FolderCounts::default();
        assert_eq!(
            cache.get_or_compute(&d, false, &src),
            Some(ItemCount::Exact(1))
        );
        assert_eq!(
            cache.get_or_compute(&d, true, &src),
            Some(ItemCount::Exact(3))
        );
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn empty_and_unreadable_folders_yield_no_badge_and_stay_cached() {
        let empty = PathBuf::from("/empty");
        let unreadable = PathBuf::from("/locked");
        let src = FakeSource::new(HashMap::from([(empty.clone(), Vec::new())]));
        src.set_stamp(&empty, 1, 1);
        src.set_stamp(&unreadable, 1, 1);
        let mut cache = FolderCounts::default();
        assert_eq!(cache.get_or_compute(&empty, false, &src), None);
        assert_eq!(cache.get_or_compute(&unreadable, false, &src), None);
        assert_eq!(cache.len(), 2, "no-badge results are cached too");
        src.clear_calls();
        assert_eq!(cache.get_or_compute(&empty, false, &src), None);
        assert_eq!(src.call_count(), 0);
    }

    #[test]
    fn counting_stops_at_the_cap_and_reports_overflow() {
        let big = PathBuf::from("/big");
        let names: Vec<String> = (0..=ItemCount::CAP).map(|i| format!("f{i}")).collect();
        let src = FakeSource::new(HashMap::from([(big.clone(), names)]));
        src.set_stamp(&big, 1, 1);
        let mut cache = FolderCounts::default();
        assert_eq!(
            cache.get_or_compute(&big, false, &src),
            Some(ItemCount::Overflow)
        );
        assert_eq!(ItemCount::Overflow.label(), "10,000+");
        assert_eq!(ItemCount::Exact(9_999).label(), "9,999");
    }

    #[test]
    fn cache_evicts_oldest_entries_past_512() {
        let mut cache = FolderCounts::default();
        let stamp = Stamp::synthetic(Some(UNIX_EPOCH), 0);
        let src = FakeSource::new(HashMap::new());
        for i in 1..=(MAX_ENTRIES + 10) {
            let p = PathBuf::from(format!("/d/{i}"));
            cache.insert(p.clone(), false, stamp, Some(ItemCount::Exact(i)));
        }
        assert_eq!(cache.len(), MAX_ENTRIES);
        // /d/1 was the oldest evicted; a fresh computation on the empty fake
        // yields no badge, proving the entry is gone.
        assert_eq!(cache.get_or_compute(Path::new("/d/1"), false, &src), None);
        // /d/522 (newest) survived eviction.
        assert_eq!(
            cache.get_or_compute(Path::new("/d/522"), false, &src),
            Some(ItemCount::Exact(522))
        );
    }

    #[test]
    fn invalidate_drops_both_hidden_keys_and_prefix() {
        let mut cache = FolderCounts::default();
        let stamp = Stamp::synthetic(Some(UNIX_EPOCH), 0);
        let d = PathBuf::from("/w/d");
        cache.insert(d.clone(), true, stamp, Some(ItemCount::Exact(1)));
        cache.insert(d.clone(), false, stamp, Some(ItemCount::Exact(2)));
        cache.insert(d.join("sub"), false, stamp, Some(ItemCount::Exact(3)));
        cache.invalidate(&d);
        assert_eq!(cache.len(), 1);
        cache.invalidate_under(Path::new("/w"));
        assert_eq!(cache.len(), 0);
        cache.insert(d.clone(), false, stamp, Some(ItemCount::Exact(4)));
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    fn row(path: &str, folder: bool, section: RowSection, missing: bool) -> Row {
        Row {
            path: PathBuf::from(path),
            depth: 0,
            folder,
            favorite: false,
            band: omni_core::sidebar::SidebarSection::Workspace,
            label: None,
            section,
            missing,
            kind: String::new(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            placeholder: false,
            item_count: None,
        }
    }

    #[test]
    fn apply_updates_matching_folder_rows_and_ignores_everything_else() {
        let target = "/dir/sub";
        let mut rows = vec![
            row(target, true, RowSection::Entry, false),
            row(target, false, RowSection::Entry, false), // file row
            row(target, true, RowSection::Entry, true),   // missing-on-disk row
            {
                let mut r = row(target, true, RowSection::Entry, false);
                r.placeholder = true; // empty-placeholder row
                r
            },
            row(target, true, RowSection::FavoritesHeader, false), // header
            row("/dir/other", true, RowSection::Entry, false),
        ];
        assert!(apply_folder_count(
            &mut rows,
            Path::new(target),
            ItemCount::Exact(40)
        ));
        assert_eq!(rows[0].item_count, Some(ItemCount::Exact(40)));
        assert!(rows[1].item_count.is_none());
        assert!(rows[2].item_count.is_none());
        assert!(rows[3].item_count.is_none());
        assert!(rows[4].item_count.is_none());
        assert!(rows[5].item_count.is_none());
        // No matching row: silently dropped.
        assert!(!apply_folder_count(
            &mut rows,
            Path::new("/dir/gone"),
            ItemCount::Exact(1)
        ));
    }

    #[test]
    fn scheduling_filter_selects_only_uncounted_selectable_folder_rows() {
        let mut rows = vec![
            row("/a", true, RowSection::Entry, false),  // needs count
            row("/b", false, RowSection::Entry, false), // file
            row("/c", true, RowSection::Entry, true),   // missing
            row("/d", true, RowSection::WorkspaceHeader, false), // header
        ];
        let placeholder = {
            let mut r = row("/e", true, RowSection::Entry, false);
            r.placeholder = true;
            r
        };
        rows.push(placeholder);
        assert_eq!(folders_needing_counts(&rows), vec![PathBuf::from("/a")]);
        rows[0].item_count = Some(ItemCount::Exact(3));
        assert!(folders_needing_counts(&rows).is_empty());
    }
}
