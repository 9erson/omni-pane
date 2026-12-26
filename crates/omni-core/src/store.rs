use crate::{Session, buffers, observability, workflow};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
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
        Ok(db)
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

/// Compare against the exact version opened by the editor. Publish only a
/// complete, synced file, using a no-clobber link for new destinations.
pub fn save_text(path: &Path, expected: Option<&str>, text: &str) -> Result<()> {
    let _t = workflow::span("save_text");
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
}
