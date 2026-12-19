pub mod csv;
pub mod json;
pub mod languages;
mod layout;
pub mod markdown;
pub mod python_completions;
pub mod python_indent;
pub mod viewer;
use anyhow::{Context, Result, bail, ensure};
pub use layout::*;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
pub use viewer::{MediaState, ViewerKind, ZoomState};

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LightTheme {
    #[default]
    GithubLight,
    CatppuccinLatte,
    AtomOneLight,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DarkTheme {
    #[default]
    TokyoNight,
    CatppuccinMocha,
    OneDarkPro,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub wrap: bool,
    pub line_numbers: bool,
    pub font_size: u8,
    pub appearance: Appearance,
    pub light_theme: LightTheme,
    pub dark_theme: DarkTheme,
    pub shortcuts: BTreeMap<String, String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            wrap: false,
            line_numbers: true,
            font_size: 13,
            appearance: Appearance::default(),
            light_theme: LightTheme::default(),
            dark_theme: DarkTheme::default(),
            shortcuts: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn parse(input: &str) -> Result<Self> {
        let value: Self = toml::from_str(input)?;
        ensure!(
            (9..=36).contains(&value.font_size),
            "Font size must be between 9 and 36"
        );
        Ok(value)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Resource {
    Editor(Id),
    // Retained for backward compatibility with persisted read-only file-pager tabs;
    // rich viewers use `Resource::Media` so per-kind viewer state round-trips cleanly.
    File(PathBuf),
    Directory(PathBuf),
    Terminal(PathBuf),
    Browser(String),
    Media {
        path: PathBuf,
        #[serde(default)]
        state: MediaState,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Tab {
    pub resource: Resource,
    pub pinned: bool,
    pub preview: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Document {
    pub path: Option<PathBuf>,
    pub number: Id,
    // Only modified documents and scratches need their content stored.
    pub recovery: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub layout: Layout,
    pub active: Id,
    pub tabs: BTreeMap<Id, Tab>,
    pub docs: BTreeMap<Id, Document>,
    pub roots: Vec<PathBuf>,
    pub explorer: bool,
    pub inspector: bool,
    pub left: f32,
    pub right: f32,
    pub next: Id,
    pub scratch: Id,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            layout: Layout::single(1, 2),
            active: 1,
            tabs: BTreeMap::from([(
                2,
                Tab {
                    resource: Resource::Editor(3),
                    pinned: false,
                    preview: false,
                },
            )]),
            docs: BTreeMap::from([(
                3,
                Document {
                    path: None,
                    number: 1,
                    recovery: None,
                },
            )]),
            roots: Vec::new(),
            explorer: false,
            inspector: false,
            left: 228.,
            right: 230.,
            next: 4,
            scratch: 1,
        }
    }
}

impl Session {
    pub fn alloc(&mut self) -> Id {
        let id = self.next;
        self.next += 1;
        id
    }
    pub fn current(&self) -> Id {
        self.layout.pane(self.active).active
    }
    pub fn validate(&self) -> Result<()> {
        let panes = self.layout.panes();
        ensure!(
            panes.iter().any(|p| p.id == self.active),
            "Missing active pane"
        );
        let mut ids = std::collections::BTreeSet::new();
        for p in panes {
            ensure!(p.tabs.contains(&p.active), "Missing active tab");
            for t in &p.tabs {
                ensure!(ids.insert(t) && self.tabs.contains_key(t), "Invalid tab");
                match &self.tabs[t].resource {
                    Resource::Editor(d) => {
                        ensure!(self.docs.contains_key(d), "Missing document");
                    }
                    Resource::Media { path, state } => {
                        // Missing or stale on-disk files remain valid so restored windows keep
                        // their layout and show the viewer's inline error/retry card; only
                        // structurally invalid state is rejected.
                        ensure!(!path.as_os_str().is_empty(), "Empty media path");
                        ensure!(state.is_valid(), "Invalid media viewer state");
                    }
                    _ => {}
                }
            }
        }
        ensure!(ids.len() == self.tabs.len(), "Orphan tab");
        Ok(())
    }
}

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
                eprintln!("Cannot open session database: {e}");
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
                eprintln!("Cannot read session database: {e}");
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
        metadata.len() <= 16 * 1024 * 1024,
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
    #[test]
    fn recovery_round_trip() -> Result<()> {
        let db = Store::open(Path::new(":memory:"))?;
        let mut s = Session::default();
        let id = db.insert(&s)?;
        s.docs.get_mut(&3).unwrap().recovery = Some(("📝".into(), "".into()));
        db.save(id, &s)?;
        assert_eq!(db.load()?, [(id, s)]);
        db.forget(id)?;
        assert!(db.load()?.is_empty());
        Ok(())
    }
    #[test]
    fn recovers_from_corrupt_database() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "omni-recovery-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        ));
        fs::create_dir_all(&dir)?;
        let path = dir.join("sessions.db");
        let store = Store::open(&path)?;
        let mut session = Session::default();
        session.docs.get_mut(&3).unwrap().recovery = Some(("draft".into(), "".into()));
        let id = store.insert(&session)?;
        drop(store);
        fs::write(&path, b"corrupt")?;
        let store = Store::open(&path)?;
        assert_eq!(store.load()?, vec![(id, session)]);
        drop(store);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn never_overwrite_unseen_edits() -> Result<()> {
        let file = std::env::temp_dir().join(format!("omni-save-{}", std::process::id()));
        save_text(&file, None, "one")?;
        assert!(save_text(&file, None, "two").is_err());
        save_text(&file, Some("one"), "two")?;
        assert!(save_text(&file, Some("one"), "lost").is_err());
        assert_eq!(read_text(&file)?, "two");
        fs::remove_file(file)?;
        Ok(())
    }
    #[test]
    fn settings_preserve_old_defaults() -> Result<()> {
        let parsed = Settings::parse(
            r#"
wrap = true
line_numbers = false
font_size = 16
"#,
        )?;
        assert_eq!(
            parsed,
            Settings {
                wrap: true,
                line_numbers: false,
                font_size: 16,
                appearance: Appearance::System,
                light_theme: LightTheme::GithubLight,
                dark_theme: DarkTheme::TokyoNight,
                shortcuts: BTreeMap::new(),
            }
        );
        assert_eq!(Settings::parse("")?, Settings::default());
        Ok(())
    }
    #[test]
    fn settings_theme_roundtrip() -> Result<()> {
        let settings = Settings {
            wrap: true,
            line_numbers: false,
            font_size: 15,
            appearance: Appearance::Dark,
            light_theme: LightTheme::CatppuccinLatte,
            dark_theme: DarkTheme::CatppuccinMocha,
            shortcuts: BTreeMap::from([("save".into(), "cmd-s".into())]),
        };
        let encoded = toml::to_string(&settings)?;
        assert!(encoded.contains("appearance = \"dark\""));
        assert!(encoded.contains("light_theme = \"catppuccin-latte\""));
        assert!(encoded.contains("dark_theme = \"catppuccin-mocha\""));
        assert_eq!(Settings::parse(&encoded)?, settings);

        let atom_and_one = Settings::parse(
            r#"
appearance = "light"
light_theme = "atom-one-light"
dark_theme = "one-dark-pro"
"#,
        )?;
        assert_eq!(atom_and_one.appearance, Appearance::Light);
        assert_eq!(atom_and_one.light_theme, LightTheme::AtomOneLight);
        assert_eq!(atom_and_one.dark_theme, DarkTheme::OneDarkPro);
        Ok(())
    }
    #[test]
    fn settings_reject_invalid_combinations() {
        assert!(Settings::parse(r#"light_theme = "tokyo-night""#).is_err());
        assert!(Settings::parse(r#"dark_theme = "github-light""#).is_err());
        assert!(Settings::parse(r#"appearance = "midnight""#).is_err());
        assert!(Settings::parse(r#"font_size = 8"#).is_err());
        assert!(Settings::parse(r#"unknown_key = true"#).is_err());
    }
    #[test]
    fn media_resource_validates_and_restores_stale_paths() -> Result<()> {
        let db = Store::open(Path::new(":memory:"))?;
        let mut session = Session::default();
        let tab_id = session.alloc();
        session.tabs.insert(
            tab_id,
            Tab {
                resource: Resource::Media {
                    path: PathBuf::from("/nonexistent/stale/photo.png"),
                    state: MediaState::Image {
                        zoom: ZoomState {
                            scale: Some(2.5),
                            pan_x: -40.0,
                            pan_y: 18.0,
                        },
                    },
                },
                pinned: true,
                preview: false,
            },
        );
        session.layout.pane_mut(1).tabs.push(tab_id);
        session.validate()?;
        let row_id = db.insert(&session)?;
        assert_eq!(db.load()?, vec![(row_id, session.clone())]);

        // Forward-compatibility: omitted `state` defaults to fit-mode Image.
        let forward_compat: Resource =
            serde_json::from_str(r#"{"Media":{"path":"/tmp/missing.webp"}}"#)?;
        assert_eq!(
            forward_compat,
            Resource::Media {
                path: PathBuf::from("/tmp/missing.webp"),
                state: MediaState::default(),
            }
        );

        // Reject empty paths and out-of-range/non-finite zoom scale.
        session.tabs.get_mut(&tab_id).unwrap().resource = Resource::Media {
            path: PathBuf::new(),
            state: MediaState::default(),
        };
        assert!(session.validate().is_err());

        session.tabs.get_mut(&tab_id).unwrap().resource = Resource::Media {
            path: PathBuf::from("/tmp/bad-zoom.png"),
            state: MediaState::Image {
                zoom: ZoomState {
                    scale: Some(99.0),
                    pan_x: 0.0,
                    pan_y: 0.0,
                },
            },
        };
        assert!(session.validate().is_err());

        // PDF media tabs validate stale paths and large page indices, and forward-compat defaults.
        session.tabs.get_mut(&tab_id).unwrap().resource = Resource::Media {
            path: PathBuf::from("/nonexistent/stale/paper.pdf"),
            state: MediaState::Pdf {
                zoom: ZoomState {
                    scale: Some(1.5),
                    pan_x: 0.0,
                    pan_y: 0.0,
                },
                page: 420,
            },
        };
        session.validate()?;
        db.save(row_id, &session)?;
        assert_eq!(db.load()?, vec![(row_id, session.clone())]);

        let minimal_pdf: Resource =
            serde_json::from_str(r#"{"Media":{"path":"/tmp/doc.pdf","state":{"kind":"pdf"}}}"#)?;
        assert_eq!(
            minimal_pdf,
            Resource::Media {
                path: PathBuf::from("/tmp/doc.pdf"),
                state: MediaState::Pdf {
                    zoom: ZoomState::default(),
                    page: 0,
                },
            }
        );

        // Reject invalid zoom inside MediaState::Pdf as well.
        session.tabs.get_mut(&tab_id).unwrap().resource = Resource::Media {
            path: PathBuf::from("/tmp/doc.pdf"),
            state: MediaState::Pdf {
                zoom: ZoomState {
                    scale: Some(0.01),
                    pan_x: 0.0,
                    pan_y: 0.0,
                },
                page: 3,
            },
        };
        assert!(session.validate().is_err());
        Ok(())
    }
}
