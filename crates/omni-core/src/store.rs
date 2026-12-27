use crate::{Session, buffers, observability, workflow};
use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Store {
    db: Option<Connection>,
    fallback: Option<PathBuf>,
}

/// Whether any document carries non-empty recovery drafts — unsaved text a
/// failed DB UPDATE would lose. The second tuple element is the saved
/// baseline and never counts as content.
fn has_recovery_content(session: &Session) -> bool {
    session.docs.values().any(|d| {
        d.recovery
            .as_ref()
            .is_some_and(|(text, _)| !text.is_empty())
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let memory = path == Path::new(":memory:");
        let fallback = (!memory).then(|| path.with_extension("recovery"));
        match Self::open_connection(path, memory) {
            Ok(db) => Ok(Self {
                db: Some(db),
                fallback,
            }),
            Err(e) if memory => Err(e),
            Err(first) => {
                // A hard database failure must not silently disable recovery
                // persistence. Quarantine the unreadable file (rename, never
                // delete) and retry once; if the retry also fails, degrade to
                // an in-memory database while keeping the file recovery
                // fallback so unsaved drafts still survive to the next launch.
                Self::quarantine(path);
                match Self::open_connection(path, false) {
                    Ok(db) => Ok(Self {
                        db: Some(db),
                        fallback,
                    }),
                    Err(_) => {
                        observability::warn(
                            "omni_core::store",
                            "db_degraded_recovery_only",
                            format!(
                                "Session database unusable ({first}); sessions continue in memory and recovery drafts persist via {}",
                                fallback
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default()
                            ),
                            None,
                        );
                        let db = Connection::open_in_memory()?;
                        db.execute_batch(
                            "CREATE TABLE IF NOT EXISTS windows(id INTEGER PRIMARY KEY, session TEXT NOT NULL)",
                        )?;
                        Ok(Self {
                            db: Some(db),
                            fallback,
                        })
                    }
                }
            }
        }
    }

    fn open_connection(path: &Path, memory: bool) -> Result<Connection> {
        #[cfg(unix)]
        if !memory {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .mode(0o600)
                .open(path)?;
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
        let db = Connection::open(path)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS windows(id INTEGER PRIMARY KEY, session TEXT NOT NULL)",
        )?;
        Self::reclaim_space(&db);
        Ok(db)
    }

    /// Give back the room large drafts took once they are gone; SQLite never
    /// shrinks its file by itself. A failure only leaves the file large.
    fn reclaim_space(db: &Connection) {
        const WORTHWHILE: i64 = 1024 * 1024;
        let free = db.query_row(
            "SELECT freelist_count * page_size FROM pragma_freelist_count, pragma_page_size",
            [],
            |row| row.get::<_, i64>(0),
        );
        if free.is_ok_and(|bytes| bytes > WORTHWHILE) {
            let _ = db.execute_batch("VACUUM");
        }
    }

    /// Move an unusable database file aside — rename, never delete — so a
    /// fresh one can be created: `session.sqlite3` becomes
    /// `session.sqlite3.corrupt-<unixtime>`. A failed rename is left in
    /// place for the retry to report.
    fn quarantine(path: &Path) {
        if !path.exists() {
            return;
        }
        let unixtime = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let Some(name) = path.file_name() else {
            return;
        };
        let quarantined =
            path.with_file_name(format!("{}.corrupt-{unixtime}", name.to_string_lossy()));
        let _ = fs::rename(path, quarantined);
    }

    fn fallback_path(&self, id: i64) -> Option<PathBuf> {
        self.fallback.as_ref().map(|p| p.join(format!("{id}.json")))
    }

    fn write_fallback(&self, id: i64, session: &Session) -> Result<()> {
        let Some(path) = self.fallback_path(id) else {
            return Ok(());
        };
        if !session.docs.values().any(|d| d.recovery.is_some()) {
            if path.exists() {
                fs::remove_file(path)?;
            }
            return Ok(());
        }
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let tmp = dir.join(format!(
            ".{}-{}.tmp",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| -> Result<()> {
            let mut file = options.open(&tmp)?;
            serde_json::to_writer(&mut file, &(1u32, session))?;
            file.sync_all()?;
            fs::rename(&tmp, &path)?;
            Ok(())
        })();
        let _ = fs::remove_file(tmp);
        result
    }

    pub fn load(&self) -> Result<Vec<(i64, Session)>> {
        let mut result = BTreeMap::new();
        if let Some(db) = &self.db {
            let loaded = (|| -> Result<()> {
                let mut query = db.prepare("SELECT id,session FROM windows ORDER BY id")?;
                let rows =
                    query.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
                for row in rows {
                    let (id, json) = row?;
                    match parse_session_row(&json) {
                        Ok(s) => {
                            result.insert(id, s);
                        }
                        Err(error) => observability::warn(
                            "omni_core::store",
                            "session_row_skipped",
                            format!("Skipping unparsable session row for window {id}"),
                            Some(serde_json::json!({
                                "window_id": id,
                                "error": error,
                            })),
                        ),
                    }
                }
                Ok(())
            })();
            if let Err(e) = loaded {
                observability::error(
                    "omni_core::store",
                    "read_db_error",
                    format!("Cannot read session database: {e}"),
                    None,
                );
            }
        }
        if let Some(dir) = &self.fallback {
            if dir.is_dir() {
                for entry in fs::read_dir(dir)? {
                    let path = entry?.path();
                    let Some(id) = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.parse::<i64>().ok())
                    else {
                        continue;
                    };
                    if path.extension().and_then(|s| s.to_str()) != Some("json") {
                        continue;
                    }
                    match read_recovery_draft(&path) {
                        DraftOutcome::Loaded(fallback) => {
                            // Prefer the fallback record when the DB row carries no
                            // recovery drafts but the fallback does: the fallback was
                            // written just before the DB UPDATE that never landed, so
                            // it is the only copy of that unsaved content. Recovery
                            // records carry no timestamps, so when BOTH sides hold
                            // non-empty drafts their order cannot be determined and
                            // the committed DB row stays authoritative (residual
                            // rule); an empty or unparseable fallback never overwrites
                            // a non-empty DB row either.
                            if result.get(&id).is_some_and(|db| {
                                has_recovery_content(db) || !has_recovery_content(&fallback)
                            }) {
                                continue;
                            }
                            result.insert(id, fallback);
                        }
                        DraftOutcome::Unreadable(error) => {
                            observability::warn(
                                "omni_core::store",
                                "recovery_draft_unreadable",
                                format!(
                                    "Recovery draft could not be read; its unsaved content is not recoverable: {error}"
                                ),
                                Some(serde_json::json!({
                                    "path": path.display().to_string(),
                                    "error": error,
                                })),
                            );
                        }
                        DraftOutcome::Skipped(error) => {
                            observability::warn(
                                "omni_core::store",
                                "session_row_skipped",
                                format!("Skipping invalid recovery draft: {error}"),
                                Some(serde_json::json!({
                                    "window_id": id,
                                    "path": path.display().to_string(),
                                    "error": error,
                                })),
                            );
                        }
                    }
                }
            }
        }
        Ok(result.into_iter().collect())
    }

    pub fn insert(&self, session: &Session) -> Result<i64> {
        session.validate()?;
        let db = self.db.as_ref().context("Session database unavailable")?;
        db.execute(
            "INSERT INTO windows(session) VALUES(?1)",
            [serde_json::to_string(session)?],
        )?;
        let id = db.last_insert_rowid();
        self.write_fallback(id, session)?;
        Ok(id)
    }

    pub fn save(&self, id: i64, session: &Session) -> Result<()> {
        session.validate()?;
        if session.docs.values().any(|d| d.recovery.is_some()) {
            self.write_fallback(id, session)?;
        }
        let db = self.db.as_ref().context("Session database unavailable")?;
        db.execute(
            "UPDATE windows SET session=?2 WHERE id=?1",
            (id, serde_json::to_string(session)?),
        )?;
        if !session.docs.values().any(|d| d.recovery.is_some()) {
            self.write_fallback(id, session)?;
        }
        Ok(())
    }

    pub fn forget(&self, id: i64) -> Result<()> {
        let db = self.db.as_ref().context("Session database unavailable")?;
        db.execute("DELETE FROM windows WHERE id=?1", [id])?;
        if let Some(path) = self.fallback_path(id) {
            if path.exists() {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

/// Parse one session row straight from the database. `Err` names the parse
/// or validation failure for the `session_row_skipped` event.
fn parse_session_row(json: &str) -> std::result::Result<Session, String> {
    let session: Session =
        serde_json::from_str(json).map_err(|e| format!("malformed session JSON: {e}"))?;
    session
        .validate()
        .map(|()| session)
        .map_err(|e| e.to_string())
}

/// The result of reading one recovery-draft file from the fallback store.
enum DraftOutcome {
    Loaded(Session),
    /// The file could not be interpreted as a recovery draft at all
    /// (unreadable, malformed envelope, unknown version): its unsaved
    /// content is unrecoverable.
    Unreadable(String),
    /// The draft parsed but the session inside failed validation.
    Skipped(String),
}

fn read_recovery_draft(path: &Path) -> DraftOutcome {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) => return DraftOutcome::Unreadable(e.to_string()),
    };
    let (version, session) = match serde_json::from_slice::<(u32, Session)>(&data) {
        Ok(parsed) => parsed,
        Err(e) => return DraftOutcome::Unreadable(format!("malformed draft: {e}")),
    };
    if version != 1 {
        return DraftOutcome::Unreadable(format!("unsupported draft version {version}"));
    }
    match session.validate() {
        Ok(()) => DraftOutcome::Loaded(session),
        Err(e) => DraftOutcome::Skipped(e.to_string()),
    }
}

pub fn read_text(path: &Path) -> Result<String> {
    let _t = workflow::span("load_text");
    let metadata = fs::metadata(path)?;
    ensure!(metadata.is_file(), "Not a regular file");
    ensure!(
        metadata.len() <= buffers::MAX_EDITABLE_BYTES as u64,
        "File exceeds the 16 MiB editor limit"
    );
    let text = fs::read_to_string(path).context("Cannot read as UTF-8")?;
    ensure!(!text.contains('\0'), "Binary file");
    Ok(text)
}

/// What a text save may replace.
#[derive(Clone, Copy, Debug)]
pub enum Replace<'a> {
    /// Only a file holding exactly these bytes.
    Version(&'a [u8]),
    /// Whatever is there, because the user already agreed to replace it.
    Anything,
}

/// A save that needs the user's word before it can go ahead. The file on
/// disk is untouched.
#[derive(Debug)]
pub enum SaveRefusal {
    /// The file no longer holds the expected version; these are its bytes.
    Changed(Vec<u8>),
    ReadOnly,
}

impl std::fmt::Display for SaveRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Changed(_) => "File changed on disk",
            Self::ReadOnly => "File is read-only",
        })
    }
}

impl std::error::Error for SaveRefusal {}

/// Write `text` to `path`, publishing only a complete, synced file. A file
/// that is missing is created, and one that appears meanwhile is never
/// replaced. A replaced file keeps its permissions and extended attributes,
/// and a link keeps pointing at the file that is written. Refuses with a
/// [`SaveRefusal`] what needs the user's consent.
pub fn save_text(
    path: &Path,
    replace: Replace<'_>,
    allow_read_only: bool,
    text: &str,
) -> Result<()> {
    let _t = workflow::span("save_text");
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => {
            fs::canonicalize(path).context("The file this link points to is missing")?
        }
        _ => path.to_owned(),
    };
    let current = match fs::metadata(&target) {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(meta) = &current {
        ensure!(meta.is_file(), "Not a regular file");
        if !allow_read_only && is_read_only(&target, meta) {
            return Err(SaveRefusal::ReadOnly.into());
        }
    }
    let temp = target.with_file_name(format!(
        ".omni-pane-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => anyhow::anyhow!("Its folder no longer exists"),
            _ => error.into(),
        })?;
    let result = (|| -> Result<()> {
        if let Some(meta) = &current {
            take_attributes(&target, &temp, meta)?;
        }
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        let exists = match replace {
            Replace::Anything => fs::symlink_metadata(&target).is_ok(),
            Replace::Version(expected) => match fs::read(&target) {
                Ok(disk) if disk == expected => true,
                Ok(disk) => return Err(SaveRefusal::Changed(disk).into()),
                Err(error) if error.kind() == ErrorKind::NotFound => false,
                Err(error) => return Err(error.into()),
            },
        };
        if exists {
            replace_file(&temp, &target)?;
        } else {
            publish_new(&temp, &target)?;
        }
        Ok(())
    })();
    let _ = fs::remove_file(temp);
    result
}

/// Whether `path` is a file the user must agree to overwrite because it is
/// protected against changes.
pub fn asks_before_overwrite(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && is_read_only(path, &meta))
}

/// Whether the user would have to unlock the file to change it.
fn is_read_only(path: &Path, meta: &fs::Metadata) -> bool {
    if meta.permissions().readonly() {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|path| {
            // SAFETY: a valid NUL-terminated path.
            unsafe { libc::access(path.as_ptr(), libc::W_OK) != 0 }
        })
    }
    #[cfg(windows)]
    {
        // Permission is decided by the access list, so ask for it.
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .is_err_and(|error| error.kind() == ErrorKind::PermissionDenied)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        false
    }
}

/// Force a finished file to disk. Windows flushes only through a handle that
/// may write.
pub fn flush(path: &Path) -> std::io::Result<()> {
    fs::OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(path)?
        .sync_all()
}

/// Move the finished file `staged` over `target`. The user has agreed to
/// overwrite a read-only target by now, which Windows would still refuse.
pub fn replace_file(staged: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if let Ok(meta) = fs::metadata(target)
        && meta.permissions().readonly()
    {
        let locked = meta.permissions();
        let mut open = locked.clone();
        #[allow(clippy::permissions_set_readonly_false)]
        open.set_readonly(false);
        fs::set_permissions(target, open)?;
        return fs::rename(staged, target).inspect_err(|_| {
            let _ = fs::set_permissions(target, locked);
        });
    }
    fs::rename(staged, target)
}

/// Make `staged` ready to replace `target`: it takes over the permissions,
/// access list and extended attributes, Finder tags and comments among them.
/// Every in-place save calls this before its rename.
pub fn prepare_replacement(target: &Path, staged: &Path) -> std::io::Result<()> {
    take_attributes(target, staged, &fs::metadata(target)?)
}

fn take_attributes(target: &Path, staged: &Path, meta: &fs::Metadata) -> std::io::Result<()> {
    // Attributes first: a read-only file refuses them.
    if let Err(error) = copy_extended_attributes(target, staged) {
        observability::warn(
            "omni_core::store",
            "save_attributes_lost",
            format!("Saving without the file's extended attributes: {error}"),
            Some(serde_json::json!({ "path": target.display().to_string() })),
        );
    }
    fs::set_permissions(staged, meta.permissions())
}

/// Give `staged` the extended attributes and access list of `source`.
pub fn copy_extended_attributes(source: &Path, staged: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let path = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
        let (from, to) = (path(source)?, path(staged)?);
        // SAFETY: both are valid NUL-terminated paths and no state is passed.
        let status = unsafe {
            libc::copyfile(
                from.as_ptr(),
                to.as_ptr(),
                std::ptr::null_mut(),
                libc::COPYFILE_XATTR | libc::COPYFILE_ACL,
            )
        };
        if status != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    #[cfg(target_os = "linux")]
    linux::copy_attributes(source, staged)?;
    #[cfg(windows)]
    windows::copy_access_list(source, staged)?;
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let _ = (source, staged);
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::{CStr, CString};
    use std::io::{Error, Result};
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    /// The user's own attributes and the POSIX access list. The rest belongs
    /// to the system: a security label follows the folder, and a capability
    /// must not survive a change of content.
    pub(super) fn copy_attributes(source: &Path, staged: &Path) -> Result<()> {
        let from = CString::new(source.as_os_str().as_bytes())?;
        let to = CString::new(staged.as_os_str().as_bytes())?;
        // SAFETY (all three calls): valid NUL-terminated strings, and `filled`
        // passes a null buffer with size 0 or one of the size it states.
        let names = match filled(|buffer, size| unsafe {
            libc::listxattr(from.as_ptr(), buffer.cast(), size)
        }) {
            // A file system without attributes has none to lose.
            Err(error) if error.raw_os_error() == Some(libc::ENOTSUP) => return Ok(()),
            names => names?,
        };
        for name in names.split_inclusive(|byte| *byte == 0) {
            if !name.starts_with(b"user.") && name != b"system.posix_acl_access\0" {
                continue;
            }
            let Ok(name) = CStr::from_bytes_with_nul(name) else {
                continue;
            };
            let value = filled(|buffer, size| unsafe {
                libc::getxattr(from.as_ptr(), name.as_ptr(), buffer.cast(), size)
            })?;
            let set = unsafe {
                libc::setxattr(
                    to.as_ptr(),
                    name.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                )
            };
            if set != 0 {
                return Err(Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Ask for the size, then for that many bytes.
    fn filled(call: impl Fn(*mut u8, usize) -> isize) -> Result<Vec<u8>> {
        let size = call(std::ptr::null_mut(), 0);
        let mut bytes = vec![0; usize::try_from(size).map_err(|_| Error::last_os_error())?];
        if !bytes.is_empty() {
            let read = call(bytes.as_mut_ptr(), bytes.len());
            bytes.truncate(usize::try_from(read).map_err(|_| Error::last_os_error())?);
        }
        Ok(bytes)
    }
}

#[cfg(windows)]
mod windows {
    use std::io::{Error, Result};
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl,
        PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };

    /// The access list, including whether it ignores the folder's.
    pub(super) fn copy_access_list(source: &Path, staged: &Path) -> Result<()> {
        let wide =
            |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() };
        let (from, to) = (wide(source), wide(staged));
        let check = |code: u32| match code {
            ERROR_SUCCESS => Ok(()),
            code => Err(Error::from_raw_os_error(code as i32)),
        };
        let mut list = std::ptr::null_mut();
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: NUL-terminated paths and out-pointers to live locals.
        check(unsafe {
            GetNamedSecurityInfoW(
                from.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut list,
                std::ptr::null_mut(),
                &mut descriptor,
            )
        })?;
        let (mut control, mut revision) = (0, 0);
        // SAFETY: `descriptor` came from the call above, `list` points into
        // it, and it is freed only after both uses.
        let copied = unsafe {
            GetSecurityDescriptorControl(descriptor, &mut control, &mut revision);
            let inheritance = if control & SE_DACL_PROTECTED != 0 {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
            let code = SetNamedSecurityInfoW(
                to.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | inheritance,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                list,
                std::ptr::null(),
            );
            LocalFree(descriptor);
            code
        };
        check(copied)
    }
}

const PATH_TAKEN: &str = "Another file just appeared at this path";

/// Move a finished file to a path that must still be free.
fn publish_new(temp: &Path, target: &Path) -> Result<()> {
    match fs::hard_link(temp, target) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(error).context(PATH_TAKEN),
        // exFAT and many network volumes have no hard links.
        Err(_) => publish_new_without_links(temp, target),
        Ok(()) => Ok(()),
    }
}

/// Claim the name with an empty file, then rename over the claim.
fn publish_new_without_links(temp: &Path, target: &Path) -> Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .context(PATH_TAKEN)?;
    fs::rename(temp, target).inspect_err(|_| {
        let _ = fs::remove_file(target);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draft_file(tag: &str, contents: &[u8]) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("omni-store-draft-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create draft dir");
        let path = dir.join("draft.json");
        fs::write(&path, contents).expect("write draft fixture");
        (dir, path)
    }

    fn valid_draft_bytes() -> Vec<u8> {
        serde_json::to_vec(&(1u32, Session::default())).expect("serialize session draft")
    }

    #[test]
    fn corrupt_recovery_draft_is_reported_unreadable() {
        let (dir, path) = draft_file("corrupt", b"{\"truncated\": ");
        assert!(matches!(
            read_recovery_draft(&path),
            DraftOutcome::Unreadable(_)
        ));

        fs::write(&path, b"").expect("rewrite empty draft");
        assert!(matches!(
            read_recovery_draft(&path),
            DraftOutcome::Unreadable(_)
        ));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_session_in_draft_is_reported_skipped() {
        // An envelope pointing at a missing active pane parses but fails
        // validation, which is a skip, not an unreadable draft.
        let mut value = json!([1, Session::default()]);
        value[1]["active"] = json!(99_999);
        let (dir, path) = draft_file("invalid-session", value.to_string().as_bytes());
        assert!(matches!(
            read_recovery_draft(&path),
            DraftOutcome::Skipped(_)
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn valid_recovery_draft_loads() {
        let (dir, path) = draft_file("valid", &valid_draft_bytes());
        assert!(matches!(
            read_recovery_draft(&path),
            DraftOutcome::Loaded(_)
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_session_row_is_reported_skipped() {
        assert!(parse_session_row("not json").is_err());
        let mut value = json!(Session::default());
        value["active"] = json!(99_999);
        assert!(parse_session_row(&value.to_string()).is_err());
        assert!(parse_session_row(&serde_json::to_string(&Session::default()).unwrap()).is_ok());
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            // The counter keeps parallel tests off each other's directories
            // even when the clock's nanoseconds coincide.
            static DIRS: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "omni-store-test-{}-{}-{}",
                std::process::id(),
                DIRS.fetch_add(1, Ordering::Relaxed),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> PathBuf {
            self.0.clone()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The default session with one non-empty unsaved draft on its scratch
    /// document (doc 3 in the default layout).
    fn drafted(text: &str) -> Session {
        let mut session = Session::default();
        session.set_doc_recovery(3, Some((text.to_string(), String::new())));
        session
    }

    /// The draft text of the first recovered document, if any.
    fn draft_of(session: &Session) -> Option<&str> {
        session
            .docs
            .values()
            .find_map(|d| d.recovery.as_ref().map(|(text, _)| text.as_str()))
    }

    #[test]
    fn save_load_roundtrip_keeps_recovery_drafts() {
        let tmp = TempDir::new();
        let store = Store::open(&tmp.path().join("session.sqlite3")).unwrap();
        let mut session = drafted("unsaved draft");
        let id = store.insert(&session).unwrap();
        session.set_doc_recovery(3, Some(("edited draft".into(), String::new())));
        store.save(id, &session).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0, id);
        assert_eq!(draft_of(&loaded[0].1), Some("edited draft"));
    }

    #[test]
    fn fallback_wins_when_db_row_lacks_recovery_drafts() {
        let tmp = TempDir::new();
        let db_path = tmp.path().join("session.sqlite3");
        let store = Store::open(&db_path).unwrap();
        let id = store.insert(&Session::default()).unwrap();
        // Saving the drafts writes the fallback file and then updates the DB
        // row; a failure or crash between the two leaves the committed row
        // draft-less while the newer fallback file holds the drafts.
        store.save(id, &drafted("newest draft")).unwrap();
        // Rewind the committed row to that draft-less state by hand, keeping
        // the newer fallback file in place.
        let raw = Connection::open(&db_path).unwrap();
        raw.execute(
            "UPDATE windows SET session=?2 WHERE id=?1",
            (id, serde_json::to_string(&Session::default()).unwrap()),
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(draft_of(&loaded[0].1), Some("newest draft"));
    }

    #[test]
    fn db_row_wins_when_both_records_hold_drafts() {
        let tmp = TempDir::new();
        let db_path = tmp.path().join("session.sqlite3");
        let store = Store::open(&db_path).unwrap();
        let id = store.insert(&Session::default()).unwrap();
        store.save(id, &drafted("older draft")).unwrap();
        store.save(id, &drafted("newer draft")).unwrap();
        // Rewind the committed row to the previous drafts, as a failed later
        // UPDATE would leave it. Without timestamps the order of two
        // draft-bearing records is unknowable, so the committed DB row stays
        // authoritative.
        let raw = Connection::open(&db_path).unwrap();
        raw.execute(
            "UPDATE windows SET session=?2 WHERE id=?1",
            (id, serde_json::to_string(&drafted("older draft")).unwrap()),
        )
        .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(draft_of(&loaded[0].1), Some("older draft"));
    }

    #[test]
    fn corrupt_db_row_skipped_without_dropping_other_rows() {
        let tmp = TempDir::new();
        let db_path = tmp.path().join("session.sqlite3");
        let store = Store::open(&db_path).unwrap();
        let first = store.insert(&Session::default()).unwrap();
        let second = store.insert(&drafted("second window")).unwrap();
        let raw = Connection::open(&db_path).unwrap();
        raw.execute("UPDATE windows SET session='not json' WHERE id=?1", [first])
            .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0, second);
        assert_eq!(draft_of(&loaded[0].1), Some("second window"));
    }

    #[test]
    fn corrupt_fallback_file_ignored_when_db_row_is_good() {
        let tmp = TempDir::new();
        let store = Store::open(&tmp.path().join("session.sqlite3")).unwrap();
        let id = store.insert(&Session::default()).unwrap();
        store.save(id, &drafted("from the db")).unwrap();
        let fallback = tmp
            .path()
            .join("session.recovery")
            .join(format!("{id}.json"));
        fs::write(&fallback, b"not a recovery record").unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(draft_of(&loaded[0].1), Some("from the db"));
    }

    #[test]
    fn corrupt_fallback_file_ignored_when_it_is_the_only_record() {
        let tmp = TempDir::new();
        let store = Store::open(&tmp.path().join("session.sqlite3")).unwrap();
        let dir = tmp.path().join("session.recovery");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("7.json"), b"not a recovery record").unwrap();
        assert!(store.load().unwrap().is_empty());
    }

    #[test]
    fn corrupt_db_file_is_quarantined_and_store_recovers() {
        let tmp = TempDir::new();
        let db_path = tmp.path().join("session.sqlite3");
        fs::write(&db_path, b"definitely not a sqlite database").unwrap();
        // Opening must quarantine the unreadable file and succeed with a
        // fresh database, never fail hard or delete data.
        let store = Store::open(&db_path).unwrap();
        let quarantined = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with("session.sqlite3.corrupt-")
                })
            })
            .expect("quarantined copy of the corrupt database");
        assert_eq!(
            fs::read(&quarantined).unwrap(),
            b"definitely not a sqlite database"
        );
        // The fresh store works and the recovery fallback still writes.
        let session = drafted("kept draft");
        let id = store.insert(&session).unwrap();
        store.save(id, &session).unwrap();
        assert!(
            tmp.path()
                .join("session.recovery")
                .join(format!("{id}.json"))
                .exists()
        );
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(draft_of(&loaded[0].1), Some("kept draft"));
    }

    #[test]
    fn open_degrades_to_in_memory_db_with_recovery_fallback_when_path_is_unusable() {
        let tmp = TempDir::new();
        // A regular file where the database's parent directory should be:
        // both open attempts fail, and opening the store must still succeed
        // with sessions continuing in memory.
        let blocker = tmp.path().join("blocker");
        fs::write(&blocker, b"x").unwrap();
        let db_path = blocker.join("nested").join("session.sqlite3");
        let store = Store::open(&db_path).unwrap();
        let id = store.insert(&Session::default()).unwrap();
        store.save(id, &Session::default()).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0, id);
    }

    #[test]
    fn the_database_gives_back_the_room_of_a_large_draft() {
        let dir = TempDir::new();
        let store = Store::open(&dir.path().join("sessions.db")).unwrap();
        let id = store
            .insert(&drafted(&"x".repeat(4 * 1024 * 1024)))
            .unwrap();
        store.save(id, &Session::default()).unwrap();
        drop(store);
        assert!(fs::metadata(dir.path().join("sessions.db")).unwrap().len() > 4 * 1024 * 1024);

        let store = Store::open(&dir.path().join("sessions.db")).unwrap();
        assert!(fs::metadata(dir.path().join("sessions.db")).unwrap().len() < 1024 * 1024);
        assert_eq!(store.load().unwrap(), vec![(id, Session::default())]);
    }

    fn refusal(result: Result<()>) -> SaveRefusal {
        result.unwrap_err().downcast().expect("a refusal")
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The names in `dir`, to prove no staging file is left behind.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn an_unseen_version_is_refused_until_the_user_accepts_replacing_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "theirs").unwrap();
        let refused = refusal(save_text(&file, Replace::Version(b"base"), false, "mine"));
        let SaveRefusal::Changed(disk) = refused else {
            panic!("expected a conflict, got {refused:?}");
        };
        assert_eq!(read_text(&file).unwrap(), "theirs");

        // Agreeing covers the version that was shown, not a later one.
        fs::write(&file, "theirs again").unwrap();
        assert!(matches!(
            refusal(save_text(&file, Replace::Version(&disk), false, "mine")),
            SaveRefusal::Changed(_)
        ));
        fs::write(&file, "theirs").unwrap();
        save_text(&file, Replace::Version(&disk), false, "mine").unwrap();
        assert_eq!(read_text(&file).unwrap(), "mine");
        assert_eq!(names(dir.path()), ["a.txt"]);
    }

    #[test]
    fn save_as_replaces_an_existing_file_and_creates_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old.txt"), dir.path().join("new.txt"));
        fs::write(&old, "before").unwrap();
        for file in [&old, &new] {
            save_text(file, Replace::Anything, false, "after").unwrap();
            assert_eq!(read_text(file).unwrap(), "after");
        }
        assert_eq!(names(dir.path()), ["new.txt", "old.txt"]);
    }

    #[test]
    fn a_deleted_file_is_written_back_to_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gone.txt");
        save_text(&file, Replace::Version(b"base"), false, "kept").unwrap();
        assert_eq!(read_text(&file).unwrap(), "kept");

        let orphan = dir.path().join("no-folder/gone.txt");
        let error = save_text(&orphan, Replace::Version(b"base"), false, "kept").unwrap_err();
        assert_eq!(error.to_string(), "Its folder no longer exists");
    }

    #[test]
    fn publishing_without_hard_links_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let (temp, target) = (dir.path().join("temp"), dir.path().join("target"));
        fs::write(&temp, "whole").unwrap();
        publish_new_without_links(&temp, &target).unwrap();
        assert_eq!(read_text(&target).unwrap(), "whole");

        fs::write(&temp, "other").unwrap();
        assert!(publish_new_without_links(&temp, &target).is_err());
        assert!(publish_new(&temp, &target).is_err());
        assert_eq!(read_text(&target).unwrap(), "whole");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_file_needs_consent_and_stays_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("locked.txt");
        fs::write(&file, "one").unwrap();
        set_mode(&file, 0o444);
        for replace in [Replace::Version(b"one"), Replace::Anything] {
            assert!(matches!(
                refusal(save_text(&file, replace, false, "two")),
                SaveRefusal::ReadOnly
            ));
        }
        assert_eq!(read_text(&file).unwrap(), "one");
        save_text(&file, Replace::Version(b"one"), true, "two").unwrap();
        assert_eq!(read_text(&file).unwrap(), "two");
        assert_eq!(mode(&file), 0o444);
    }

    #[cfg(unix)]
    #[test]
    fn saving_through_a_link_writes_the_file_and_keeps_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let (file, link) = (dir.path().join("real.txt"), dir.path().join("link.txt"));
        fs::write(&file, "one").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        save_text(&link, Replace::Version(b"one"), false, "two").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&file).unwrap(), "two");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_save_keeps_finder_tags_custom_attributes_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tagged.txt");
        fs::write(&file, "one").unwrap();
        let xattr = |args: &[&str]| {
            let out = std::process::Command::new("/usr/bin/xattr")
                .args(args)
                .arg(&file)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let tags = "com.apple.metadata:_kMDItemUserTags";
        xattr(&["-w", tags, "red"]);
        xattr(&["-w", "com.example.note", "keep me"]);
        set_mode(&file, 0o640);
        save_text(&file, Replace::Version(b"one"), false, "two").unwrap();
        assert_eq!(xattr(&["-p", tags]).trim(), "red");
        assert_eq!(xattr(&["-p", "com.example.note"]).trim(), "keep me");
        assert_eq!(mode(&file), 0o640);
        assert_eq!(read_text(&file).unwrap(), "two");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_save_keeps_user_attributes_and_mode() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let file = dir.path().join("tagged.txt");
        fs::write(&file, "one").unwrap();
        let path = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
        let name = c"user.example.note";
        // SAFETY: NUL-terminated strings and a buffer of the stated size.
        let set = unsafe {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                b"keep me".as_ptr().cast(),
                7,
                0,
            )
        };
        if set != 0 {
            eprintln!("skipped: this file system has no user attributes");
            return;
        }
        set_mode(&file, 0o640);
        save_text(&file, Replace::Version(b"one"), false, "two").unwrap();
        let mut held = [0u8; 16];
        // SAFETY: as above.
        let size = unsafe {
            libc::getxattr(
                path.as_ptr(),
                name.as_ptr(),
                held.as_mut_ptr().cast(),
                held.len(),
            )
        };
        assert_eq!(&held[..usize::try_from(size).unwrap()], b"keep me");
        assert_eq!(mode(&file), 0o640);
    }
}
