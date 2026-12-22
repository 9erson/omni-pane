use crate::{Session, buffers, observability};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub struct Store {
    db: Option<Connection>,
    fallback: Option<PathBuf>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let memory = path == Path::new(":memory:");
        let fallback = (!memory).then(|| path.with_extension("recovery"));
        let opened = (|| -> Result<Connection> {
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
            Ok(db)
        })();
        match opened {
            Ok(db) => Ok(Self {
                db: Some(db),
                fallback,
            }),
            Err(e) if fallback.as_ref().is_some_and(|p| p.is_dir()) => {
                observability::error(
                    "omni_core::store",
                    "open_db_fallback",
                    format!("Cannot open session database: {e}"),
                    None,
                );
                Ok(Self { db: None, fallback })
            }
            Err(e) => Err(e),
        }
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
                    if path.extension().and_then(|s| s.to_str()) != Some("json")
                        || result.contains_key(&id)
                    {
                        continue;
                    }
                    match read_recovery_draft(&path) {
                        DraftOutcome::Loaded(session) => {
                            result.insert(id, session);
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

/// Compare against the exact version opened by the editor. Publish only a
/// complete, synced file, using a no-clobber link for new destinations.
pub fn save_text(path: &Path, expected: Option<&str>, text: &str) -> Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let file_name = format!(
        ".omni-pane-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    );
    let temp = path.with_file_name(file_name);
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| -> Result<()> {
        out.write_all(text.as_bytes())?;
        if expected.is_some() {
            out.set_permissions(fs::metadata(path)?.permissions())?;
        }
        out.sync_all()?;
        if let Some(baseline) = expected {
            if fs::symlink_metadata(path)?.is_symlink() || fs::read(path)? != baseline.as_bytes() {
                bail!("File changed on disk. Save As to keep both versions.");
            }
            fs::rename(&temp, path)?;
        } else {
            fs::hard_link(&temp, path)
                .context("Cannot create file without replacing an existing path")?;
        }
        Ok(())
    })();
    let _ = fs::remove_file(temp);
    result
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
}
