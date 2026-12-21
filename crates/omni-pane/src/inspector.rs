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
/// on JSON editors (`.json` by path or JSON-sniffed content), and an empty
/// list for every other tab kind — the Transforms section hides entirely
/// when this is empty.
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
    fn non_editor_tab_kinds_yield_an_empty_list() {
        let image = media("/tmp/a.png", ViewerKind::Image);
        let directory = Tab {
            resource: Resource::Directory(PathBuf::from("/tmp/src")),
            pinned: false,
            preview: false,
        };
        for tab in [
            image,
            media("/tmp/a.pdf", ViewerKind::Pdf),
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
    fn plain_text_editor_with_json_language_context_never_lists_json_verbs() {
        // A non-JSON editor must not inherit JSON verbs even when the
        // sniffing context is present for some other tab.
        let rows = inspector_transforms(Some(&editor()), None, None, None);
        let labels: Vec<_> = rows.iter().map(|(l, _)| *l).collect();
        assert_eq!(labels, TEXT_TRANSFORMS);
    }
}
