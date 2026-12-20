use super::{HashSet, Path, PathBuf, name};
use objc2_foundation::NSString;
use std::os::unix::fs::MetadataExt;

#[derive(Clone)]
pub(super) struct Row {
    pub path: PathBuf,
    pub depth: usize,
    pub folder: bool,
    pub favorite: bool,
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
                path,
                folder,
                depth,
                favorite: false,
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

    eprintln!(
        "PROFILE 10k tree: initial_rows={} ({baseline_ms:.2} ms), full_expand_rows={} ({full_expand_ms:.2} ms)",
        baseline.rows.len(),
        after_full.rows.len(),
    );

    let _ = std::fs::remove_dir_all(&dir);
}
