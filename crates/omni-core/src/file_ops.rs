//! Moving, copying and trashing files without ever replacing one, where the
//! system has no single call for it. The Explorer runs on these off macOS.

use std::fs::{self, Metadata};
use std::io::{self, Error, ErrorKind};
use std::path::Path;

/// What tells a file from one that took its place.
pub fn identity(meta: &Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        (meta.dev(), meta.ino())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        // Kept by a move; a new file gets its own.
        (meta.creation_time(), 0)
    }
}

/// The path with links resolved. Windows answers in its `\\?\` form, which
/// people do not write and shells refuse as a folder, so that is undone.
pub fn canonical(path: &Path) -> io::Result<std::path::PathBuf> {
    let path = fs::canonicalize(path)?;
    if cfg!(windows)
        && let Some(plain) = path.to_str().and_then(without_verbatim)
    {
        return Ok(plain.into());
    }
    Ok(path)
}

/// `\\\\?\\C:\\a` as `C:\\a` and `\\\\?\\UNC\\server\\a` as `\\\\server\\a`. `None` when
/// only the long form names the file.
fn without_verbatim(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let plain = match rest.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => {
            let drive = rest.as_bytes();
            (drive.first()?.is_ascii_alphabetic() && drive.get(1..3)? == br":\")
                .then(|| rest.to_owned())?
        }
    };
    // Longer paths, and names Windows would change, need the prefix.
    let rewritten = plain.split('\\').any(|name| name.ends_with(['.', ' ']));
    (plain.len() < 260 && !rewritten).then_some(plain)
}

/// Rename `from` to the free name `to` in one step. Fails if `to` exists or
/// is on another volume.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let a = std::ffi::CString::new(from.as_os_str().as_bytes())?;
        let b = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: both paths are NUL-terminated and outlive the call.
        #[cfg(target_os = "macos")]
        let status = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) };
        // SAFETY: as above.
        #[cfg(target_os = "linux")]
        let status = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                a.as_ptr(),
                libc::AT_FDCWD,
                b.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if status != 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        let wide = |path: &Path| -> io::Result<Vec<u16>> {
            let path = std::path::absolute(path)?;
            Ok(path.as_os_str().encode_wide().chain(Some(0)).collect())
        };
        let (a, b) = (wide(from)?, wide(to)?);
        // SAFETY: NUL-terminated paths that outlive the call. No flags: it
        // neither replaces a file nor copies across volumes.
        let moved = unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(a.as_ptr(), b.as_ptr(), 0)
        };
        if moved == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}

/// Copy the file, link or folder `from` to the free name `to`, with
/// permissions, attributes and times. A copy that fails is removed again.
pub fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_dir() {
        fs::create_dir(to)?;
        return copy_folder(from, to, &meta).inspect_err(|_| {
            // Everything in it was made here.
            let _ = fs::remove_dir_all(to);
        });
    }
    if meta.is_symlink() {
        return copy_link(from, to);
    }
    if !meta.is_file() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("{} is not a file or folder", from.display()),
        ));
    }
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)?;
    fs::File::open(from)
        .and_then(|mut source| io::copy(&mut source, &mut target))
        .and_then(|_| finish(from, to, &meta, &target))
        .inspect_err(|_| {
            let _ = fs::remove_file(to);
        })
}

fn finish(from: &Path, to: &Path, meta: &Metadata, target: &fs::File) -> io::Result<()> {
    // Not every volume takes attributes, and the contents matter more.
    let _ = crate::store::copy_extended_attributes(from, to);
    if let Ok(modified) = meta.modified() {
        let _ = target.set_modified(modified);
    }
    fs::set_permissions(to, meta.permissions())
}

fn copy_folder(from: &Path, to: &Path, meta: &Metadata) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copy_new(&entry.path(), &to.join(entry.file_name()))?;
    }
    let _ = crate::store::copy_extended_attributes(from, to);
    fs::set_permissions(to, meta.permissions())
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}

#[cfg(windows)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    let target = fs::read_link(from)?;
    if fs::metadata(from).is_ok_and(|meta| meta.is_dir()) {
        std::os::windows::fs::symlink_dir(target, to)
    } else {
        std::os::windows::fs::symlink_file(target, to)
    }
}

/// The FreeDesktop.org trash, which Linux file managers share.
#[cfg(target_os = "linux")]
pub mod trash {
    use super::*;
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    use std::path::PathBuf;

    /// Move `path` to the trash of its own volume and return where it is now.
    /// It is only ever renamed: when that is not possible, it stays.
    pub fn put(path: &Path) -> io::Result<PathBuf> {
        let path = in_real_folder(path)?;
        let device = fs::symlink_metadata(&path)?.dev();
        let home = crate::app_paths::data_home().join("Trash");
        put_in(&path, &folder(&path, device, home)?)
    }

    /// The path with its folder's links resolved. Through a link to another
    /// volume, the link would seem to be that volume's top folder. The item
    /// itself may be a link, which is what gets moved.
    fn in_real_folder(path: &Path) -> io::Result<PathBuf> {
        let path = std::path::absolute(path)?;
        match (path.parent(), path.file_name()) {
            (Some(folder), Some(name)) => Ok(fs::canonicalize(folder)?.join(name)),
            _ => Ok(path),
        }
    }

    /// A trash folder and the folder paths in it are relative to.
    struct Trash {
        folder: PathBuf,
        top: Option<PathBuf>,
    }

    fn folder(path: &Path, device: u64, home: PathBuf) -> io::Result<Trash> {
        private(&home)?;
        if fs::metadata(&home)?.dev() == device {
            return Ok(Trash {
                folder: home,
                top: None,
            });
        }
        // Another volume has its own at its top folder.
        let top = path
            .ancestors()
            .skip(1)
            .take_while(|dir| fs::metadata(dir).is_ok_and(|meta| meta.dev() == device))
            .last()
            .ok_or_else(|| Error::other("This volume has no trash"))?;
        // SAFETY: always succeeds.
        let user = unsafe { libc::getuid() };
        let folder = top.join(format!(".Trash-{user}"));
        private(&folder)
            .map_err(|_| Error::other("This volume has no trash, so nothing was deleted"))?;
        Ok(Trash {
            folder,
            top: Some(top.to_owned()),
        })
    }

    /// Make sure the folder exists and is the user's own, not a link.
    fn private(folder: &Path) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let meta = fs::symlink_metadata(folder)?;
        // SAFETY: always succeeds.
        if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } {
            return Err(Error::other("The trash folder belongs to someone else"));
        }
        Ok(())
    }

    fn put_in(path: &Path, trash: &Trash) -> io::Result<PathBuf> {
        if trash.folder.starts_with(path) {
            return Err(Error::other("This folder holds the trash itself"));
        }
        let (files, info) = (trash.folder.join("files"), trash.folder.join("info"));
        private(&files)?;
        private(&info)?;
        let name = path
            .file_name()
            .ok_or_else(|| Error::other("This folder cannot be moved to the trash"))?;
        let original = match &trash.top {
            Some(top) => path.strip_prefix(top).map_err(Error::other)?,
            None => path,
        };
        let record = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            encoded(original),
            local_time()
        );
        for n in 1..10_000 {
            let mut taken = name.to_owned();
            if n > 1 {
                taken.push(format!(".{n}"));
            }
            let mut entry = taken.clone();
            entry.push(".trashinfo");
            let entry = info.join(entry);
            // Creating the record claims the name.
            let mut file = match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&entry)
            {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                file => file?,
            };
            let target = files.join(&taken);
            let moved = file
                .write_all(record.as_bytes())
                .and_then(|()| rename_new(path, &target));
            match moved {
                Ok(()) => return Ok(target),
                Err(error) => {
                    let _ = fs::remove_file(&entry);
                    if error.kind() != ErrorKind::AlreadyExists {
                        return Err(error);
                    }
                }
            }
        }
        Err(Error::other("The trash is full of items with this name"))
    }

    /// Forget the record of an item that was moved back out of the trash.
    pub fn forget(trashed: &Path) {
        let (Some(files), Some(name)) = (trashed.parent(), trashed.file_name()) else {
            return;
        };
        if files.file_name().is_none_or(|folder| folder != "files") || trashed.exists() {
            return;
        }
        let mut entry = name.to_owned();
        entry.push(".trashinfo");
        let _ = fs::remove_file(files.with_file_name("info").join(entry));
    }

    /// Percent-encoded as in a URL, keeping the separators.
    fn encoded(path: &Path) -> String {
        use std::fmt::Write as _;
        use std::os::unix::ffi::OsStrExt as _;
        let mut out = String::new();
        for byte in path.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-_.~".contains(byte) {
                out.push(char::from(*byte));
            } else {
                let _ = write!(out, "%{byte:02X}");
            }
        }
        out
    }

    fn local_time() -> String {
        // SAFETY: `time` accepts null, and `localtime_r` fills `parts`, which
        // zeroes initialize validly.
        let parts = unsafe {
            let now = libc::time(std::ptr::null_mut());
            let mut parts: libc::tm = std::mem::zeroed();
            libc::localtime_r(&now, &mut parts);
            parts
        };
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            parts.tm_year + 1900,
            parts.tm_mon + 1,
            parts.tm_mday,
            parts.tm_hour,
            parts.tm_min,
            parts.tm_sec
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn an_item_moves_with_a_record_and_comes_back_without_one() {
            let dir = tempfile::tempdir().unwrap();
            let trash = Trash {
                folder: dir.path().join("Trash"),
                top: None,
            };
            private(&trash.folder).unwrap();
            assert!(put_in(dir.path(), &trash).is_err(), "it holds the trash");
            let item = dir.path().join("a b.txt");
            let mut held = Vec::new();
            for text in ["one", "two"] {
                fs::write(&item, text).unwrap();
                let target = put_in(&item, &trash).unwrap();
                assert!(!item.exists());
                assert_eq!(fs::read_to_string(&target).unwrap(), text);
                held.push(target);
            }
            let record = trash.folder.join("info/a b.txt.trashinfo");
            let text = fs::read_to_string(&record).unwrap();
            assert!(text.starts_with("[Trash Info]\nPath=/"), "{text}");
            assert!(text.contains("a%20b.txt\nDeletionDate=2"), "{text}");
            rename_new(&held[0], &item).unwrap();
            forget(&held[0]);
            assert!(!record.exists());
            assert!(trash.folder.join("info/a b.txt.2.trashinfo").exists());
        }

        #[test]
        fn only_the_folder_of_an_item_is_resolved() {
            let dir = tempfile::tempdir().unwrap();
            let real = fs::canonicalize(dir.path()).unwrap().join("real");
            fs::create_dir(&real).unwrap();
            std::os::unix::fs::symlink("target", real.join("item")).unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(
                in_real_folder(&link.join("item")).unwrap(),
                real.join("item")
            );
            assert_eq!(in_real_folder(&link).unwrap(), real.with_file_name("link"));
        }

        #[test]
        fn a_link_in_place_of_the_trash_is_refused() {
            let dir = tempfile::tempdir().unwrap();
            let link = dir.path().join("Trash");
            std::os::unix::fs::symlink(dir.path(), &link).unwrap();
            assert!(private(&link).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_long_windows_form_is_undone_where_it_can_be() {
        for (long, plain) in [
            (r"\\?\C:\Users\a", Some(r"C:\Users\a")),
            (r"\\?\UNC\server\share", Some(r"\\server\share")),
            (r"C:\Users", None),
            (r"\\?\Volume{0}\a", None),
            (r"\\?\C:\a.", None),
        ] {
            assert_eq!(without_verbatim(long).as_deref(), plain, "{long}");
        }
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        assert_eq!(without_verbatim(&long), None);
    }

    #[test]
    fn neither_a_rename_nor_a_copy_replaces_anything() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        assert!(rename_new(&a, &b).is_err());
        assert!(copy_new(&a, &b).is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        let free = dir.path().join("free");
        rename_new(&a, &free).unwrap();
        assert_eq!(fs::read_to_string(&free).unwrap(), "a");
        assert!(!a.exists());
    }

    #[test]
    fn a_folder_is_copied_whole() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        fs::create_dir_all(from.join("deep")).unwrap();
        fs::write(from.join("deep/file"), "text").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("deep/file", from.join("link")).unwrap();
        let to = dir.path().join("to");
        copy_new(&from, &to).unwrap();
        assert_eq!(fs::read_to_string(to.join("deep/file")).unwrap(), "text");
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(to.join("link")).unwrap(),
            Path::new("deep/file")
        );
    }
}
