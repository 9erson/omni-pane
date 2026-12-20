use super::{HashSet, Path, PathBuf, name};
use objc2_foundation::NSString;
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;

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
/// Default OS filesystem implementation of [`DirSource`].
pub(super) struct FsDirSource;

impl DirSource for FsDirSource {
    fn read_dir(&self, path: &Path, hidden: bool, details: bool) -> Result<Vec<Row>, String> {
        read_dir_rows(path, hidden, details)
    }
}

fn read_dir_rows(path: &Path, hidden: bool, details: bool) -> Result<Vec<Row>, String> {
    let entries = std::fs::read_dir(path).map_err(|e| format!("{} · {e}", name(path)))?;
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let label = entry.file_name();
        if !hidden && label.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let path = entry.path();
        let folder = entry
            .file_type()
            .is_ok_and(|t| t.is_dir() || (t.is_symlink() && path.is_dir()));
        let mut row = Row {
            path: path.clone(),
            folder,
            depth: 0,
            favorite: false,
            kind: kind_label(&path, folder),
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
        rows.push((NSString::from_str(&label.to_string_lossy()), row));
    }
    rows.sort_by(|(a, x), (b, y)| {
        y.folder
            .cmp(&x.folder)
            .then_with(|| a.localizedStandardCompare(b).into())
    });
    Ok(rows.into_iter().map(|(_, row)| row).collect())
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
        hidden: bool,
        source: &dyn DirSource,
    ) -> Listing {
        let mut list = Listing::default();
        if let Some(dir) = dir {
            // Directory-tab mode keeps only its own directory entry.
            self.entries.retain(|k, _| k == dir);
            self.flatten_dir(dir, 0, &HashSet::new(), hidden, true, source, &mut list);
        } else {
            // Keep memory proportional to expanded folders.
            self.entries.retain(|k, _| expanded.contains(k));
            for p in roots
                .iter()
                .map(|p| (p, false))
                .chain(pins.iter().map(|p| (p, true)))
            {
                list.rows.push(Row::folder(p.0.clone(), p.1));
                if expanded.contains(p.0) {
                    self.flatten_dir(p.0, 1, expanded, hidden, false, source, &mut list);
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
            let recurse = (row.folder && expanded.contains(&row.path)).then(|| row.path.clone());
            list.rows.push(row);
            if let Some(child) = recurse {
                self.flatten_dir(&child, depth + 1, expanded, hidden, false, source, list);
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
            kind: "Folder".to_owned(),
            size: String::new(),
            date: String::new(),
        }
    }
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
        hidden: bool,
    ) -> Self {
        let mut list = Self::default();
        if let Some(dir) = dir {
            list.read(&dir, 0, &HashSet::new(), hidden, true)
        } else {
            for p in roots
                .into_iter()
                .map(|p| (p, false))
                .chain(pins.into_iter().map(|p| (p, true)))
            {
                list.rows.push(Row::folder(p.0.clone(), p.1));
                if expanded.contains(&p.0) {
                    list.read(&p.0, 1, &expanded, hidden, false)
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
    ) {
        self.watched.insert(path.to_owned());
        let entries = match std::fs::read_dir(path) {
            Ok(v) => v,
            Err(e) => {
                self.error = Some(format!("{} · {e}", name(path)));
                return;
            }
        };
        let mut rows = Vec::new();
        for entry in entries.flatten() {
            let label = entry.file_name();
            if !hidden && label.as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let path = entry.path();
            let folder = entry
                .file_type()
                .is_ok_and(|t| t.is_dir() || (t.is_symlink() && path.is_dir()));
            let mut row = Row {
                path: path.clone(),
                folder,
                depth,
                favorite: false,
                kind: kind_label(&path, folder),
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
            rows.push((NSString::from_str(&label.to_string_lossy()), row));
        }
        rows.sort_by(|(a, x), (b, y)| {
            y.folder
                .cmp(&x.folder)
                .then_with(|| a.localizedStandardCompare(b).into())
        });
        for (_, row) in rows {
            let recurse = (row.folder && expanded.contains(&row.path)).then(|| row.path.clone());
            self.rows.push(row);
            if let Some(child) = recurse {
                self.read(&child, depth + 1, expanded, hidden, false)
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
            hidden,
        )
    };
    assert_eq!(load(false, false).rows.len(), 1);
    assert_eq!(load(true, true).rows.len(), 5);
    assert_eq!(
        load(true, false)
            .rows
            .iter()
            .skip(1)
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
    let baseline = Listing::load(vec![dir.clone()], vec![], None, expanded.clone(), false);
    let baseline_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // Expand the 50th folder via full reload (before path).
    expanded.insert(new_folder.clone());
    let t1 = std::time::Instant::now();
    let after_full = Listing::load(vec![dir.clone()], vec![], None, expanded.clone(), false);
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
        false,
        &FsDirSource,
    );
    let t2 = std::time::Instant::now();
    let after_cached = cache.load(
        std::slice::from_ref(&dir),
        &[],
        None,
        &expanded,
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
            false,
            &src,
        );
        assert_eq!(list.rows.len(), 4);
        assert_eq!(calls.lock().unwrap().len(), 2); // root + a

        // Expanding `b` reads ONLY `b` (exact count = 1 new read).
        calls.lock().unwrap().clear();
        expanded.insert(b.clone());
        let list = cache.load(
            std::slice::from_ref(&root),
            &[],
            None,
            &expanded,
            false,
            &src,
        );
        assert_eq!(list.rows.len(), 5);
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
            false,
            &src,
        );
        assert_eq!(list.rows.len(), 4);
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
            false,
            &src,
        );
        assert_eq!(*calls.lock().unwrap(), vec![b.clone()]);
    }
}
