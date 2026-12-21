use anyhow::{Context, Result, ensure};
use objc2_foundation::{NSFileManager, NSURL};
use std::{
    ffi::CString,
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

/// Outcome of validating a file drag-and-drop before touching the filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DropDecision {
    Reject(&'static str),
    Move,
    Copy,
    /// Favorite-to-favorite: reorder pins only, never touch the filesystem.
    Reorder,
}

/// Pure drop-validation seam (#295). Blocks destructive moves before any
/// filesystem work happens: `$HOME`, any registered Explorer root, or a
/// folder dropped into itself or one of its descendants.
pub(super) fn validate_drop(
    source: &Path,
    target: &Path,
    roots: &[PathBuf],
    source_is_favorite: bool,
    target_is_favorite: bool,
    alt: bool,
) -> DropDecision {
    if source_is_favorite && target_is_favorite {
        return DropDecision::Reorder;
    }
    if source == home_dir() {
        return DropDecision::Reject("Can't move the home folder");
    }
    if roots.iter().any(|r| r == source) {
        return DropDecision::Reject("Can't move a registered root folder");
    }
    if target.starts_with(source) {
        return DropDecision::Reject("Can't move a folder into itself");
    }
    if alt {
        DropDecision::Copy
    } else {
        DropDecision::Move
    }
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/"))
}

#[derive(Clone, Debug)]
pub(super) enum Operation {
    Create(PathBuf, bool),
    Copy(PathBuf, PathBuf),
    Move(PathBuf, PathBuf),
    Trash(PathBuf),
}

pub(super) fn resolve_trash(selected: Option<&Path>) -> Option<Operation> {
    selected.map(|path| Operation::Trash(path.to_owned()))
}

pub(super) fn child(dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty() && name != "." && name != ".." && !name.contains('/'),
        "Enter one file or folder name"
    );
    Ok(dir.join(name))
}

/// Pure copy-name numbering (#294): the first copy appends ` copy`, later
/// ones count up (`name copy 2.ext`). GPUI- and filesystem-free so the
/// scheme is testable in isolation.
pub(super) fn copy_name(
    stem: &std::ffi::OsStr,
    ext: Option<&std::ffi::OsStr>,
    i: usize,
) -> std::ffi::OsString {
    let mut name = stem.to_owned();
    if i == 1 {
        name.push(" copy");
    } else {
        name.push(format!(" copy {i}").as_str());
    }
    if let Some(ext) = ext {
        name.push(".");
        name.push(ext);
    }
    name
}

pub(super) fn duplicate(path: &Path) -> Result<PathBuf> {
    let stem = path.file_stem().context("No file name")?;
    let ext = path.extension();
    for i in 1..10000 {
        let candidate = path.with_file_name(copy_name(stem, ext, i));
        if !candidate.try_exists()? && !candidate.is_symlink() {
            return Ok(candidate);
        }
    }
    anyhow::bail!("No available copy name")
}

pub(super) struct Undo(Operation, u64, u64);

impl Undo {
    pub fn checked(&self) -> Result<Operation> {
        let m = self.0.source().symlink_metadata()?;
        ensure!(
            (m.dev(), m.ino()) == (self.1, self.2),
            "Item replaced since last operation"
        );
        Ok(self.0.clone())
    }
}

impl Operation {
    pub fn source(&self) -> &Path {
        match self {
            Self::Create(p, _) | Self::Copy(p, _) | Self::Move(p, _) | Self::Trash(p) => p,
        }
    }
    pub fn run(&self) -> Result<Option<Undo>> {
        use Operation::*;
        let url = |p: &Path| NSURL::from_file_path(p).context("Invalid file URL");
        let manager = NSFileManager::defaultManager();
        let inverse = match self {
            Create(p, folder) => {
                if *folder {
                    fs::create_dir(p)?
                } else {
                    fs::File::create_new(p)?;
                }
                Trash(p.clone())
            }
            Copy(from, to) => {
                if !from.is_symlink() && from.is_dir() {
                    let parent = to.parent().context("Missing destination")?.canonicalize()?;
                    ensure!(
                        !parent.starts_with(from.canonicalize()?),
                        "Cannot copy a folder inside itself"
                    );
                }
                ensure!(
                    !to.try_exists()? && !to.is_symlink(),
                    "Destination already exists"
                );
                manager
                    .copyItemAtURL_toURL_error(&*url(from)?, &*url(to)?)
                    .map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))?;
                Trash(to.clone())
            }
            Move(from, to) => {
                let a = CString::new(from.as_os_str().as_bytes())?;
                let b = CString::new(to.as_os_str().as_bytes())?;
                // Both paths remain NUL-terminated for the call. Never replace an existing item.
                if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) } != 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                Move(to.clone(), from.clone())
            }
            Trash(p) => {
                let mut target = None;
                manager
                    .trashItemAtURL_resultingItemURL_error(&*url(p)?, Some(&mut target))
                    .map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))?;
                let Some(target) = target.and_then(|t| t.to_file_path()) else {
                    return Ok(None);
                };
                Move(target, p.clone())
            }
        };
        Ok(inverse
            .source()
            .symlink_metadata()
            .ok()
            .map(|m| Undo(inverse, m.dev(), m.ino())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copy_name_numbering_is_pure_and_copy_style() {
        use std::ffi::OsStr;
        let name = |p: &str, i: usize| {
            let path = Path::new(p);
            copy_name(path.file_stem().unwrap(), path.extension(), i)
        };
        // First copy appends " copy" before the extension.
        assert_eq!(name("report.txt", 1), OsStr::new("report copy.txt"));
        // Subsequent copies count up.
        assert_eq!(name("report.txt", 2), OsStr::new("report copy 2.txt"));
        assert_eq!(name("report.txt", 10), OsStr::new("report copy 10.txt"));
        // Extensionless files number without a dot.
        assert_eq!(name("Makefile", 1), OsStr::new("Makefile copy"));
        assert_eq!(name("Makefile", 3), OsStr::new("Makefile copy 3"));
        // Multi-dot names treat the last suffix as the extension.
        assert_eq!(name("archive.tar.gz", 1), OsStr::new("archive.tar copy.gz"));
        // Numbering always appends to the full stem, so duplicating a copy
        // nests rather than rebasing (shipped scheme).
        assert_eq!(name("a copy", 2), OsStr::new("a copy copy 2"));
    }

    #[test]
    fn drop_validation_rules() {
        let home = home_dir();
        let root = Path::new("/Users/tester/Projects");
        let roots = vec![root.to_path_buf(), PathBuf::from("/tmp/notes")];
        let folder = root.join("site");
        let nested = folder.join("assets");
        let file = root.join("site/report.txt");
        let target_is_favorite = |d: DropDecision| d == DropDecision::Reorder;

        // $HOME is never movable.
        assert_eq!(
            validate_drop(&home, root, &roots, false, false, false),
            DropDecision::Reject("Can't move the home folder")
        );
        // Registered roots are never movable, favorite or not.
        assert_eq!(
            validate_drop(root, &nested, &roots, false, false, false),
            DropDecision::Reject("Can't move a registered root folder")
        );
        // A folder into itself or any descendant is rejected.
        assert_eq!(
            validate_drop(&folder, &folder, &roots, false, false, false),
            DropDecision::Reject("Can't move a folder into itself")
        );
        assert_eq!(
            validate_drop(&folder, &nested, &roots, false, false, false),
            DropDecision::Reject("Can't move a folder into itself")
        );
        // Normal files and folders move, and ⌥ copies instead.
        assert_eq!(
            validate_drop(&file, &nested, &roots, false, false, false),
            DropDecision::Move
        );
        assert_eq!(
            validate_drop(&file, &nested, &roots, false, false, true),
            DropDecision::Copy
        );
        assert_eq!(
            validate_drop(&folder, root, &roots, false, false, false),
            DropDecision::Move
        );
        // Favorite-to-favorite is a pure ordering decision.
        assert!(target_is_favorite(validate_drop(
            &home, &nested, &roots, true, true, false
        )));
        // A favorite source moving into a non-favorite folder still gets
        // validated and can move.
        assert_eq!(
            validate_drop(root, &nested, &roots, true, false, false),
            DropDecision::Reject("Can't move a registered root folder")
        );
    }

    #[test]
    fn exclusive_operations() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "omni-ops-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&dir)?;
        for bad in ["", "../escape", "..", ".", "/tmp"] {
            assert!(child(&dir, bad).is_err())
        }
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        fs::write(&a, "source")?;
        fs::write(&b, "existing")?;
        assert!(Operation::Move(a.clone(), b.clone()).run().is_err());
        assert!(Operation::Copy(a.clone(), b.clone()).run().is_err());
        assert!(Operation::Create(b.clone(), false).run().is_err());
        assert!(
            Operation::Copy(dir.clone(), dir.join("nested"))
                .run()
                .is_err()
        );
        assert_eq!(fs::read_to_string(&b)?, "existing");
        let copy = duplicate(&a)?;
        Operation::Copy(a.clone(), copy.clone()).run()?;
        assert_eq!(duplicate(&a)?, dir.join("a copy 2.txt"));
        let undo = Operation::Move(a.clone(), dir.join("moved"))
            .run()?
            .unwrap();
        undo.checked()?.run()?;
        assert_eq!(fs::read_to_string(&a)?, "source");
        assert!(resolve_trash(None).is_none());
        assert!(matches!(
            resolve_trash(Some(&a)),
            Some(Operation::Trash(p)) if p == a
        ));
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
