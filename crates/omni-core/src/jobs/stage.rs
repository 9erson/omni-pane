//! Private staging and no-clobber publication.
//!
//! Work is written into a [`JobStage`] and only a finished file ever reaches
//! its final name, through [`publish_no_clobber`].

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::{fs, io};

/// Longest staged file name, in bytes. Leaves room for a numeric suffix.
const MAX_NAME_BYTES: usize = 200;
/// How many numbered names are tried before giving up.
const MAX_NUMBERED: u32 = 10_000;

/// A private (`0700`) staging directory, removed with everything in it on
/// drop: success, error, cancellation and unwinding alike.
pub struct JobStage {
    dir: tempfile::TempDir,
    taken: Mutex<HashSet<String>>,
}

impl JobStage {
    /// Stage inside `parent`. Use the destination folder so publication is an
    /// atomic link on the same volume.
    pub fn new_in(parent: &Path) -> io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(".omni-job-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        Ok(Self {
            dir: builder.tempdir_in(parent)?,
            taken: Mutex::default(),
        })
    }

    /// Stage in the folder that will receive `destination`.
    pub fn beside(destination: &Path) -> io::Result<Self> {
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Self::new_in(parent)
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Reserve a path no other call on this stage returns. The name is
    /// sanitized to one plain component, so it can never leave the stage;
    /// the file itself is not created.
    pub fn file(&self, name: &str) -> PathBuf {
        let name = sanitize_name(name);
        let mut taken = self.taken.lock().unwrap_or_else(|e| e.into_inner());
        let mut candidate = name.clone();
        let mut serial = 1;
        // Case-folded because the default macOS volume is case-insensitive.
        while !taken.insert(candidate.to_lowercase()) {
            candidate = numbered(Path::new(&name), serial)
                .to_string_lossy()
                .into_owned();
            serial += 1;
        }
        self.path().join(candidate)
    }
}

/// Reduce `name` to one safe file name: no separators, control characters,
/// leading dots or dashes, and no `%`, which FFmpeg and Ghostscript expand in
/// output names.
pub fn sanitize_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '%' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let clean = clean.trim().trim_start_matches(['.', '-']);
    if clean.is_empty() {
        return "file".into();
    }
    if clean.len() <= MAX_NAME_BYTES {
        return clean.into();
    }
    let extension = Path::new(clean)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| ext.len() <= 16)
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    let mut end = MAX_NAME_BYTES - extension.len();
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{extension}", &clean[..end])
}

/// What to do when the requested name is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Collision {
    /// Fail. For a destination the user picked by name.
    Refuse,
    /// Try `name-N.ext`, counting up from this number.
    NumberFrom(u32),
}

/// Give the finished file `staged` its final name, without ever replacing
/// anything: an existing file, a dangling symlink, a differently cased twin
/// or a concurrent writer all count as taken. Returns the name it got.
///
/// The name appears atomically through a hard link. On volumes without hard
/// links it falls back to an exclusive create and copy, removed on failure.
pub fn publish_no_clobber(
    staged: &Path,
    requested: &Path,
    collision: Collision,
) -> io::Result<PathBuf> {
    if !fs::symlink_metadata(staged)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The staged output is not a regular file",
        ));
    }
    fs::File::open(staged)?.sync_all()?;
    let numbers = match collision {
        Collision::Refuse => 0..0,
        Collision::NumberFrom(first) => first..first.saturating_add(MAX_NUMBERED),
    };
    let names = std::iter::once(requested.to_path_buf())
        .chain(numbers.map(|n| requested.with_file_name(numbered(requested, n))));
    for destination in names {
        match place(staged, &destination) {
            Ok(()) => return Ok(destination),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{} already exists", requested.display()),
    ))
}

fn numbered(path: &Path, n: u32) -> OsString {
    let mut stem = path.file_stem().unwrap_or_default();
    let mut extension = path.extension().map(OsStr::to_os_string);
    // `.tar.gz` and friends stay whole: `name-1.tar.gz`.
    if let Some(inner) = extension.as_ref()
        && Path::new(stem)
            .extension()
            .is_some_and(|tar| tar.eq_ignore_ascii_case("tar"))
    {
        let mut compound = OsString::from("tar.");
        compound.push(inner);
        extension = Some(compound);
        stem = Path::new(stem).file_stem().unwrap_or_default();
    }
    let mut name = stem.to_os_string();
    name.push(format!("-{n}"));
    if let Some(extension) = extension {
        name.push(".");
        name.push(extension);
    }
    name
}

fn place(staged: &Path, destination: &Path) -> io::Result<()> {
    match fs::hard_link(staged, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(error),
        // Volumes without links report this in several ways; a folder that is
        // truly unwritable fails the copy with its own error.
        Err(_) => copy_exclusive(staged, destination),
    }
}

fn copy_exclusive(staged: &Path, destination: &Path) -> io::Result<()> {
    let mut source = fs::File::open(staged)?;
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let copied = io::copy(&mut source, &mut target).and_then(|_| target.sync_all());
    if copied.is_err() {
        let _ = fs::remove_file(destination);
    }
    copied
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn stage_is_private_and_removed_on_drop_and_on_unwind() {
        let root = tempfile::tempdir().unwrap();
        let stage = JobStage::beside(&root.path().join("out.png")).unwrap();
        fs::write(stage.file("a.png"), b"x").unwrap();
        fs::create_dir(stage.file("nested")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(stage.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        drop(stage);
        assert!(entries(root.path()).is_empty());

        let parent = root.path().to_path_buf();
        let unwound = std::panic::catch_unwind(move || {
            let stage = JobStage::new_in(&parent).unwrap();
            fs::write(stage.file("a"), b"x").unwrap();
            panic!("worker bug");
        });
        assert!(unwound.is_err());
        assert!(entries(root.path()).is_empty());
    }

    #[test]
    fn staged_names_stay_inside_and_never_repeat() {
        let root = tempfile::tempdir().unwrap();
        let stage = JobStage::new_in(root.path()).unwrap();
        for hostile in ["../../etc/passwd", "/etc/passwd", "..", "", "-rf", "a\0b"] {
            let path = stage.file(hostile);
            assert_eq!(path.parent(), Some(stage.path()), "{hostile:?}");
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(!name.starts_with(['.', '-']), "{name}");
        }
        assert_eq!(stage.file("Photo.png"), stage.path().join("Photo.png"));
        assert_eq!(stage.file("photo.png"), stage.path().join("photo-1.png"));
        assert_eq!(sanitize_name("page-%d.png"), "page-_d.png");
        let long = sanitize_name(&format!("{}.jpeg", "é".repeat(300)));
        assert!(long.len() <= MAX_NAME_BYTES && long.ends_with(".jpeg"));
    }

    #[test]
    fn publishing_numbers_past_files_and_dangling_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let stage = JobStage::new_in(dir).unwrap();
        let staged = stage.file("out.png");
        fs::write(&staged, b"new").unwrap();
        let wanted = dir.join("photo.png");
        fs::write(&wanted, b"mine").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("nowhere"), dir.join("photo-1.png")).unwrap();

        let published = publish_no_clobber(&staged, &wanted, Collision::NumberFrom(1)).unwrap();
        assert_eq!(published, dir.join("photo-2.png"));
        assert_eq!(fs::read(&published).unwrap(), b"new");
        assert_eq!(fs::read(&wanted).unwrap(), b"mine");

        let error = publish_no_clobber(&staged, &wanted, Collision::Refuse).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        drop(stage);
        assert_eq!(fs::read(&published).unwrap(), b"new");
    }

    #[test]
    fn racing_publishers_each_get_their_own_name() {
        let root = tempfile::tempdir().unwrap();
        let wanted = root.path().join("clip.mp4");
        let mut published: Vec<PathBuf> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8u8)
                .map(|n| {
                    let wanted = &wanted;
                    scope.spawn(move || {
                        let stage = JobStage::beside(wanted).unwrap();
                        let staged = stage.file("clip.mp4");
                        fs::write(&staged, [n]).unwrap();
                        let path =
                            publish_no_clobber(&staged, wanted, Collision::NumberFrom(1)).unwrap();
                        assert_eq!(fs::read(&path).unwrap(), [n]);
                        path
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        published.sort();
        published.dedup();
        assert_eq!(published.len(), 8);
        assert_eq!(entries(root.path()).len(), 8);
    }

    #[test]
    fn the_copy_fallback_is_exclusive_too() {
        let root = tempfile::tempdir().unwrap();
        let staged = root.path().join("staged");
        fs::write(&staged, b"new").unwrap();
        let taken = root.path().join("taken");
        fs::write(&taken, b"mine").unwrap();
        let error = copy_exclusive(&staged, &taken).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&taken).unwrap(), b"mine");
        copy_exclusive(&staged, &root.path().join("free")).unwrap();
        assert_eq!(fs::read(root.path().join("free")).unwrap(), b"new");
    }

    #[test]
    fn a_staged_symlink_or_folder_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let stage = JobStage::new_in(root.path()).unwrap();
        let folder = stage.file("folder");
        fs::create_dir(&folder).unwrap();
        assert!(publish_no_clobber(&folder, &root.path().join("out"), Collision::Refuse).is_err());
        #[cfg(unix)]
        {
            let link = stage.file("link");
            std::os::unix::fs::symlink("/etc/hosts", &link).unwrap();
            assert!(
                publish_no_clobber(&link, &root.path().join("out"), Collision::Refuse).is_err()
            );
        }
        assert!(!root.path().join("out").exists());
    }
}
