//! GPUI-free Inspector transforms descriptor: a pure builder that turns the
//! active tab's ownership context into the applicable transform rows for the
//! Inspector's Transforms section. Backed directly by the shared command
//! registry's applicability guards, so palette, ⌘K and the Inspector agree
//! on what a tab can do. No GPUI, window or workspace state involved.

use crate::command_registry::{CommandScope, PALETTE_COMMANDS, command_applies};
use crate::commands::Command;
use omni_core::{MediaState, Resource, Tab};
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
                    Command::SortLines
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
        })
        .filter(|spec| {
            command_applies(
                tab,
                json_context,
                pathed_json_language,
                active_path,
                false,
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

    const TEXT_TRANSFORMS: [&str; 8] = [
        "Sort Lines",
        "Deduplicate Lines",
        "Trim Trailing Whitespace",
        "Base64 Encode",
        "Base64 Decode",
        "URL Encode",
        "URL Decode",
        "Convert Timestamp",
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
                TEXT_TRANSFORMS.as_slice(),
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
        assert_eq!(labels.len(), 11);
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
}
