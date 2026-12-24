//! GPUI-free, in-memory folder size cache with a budgeted walk and symlink-cycle
//! protection for directory-tab listings (#176). Never persisted.

use super::listing::Row;
use crate::file_watch::Stamp;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

pub(super) const MAX_ENTRIES: usize = 256;
pub(super) const ENTRY_BUDGET: usize = 100_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FolderSize {
    Bytes(u64),
    OverBudget,
}

impl FolderSize {
    /// Format via the centralized `omni_core::tab_footer::format_bytes`;
    /// over-budget folders display an em dash.
    pub(crate) fn format(self) -> String {
        match self {
            Self::Bytes(bytes) => omni_core::tab_footer::format_bytes(bytes),
            Self::OverBudget => "—".to_owned(),
        }
    }
}

/// #517: Folder statistics snapshot computed within the shared `ENTRY_BUDGET`
/// and symlink-cycle protection: total size plus the largest direct children.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FolderStats {
    pub(crate) total: FolderSize,
    pub(crate) largest_children: Vec<(String, FolderSize)>,
}

/// Walk `root` recursively within `budget` total entries, returning both the
/// folder's total size and its top `top_n` largest direct children. Uses the
/// exact same entry budget and visited-set symlink-cycle protection as
/// [`walk_folder_size`].
pub(crate) fn walk_folder_stats(
    root: &Path,
    source: &dyn SizeSource,
    budget: usize,
    top_n: usize,
) -> FolderStats {
    let mut visited = HashSet::new();
    visited.insert(root.to_owned());
    let Ok(direct) = source.read_entries(root) else {
        return FolderStats {
            total: FolderSize::Bytes(0),
            largest_children: Vec::new(),
        };
    };

    let mut seen_entries: usize = 0;
    let mut total_bytes: u64 = 0;
    let mut children: Vec<(String, u64)> = Vec::new();

    for entry in direct {
        seen_entries += 1;
        if seen_entries > budget {
            return FolderStats {
                total: FolderSize::OverBudget,
                largest_children: Vec::new(),
            };
        }
        let child_name = entry
            .path
            .file_name()
            .unwrap_or(entry.path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let child_bytes = if entry.is_dir {
            let mut sub_bytes: u64 = 0;
            let mut stack = vec![entry.path];
            while let Some(dir) = stack.pop() {
                if !visited.insert(dir.clone()) {
                    continue;
                }
                let Ok(sub_entries) = source.read_entries(&dir) else {
                    continue;
                };
                for sub in sub_entries {
                    seen_entries += 1;
                    if seen_entries > budget {
                        return FolderStats {
                            total: FolderSize::OverBudget,
                            largest_children: Vec::new(),
                        };
                    }
                    if sub.is_dir {
                        if !visited.contains(&sub.path) {
                            stack.push(sub.path);
                        }
                    } else {
                        sub_bytes = sub_bytes.saturating_add(sub.bytes);
                    }
                }
            }
            sub_bytes
        } else {
            entry.bytes
        };
        total_bytes = total_bytes.saturating_add(child_bytes);
        children.push((child_name, child_bytes));
    }

    children.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    children.truncate(top_n);
    FolderStats {
        total: FolderSize::Bytes(total_bytes),
        largest_children: children
            .into_iter()
            .map(|(name, bytes)| (name, FolderSize::Bytes(bytes)))
            .collect(),
    }
}

#[derive(Clone, Debug)]
pub(super) struct DirEntryInfo {
    pub path: PathBuf,
    pub is_dir: bool,
    pub bytes: u64,
}

/// Injectable filesystem source for folder size walks and stamps so tests use
/// counting fakes instead of touching disk.
pub(super) trait SizeSource: Send + Sync {
    fn stamp(&self, dir: &Path) -> Stamp;
    fn read_entries(&self, dir: &Path) -> Result<Vec<DirEntryInfo>, ()>;
}

/// Production `std::fs` implementation of [`SizeSource`].
pub(super) struct FsSizeSource;

impl SizeSource for FsSizeSource {
    fn stamp(&self, dir: &Path) -> Stamp {
        let meta = std::fs::metadata(dir).ok();
        meta.as_ref().map(Stamp::from_metadata).unwrap_or_default()
    }

    fn read_entries(&self, dir: &Path) -> Result<Vec<DirEntryInfo>, ()> {
        let entries = std::fs::read_dir(dir).map_err(|_| ())?;
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let ft = entry.file_type().map_err(|_| ())?;
            let is_dir = ft.is_dir() || (ft.is_symlink() && path.is_dir());
            let bytes = if is_dir {
                0
            } else {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            };
            out.push(DirEntryInfo {
                path,
                is_dir,
                bytes,
            });
        }
        Ok(out)
    }
}

/// Walk `root` recursively up to `budget` total entries, visiting each
/// directory at most once so symlink cycles terminate.
pub(super) fn walk_folder_size(root: &Path, source: &dyn SizeSource, budget: usize) -> FolderSize {
    let mut visited = HashSet::new();
    let mut stack = vec![root.to_owned()];
    let mut total_bytes: u64 = 0;
    let mut seen_entries: usize = 0;

    while let Some(dir) = stack.pop() {
        if !visited.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = source.read_entries(&dir) else {
            continue;
        };
        for entry in entries {
            seen_entries += 1;
            if seen_entries > budget {
                return FolderSize::OverBudget;
            }
            if entry.is_dir {
                if !visited.contains(&entry.path) {
                    stack.push(entry.path);
                }
            } else {
                total_bytes = total_bytes.saturating_add(entry.bytes);
            }
        }
    }
    FolderSize::Bytes(total_bytes)
}

#[derive(Clone, Copy, Debug)]
struct CachedSize {
    stamp: Stamp,
    size: FolderSize,
}

/// Bounded in-memory folder-size cache keyed by folder path with oldest-first
/// eviction and stamp-based revalidation.
#[derive(Default)]
pub(super) struct FolderSizes {
    entries: HashMap<PathBuf, CachedSize>,
    order: VecDeque<PathBuf>,
}

impl FolderSizes {
    pub(super) fn get_valid(&self, folder: &Path, current_stamp: Stamp) -> Option<FolderSize> {
        let entry = self.entries.get(folder)?;
        (entry.stamp == current_stamp).then_some(entry.size)
    }

    pub(super) fn insert(&mut self, folder: PathBuf, stamp: Stamp, size: FolderSize) {
        if self.entries.contains_key(&folder) {
            self.entries.insert(folder, CachedSize { stamp, size });
            return;
        }
        while self.entries.len() >= MAX_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(folder.clone());
        self.entries.insert(folder, CachedSize { stamp, size });
    }

    /// Return the cached size when its stamp still matches; otherwise walk
    /// through `source` and store the fresh value.
    pub(super) fn get_or_compute(&mut self, folder: &Path, source: &dyn SizeSource) -> FolderSize {
        let stamp = source.stamp(folder);
        if let Some(size) = self.get_valid(folder, stamp) {
            return size;
        }
        let size = walk_folder_size(folder, source, ENTRY_BUDGET);
        self.insert(folder.to_owned(), stamp, size);
        size
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Merge a completed folder size onto matching folder rows in `rows`.
/// Returns `true` if a matching row was updated, `false` if the row is gone.
pub(super) fn apply_folder_size(rows: &mut [Row], folder: &Path, size: FolderSize) -> bool {
    let mut updated = false;
    let formatted = size.format();
    for row in rows {
        if row.folder && row.path == folder {
            row.size = formatted.clone();
            row.bytes = match size {
                FolderSize::Bytes(bytes) => Some(bytes),
                FolderSize::OverBudget => None,
            };
            updated = true;
        }
    }
    updated
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, UNIX_EPOCH};

    struct FakeSource {
        stamps: Mutex<HashMap<PathBuf, Stamp>>,
        trees: HashMap<PathBuf, Vec<DirEntryInfo>>,
        calls: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl FakeSource {
        fn new(trees: HashMap<PathBuf, Vec<DirEntryInfo>>) -> Self {
            Self {
                stamps: Mutex::new(HashMap::new()),
                trees,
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

    impl SizeSource for FakeSource {
        fn stamp(&self, dir: &Path) -> Stamp {
            self.stamps
                .lock()
                .unwrap()
                .get(dir)
                .copied()
                .unwrap_or_else(|| Stamp::synthetic(Some(UNIX_EPOCH), 0))
        }

        fn read_entries(&self, dir: &Path) -> Result<Vec<DirEntryInfo>, ()> {
            self.calls.lock().unwrap().push(dir.to_owned());
            Ok(self.trees.get(dir).cloned().unwrap_or_default())
        }
    }

    #[test]
    fn cold_walk_runs_once_and_revalidates_only_on_stamp_change() {
        let a = PathBuf::from("/root/a");
        let b = PathBuf::from("/root/b");
        let mut trees = HashMap::new();
        trees.insert(
            a.clone(),
            vec![DirEntryInfo {
                path: a.join("f.bin"),
                is_dir: false,
                bytes: 512,
            }],
        );
        trees.insert(
            b.clone(),
            vec![DirEntryInfo {
                path: b.join("g.bin"),
                is_dir: false,
                bytes: 2048,
            }],
        );
        let src = FakeSource::new(trees);
        src.set_stamp(&a, 1, 1);
        src.set_stamp(&b, 1, 1);

        let mut cache = FolderSizes::default();
        assert_eq!(cache.get_or_compute(&a, &src), FolderSize::Bytes(512));
        assert_eq!(cache.get_or_compute(&b, &src), FolderSize::Bytes(2048));
        assert_eq!(src.call_count(), 2);

        // Repeat with unchanged stamps: zero walks.
        src.clear_calls();
        assert_eq!(cache.get_or_compute(&a, &src), FolderSize::Bytes(512));
        assert_eq!(cache.get_or_compute(&b, &src), FolderSize::Bytes(2048));
        assert_eq!(src.call_count(), 0);

        // Stamp change on `a` only re-walks `a`.
        src.set_stamp(&a, 2, 1);
        assert_eq!(cache.get_or_compute(&a, &src), FolderSize::Bytes(512));
        assert_eq!(cache.get_or_compute(&b, &src), FolderSize::Bytes(2048));
        assert_eq!(src.call_count(), 1);
    }

    #[test]
    fn budget_aborts_to_over_budget_and_symlink_cycles_terminate() {
        // Budget abort: 100_001 files in one directory yields OverBudget.
        let big = PathBuf::from("/big");
        let mut trees = HashMap::new();
        let files = (0..=ENTRY_BUDGET)
            .map(|i| DirEntryInfo {
                path: big.join(format!("f{i}")),
                is_dir: false,
                bytes: 10,
            })
            .collect();
        trees.insert(big.clone(), files);
        let src = FakeSource::new(trees);
        assert_eq!(
            walk_folder_size(&big, &src, ENTRY_BUDGET),
            FolderSize::OverBudget
        );
        assert_eq!(FolderSize::OverBudget.format(), "—");

        // Symlink cycle: a -> b -> a terminates, visiting each dir once.
        let a = PathBuf::from("/cyc/a");
        let b = PathBuf::from("/cyc/b");
        let mut cyc = HashMap::new();
        cyc.insert(
            a.clone(),
            vec![
                DirEntryInfo {
                    path: b.clone(),
                    is_dir: true,
                    bytes: 0,
                },
                DirEntryInfo {
                    path: a.join("one"),
                    is_dir: false,
                    bytes: 100,
                },
            ],
        );
        cyc.insert(
            b.clone(),
            vec![
                DirEntryInfo {
                    path: a.clone(),
                    is_dir: true,
                    bytes: 0,
                },
                DirEntryInfo {
                    path: b.join("two"),
                    is_dir: false,
                    bytes: 250,
                },
            ],
        );
        let cyc_src = FakeSource::new(cyc);
        assert_eq!(
            walk_folder_size(&a, &cyc_src, ENTRY_BUDGET),
            FolderSize::Bytes(350)
        );
        assert_eq!(cyc_src.call_count(), 2);
    }

    #[test]
    fn cache_evicts_oldest_entries_past_cap() {
        let mut cache = FolderSizes::default();
        let stamp = Stamp::synthetic(Some(UNIX_EPOCH), 0);
        for i in 0..(MAX_ENTRIES + 10) {
            cache.insert(
                PathBuf::from(format!("/d/{i}")),
                stamp,
                FolderSize::Bytes(i as u64),
            );
        }
        assert_eq!(cache.len(), MAX_ENTRIES);
        assert_eq!(cache.get_valid(Path::new("/d/0"), stamp), None);
        assert_eq!(
            cache.get_valid(Path::new("/d/265"), stamp),
            Some(FolderSize::Bytes(265))
        );
    }

    #[test]
    fn apply_folder_size_updates_matching_row_and_drops_missing() {
        let mut rows = vec![Row {
            path: PathBuf::from("/dir/sub"),
            depth: 0,
            folder: true,
            favorite: false,
            band: omni_core::sidebar::SidebarSection::Workspace,
            label: None,
            section: omni_core::favorites::RowSection::Entry,
            missing: false,
            kind: "Folder".to_owned(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            item_count: None,
            placeholder: false,
        }];
        assert!(apply_folder_size(
            &mut rows,
            Path::new("/dir/sub"),
            FolderSize::Bytes(1024)
        ));
        assert_eq!(rows[0].size, omni_core::tab_footer::format_bytes(1024));
        assert!(apply_folder_size(
            &mut rows,
            Path::new("/dir/sub"),
            FolderSize::OverBudget
        ));
        assert_eq!(rows[0].size, "—");
        assert!(!apply_folder_size(
            &mut rows,
            Path::new("/dir/gone"),
            FolderSize::Bytes(10)
        ));
    }

    #[test]
    fn walk_folder_stats_ranks_largest_direct_children_and_honors_budget() {
        let root = PathBuf::from("/root");
        let sub = root.join("sub");
        let mut trees = HashMap::new();
        trees.insert(
            root.clone(),
            vec![
                DirEntryInfo {
                    path: root.join("small.txt"),
                    is_dir: false,
                    bytes: 100,
                },
                DirEntryInfo {
                    path: sub.clone(),
                    is_dir: true,
                    bytes: 0,
                },
                DirEntryInfo {
                    path: root.join("medium.bin"),
                    is_dir: false,
                    bytes: 500,
                },
            ],
        );
        trees.insert(
            sub.clone(),
            vec![DirEntryInfo {
                path: sub.join("deep.bin"),
                is_dir: false,
                bytes: 900,
            }],
        );
        let src = FakeSource::new(trees);
        let stats = walk_folder_stats(&root, &src, ENTRY_BUDGET, 2);
        assert_eq!(stats.total, FolderSize::Bytes(1500));
        assert_eq!(
            stats.largest_children,
            vec![
                ("sub".to_owned(), FolderSize::Bytes(900)),
                ("medium.bin".to_owned(), FolderSize::Bytes(500)),
            ]
        );

        // Over-budget aborts cleanly to OverBudget with em-dash formatting.
        let over = walk_folder_stats(&root, &src, 2, 5);
        assert_eq!(over.total, FolderSize::OverBudget);
        assert_eq!(over.total.format(), "—");
        assert!(over.largest_children.is_empty());
    }
}
