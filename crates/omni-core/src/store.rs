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
                    if let Ok(s) = serde_json::from_str::<Session>(&json) {
                        if s.validate().is_ok() {
                            result.insert(id, s);
                        }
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
                    if let Ok(data) = fs::read(&path) {
                        if let Ok((1, session)) = serde_json::from_slice::<(u32, Session)>(&data) {
                            if session.validate().is_ok() {
                                result.insert(id, session);
                            }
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
