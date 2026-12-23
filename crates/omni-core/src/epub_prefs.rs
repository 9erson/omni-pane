//! GPUI-free per-book EPUB reader preferences (#396): font family, bounded
//! font size and a Light/Dark/Sepia reader appearance, persisted in one
//! atomic JSON sidecar per book under
//! `Library/Application Support/Omni Pane/reader-prefs/`, keyed by the
//! book's canonical path. Corrupt, truncated or missing sidecars degrade to
//! defaults — reading never blocks on local state — and invalid stored
//! values (a family outside the bounded list, an out-of-range size) fall
//! back to their default on load. Nothing syncs; nothing telemetry.
//!
//! Deliberately separate from Settings and the session store; the reader
//! appearance is reader-scoped color data, never the app-wide theme.

use std::path::{Path, PathBuf};

/// The bounded list of reading font families. All are standard macOS
/// installations; the pane crate filters this list against the fonts
/// actually installed (enumerated via the text system) before offering it —
/// nothing is bundled or downloaded, and a stored family outside this list
/// falls back to the default on load.
pub const READER_FONT_FAMILIES: &[&str] = &[
    "Helvetica Neue",
    "Avenir Next",
    "Georgia",
    "Palatino",
    "Times New Roman",
];

/// The default reader font family (index into [`READER_FONT_FAMILIES`]).
pub const DEFAULT_FONT_FAMILY: &str = "Georgia";

/// Inclusive reader font-size bounds in points, and the toolbar step.
pub const MIN_FONT_SIZE: u8 = 12;
pub const MAX_FONT_SIZE: u8 = 28;
pub const FONT_SIZE_STEP: u8 = 2;
pub const DEFAULT_FONT_SIZE: u8 = 16;

/// Trailing-edge debounce window for preference saves while reading. The
/// pane schedules one atomic write this many milliseconds after the last
/// change; rapid toolbar edits collapse into a single disk write.
pub const SAVE_DEBOUNCE_MS: u64 = 400;

/// The chapter index a stored position lands on: the stored index when it
/// is inside the resolved chapter list, the first chapter otherwise
/// (#397) — a book whose chapters resolved differently never mis-lands on
/// a foreign entry, and an empty list has nowhere to land at all.
pub fn clamp_restored_chapter(stored: usize, chapter_count: usize) -> usize {
    if stored < chapter_count { stored } else { 0 }
}

/// Reader-scoped appearance: applies only inside the reading surface's
/// chapter body. Never the app-wide appearance setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReaderAppearance {
    #[default]
    Light,
    Dark,
    Sepia,
}

impl ReaderAppearance {
    /// Cycle order Light → Dark → Sepia → Light (the control's click step).
    pub fn next(self) -> Self {
        match self {
            ReaderAppearance::Light => ReaderAppearance::Dark,
            ReaderAppearance::Dark => ReaderAppearance::Sepia,
            ReaderAppearance::Sepia => ReaderAppearance::Light,
        }
    }

    /// The control's label for an appearance value.
    pub fn label(self) -> &'static str {
        match self {
            ReaderAppearance::Light => "Light",
            ReaderAppearance::Dark => "Dark",
            ReaderAppearance::Sepia => "Sepia",
        }
    }

    /// Reader-scoped chapter-body colors as `(background, foreground)`
    /// `0xRRGGBBAA`. Applied only to the shared chapter-body path; every
    /// other surface keeps the app theme.
    pub fn colors(self) -> (u32, u32) {
        match self {
            ReaderAppearance::Light => (0xFFFFFFFF, 0x1F2933FF),
            ReaderAppearance::Dark => (0x1E1E1EFF, 0xD6D6D6FF),
            ReaderAppearance::Sepia => (0xF4ECD8FF, 0x5B4636FF),
        }
    }
}

/// Per-book reader preferences: everything the reading surface needs to
/// render the chapter body, in both the chapter-picker and focused modes,
/// plus the reading position (#397) — the last chapter index and the
/// in-chapter scroll offset (scroll-top pixels, never negative) written
/// debounced while reading. Absent fields deserialize to their defaults,
/// so sidecars written before the position fields existed stay readable.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ReaderPreferences {
    /// Family name; must be a member of [`READER_FONT_FAMILIES`] to load.
    pub font_family: String,
    /// Size in points, clamped to `[MIN_FONT_SIZE, MAX_FONT_SIZE]`.
    pub font_size: u8,
    /// Reader-scoped appearance of the chapter body.
    pub appearance: ReaderAppearance,
    /// #397: the chapter index last displayed. Clamped into the resolved
    /// chapter list on restore, never persisted out of range.
    pub last_chapter: usize,
    /// #397: the in-chapter scroll offset (scroll-top in px, from the
    /// chapter body's top). Applied best-effort on restore; a stored value
    /// beyond the available content simply clamps.
    pub last_scroll_offset: f32,
}

impl Default for ReaderPreferences {
    fn default() -> Self {
        Self {
            font_family: DEFAULT_FONT_FAMILY.to_owned(),
            font_size: DEFAULT_FONT_SIZE,
            appearance: ReaderAppearance::Light,
            last_chapter: 0,
            last_scroll_offset: 0.0,
        }
    }
}

impl ReaderPreferences {
    /// Strict validation on load: a family outside the bounded list falls
    /// back to the default, an out-of-range size falls back to the default.
    /// Applied after every deserialization so a hand-edited sidecar can
    /// never inject an unrenderable family or an absurd size.
    pub fn validated(mut self) -> Self {
        if !READER_FONT_FAMILIES.contains(&self.font_family.as_str()) {
            self.font_family = DEFAULT_FONT_FAMILY.to_owned();
        }
        if !(MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&self.font_size) {
            self.font_size = DEFAULT_FONT_SIZE;
        }
        // #397: the scroll offset is a distance from the chapter top — a
        // negative or non-finite stored value is corrupt, not far down.
        if !self.last_scroll_offset.is_finite() || self.last_scroll_offset < 0.0 {
            self.last_scroll_offset = 0.0;
        }
        self
    }

    /// Step the size by [`FONT_SIZE_STEP`], clamped at both ends. Returns
    /// whether anything changed (and therefore needs saving).
    pub fn step_font_size(&mut self, up: bool) -> bool {
        let next = if up {
            self.font_size.saturating_add(FONT_SIZE_STEP)
        } else {
            self.font_size.saturating_sub(FONT_SIZE_STEP)
        };
        let clamped = next.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if clamped == self.font_size {
            return false;
        }
        self.font_size = clamped;
        true
    }

    /// Move to the next family in the bounded list, wrapping. Returns
    /// whether anything changed (the list is never empty, so always true).
    pub fn cycle_font_family(&mut self) -> bool {
        let index = READER_FONT_FAMILIES
            .iter()
            .position(|f| *f == self.font_family)
            .map_or(0, |i| i);
        let next = READER_FONT_FAMILIES[(index + 1) % READER_FONT_FAMILIES.len()];
        if next == self.font_family {
            return false;
        }
        self.font_family = next.to_owned();
        true
    }

    /// Cycle Light → Dark → Sepia → Light. Returns whether anything
    /// changed (always true).
    pub fn cycle_appearance(&mut self) -> bool {
        self.appearance = self.appearance.next();
        true
    }
}

/// The sidecar path for a book: one JSON file per book under
/// `<support_dir>/reader-prefs/`, keyed by the book's canonical path via a
/// stable 64-bit FNV-1a digest (filesystem-safe, deterministic across
/// launches, and distinct per distinct canonical path).
pub fn sidecar_path(support_dir: &Path, book_path: &Path) -> PathBuf {
    let key = fnv1a64(book_path.to_string_lossy().as_bytes());
    support_dir
        .join("reader-prefs")
        .join(format!("{key:016x}.json"))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Load the per-book preferences from `path`. Any failure — absent file,
/// malformed or truncated JSON, unreadable file — yields the defaults
/// without panicking; a parseable file additionally passes through
/// [`ReaderPreferences::validated`] so unknown families and out-of-range
/// sizes fall back per field. Failures other than an absent file emit a
/// `reader_prefs_load_error` warn so silent resets stay observable.
pub fn load_reader_prefs(path: &Path) -> ReaderPreferences {
    let degrade = |message: String| {
        crate::observability::warn(
            "omni_core::epub_prefs",
            "reader_prefs_load_error",
            message,
            Some(serde_json::json!({
                "path": path.display().to_string(),
            })),
        );
        ReaderPreferences::default()
    };
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<ReaderPreferences>(&bytes) {
            Ok(prefs) => prefs.validated(),
            Err(error) => degrade(format!(
                "Cannot parse reader preferences; using defaults: {error}"
            )),
        },
        // A missing file is the normal first-read shape; anything else that
        // blocks reading an existing file is worth surfacing.
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => degrade(format!(
            "Cannot read reader preferences; using defaults: {error}"
        )),
        Err(_) => ReaderPreferences::default(),
    }
}

/// Atomically save per-book preferences to `path`: write a temp file in the
/// same directory, then rename over the destination. A failed save never
/// leaves a partial sidecar — the previous file stays intact.
pub fn save_reader_prefs(path: &Path, prefs: &ReaderPreferences) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut temp = dir.join(
        path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("prefs")),
    );
    temp.set_extension("tmp");
    std::fs::write(&temp, serde_json::to_vec(prefs)?)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "omni-epub-prefs-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> PathBuf {
            self.0.join("book.json")
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            // Restore write permission so cleanup cannot fail on the
            // read-only-directory test.
            let _ =
                fs::set_permissions(&self.0, std::os::unix::fs::PermissionsExt::from_mode(0o755));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn prefs(family: &str, size: u8, appearance: ReaderAppearance) -> ReaderPreferences {
        ReaderPreferences {
            font_family: family.to_owned(),
            font_size: size,
            appearance,
            last_chapter: 0,
            last_scroll_offset: 0.0,
        }
    }

    #[test]
    fn defaults_are_bounded_and_valid() {
        let d = ReaderPreferences::default();
        assert_eq!(
            d,
            prefs(
                DEFAULT_FONT_FAMILY,
                DEFAULT_FONT_SIZE,
                ReaderAppearance::Light
            )
        );
        assert!(READER_FONT_FAMILIES.contains(&d.font_family.as_str()));
        assert!((MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&d.font_size));
    }

    #[test]
    fn validation_falls_back_for_unknown_family_and_out_of_range_size() {
        let loaded = prefs("Comic Sans", 250, ReaderAppearance::Sepia).validated();
        assert_eq!(loaded.font_family, DEFAULT_FONT_FAMILY);
        assert_eq!(loaded.font_size, DEFAULT_FONT_SIZE);
        assert_eq!(
            loaded.appearance,
            ReaderAppearance::Sepia,
            "valid fields kept"
        );

        // Boundaries stay.
        let lo = prefs("Georgia", MIN_FONT_SIZE, ReaderAppearance::Light).validated();
        assert_eq!(lo.font_size, MIN_FONT_SIZE);
        let hi = prefs("Georgia", MAX_FONT_SIZE, ReaderAppearance::Dark).validated();
        assert_eq!(hi.font_size, MAX_FONT_SIZE);
    }

    #[test]
    fn stepping_clamps_at_both_ends() {
        let mut p = ReaderPreferences::default();
        assert!(p.step_font_size(true));
        assert_eq!(p.font_size, DEFAULT_FONT_SIZE + FONT_SIZE_STEP);
        let mut floor = prefs("Georgia", MIN_FONT_SIZE, ReaderAppearance::Light);
        assert!(!floor.step_font_size(false), "already at the floor");
        assert_eq!(floor.font_size, MIN_FONT_SIZE);
        let mut ceil = prefs("Georgia", MAX_FONT_SIZE, ReaderAppearance::Light);
        assert!(!ceil.step_font_size(true), "already at the ceiling");
        assert_eq!(ceil.font_size, MAX_FONT_SIZE);
    }

    #[test]
    fn family_and_appearance_cycles_wrap() {
        let mut p = prefs("Helvetica Neue", 16, ReaderAppearance::Light);
        // Cycling from the first family lands on the second, and the last
        // family wraps back to the first.
        let mut families: Vec<String> = Vec::new();
        families.push(p.font_family.clone());
        for _ in 0..READER_FONT_FAMILIES.len() {
            assert!(p.cycle_font_family());
            families.push(p.font_family.clone());
        }
        assert_eq!(families[0], families[READER_FONT_FAMILIES.len()], "wraps");
        let unique: std::collections::HashSet<&String> = families[1..].iter().collect();
        assert_eq!(unique.len(), READER_FONT_FAMILIES.len(), "every family hit");

        let mut a = ReaderAppearance::Light;
        a = a.next();
        assert_eq!(a, ReaderAppearance::Dark);
        a = a.next();
        assert_eq!(a, ReaderAppearance::Sepia);
        a = a.next();
        assert_eq!(a, ReaderAppearance::Light, "wraps");
        assert!(p.cycle_appearance());
    }

    #[test]
    fn round_trip_persists_in_temp_dir() {
        let tmp = TempDir::new();
        let state = prefs("Palatino", 22, ReaderAppearance::Sepia);
        save_reader_prefs(&tmp.path(), &state).unwrap();
        assert_eq!(load_reader_prefs(&tmp.path()), state);
        // No temp residue beside the sidecar.
        let entries: Vec<_> = fs::read_dir(&tmp.0).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn corrupt_truncated_and_missing_files_degrade_to_defaults() {
        let tmp = TempDir::new();
        assert_eq!(load_reader_prefs(&tmp.path()), ReaderPreferences::default());
        fs::write(tmp.path(), "{\"font_family\": \"Geor").unwrap();
        assert_eq!(load_reader_prefs(&tmp.path()), ReaderPreferences::default());
        fs::write(tmp.path(), "not json at all").unwrap();
        assert_eq!(load_reader_prefs(&tmp.path()), ReaderPreferences::default());
        // Unknown appearance variant: unparseable as the enum → defaults.
        fs::write(
            tmp.path(),
            r#"{"font_family":"Georgia","font_size":16,"appearance":"Nord"}"#,
        )
        .unwrap();
        assert_eq!(load_reader_prefs(&tmp.path()), ReaderPreferences::default());
    }

    #[test]
    fn missing_fields_take_defaults_and_valid_fields_survive() {
        let tmp = TempDir::new();
        fs::write(tmp.path(), r#"{"font_family":"Palatino","font_size":22}"#).unwrap();
        assert_eq!(
            load_reader_prefs(&tmp.path()),
            prefs("Palatino", 22, ReaderAppearance::Light)
        );
        // A stored file with an invalid family keeps the valid size.
        fs::write(
            tmp.path(),
            r#"{"font_family":"JetBrains Mono","font_size":18,"appearance":"Dark"}"#,
        )
        .unwrap();
        assert_eq!(
            load_reader_prefs(&tmp.path()),
            prefs(DEFAULT_FONT_FAMILY, 18, ReaderAppearance::Dark)
        );
    }

    #[test]
    fn position_fields_round_trip_through_the_sidecar() {
        let tmp = TempDir::new();
        let mut state = prefs("Georgia", 16, ReaderAppearance::Light);
        state.last_chapter = 3;
        state.last_scroll_offset = 512.5;
        save_reader_prefs(&tmp.path(), &state).unwrap();
        assert_eq!(load_reader_prefs(&tmp.path()), state);
    }

    #[test]
    fn positionless_sidecars_load_with_position_defaults() {
        // The exact shape the preferences ticket (#396) wrote: appearance
        // fields only, no position.
        let tmp = TempDir::new();
        fs::write(
            tmp.path(),
            r#"{"font_family":"Palatino","font_size":22,"appearance":"Sepia"}"#,
        )
        .unwrap();
        assert_eq!(
            load_reader_prefs(&tmp.path()),
            prefs("Palatino", 22, ReaderAppearance::Sepia)
        );
        let loaded = load_reader_prefs(&tmp.path());
        assert_eq!(loaded.last_chapter, 0);
        assert_eq!(loaded.last_scroll_offset, 0.0);
    }

    #[test]
    fn non_finite_or_negative_scroll_offsets_fall_back_to_zero() {
        for offset in [-120.0f32, f32::NAN, f32::INFINITY] {
            let loaded = prefs("Georgia", 16, ReaderAppearance::Light);
            let loaded = ReaderPreferences {
                last_scroll_offset: offset,
                ..loaded
            }
            .validated();
            assert_eq!(loaded.last_scroll_offset, 0.0, "offset {offset} clamps");
            assert_eq!(loaded.font_family, "Georgia", "other fields survive");
        }
        let ok = ReaderPreferences {
            last_scroll_offset: 740.25,
            ..prefs("Georgia", 16, ReaderAppearance::Light)
        }
        .validated();
        assert_eq!(ok.last_scroll_offset, 740.25, "finite offset stays");
    }

    #[test]
    fn clamp_restored_chapter_lands_in_the_resolved_list() {
        assert_eq!(clamp_restored_chapter(0, 5), 0);
        assert_eq!(clamp_restored_chapter(4, 5), 4, "in range stays");
        assert_eq!(clamp_restored_chapter(5, 5), 0, "one past clamps to first");
        assert_eq!(clamp_restored_chapter(99, 5), 0, "far past clamps to first");
        assert_eq!(clamp_restored_chapter(0, 0), 0, "empty book stays put");
    }

    #[test]
    fn failed_atomic_save_keeps_the_previous_file_intact() {
        let tmp = TempDir::new();
        let first = prefs("Georgia", 16, ReaderAppearance::Light);
        save_reader_prefs(&tmp.path(), &first).unwrap();

        // Make the directory read-only so the temp write fails; the rename
        // never happens and the previous sidecar stays untouched.
        let mut perms = fs::metadata(&tmp.0).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt as _;
        perms.set_mode(0o555);
        fs::set_permissions(&tmp.0, perms.clone()).unwrap();
        let second = prefs("Palatino", 22, ReaderAppearance::Dark);
        assert!(save_reader_prefs(&tmp.path(), &second).is_err());
        fs::set_permissions(&tmp.0, perms).unwrap();

        assert_eq!(
            load_reader_prefs(&tmp.path()),
            first,
            "previous file intact"
        );
    }

    #[test]
    fn sidecar_paths_are_stable_and_distinct_per_canonical_book() {
        let dir = TempDir::new().0.clone();
        let a = Path::new("/Users/reader/Books/one.epub");
        let b = Path::new("/Users/reader/Books/two.epub");
        let pa = sidecar_path(&dir, a);
        let pb = sidecar_path(&dir, b);
        assert_ne!(pa, pb);
        assert_eq!(pa, sidecar_path(&dir, a), "deterministic across calls");
        assert_eq!(pa.parent().unwrap(), dir.join("reader-prefs"));
        assert!(pa.extension().is_some_and(|e| e == "json"));
    }
}
