use crate::observability;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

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
    /// The removed global editor wrap preference (#733): wrapping is now
    /// per-tab runtime state that starts on and is never persisted. The key
    /// is still read so an old settings file keeps every other preference,
    /// and is never written again.
    #[serde(skip_serializing)]
    pub wrap: bool,
    pub line_numbers: bool,
    pub font_size: u8,
    pub appearance: Appearance,
    pub light_theme: LightTheme,
    pub dark_theme: DarkTheme,
    pub log_level: observability::LogLevel,
    pub log_to_file: bool,
    pub log_to_stderr: bool,
    /// Shared dot-prefixed (hidden) file visibility (#354): one saved
    /// preference for the Explorer sidebar and every directory tab across
    /// all windows. Defaults off; legacy files omitting the key parse as off.
    pub show_hidden_files: bool,
    /// The toolbar under the tab strip in every window (#717). Defaults on.
    pub show_toolbar: bool,
    pub model3d: ModelDefaults,
    /// The default annotation author (#442), applied to newly created PDF
    /// highlights and sticky notes. Empty means unattributed.
    pub pdf_author: String,
    /// Opt-in local Contacts AutoFill (#446): when on, filling a PDF form
    /// text field may offer suggestions read from the local Contacts
    /// store — still gated by a per-session consent dialog and macOS's
    /// own Contacts permission. Strictly local; never networked, never
    /// logged. Defaults off.
    pub pdf_contacts_autofill: bool,
    /// The colour behind images and PDF pages (#462).
    pub canvas_background: crate::presentation::CanvasBackground,
    /// What 100% zoom means (#462).
    pub actual_size: crate::presentation::ScaleDefinition,
    /// Ask GitHub for a newer release once a day. When off, the app makes no
    /// update request on its own.
    pub check_for_updates: bool,
    pub shortcuts: BTreeMap<String, String>,
}

/// Applied on open. Restored tabs have their own saved MediaState.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ModelDefaults {
    pub camera: crate::model3d::CameraPreset,
    pub renderer: crate::model3d::Renderer,
    /// Read from settings written before `renderer` existed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wireframe: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub software: bool,
    pub double_sided: bool,
}

impl ModelDefaults {
    pub fn renderer(self) -> crate::model3d::Renderer {
        use crate::model3d::Renderer;
        match self.renderer {
            Renderer::Automatic if self.wireframe => Renderer::Wireframe,
            Renderer::Automatic if self.software => Renderer::Software,
            renderer => renderer,
        }
    }

    pub fn set_renderer(&mut self, renderer: crate::model3d::Renderer) {
        self.renderer = renderer;
        self.wireframe = false;
        self.software = false;
    }

    pub fn initial_state(self) -> crate::MediaState {
        crate::MediaState::Model3d {
            camera: self.camera,
            renderer: self.renderer(),
            double_sided: self.double_sided,
        }
    }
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
            log_level: observability::LogLevel::default(),
            log_to_file: true,
            log_to_stderr: false,
            show_hidden_files: false,
            show_toolbar: true,
            model3d: ModelDefaults::default(),
            pdf_author: String::new(),
            pdf_contacts_autofill: false,
            canvas_background: Default::default(),
            actual_size: Default::default(),
            check_for_updates: true,
            shortcuts: BTreeMap::new(),
        }
    }
}

/// Why a settings file was not used, on one line. `Display` quotes nothing
/// from the file, so it may be logged; [`Self::for_user`] may not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsError {
    reason: String,
    unknown_key: Option<String>,
}

impl SettingsError {
    /// The reason, naming the key the app does not know.
    pub fn for_user(&self) -> String {
        match &self.unknown_key {
            Some(key) => format!("{}, unknown key “{key}”", self.reason),
            None => self.reason.clone(),
        }
    }
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl From<String> for SettingsError {
    fn from(reason: String) -> Self {
        Self {
            reason,
            unknown_key: None,
        }
    }
}

/// The key in serde's "unknown field" message, fit for one short line.
fn unknown_key(message: &str) -> Option<String> {
    const MAX_CHARS: usize = 60;
    let (key, _) = message.strip_prefix("unknown field `")?.split_once("`, ")?;
    let mut shown: String = key
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_CHARS)
        .collect();
    if key.chars().nth(MAX_CHARS).is_some() {
        shown.push('…');
    }
    Some(shown)
}

impl Settings {
    pub const MIN_FONT_SIZE: u8 = 9;
    pub const MAX_FONT_SIZE: u8 = 36;

    /// The editor font size `steps` points away, clamped to the parse bounds.
    pub fn zoomed_font_size(&self, steps: i8) -> u8 {
        self.font_size
            .saturating_add_signed(steps)
            .clamp(Self::MIN_FONT_SIZE, Self::MAX_FONT_SIZE)
    }

    pub fn parse(input: &str) -> Result<Self> {
        let value: Self = toml::from_str(input)?;
        ensure!(
            (Self::MIN_FONT_SIZE..=Self::MAX_FONT_SIZE).contains(&value.font_size),
            "Font size must be between 9 and 36"
        );
        Ok(value)
    }

    /// [`Self::parse`] with a one-line reason. TOML errors go on to quote the
    /// file, so only their first line (the position) is kept as the reason.
    pub fn parse_or_explain(input: &str) -> Result<Self, SettingsError> {
        Self::parse(input).map_err(|error| SettingsError {
            unknown_key: error
                .downcast_ref::<toml::de::Error>()
                .and_then(|error| unknown_key(error.message())),
            reason: error
                .to_string()
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned(),
        })
    }

    /// The saved settings, or the defaults when there is no file yet. The
    /// error is one line.
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        let bytes = read(path).map_err(|error| format!("{error:#}"))?;
        let Some(bytes) = bytes else {
            return Ok(Self::default());
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| "it is not UTF-8 text".to_owned())?;
        Self::parse_or_explain(text)
    }

    /// Replace the file in one step. A file that does not parse is kept
    /// beside it first, and its new path returned; one that cannot be read
    /// is left alone and fails the save.
    pub fn save(&self, path: &Path) -> Result<Option<PathBuf>> {
        let text = toml::to_string_pretty(self)?;
        let parent = path.parent().context("settings.toml has no folder")?;
        std::fs::create_dir_all(parent)?;
        let kept = match read(path)? {
            Some(old) if !std::str::from_utf8(&old).is_ok_and(|old| Self::parse(old).is_ok()) => {
                Some(keep_invalid(parent, &old).context("cannot keep the unreadable file")?)
            }
            _ => None,
        };
        // Write through a symlinked file rather than replacing the link.
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let mut temp = temp_beside(path.parent().unwrap_or(parent), text.as_bytes())?;
        if let Ok(existing) = std::fs::metadata(&path) {
            temp.as_file_mut().set_permissions(existing.permissions())?;
        }
        temp.persist(&path)?;
        Ok(kept)
    }
}

/// `None` when nothing is there. A link to a missing file is an error: its
/// target may only be away for now.
fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if std::fs::symlink_metadata(path).is_ok() {
                bail!("it links to a file that does not exist");
            }
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn temp_beside(folder: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let mut temp = tempfile::NamedTempFile::new_in(folder)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

/// Copy an invalid file's content to the first free `settings.invalid*.toml`,
/// or name the copy that already holds it.
fn keep_invalid(folder: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let mut temp = temp_beside(folder, bytes)?;
    for number in 1u32.. {
        let kept = folder.join(match number {
            1 => "settings.invalid.toml".to_owned(),
            n => format!("settings.invalid-{n}.toml"),
        });
        match temp.persist_noclobber(&kept) {
            Ok(_) => return Ok(kept),
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                if std::fs::read(&kept).is_ok_and(|old| old == bytes) {
                    return Ok(kept);
                }
                temp = error.file;
            }
            Err(error) => return Err(error.error.into()),
        }
    }
    bail!("no free name")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BROKEN: &str =
        "font_size = 20\nfuture_key = \"private text\"\n\n[shortcuts]\nSave = \"cmd-s\"\n";

    fn files(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_missing_file_loads_the_defaults_and_a_save_creates_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("support/settings.toml");
        assert_eq!(Settings::load(&path), Ok(Settings::default()));
        let settings = Settings {
            font_size: 20,
            ..Default::default()
        };
        assert_eq!(settings.save(&path).unwrap(), None);
        assert_eq!(Settings::load(&path), Ok(settings));
        assert_eq!(files(path.parent().unwrap()), ["settings.toml"]);
    }

    #[test]
    fn a_load_error_gives_the_position_without_quoting_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        std::fs::write(&path, BROKEN).unwrap();
        let error = Settings::load(&path).unwrap_err();
        let logged = error.to_string();
        assert!(logged.contains("line 2"), "{logged}");
        assert!(!logged.contains("future_key"), "{logged}");
        let shown = error.for_user();
        assert!(shown.contains("line 2"), "{shown}");
        assert!(shown.ends_with("unknown key “future_key”"), "{shown}");
        for text in [logged, shown] {
            assert!(!text.contains("private") && !text.contains('\n'), "{text}");
        }
    }

    #[test]
    fn an_unknown_key_is_named_in_a_table_and_a_wrong_value_is_not_quoted() {
        let shown = |input: &str| Settings::parse_or_explain(input).unwrap_err().for_user();
        assert!(shown("[model3d]\nzoom = 1").ends_with("unknown key “zoom”"));
        assert!(shown("\"a\\nb\" = 1").ends_with("unknown key “a b”"));
        assert!(shown(&format!("{} = 1", "k".repeat(500))).len() < 200);
        let wrong = shown("font_size = \"private\"");
        assert!(!wrong.contains("private"), "{wrong}");
    }

    #[test]
    fn saving_over_an_invalid_file_keeps_every_different_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let saves_and_keeps = |content: &[u8], name: &str| {
            std::fs::write(&path, content).unwrap();
            let kept = Settings::default().save(&path).unwrap();
            assert_eq!(kept, Some(dir.path().join(name)));
            assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), content);
            assert_eq!(Settings::load(&path), Ok(Settings::default()));
        };
        saves_and_keeps(BROKEN.as_bytes(), "settings.invalid.toml");
        saves_and_keeps(b"not \xff text", "settings.invalid-2.toml");
        saves_and_keeps(BROKEN.as_bytes(), "settings.invalid.toml");
        assert_eq!(Settings::default().save(&path).unwrap(), None);
        assert_eq!(files(dir.path()).len(), 3, "no temporary files stay");
    }

    #[cfg(unix)]
    #[test]
    fn a_save_writes_through_a_link_and_keeps_the_file_mode() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dotfiles.toml");
        let path = dir.path().join("settings.toml");
        std::fs::write(&target, "").unwrap();
        std::fs::set_permissions(&target, PermissionsExt::from_mode(0o640)).unwrap();
        symlink(&target, &path).unwrap();
        Settings::default().save(&path).unwrap();
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(Settings::load(&target), Ok(Settings::default()));
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);

        std::fs::remove_file(&target).unwrap();
        assert!(Settings::load(&path).is_err(), "the target may come back");
        assert!(Settings::default().save(&path).is_err());
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        // Reading a folder fails for any user, root included.
        let path = dir.path().join("settings.toml");
        std::fs::create_dir(&path).unwrap();
        assert!(Settings::load(&path).is_err());
        assert!(Settings::default().save(&path).is_err());
        assert_eq!(files(dir.path()), ["settings.toml"]);
    }

    #[test]
    fn zoom_steps_stay_inside_the_parse_bounds() {
        let mut settings = Settings::default();
        assert_eq!(settings.zoomed_font_size(1), 14);
        settings.font_size = 36;
        assert_eq!(settings.zoomed_font_size(1), 36);
        settings.font_size = 9;
        assert_eq!(settings.zoomed_font_size(-1), 9);
    }

    #[test]
    fn legacy_settings_omitting_show_hidden_files_parse_as_off() {
        let settings =
            Settings::parse("line_numbers = true\nfont_size = 13\n").expect("legacy file parses");
        assert!(!settings.show_hidden_files);
    }

    /// #733: the removed global wrap preference still loads beside every
    /// other setting, and is never written again.
    #[test]
    fn an_old_file_with_the_wrap_key_loads_and_drops_it_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        std::fs::write(
            &path,
            "wrap = true\nline_numbers = false\nfont_size = 20\nappearance = 'dark'\n",
        )
        .unwrap();
        let settings = Settings::load(&path).expect("old file loads in full");
        assert!(!settings.line_numbers);
        assert_eq!(settings.font_size, 20);
        assert_eq!(settings.appearance, Appearance::Dark);
        settings.save(&path).expect("save");
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("wrap"), "{saved}");
        Settings::parse(&saved).expect("the saved file parses");
    }

    #[test]
    fn empty_settings_default_to_hidden_files_off() {
        assert!(!Settings::parse("").expect("empty parses").show_hidden_files);
    }

    #[test]
    fn legacy_settings_default_to_an_empty_pdf_author() {
        let settings = Settings::parse("font_size = 13\n").expect("legacy file parses");
        assert_eq!(settings.pdf_author, "");
        let mut settings = Settings::default();
        settings.pdf_author = "Gerson Nazareth".into();
        let written = toml::to_string_pretty(&settings).expect("serialize");
        let parsed = Settings::parse(&written).expect("re-parse");
        assert_eq!(parsed.pdf_author, "Gerson Nazareth");
    }

    #[test]
    fn viewer_preferences_default_for_old_files_and_round_trip() {
        use crate::presentation::{CanvasBackground, ScaleDefinition};
        let old = Settings::parse("font_size = 13\n").expect("legacy file parses");
        assert_eq!(old.canvas_background, CanvasBackground::System);
        assert_eq!(old.actual_size, ScaleDefinition::Pixel);
        let written = "canvas_background = \"dark-gray\"\nactual_size = \"print\"\n";
        let chosen = Settings::parse(written).expect("new keys parse");
        assert_eq!(chosen.canvas_background, CanvasBackground::DarkGray);
        assert_eq!(chosen.actual_size, ScaleDefinition::Print);
        let again = Settings::parse(&toml::to_string_pretty(&chosen).unwrap()).unwrap();
        assert_eq!(again, chosen);
    }

    #[test]
    fn explicit_show_hidden_files_values_round_trip() {
        for expected in [true, false] {
            let mut settings = Settings::default();
            settings.show_hidden_files = expected;
            let written = toml::to_string_pretty(&settings).expect("serialize");
            let parsed = Settings::parse(&written).expect("re-parse");
            assert_eq!(parsed.show_hidden_files, expected);
            assert!(
                written.contains(&format!("show_hidden_files = {expected}")),
                "explicit value must persist verbatim"
            );
        }
    }

    #[test]
    fn non_boolean_show_hidden_files_fails_parsing() {
        assert!(Settings::parse("show_hidden_files = \"yes\"\n").is_err());
        assert!(Settings::parse("show_hidden_files = 1\n").is_err());
    }
}

#[test]
fn model3d_defaults_apply_only_to_fresh_state() {
    let settings =
        Settings::parse("[model3d]\ncamera='top'\nwireframe=true\ndouble_sided=true").unwrap();
    assert_eq!(
        settings.model3d.initial_state(),
        crate::MediaState::Model3d {
            camera: crate::model3d::CameraPreset::Top,
            renderer: crate::model3d::Renderer::Wireframe,
            double_sided: true,
        }
    );
    assert_eq!(
        Settings::parse(&toml::to_string(&settings).unwrap()).unwrap(),
        settings
    );

    // An explicit renderer wins over the older switches and round-trips.
    let mut settings = Settings::parse("[model3d]\nrenderer='storm'\nwireframe=true").unwrap();
    assert_eq!(settings.model3d.renderer(), crate::model3d::Renderer::Storm);
    settings
        .model3d
        .set_renderer(crate::model3d::Renderer::Automatic);
    let text = toml::to_string(&settings).unwrap();
    assert!(!text.contains("wireframe"));
    assert_eq!(
        Settings::parse(&text).unwrap().model3d.renderer(),
        crate::model3d::Renderer::Automatic
    );
}
