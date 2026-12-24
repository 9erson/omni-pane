//! GPUI-free Inspector transforms descriptor: a pure builder that turns the
//! active tab's ownership context into the applicable transform rows for the
//! Inspector's Transforms section. Backed directly by the shared command
//! registry's applicability guards, so palette, ⌘K and the Inspector agree
//! on what a tab can do. No GPUI, window or workspace state involved.

use crate::command_registry::{CommandScope, PALETTE_COMMANDS, command_applies};
use crate::commands::Command;
use omni_core::Tab;
#[cfg(test)]
use omni_core::{MediaState, Resource};
use std::fs;
use std::path::Path;

/// Which collapsible Inspector section a header toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InspectorSection {
    Preview,
    Outline,
    Transforms,
    Metadata,
}

/// Per-window collapse state for the Inspector's four sections. Defaults
/// fully expanded; runtime-only — never persisted to the session store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InspectorSections {
    pub(crate) preview: bool,
    pub(crate) outline: bool,
    pub(crate) transforms: bool,
    pub(crate) metadata: bool,
}

impl Default for InspectorSections {
    fn default() -> Self {
        Self {
            preview: true,
            outline: true,
            transforms: true,
            metadata: true,
        }
    }
}

impl InspectorSections {
    /// Flip a section between collapsed and expanded, returning the new
    /// expanded flag.
    pub(crate) fn toggle(&mut self, section: InspectorSection) -> bool {
        let slot = match section {
            InspectorSection::Preview => &mut self.preview,
            InspectorSection::Outline => &mut self.outline,
            InspectorSection::Transforms => &mut self.transforms,
            InspectorSection::Metadata => &mut self.metadata,
        };
        *slot = !*slot;
        *slot
    }
}

/// #309: GPUI-free Inspector target resolution. The ephemeral Get Info
/// inspected-path override wins when set; once cleared, the Inspector
/// falls back cleanly to the active tab's path.
#[cfg(test)]
pub(crate) fn inspector_target<'a>(
    inspected_override: Option<&'a Path>,
    active_tab_path: Option<&'a Path>,
) -> Option<&'a Path> {
    inspected_override.or(active_tab_path)
}

/// #513: GPUI-free descriptor for the Inspector quick-actions row
/// (Show in Finder, Quick Look, Trash). Hidden for pathless scratchpads and
/// while a multi-selection summary replaces single-target content; disabled
/// when the resolved target no longer exists on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuickActionsState {
    pub(crate) target: std::path::PathBuf,
    pub(crate) enabled: bool,
}

pub(crate) fn quick_actions_state(
    inspected_override: Option<&Path>,
    active_tab_path: Option<&Path>,
    summary_active: bool,
) -> Option<QuickActionsState> {
    if summary_active {
        return None;
    }
    let target = inspected_override.or(active_tab_path)?;
    Some(QuickActionsState {
        target: target.to_path_buf(),
        enabled: fs::symlink_metadata(target).is_ok(),
    })
}

/// #331: one inspected item feeding the multi-selection summary card.
/// `bytes` is `None` when the item is unsized — a folder (size still
/// calculating, never aggregated) or an item whose metadata is unreadable.
pub(crate) struct SummaryEntry {
    pub(crate) is_dir: bool,
    pub(crate) bytes: Option<u64>,
}

/// Pure multi-selection summary projection (#331): GPUI-free, backed by
/// the shared omni-core byte formatter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MultiItemSummary {
    pub(crate) count: usize,
    pub(crate) files: usize,
    pub(crate) folders: usize,
    /// Combined size of the sized items only.
    pub(crate) total_bytes: u64,
    /// Items excluded from the total (unsized or still-calculating).
    pub(crate) excluded: usize,
}

impl MultiItemSummary {
    pub(crate) fn heading(&self) -> String {
        format!("{} items selected", self.count)
    }

    pub(crate) fn breakdown(&self) -> String {
        format!(
            "{} file{}, {} folder{}",
            self.files,
            if self.files == 1 { "" } else { "s" },
            self.folders,
            if self.folders == 1 { "" } else { "s" },
        )
    }

    pub(crate) fn total_label(&self) -> String {
        let total = omni_core::tab_footer::format_bytes(self.total_bytes);
        if self.excluded == 0 {
            format!("Total: {total}")
        } else {
            format!(
                "Total: {total} ({}/{}, {} item{} excluded)",
                self.count - self.excluded,
                self.count,
                self.excluded,
                if self.excluded == 1 { "" } else { "s" },
            )
        }
    }
}

/// #331: the summary card applies from two selected items up; below that
/// the Inspector keeps its standard single-item view.
pub(crate) fn inspector_multi_summary(entries: &[SummaryEntry]) -> Option<MultiItemSummary> {
    if entries.len() < 2 {
        return None;
    }
    let mut summary = MultiItemSummary {
        count: entries.len(),
        files: 0,
        folders: 0,
        total_bytes: 0,
        excluded: 0,
    };
    for entry in entries {
        if entry.is_dir {
            summary.folders += 1;
        } else {
            summary.files += 1;
        }
        match entry.bytes {
            Some(bytes) => summary.total_bytes += bytes,
            None => summary.excluded += 1,
        }
    }
    Some(summary)
}

/// Filesystem snapshot of a multi-selection into summary entries. Folders
/// and unreadable items are unsized (`None`); plain files report their
/// byte length.
pub(crate) fn summary_entries(
    paths: &[std::path::PathBuf],
) -> (Vec<SummaryEntry>, Vec<(String, String)>) {
    let mut kinds = std::collections::BTreeSet::new();
    let mut dates = Vec::new();
    let mut unreadable = 0;
    let mut modes = std::collections::BTreeSet::new();
    let entries = paths
        .iter()
        .map(|path| match fs::metadata(path) {
            Ok(meta) => {
                kinds.insert(if meta.is_dir() {
                    "Folder".into()
                } else {
                    path.extension()
                        .map(|s| s.to_string_lossy().to_uppercase())
                        .unwrap_or_else(|| "File".into())
                });
                modes.insert(if meta.permissions().readonly() {
                    "Read only"
                } else {
                    "Write bits set"
                });
                dates.extend(meta.modified());
                SummaryEntry {
                    is_dir: meta.is_dir(),
                    bytes: meta.is_file().then_some(meta.len()),
                }
            }
            Err(_) => {
                unreadable += 1;
                SummaryEntry {
                    is_dir: false,
                    bytes: None,
                }
            }
        })
        .collect();
    let mut rows = vec![(UNREADABLE_METADATA_LABEL.into(), unreadable.to_string())];
    if let Some(parent) = paths.first().and_then(|p| p.parent()) {
        rows.push((
            "Parent".into(),
            if paths.iter().all(|p| p.parent() == Some(parent)) {
                parent.display().to_string()
            } else {
                "Mixed".into()
            },
        ));
    }
    if let Some(kind) = kinds.first() {
        rows.push((
            "Kind".into(),
            if kinds.len() == 1 {
                kind.clone()
            } else {
                "Mixed".into()
            },
        ));
    }
    if let Some(mode) = modes.first() {
        rows.push((
            "Permissions".into(),
            if modes.len() == 1 {
                (*mode).into()
            } else {
                "Mixed".into()
            },
        ));
    }
    if let (Some(min), Some(max)) = (dates.iter().min(), dates.iter().max()) {
        if let (Some(first), Some(last)) = (local_time(*min), local_time(*max)) {
            rows.push((
                "Modified".into(),
                if first == last {
                    first
                } else {
                    format!("{first} – {last}")
                },
            ));
        }
    }
    (entries, rows)
}

/// Metadata rows for the multi-selection summary card, when active.
pub(crate) fn summary_rows(summary: &MultiItemSummary) -> Vec<(String, String)> {
    vec![
        (summary.heading(), String::new()),
        ("Files".to_string(), summary.files.to_string()),
        ("Folders".to_string(), summary.folders.to_string()),
        ("Combined Size".to_string(), summary.total_label()),
    ]
}

/// Reuse bounded magic-byte detection until the disk stamp changes.
#[derive(Default)]
pub(crate) struct DetectedKind {
    stamp: Option<(std::path::PathBuf, std::time::SystemTime, u64)>,
    rows: Vec<(String, String)>,
}

/// #517: Window-runtime cache for the Inspector's Folder Statistics card,
/// keyed on `(path, stamp, show_hidden_files)`. Never persisted.
#[derive(Default)]
pub(crate) struct InspectorFolderStatsCache {
    pub(crate) cached: Option<(
        (std::path::PathBuf, crate::file_watch::Stamp, bool),
        crate::files::FolderStats,
        Option<String>,
    )>,
    pub(crate) in_flight: Option<(std::path::PathBuf, crate::file_watch::Stamp, bool)>,
}

/// #518: Window-runtime cache for the Inspector's Git status rows (branch +
/// per-file state), keyed on `(path, stamp)`. `None` result is cached too so
/// paths outside any repository never re-run git on repaints. Never persisted.
#[derive(Default)]
pub(crate) struct InspectorGitCache {
    pub(crate) cached: Option<(
        (std::path::PathBuf, crate::file_watch::Stamp),
        Option<crate::files::InspectorGitInfo>,
    )>,
    pub(crate) in_flight: Option<(std::path::PathBuf, crate::file_watch::Stamp)>,
}

/// #523: Window-runtime cache for the Inspector's PDF first-page thumbnail,
/// keyed on `(path, stamp)` so external file changes refresh it while the
/// PDF tab's own page cache remains untouched. Never persisted.
#[derive(Default)]
pub(crate) struct InspectorPdfThumbCache {
    pub(crate) cached: Option<(
        (std::path::PathBuf, crate::file_watch::Stamp),
        std::sync::Arc<gpui::RenderImage>,
        String,
    )>,
    pub(crate) in_flight: Option<(std::path::PathBuf, crate::file_watch::Stamp)>,
}
impl DetectedKind {
    pub(crate) fn detect(&mut self, path: &Path) -> Vec<(String, String)> {
        let Ok(meta) = fs::metadata(path) else {
            return vec![];
        };
        if !meta.is_file() {
            return vec![];
        }
        let Ok(modified) = meta.modified() else {
            return vec![];
        };
        let stamp = (path.to_owned(), modified, meta.len());
        if self.stamp.as_ref() != Some(&stamp) {
            self.stamp = Some(stamp);
            self.rows = project_rows(path);
            let label = omni_core::viewer::sniff_file_kind(path);
            if label != omni_core::viewer::SNIFF_FALLBACK_LABEL {
                self.rows.insert(0, ("Detected type".into(), label.into()));
            }
            if (label == "Video" || omni_core::viewer::video_format_from_extension(path).is_some())
                && let Some(video_rows) = omni_core::pager::video::quick_metadata_rows(path)
            {
                if label == omni_core::viewer::SNIFF_FALLBACK_LABEL {
                    self.rows
                        .insert(0, ("Detected type".into(), "Video".into()));
                }
                self.rows.extend(video_rows);
            }
        }
        self.rows.clone()
    }
}

fn project_rows(path: &Path) -> Vec<(String, String)> {
    use std::io::Read;
    let mut rows = Vec::new();
    let Some(dir) = path.parent() else {
        return rows;
    };
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let filename = match ext.as_str() {
        "py" => {
            let resolved = omni_core::python_run::resolve_python(path);
            rows.push(("Interpreter".into(), resolved.interpreter));
            rows.push((
                "Environment".into(),
                match resolved.source {
                    omni_core::python_run::InterpreterSource::Path => "PATH".into(),
                    omni_core::python_run::InterpreterSource::Virtualenv(_) => {
                        "Virtual environment".into()
                    }
                },
            ));
            rows.push(("Run directory".into(), dir.display().to_string()));
            return rows;
        }
        "pyi" => {
            let pair = path.with_extension("py");
            if pair.is_file() {
                rows.push(("Implementation".into(), pair.display().to_string()));
            }
            return rows;
        }
        "rs" => "Cargo.toml",
        "ts" => "tsconfig.json",
        "js" => "package.json",
        _ => return rows,
    };
    let Some(config) = dir
        .ancestors()
        .take(32)
        .map(|p| p.join(filename))
        .find(|p| p.is_file())
    else {
        return rows;
    };
    rows.push((filename.into(), config.display().to_string()));
    if ext == "rs"
        && let Some(root) = config.parent()
        && let Ok(relative) = path.strip_prefix(root)
    {
        rows.push((
            "Package-relative source".into(),
            relative.display().to_string(),
        ));
    }
    let mut raw = String::new();
    let Ok(file) = fs::File::open(config) else {
        return rows;
    };
    if file.take(65537).read_to_string(&mut raw).is_err() || raw.len() > 65536 {
        return rows;
    }
    if ext == "rs" {
        if let Ok(manifest) = toml::from_str::<toml::Value>(&raw)
            && let Some(name) = manifest
                .get("package")
                .and_then(|v| v.get("name"))
                .and_then(|v| v.as_str())
        {
            rows.push(("Package".into(), name.into()));
        }
    } else if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
        for (label, key) in [
            ("Module kind", "/type"),
            ("Target", "/compilerOptions/target"),
            ("Module system", "/compilerOptions/module"),
        ] {
            if let Some(value) = json.pointer(key).and_then(|v| v.as_str()) {
                rows.push((label.into(), value.into()));
            }
        }
    }
    rows
}

/// #399: text emphasis class for one metadata row's cells. Pure presentation
/// tokens — rendering maps them to the active theme's colors (muted vs.
/// ambient foreground), so light and dark appearances each resolve a
/// readable hierarchy with no hardcoded colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MetadataTextClass {
    /// Quiet emphasis: the theme's muted foreground at the small meta size.
    QuietMeta,
    /// Strong emphasis: the theme's foreground at the Inspector's standard
    /// text size.
    StrongStandard,
}

/// #399: which anatomy one Inspector metadata row uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MetadataRowRole {
    /// A multi-selection summary heading — keeps its pre-#399 stacked style;
    /// only the rows below adopt the two-column anatomy.
    Heading,
    /// A failure notice (the unreadable-metadata count) — its value keeps
    /// the strong emphasis and is never truncated or hidden behind a
    /// tooltip, so the failure state stays fully visible.
    Notice,
    /// A standard key/value row.
    Standard,
}

/// Pure, GPUI-free style decision for one Inspector metadata row (#399).
/// Computed at the single metadata-row builder site in the workspace UI
/// assembly, so every Inspector surface inherits the same anatomy and
/// cannot drift per surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MetadataRowStyle {
    pub(crate) role: MetadataRowRole,
    pub(crate) label_class: MetadataTextClass,
    pub(crate) value_class: MetadataTextClass,
    /// The label ellipsizes inside its bounded column.
    pub(crate) label_truncates: bool,
    /// The value ellipsizes on one line within the remaining width.
    pub(crate) value_truncates: bool,
    /// #514: standard metadata values copy on click; headings and failure
    /// notices stay non-copyable so every Inspector surface agrees.
    pub(crate) copyable: bool,
    /// The full untruncated value text when a hover tooltip is warranted.
    pub(crate) tooltip_text: Option<String>,
}

/// #514: toast wording when clicking a copyable Inspector metadata value.
pub(crate) fn metadata_copy_toast(label: &str) -> String {
    format!("{label} copied")
}

/// Bounded width of the label column, in px. Fixed-capped so values keep
/// most of the row and long labels ellipsize instead of widening the row.
pub(crate) const METADATA_LABEL_COLUMN_PX: f32 = 96.0;

/// Char budget past which a value is assumed to ellipsize in a narrow
/// sidebar (value column ≈ sidebar width minus the bounded label column,
/// at the Inspector's standard text size) and carries a hover tooltip.
/// Approximation by design (GPUI-free): values are counted in scalars, so
/// wide glyphs (CJK ≈ 13px/char) can show a tooltip while fully fitting,
/// and a value that truncates in a very narrow sidebar under the budget
/// goes without one. Render-side truncation is unconditional, so the only
/// cost is tooltip accuracy.
const METADATA_VALUE_TRUNCATE_CHARS: usize = 24;

/// Label of the failure-notice row emitted by the multi-selection summary
/// (and classified by `is_failure_notice`); one shared literal so a wording
/// change can't silently demote the notice to a truncatable Standard row.
pub(crate) const UNREADABLE_METADATA_LABEL: &str = "Unreadable metadata";

/// Failure-notice rows whose values must never truncate or hide behind a
/// tooltip — failure states are not visually demoted. Their labels also
/// keep natural width: the fixed label column would ellipsize the failure's
/// meaning with no tooltip to recover it.
fn is_failure_notice(label: &str) -> bool {
    label == UNREADABLE_METADATA_LABEL
}

/// Resolves the #399 two-column row style for one metadata row: a quiet
/// muted small label in a bounded column and a strong full-size value
/// filling the rest, with a tooltip warranted exactly when the value is
/// expected to truncate. Heading rows (empty value) keep their current
/// style; failure notices stay fully visible.
pub(crate) fn metadata_row_style(label: &str, value: &str) -> MetadataRowStyle {
    let role = if value.is_empty() {
        MetadataRowRole::Heading
    } else if is_failure_notice(label) {
        MetadataRowRole::Notice
    } else {
        MetadataRowRole::Standard
    };
    let value_truncates =
        role == MetadataRowRole::Standard && value.chars().count() > METADATA_VALUE_TRUNCATE_CHARS;
    MetadataRowStyle {
        role,
        label_class: if role == MetadataRowRole::Heading {
            MetadataTextClass::StrongStandard
        } else {
            MetadataTextClass::QuietMeta
        },
        value_class: MetadataTextClass::StrongStandard,
        label_truncates: role == MetadataRowRole::Standard,
        value_truncates,
        copyable: role == MetadataRowRole::Standard,
        tooltip_text: value_truncates.then(|| value.to_string()),
    }
}

/// Filesystem metadata rows for an Inspector bound to an arbitrary path
/// via the Get Info override (#309). Pure std, no GPUI; missing paths
/// still produce the identity rows so the section never goes blank.
pub(crate) fn inspector_file_metadata(path: &Path) -> Vec<(String, String)> {
    let meta = fs::metadata(path);
    let mut rows = vec![
        (
            "Name".to_string(),
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
        ),
        (
            "Kind".to_string(),
            if meta.as_ref().is_ok_and(|m| m.is_dir()) {
                "Folder".to_string()
            } else {
                "File".to_string()
            },
        ),
    ];
    if let Some(len) = meta.as_ref().ok().filter(|m| m.is_file()).map(|m| m.len()) {
        rows.push(("Disk size".to_string(), format!("{} bytes", len)));
    }
    rows.push(("Path".to_string(), path.display().to_string()));
    if let Ok(meta) = meta {
        for (key, date) in [("Modified", meta.modified()), ("Created", meta.created())] {
            if let Some(value) = date.ok().and_then(local_time) {
                rows.push((key.into(), value));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            rows.push((
                "Permissions".into(),
                omni_core::finder_metadata::format_unix_mode(meta.mode()),
            ));
            rows.push(("Owner".into(), unix_owner_name(meta.uid())));
            rows.push(("Group".into(), unix_group_name(meta.gid())));
        }
        #[cfg(unix)]
        if let Ok(name) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) {
            // access checks the current user's permissions, including ACLs.
            rows.push((
                "Writable".into(),
                if unsafe { libc::access(name.as_ptr(), libc::W_OK) } == 0 {
                    "Yes"
                } else {
                    "No"
                }
                .into(),
            ));
            if meta.is_dir() {
                let mut space = std::mem::MaybeUninit::uninit();
                if unsafe { libc::statvfs(name.as_ptr(), space.as_mut_ptr()) } == 0 {
                    let space = unsafe { space.assume_init() };
                    rows.push((
                        "Available".into(),
                        omni_core::tab_footer::format_bytes(
                            (space.f_bavail as u64).saturating_mul(space.f_frsize as u64),
                        ),
                    ));
                }
                #[cfg(target_os = "macos")]
                {
                    let mut stat = std::mem::MaybeUninit::uninit();
                    if unsafe { libc::statfs(name.as_ptr(), stat.as_mut_ptr()) } == 0 {
                        let stat = unsafe { stat.assume_init() };
                        let mount = unsafe { std::ffi::CStr::from_ptr(stat.f_mntonname.as_ptr()) };
                        rows.push(("Volume".into(), mount.to_string_lossy().into_owned()));
                    }
                }
            }
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sh"))
            {
                rows.push((
                    "Executable".into(),
                    if unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0 {
                        "Yes"
                    } else {
                        "No"
                    }
                    .into(),
                ));
            }
        }
    }
    if let Ok(target) = fs::read_link(path) {
        rows.push(("Link destination".into(), target.display().to_string()));
    }
    let (tags, comment) = omni_core::finder_metadata::read_finder_xattrs(path);
    if !tags.is_empty() {
        rows.push(("Finder tags".into(), tags.join(", ")));
    }
    if let Some(comment) = comment {
        rows.push(("Finder comment".into(), comment));
    }
    rows
}

#[cfg(unix)]
fn unix_owner_name(uid: u32) -> String {
    // SAFETY: `getpwuid` returns a pointer to static libc storage or null;
    // we copy `pw_name` immediately before returning.
    unsafe {
        let pw = libc::getpwuid(uid);
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            return std::ffi::CStr::from_ptr((*pw).pw_name)
                .to_string_lossy()
                .into_owned();
        }
    }
    uid.to_string()
}

#[cfg(unix)]
fn unix_group_name(gid: u32) -> String {
    // SAFETY: `getgrgid` returns a pointer to static libc storage or null;
    // we copy `gr_name` immediately before returning.
    unsafe {
        let gr = libc::getgrgid(gid);
        if !gr.is_null() && !(*gr).gr_name.is_null() {
            return std::ffi::CStr::from_ptr((*gr).gr_name)
                .to_string_lossy()
                .into_owned();
        }
    }
    gid.to_string()
}

fn local_time(time: std::time::SystemTime) -> Option<String> {
    let seconds = time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as libc::time_t;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    let mut buf = [0u8; 64];
    unsafe {
        if libc::localtime_r(&seconds, tm.as_mut_ptr()).is_null() {
            return None;
        }
        let len = libc::strftime(
            buf.as_mut_ptr().cast(),
            buf.len(),
            c"%Y-%m-%d %H:%M".as_ptr(),
            tm.as_ptr(),
        );
        (len > 0).then(|| String::from_utf8_lossy(&buf[..len]).into_owned())
    }
}

#[cfg(test)]
mod sections_tests {
    use super::*;

    #[test]
    fn sections_default_fully_expanded_and_toggle_independently() {
        let mut s = InspectorSections::default();
        assert!(s.preview && s.outline && s.transforms && s.metadata);
        assert!(!s.toggle(InspectorSection::Outline));
        assert!(!s.outline);
        assert!(s.preview && s.transforms && s.metadata);
        assert!(s.toggle(InspectorSection::Outline));
        assert!(s.outline);
        assert!(!s.toggle(InspectorSection::Transforms));
        assert!(!s.transforms);
        assert!(
            s.preview && s.outline && s.metadata,
            "other sections untouched"
        );
        assert!(s.toggle(InspectorSection::Transforms));
        assert!(s.transforms);
    }
}

/// The applicable Inspector transform rows for the active tab, in registry
/// order: the 8 text transforms on any editor tab, the 3 JSON verbs added
/// on JSON editors (`.json` by path or JSON-sniffed content), the image
/// transform presets on Image tabs (`convert_preset_applies` per source
/// format, so no convert-to-self and no Compress on PNG) and the two PDF
/// export presets on PDF tabs, and audio copies and reports on Audio tabs.
/// Static raster and PDF buttons correspond to the presets from
/// `omni_core::media_transforms::presets_for`. An empty list for every
/// other tab kind hides the Transforms section entirely.
pub(crate) fn inspector_transforms(
    tab: Option<&Tab>,
    sniffed_json_language: Option<&str>,
    pathed_json_language: Option<&str>,
    active_path: Option<&Path>,
) -> Vec<(&'static str, Command)> {
    // JSON editors are recognized either by content sniffing (scratchpads)
    // or by the `.json` path, so a saved file keeps the verbs even when its
    // contents no longer sniff as JSON.
    let json = |lang: Option<&str>| lang == Some("json");
    let json_context = if json(sniffed_json_language) || json(pathed_json_language) {
        Some("json")
    } else {
        None
    };
    PALETTE_COMMANDS
        .iter()
        .filter(|spec| {
            matches!(
                spec.scope,
                CommandScope::Editor | CommandScope::JsonEditor | CommandScope::HtmlEditor
            ) && matches!(
                spec.command,
                Command::Export(_)
                    | Command::SortLines
                    | Command::DeduplicateLines
                    | Command::TrimTrailingWhitespace
                    | Command::Base64Encode
                    | Command::Base64Decode
                    | Command::UrlEncode
                    | Command::UrlDecode
                    | Command::ConvertTimestamp
                    | Command::FormatHtml
                    | Command::HtmlEntityEncode
                    | Command::HtmlEntityDecode
                    | Command::FormatJson
                    | Command::MinifyJson
                    | Command::CheckSchema
                    | Command::ValidateJson
            ) || matches!(spec.command,
                Command::Viewer(crate::viewer_commands::ViewerCommand::Image(image_cmd))
                    if image_cmd.preset().is_some()
            ) || matches!(
                spec.command,
                Command::Viewer(crate::viewer_commands::ViewerCommand::Pdf(
                    crate::viewer_commands::PdfCommand::ExportCurrentPageAsPng
                        | crate::viewer_commands::PdfCommand::ExportAllPagesAsPng
                        | crate::viewer_commands::PdfCommand::ExportPdf
                        | crate::viewer_commands::PdfCommand::ExportRotated
                        | crate::viewer_commands::PdfCommand::MergePdf
                        | crate::viewer_commands::PdfCommand::ExportPng
                        | crate::viewer_commands::PdfCommand::ExportJpeg
                        | crate::viewer_commands::PdfCommand::ExportText
                        | crate::viewer_commands::PdfCommand::ExportNotes
                        | crate::viewer_commands::PdfCommand::RecognizeText
                )) | Command::Viewer(crate::viewer_commands::ViewerCommand::Audio(
                    crate::viewer_commands::AudioCommand::EditWavCopy
                        | crate::viewer_commands::AudioCommand::ExportWav
                        | crate::viewer_commands::AudioCommand::ExportFlac
                        | crate::viewer_commands::AudioCommand::ExportAac
                        | crate::viewer_commands::AudioCommand::ExportMp3
                        | crate::viewer_commands::AudioCommand::ExportTags
                        | crate::viewer_commands::AudioCommand::CopyDetails
                ))
            )
        })
        .filter(|spec| {
            command_applies(
                tab,
                json_context,
                pathed_json_language,
                active_path,
                false,
                &[],
                &spec.command,
            )
        })
        .map(|spec| (spec.label, spec.command))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::ViewerKind;
    use omni_core::media_transforms::MediaPreset;
    use std::path::PathBuf;

    fn editor() -> Tab {
        Tab {
            resource: Resource::Editor(1),
            pinned: false,
            preview: false,
        }
    }

    fn media(path: &str, kind: ViewerKind) -> Tab {
        Tab {
            resource: Resource::Media {
                path: PathBuf::from(path),
                state: MediaState::for_kind(kind),
            },
            pinned: false,
            preview: false,
        }
    }

    const TEXT_TRANSFORMS: [&str; 12] = [
        "Sort Lines",
        "Deduplicate Lines",
        "Trim Trailing Whitespace",
        "Base64 Encode",
        "Base64 Decode",
        "URL Encode",
        "URL Decode",
        "Convert Timestamp",
        "Export Source as Markdown Code Block…",
        "Export Text with LF…",
        "Export Text with CRLF…",
        "Export Text as UTF-16 LE…",
    ];

    #[test]
    fn text_editor_tab_lists_exactly_the_eight_text_transforms() {
        let rows = inspector_transforms(Some(&editor()), Some("text"), Some("text"), None);
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(labels, TEXT_TRANSFORMS);
    }

    #[test]
    fn html_editor_adds_its_exports_and_format_after_the_text_transforms() {
        let rows = inspector_transforms(
            Some(&editor()),
            Some("text"),
            Some("html"),
            Some(Path::new("/tmp/page.HTM")),
        );
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            labels,
            [
                &TEXT_TRANSFORMS[..8],
                &["Export HTML as Plain Text…", "Export HTML as Markdown…"],
                &TEXT_TRANSFORMS[8..],
                &[
                    "Format HTML",
                    "Encode HTML Entities",
                    "Decode HTML Entities"
                ],
            ]
            .concat()
        );
    }

    #[test]
    fn json_sniffed_editor_adds_the_three_json_verbs_after_the_text_transforms() {
        let rows = inspector_transforms(Some(&editor()), Some("json"), Some("text"), None);
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            labels,
            [
                &TEXT_TRANSFORMS[..9],
                &[
                    "Export JSON Array as JSON Lines…",
                    "Export Records as CSV…",
                    "Export Records as TSV…",
                    "Export JSON as YAML…",
                    "Export JSON as TOML…"
                ],
                &TEXT_TRANSFORMS[9..],
                &[
                    "Validate Against Local JSON Schema…",
                    "Format JSON",
                    "Minify JSON",
                    "Validate JSON"
                ]
            ]
            .concat()
        );
    }

    #[test]
    fn path_backed_json_editor_gains_json_verbs_even_when_content_does_not_sniff_json() {
        let rows = inspector_transforms(
            Some(&editor()),
            Some("text"),
            Some("json"),
            Some(Path::new("/tmp/data.json")),
        );
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert!(labels.contains(&"Format JSON"));
        assert!(labels.contains(&"Minify JSON"));
        assert!(labels.contains(&"Validate JSON"));
        assert_eq!(labels.len(), TEXT_TRANSFORMS.len() + 9);
    }

    #[test]
    fn non_media_non_editor_tab_kinds_yield_an_empty_list() {
        let directory = Tab {
            resource: Resource::Directory(PathBuf::from("/tmp/src")),
            pinned: false,
            preview: false,
        };
        for tab in [
            media("/tmp/s.csv", ViewerKind::Sheet),
            media("/tmp/a.docx", ViewerKind::Doc),
            directory,
        ] {
            assert!(
                inspector_transforms(Some(&tab), Some("json"), Some("json"), None).is_empty(),
                "{:?} must hide Transforms entirely",
                tab.resource
            );
        }
        assert!(inspector_transforms(None, Some("json"), Some("json"), None).is_empty());
    }

    #[test]
    fn audio_exports_share_the_palette_commands() {
        use crate::viewer_commands::{AudioCommand, ViewerCommand};
        let tab = media("/tmp/a.mp3", ViewerKind::Audio);
        let rows = inspector_transforms(Some(&tab), None, None, None);
        assert!(rows.contains(&(
            "Edit a WAV Copy",
            Command::Viewer(ViewerCommand::Audio(AudioCommand::EditWavCopy))
        )));
        assert!(
            rows.iter()
                .all(|(_, command)| matches!(command, Command::Viewer(ViewerCommand::Audio(_))))
        );
    }

    #[test]
    fn png_tab_lists_exactly_the_applicable_presets_no_convert_to_self_no_compress() {
        let rows = inspector_transforms(
            Some(&media("/tmp/a.png", ViewerKind::Image)),
            None,
            None,
            None,
        );
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            labels,
            [
                "Convert to JPEG",
                "Convert to WebP",
                "Resize 50%",
                "Resize 25%",
                "Rotate 90° CW",
                "Rotate 90° CCW",
                "Rotate 180°",
                "Crop Center Square",
                "Strip Metadata Copy",
            ]
        );
    }

    #[test]
    fn jpeg_tab_adds_compress_and_omits_convert_to_jpeg() {
        let rows = inspector_transforms(
            Some(&media("/tmp/a.jpg", ViewerKind::Image)),
            None,
            None,
            None,
        );
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            labels,
            [
                "Convert to PNG",
                "Convert to WebP",
                "Resize 50%",
                "Resize 25%",
                "Rotate 90° CW",
                "Rotate 90° CCW",
                "Rotate 180°",
                "Crop Center Square",
                "Strip Metadata Copy",
                "Compress",
            ]
        );
    }

    #[test]
    fn heic_and_avif_tabs_list_cross_format_converts_only() {
        for path in ["/tmp/photo.heic", "/tmp/photo.heif", "/tmp/photo.avif"] {
            let rows =
                inspector_transforms(Some(&media(path, ViewerKind::Image)), None, None, None);
            let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
            assert_eq!(
                labels,
                ["Convert to PNG", "Convert to JPEG", "Convert to WebP"],
                "{path}"
            );
        }
    }

    #[test]
    fn non_raster_image_tabs_hide_transforms() {
        for path in ["/tmp/anim.gif", "/tmp/logo.svg"] {
            assert!(
                inspector_transforms(Some(&media(path, ViewerKind::Image)), None, None, None)
                    .is_empty(),
                "{path} must hide Transforms"
            );
        }
    }

    #[test]
    fn pdf_tab_lists_presets_and_configurable_exports() {
        let rows = inspector_transforms(
            Some(&media("/tmp/a.pdf", ViewerKind::Pdf)),
            None,
            None,
            None,
        );
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            labels,
            [
                "Export Current Page as PNG",
                "Export All Pages as PNG",
                "Export Page Range as PDF…",
                "Export Rotated PDF Copy…",
                "Merge PDF Copies…",
                "Export Page Range as PNG…",
                "Export Page Range as JPEG…",
                "Export PDF Text as TXT…",
                "Export PDF Annotations as Markdown…",
                "Review PDF OCR…",
            ]
        );
    }

    fn preset_command(preset: &MediaPreset) -> Command {
        use crate::viewer_commands::{ImageViewCommand, PdfCommand, ViewerCommand};
        match preset {
            MediaPreset::ConvertToPng => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::ConvertToPng))
            }
            MediaPreset::ConvertToJpeg => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::ConvertToJpeg))
            }
            MediaPreset::ConvertToWebP => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::ConvertToWebP))
            }
            MediaPreset::Resize50 => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::Resize50))
            }
            MediaPreset::Resize25 => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::Resize25))
            }
            MediaPreset::Rotate90Cw => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::Rotate90Cw))
            }
            MediaPreset::Rotate90Ccw => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::Rotate90Ccw))
            }
            MediaPreset::Rotate180 => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::Rotate180))
            }
            MediaPreset::CropSquare => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::CropSquare))
            }
            MediaPreset::StripMetadata => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::StripMetadata))
            }
            MediaPreset::Compress => {
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::Compress))
            }
            MediaPreset::ExportPageAsPng { .. } => {
                Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportCurrentPageAsPng))
            }
            MediaPreset::ExportAllPagesAsPng => {
                Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportAllPagesAsPng))
            }
        }
    }

    #[test]
    fn media_rows_agree_with_presets_for_one_to_one() {
        // Every registry-sourced media row maps to a preset `presets_for`
        // offers for the same source, and the counts match — the one
        // applicability truth for sidebar and palette.
        use omni_core::media_transforms::{MediaSource, SourceImageFormat, presets_for};
        let cases = [
            (
                media("/tmp/a.png", ViewerKind::Image),
                MediaSource::StaticRaster {
                    format: SourceImageFormat::Png,
                },
            ),
            (
                media("/tmp/a.jpg", ViewerKind::Image),
                MediaSource::StaticRaster {
                    format: SourceImageFormat::Jpeg,
                },
            ),
            (
                media("/tmp/a.pdf", ViewerKind::Pdf),
                MediaSource::Pdf { page_count: 3 },
            ),
        ];
        for (tab, source) in cases {
            let mut rows = inspector_transforms(Some(&tab), None, None, None);
            // Configurable PDF exports open the range editor, outside the one-click presets.
            if matches!(source, MediaSource::Pdf { .. }) {
                rows.retain(|(label, _)| !label.ends_with('…'));
            }
            let presets = presets_for(&source);
            assert_eq!(rows.len(), presets.len(), "{source:?}");
            for (_, cmd) in &rows {
                assert!(matches!(
                    cmd,
                    Command::Viewer(
                        crate::viewer_commands::ViewerCommand::Image(_)
                            | crate::viewer_commands::ViewerCommand::Pdf(_)
                    )
                ));
            }
            // The row commands are exactly the preset set, in preset
            // order (labels may differ per-preset; the registry's palette
            // label is the sidebar's truth).
            let expected: Vec<Command> = presets.iter().map(|p| preset_command(p)).collect();
            let got: Vec<Command> = rows.iter().map(|(_, c)| *c).collect();
            assert_eq!(got, expected, "{source:?}");
        }
    }

    #[test]
    fn plain_text_editor_with_json_language_context_never_lists_json_verbs() {
        // A non-JSON editor must not inherit JSON verbs even when the
        // sniffing context is present for some other tab.
        let rows = inspector_transforms(Some(&editor()), None, None, None);
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(labels, TEXT_TRANSFORMS);
    }

    /// #309: GPUI-free target resolution — the ephemeral Get Info override
    /// wins; once cleared, resolution falls back cleanly to the active tab.
    #[test]
    fn target_resolution_prefers_the_override_over_the_active_tab() {
        let o = Path::new("/tmp/selected.txt");
        let a = Path::new("/tmp/active.md");
        assert_eq!(inspector_target(Some(o), Some(a)), Some(o));
        assert_eq!(inspector_target(Some(o), None), Some(o));
    }

    #[test]
    fn target_resolution_falls_back_to_the_active_tab_once_cleared() {
        let a = Path::new("/tmp/active.md");
        assert_eq!(inspector_target(None, Some(a)), Some(a));
        assert_eq!(inspector_target(None, None), None);
    }

    fn entry(is_dir: bool, bytes: Option<u64>) -> SummaryEntry {
        SummaryEntry { is_dir, bytes }
    }

    #[test]
    fn multi_summary_below_two_items_is_suppressed() {
        assert_eq!(inspector_multi_summary(&[]), None);
        assert_eq!(inspector_multi_summary(&[entry(false, Some(10))]), None);
    }

    #[test]
    fn multi_summary_all_files_combines_sizes() {
        let s = inspector_multi_summary(&[entry(false, Some(100)), entry(false, Some(24))])
            .expect("2 files");
        assert_eq!(s.count, 2);
        assert_eq!(s.files, 2);
        assert_eq!(s.folders, 0);
        assert_eq!(s.total_bytes, 124);
        assert_eq!(s.excluded, 0);
    }

    #[test]
    fn multi_summary_all_folders_excludes_every_size() {
        let s = inspector_multi_summary(&[entry(true, None), entry(true, None), entry(true, None)])
            .expect("3 folders");
        assert_eq!(
            s,
            MultiItemSummary {
                count: 3,
                files: 0,
                folders: 3,
                total_bytes: 0,
                excluded: 3,
            }
        );
        assert!(s.total_label().contains("excluded"));
    }

    #[test]
    fn multi_summary_mixed_breakdown_and_totals() {
        let s = inspector_multi_summary(&[
            entry(false, Some(1024)),
            entry(true, None),
            entry(false, Some(1024)),
            entry(false, None),
        ])
        .expect("mixed 4");
        assert_eq!(s.count, 4);
        assert_eq!(s.files, 3);
        assert_eq!(s.folders, 1);
        assert_eq!(s.total_bytes, 2048);
        assert_eq!(s.excluded, 2);
        assert_eq!(s.heading(), "4 items selected");
        assert_eq!(s.breakdown(), "3 files, 1 folder");
    }

    #[test]
    fn multi_summary_labels_use_the_shared_byte_formatter() {
        let s = inspector_multi_summary(&[entry(false, Some(512)), entry(false, Some(512))])
            .expect("2 files");
        assert_eq!(s.total_label(), "Total: 1.0 KB");
        let s = inspector_multi_summary(&[entry(false, Some(5)), entry(false, None)])
            .expect("1 sized of 2");
        assert_eq!(s.total_label(), "Total: 5 B (1/2, 1 item excluded)");
    }

    #[test]
    fn summary_entries_snapshot_sizes_files_and_flags_folders() {
        let dir = std::env::temp_dir().join(format!("omni-summary-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        fs::write(&file, b"12345").unwrap();
        let (entries, rows) = summary_entries(&[file.clone(), dir.clone(), dir.join("gone.txt")]);
        assert!(rows.contains(&("Unreadable metadata".into(), "1".into())));
        assert!(rows.contains(&("Kind".into(), "Mixed".into())));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].is_dir, false);
        assert_eq!(entries[0].bytes, Some(5));
        assert_eq!(entries[1].is_dir, true);
        assert_eq!(entries[1].bytes, None, "folders are never aggregated");
        assert_eq!(entries[2].bytes, None, "missing items are unsized");
        assert_eq!(entries[2].is_dir, false);
        assert!(
            summary_rows(&inspector_multi_summary(&entries).unwrap())
                .iter()
                .any(|(l, _)| l == "Combined Size")
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn project_rows_read_only_small_local_configuration() {
        let dir = std::env::temp_dir().join(format!("omni-config-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("tsconfig.json"),
            r#"{"compilerOptions":{"target":"ES2022"}}"#,
        )
        .unwrap();
        assert!(
            project_rows(&dir.join("example.ts")).contains(&("Target".into(), "ES2022".into()))
        );
        fs::write(dir.join("tsconfig.json"), " ".repeat(65537)).unwrap();
        assert_eq!(project_rows(&dir.join("example.ts")).len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_metadata_rows_describe_the_bound_path() {
        let dir = std::env::temp_dir().join(format!("omni-inspector-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("info.txt");
        fs::write(&file, b"hello").unwrap();
        let labels: Vec<_> = inspector_file_metadata(&file)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(
            &labels[..5],
            ["Name", "Kind", "Disk size", "Path", "Modified"]
        );
        let rows = inspector_file_metadata(&file);
        assert_eq!(rows[0].1, "info.txt");
        assert_eq!(rows[1].1, "File");
        assert_eq!(rows[2].1, "5 bytes");
        assert!(rows[3].1.ends_with("info.txt"));
        assert!(!rows[4].1.is_empty());
        #[cfg(unix)]
        {
            let link = dir.join("linked.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            let rows = inspector_file_metadata(&link);
            assert!(rows.contains(&("Link destination".into(), file.display().to_string())));
            assert!(rows.iter().any(|(label, _)| label == "Writable"));
        }
        // Folders omit the Size row and report the Folder kind.
        let rows = inspector_file_metadata(&dir);
        assert_eq!(rows[1].1, "Folder");
        assert!(!rows.iter().any(|(l, _)| l == "Disk size"));
        // A missing path still yields identity rows (never blank).
        let missing = dir.join("gone.txt");
        let rows = inspector_file_metadata(&missing);
        assert_eq!(rows[0].1, "gone.txt");
        assert_eq!(rows[1].1, "File");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn standard_row_label_is_quiet_small_and_value_is_strong_standard() {
        let style = metadata_row_style("Path", "/tmp/notes.md");
        assert_eq!(style.role, MetadataRowRole::Standard);
        assert_eq!(style.label_class, MetadataTextClass::QuietMeta);
        assert_eq!(style.value_class, MetadataTextClass::StrongStandard);
        // Hierarchy is expressed purely in emphasis classes — no colors —
        // so light and dark themes each resolve a readable contrast pair.
        assert_ne!(style.label_class, style.value_class);
    }

    #[test]
    fn long_values_ellipsize_and_preserve_the_full_text_for_the_tooltip() {
        let long = "/Users/gerson/very/deeply/nested/library/project/folder/example.txt";
        let style = metadata_row_style("Path", long);
        assert!(style.value_truncates, "long values ellipsize on one line");
        assert_eq!(style.tooltip_text.as_deref(), Some(long));
    }

    #[test]
    fn a_tooltip_is_warranted_exactly_when_the_value_truncates() {
        for value in ["5 bytes", "", "Folder", "Video · H.264 · 1920×1080"] {
            let style = metadata_row_style("Kind", value);
            assert_eq!(
                style.tooltip_text.is_some(),
                style.value_truncates,
                "no tooltip for untruncated {value:?}"
            );
        }
        let style = metadata_row_style(
            "Path",
            "/usr/local/share/overly/long/path/that/certainly/ellipsizes",
        );
        assert!(style.value_truncates);
        assert!(style.tooltip_text.is_some());
    }

    #[test]
    fn long_labels_follow_the_same_truncation_policy() {
        let style = metadata_row_style("Package-relative source", "src/inspector.rs");
        assert!(style.label_truncates, "labels ellipsize in their column");
        assert_eq!(style.role, MetadataRowRole::Standard);
    }

    #[test]
    fn summary_heading_keeps_its_current_style_and_adopts_no_row_anatomy() {
        let style = metadata_row_style("3 items selected", "");
        assert_eq!(style.role, MetadataRowRole::Heading);
        // The heading is unchanged: strong full-size text, no truncation,
        // no tooltip — only the rows below adopt the two-column anatomy.
        assert_eq!(style.label_class, MetadataTextClass::StrongStandard);
        assert!(!style.label_truncates);
        assert!(!style.value_truncates);
        assert!(!style.copyable);
        assert_eq!(style.tooltip_text, None);
    }

    #[test]
    fn unreadable_metadata_notice_stays_fully_visible() {
        let style = metadata_row_style("Unreadable metadata", "2");
        assert_eq!(style.role, MetadataRowRole::Notice);
        // Failure states are not visually demoted: the value keeps the
        // strong emphasis and is never truncated or hidden behind a
        // tooltip, so the count is always fully readable.
        assert_eq!(style.value_class, MetadataTextClass::StrongStandard);
        assert!(!style.value_truncates);
        assert!(!style.copyable);
        assert_eq!(style.tooltip_text, None);
    }

    #[test]
    fn copyability_verdict_lives_in_row_style_descriptor() {
        assert!(metadata_row_style("Path", "/tmp/a.txt").copyable);
        assert!(metadata_row_style("SHA-256", "deadbeef").copyable);
        assert!(!metadata_row_style("3 items selected", "").copyable);
        assert!(!metadata_row_style(UNREADABLE_METADATA_LABEL, "2").copyable);
        assert_eq!(metadata_copy_toast("Path"), "Path copied");
    }

    #[cfg(unix)]
    #[test]
    fn file_metadata_includes_rwx_permissions_owner_and_group() {
        let dir = std::env::temp_dir().join(format!("omni-inspector-perm-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");
        fs::write(&file, b"hello").unwrap();
        let rows = inspector_file_metadata(&file);
        assert!(
            rows.iter()
                .any(|(k, v)| k == "Permissions" && v.contains('(') && v.len() >= 15),
            "expected rwx permissions row: {rows:?}"
        );
        assert!(rows.iter().any(|(k, v)| k == "Owner" && !v.is_empty()));
        assert!(rows.iter().any(|(k, v)| k == "Group" && !v.is_empty()));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn detected_kind_includes_bounded_video_metadata() {
        let dir = std::env::temp_dir().join(format!("omni-inspector-video-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mp4 = dir.join("clip.mp4");
        fs::write(&mp4, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isomiso2").unwrap();
        let mut kind = DetectedKind::default();
        let rows = kind.detect(&mp4);
        assert!(rows.contains(&("Detected type".into(), "Video".into())));
        assert!(
            rows.iter()
                .any(|(k, v)| k == "Container" && v.contains("MP4"))
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn quick_actions_hide_for_scratchpads_and_disable_for_vanished_targets() {
        assert_eq!(quick_actions_state(None, None, false), None);
        let dir = std::env::temp_dir().join(format!("omni-inspector-qa-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let active = dir.join("active.txt");
        let override_path = dir.join("override.txt");
        fs::write(&active, b"a").unwrap();
        fs::write(&override_path, b"b").unwrap();

        // Active tab target resolves enabled.
        let state = quick_actions_state(None, Some(&active), false).unwrap();
        assert_eq!(state.target, active);
        assert!(state.enabled);

        // Inspected override wins over active tab.
        let state = quick_actions_state(Some(&override_path), Some(&active), false).unwrap();
        assert_eq!(state.target, override_path);
        assert!(state.enabled);

        // Multi-selection summary hides single-target quick actions.
        assert_eq!(
            quick_actions_state(Some(&override_path), Some(&active), true),
            None
        );

        // Vanished target stays resolved but disables buttons.
        fs::remove_file(&override_path).unwrap();
        let state = quick_actions_state(Some(&override_path), Some(&active), false).unwrap();
        assert_eq!(state.target, override_path);
        assert!(!state.enabled);
        fs::remove_dir_all(&dir).ok();
    }
}
