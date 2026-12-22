//! GPUI-free Inspector transforms descriptor: a pure builder that turns the
//! active tab's ownership context into the applicable transform rows for the
//! Inspector's Transforms section. Backed directly by the shared command
//! registry's applicability guards, so palette, ⌘K and the Inspector agree
//! on what a tab can do. No GPUI, window or workspace state involved.

use crate::command_registry::{CommandScope, PALETTE_COMMANDS, command_applies};
use crate::commands::Command;
use omni_core::{MediaState, Resource, Tab};
use std::fs;
use std::path::Path;

/// Which collapsible Inspector section a header toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InspectorSection {
    Preview,
    Transforms,
    Metadata,
}

/// Per-window collapse state for the Inspector's three sections. Defaults
/// fully expanded; runtime-only — never persisted to the session store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InspectorSections {
    pub(crate) preview: bool,
    pub(crate) transforms: bool,
    pub(crate) metadata: bool,
}

impl Default for InspectorSections {
    fn default() -> Self {
        Self {
            preview: true,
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
pub(crate) fn inspector_target<'a>(
    inspected_override: Option<&'a Path>,
    active_tab_path: Option<&'a Path>,
) -> Option<&'a Path> {
    inspected_override.or(active_tab_path)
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
pub(crate) fn summary_entries(paths: &[std::path::PathBuf]) -> Vec<SummaryEntry> {
    paths
        .iter()
        .map(|path| match fs::metadata(path) {
            Ok(meta) => SummaryEntry {
                is_dir: meta.is_dir(),
                bytes: meta.is_file().then_some(meta.len()),
            },
            Err(_) => SummaryEntry {
                is_dir: false,
                bytes: None,
            },
        })
        .collect()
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
        rows.push(("Size".to_string(), format!("{} bytes", len)));
    }
    rows.push(("Path".to_string(), path.display().to_string()));
    if let Some(modified) = meta.as_ref().ok().and_then(|m| m.modified().ok()) {
        let seconds = modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as libc::time_t;
        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
        let mut buf = [0u8; 64];
        unsafe {
            if !libc::localtime_r(&seconds, tm.as_mut_ptr()).is_null() {
                let len = libc::strftime(
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    c"%Y-%m-%d %H:%M".as_ptr(),
                    tm.as_mut_ptr(),
                );
                if len > 0 {
                    rows.push((
                        "Modified".to_string(),
                        std::str::from_utf8(&buf[..len as usize])
                            .unwrap_or_default()
                            .to_string(),
                    ));
                }
            }
        }
    }
    rows
}

#[cfg(test)]
mod sections_tests {
    use super::*;

    #[test]
    fn sections_default_fully_expanded_and_toggle_independently() {
        let mut s = InspectorSections::default();
        assert!(s.preview && s.transforms && s.metadata);
        assert!(!s.toggle(InspectorSection::Transforms));
        assert!(!s.transforms);
        assert!(s.preview && s.metadata, "other sections untouched");
        assert!(s.toggle(InspectorSection::Transforms));
        assert!(s.transforms);
    }
}

/// The applicable Inspector transform rows for the active tab, in registry
/// order: the 8 text transforms on any editor tab, the 3 JSON verbs added
/// on JSON editors (`.json` by path or JSON-sniffed content), the image
/// transform presets on Image tabs (`convert_preset_applies` per source
/// format, so no convert-to-self and no Compress on PNG) and the two PDF
/// export presets on PDF tabs — one button per media preset from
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
            matches!(spec.scope, CommandScope::Editor | CommandScope::JsonEditor)
                && matches!(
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
                        | Command::FormatJson
                        | Command::MinifyJson
                        | Command::ValidateJson
                )
                || matches!(
                    spec.command,
                    Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                        crate::viewer_commands::ImageViewCommand::ConvertToPng
                            | crate::viewer_commands::ImageViewCommand::ConvertToJpeg
                            | crate::viewer_commands::ImageViewCommand::ConvertToWebP
                            | crate::viewer_commands::ImageViewCommand::Resize50
                            | crate::viewer_commands::ImageViewCommand::Resize25
                            | crate::viewer_commands::ImageViewCommand::Compress
                    )) | Command::Viewer(crate::viewer_commands::ViewerCommand::Pdf(
                        crate::viewer_commands::PdfCommand::ExportCurrentPageAsPng
                            | crate::viewer_commands::PdfCommand::ExportAllPagesAsPng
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
                &["Format JSON", "Minify JSON", "Validate JSON"]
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
        assert_eq!(labels.len(), TEXT_TRANSFORMS.len() + 8);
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
            media("/tmp/a.mp3", ViewerKind::Audio),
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
                "Resize 25%"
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
                "Compress"
            ]
        );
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
    fn pdf_tab_lists_exactly_the_two_export_presets() {
        let rows = inspector_transforms(
            Some(&media("/tmp/a.pdf", ViewerKind::Pdf)),
            None,
            None,
            None,
        );
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            labels,
            ["Export Current Page as PNG", "Export All Pages as PNG"]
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
            let rows = inspector_transforms(Some(&tab), None, None, None);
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
        let entries = summary_entries(&[file.clone(), dir.clone(), dir.join("gone.txt")]);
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
    fn file_metadata_rows_describe_the_bound_path() {
        let dir = std::env::temp_dir().join(format!("omni-inspector-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("info.txt");
        fs::write(&file, b"hello").unwrap();
        let labels: Vec<_> = inspector_file_metadata(&file)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(labels, ["Name", "Kind", "Size", "Path", "Modified"]);
        let rows = inspector_file_metadata(&file);
        assert_eq!(rows[0].1, "info.txt");
        assert_eq!(rows[1].1, "File");
        assert_eq!(rows[2].1, "5 bytes");
        assert!(rows[3].1.ends_with("info.txt"));
        assert!(!rows[4].1.is_empty());
        // Folders omit the Size row and report the Folder kind.
        let rows = inspector_file_metadata(&dir);
        assert_eq!(rows[1].1, "Folder");
        assert!(!rows.iter().any(|(l, _)| l == "Size"));
        // A missing path still yields identity rows (never blank).
        let missing = dir.join("gone.txt");
        let rows = inspector_file_metadata(&missing);
        assert_eq!(rows[0].1, "gone.txt");
        assert_eq!(rows[1].1, "File");
        fs::remove_dir_all(&dir).ok();
    }
}
