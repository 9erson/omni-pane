//! GPUI-free contextual tab toolbar descriptor (issue #254): one pure builder
//! maps a multi-view tab's kind, current mode and dirty flag to the toolbar a
//! pane renders — optional left-aligned tool buttons plus the optional
//! right-aligned neutral segmented Views group. UI layers translate the
//! descriptor's typed icons and actions into their own widget/command
//! vocabulary; the descriptor itself never touches GPUI.

/// The multi-view file formats that own a contextual toolbar.
/// Single-view tabs (images, PDFs, plain editors, directories, terminals,
/// browsers, large files, JSON tree) have no descriptor at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarViewKind {
    Markdown,
    Html,
    /// Plain-text MusicXML.
    Score,
    Word,
    Spreadsheet,
    Audio,
}

/// Toolbar-level action the consuming UI resolves to its own command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarAction {
    /// Unified save for the active tab (editor save or media save_edits).
    Save,
    /// Show the rendered Markdown preview.
    MarkdownPreview,
    /// Edit Markdown source in place (same tab/buffer identity).
    MarkdownEdit,
    MarkdownSplit,
    /// Toggle the Markdown outline and tasks drawer from the contextual toolbar.
    MarkdownToggleOutline,
    /// Toggle Split-mode heading tracking between source and preview.
    MarkdownToggleFollow,
    JsonSource,
    /// Show the rendered HTML page.
    HtmlPreview,
    /// Edit HTML source in place (same tab/buffer identity).
    HtmlEdit,
    HtmlSplit,
    /// Toggle the HTML heading outline drawer.
    HtmlToggleOutline,
    /// Show the engraved pages alone.
    ScorePreview,
    /// Edit the MusicXML text.
    ScoreEdit,
    ScoreSplit,
    /// Toggle Word document preview/edit.
    WordToggleEdit,
    /// Document formatting verbs, Edit mode only.
    WordBold,
    WordItalic,
    WordUnderline,
    WordStrikethrough,
    WordCycleHeading,
    WordToggleList,
    WordFind,
    WordAddParagraph,
    WordRemoveParagraph,
    WordNextCell,
    WordPreviousCell,
    WordClearCell,
    /// Toggle spreadsheet view/edit.
    SpreadsheetToggleEdit,
    /// Toggle audio play/edit.
    AudioToggleEdit,
    /// Run the current Python script (editor tabs on a `.py` path).
    RunPython,
    /// Pretty-print the active JSON document.
    FormatJson,
    /// Strip insignificant whitespace from the active JSON document.
    MinifyJson,
    /// Parse-check the active JSON document and report the outcome.
    ValidateJson,
    /// Show the live tree beside the active JSON editor.
    OpenJsonTree,
}

/// Lucide-equivalent icon identity, resolved by the UI layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarIcon {
    Save,
    Eye,
    Pencil,
    Play,
    FileText,
    Table,
    AudioLines,
    /// Pretty-print / reformat glyph.
    Format,
    /// Collapse-whitespace glyph.
    Minify,
    /// Parse-check glyph.
    Validate,
    /// Hierarchical tree glyph.
    Tree,
    /// Outline drawer toggle glyph.
    Outline,
    /// Split heading-follow toggle glyph.
    Follow,
    /// No glyph; the button shows its label alone.
    None,
}

/// A left-aligned tool button (currently: conditional Save in edit mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolbarButton {
    pub label: &'static str,
    pub icon: ToolbarIcon,
    pub action: ToolbarAction,
    pub tooltip: &'static str,
    pub enabled: bool,
}

/// One segmented Views option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewOption {
    pub label: &'static str,
    pub icon: ToolbarIcon,
    pub action: ToolbarAction,
    pub active: bool,
}

/// A contextual toolbar descriptor. Empty (no buttons, no Views group)
/// means the pane renders no toolbar at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabToolbar {
    left: Vec<ToolbarButton>,
    views: Option<Vec<ViewOption>>,
}

impl Default for TabToolbar {
    fn default() -> Self {
        Self::none()
    }
}

/// Runtime state controlling optional Markdown toolbar navigation buttons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarkdownToolbarState {
    pub has_outline: bool,
    pub outline_open: bool,
    pub split: bool,
    pub follow: bool,
}

impl TabToolbar {
    pub fn view_mode(mut self, preview: bool, split: bool) -> Self {
        if let Some(views) = self.views.as_mut().filter(|v| {
            v.len() == 3
                && matches!(
                    v[2].action,
                    ToolbarAction::MarkdownSplit
                        | ToolbarAction::HtmlSplit
                        | ToolbarAction::ScoreSplit
                )
        }) {
            views[0].active = preview;
            views[1].active = !preview && !split;
            views[2].active = split;
        }
        self
    }

    /// Append Markdown outline and Split heading-follow controls to the left
    /// side of a Markdown toolbar so navigation lives in chrome, never as raw
    /// text inside the rendered document.
    pub fn markdown_controls(mut self, state: MarkdownToolbarState) -> Self {
        if state.has_outline {
            self.left.push(ToolbarButton {
                label: if state.outline_open {
                    "Hide Outline"
                } else {
                    "Outline"
                },
                icon: ToolbarIcon::Outline,
                action: ToolbarAction::MarkdownToggleOutline,
                tooltip: if state.outline_open {
                    "Hide outline and tasks"
                } else {
                    "Show outline and tasks"
                },
                enabled: true,
            });
        }
        if state.split {
            self.left.push(ToolbarButton {
                label: if state.follow { "Unlink" } else { "Follow" },
                icon: ToolbarIcon::Follow,
                action: ToolbarAction::MarkdownToggleFollow,
                tooltip: if state.follow {
                    "Stop following active heading"
                } else {
                    "Follow active heading in preview"
                },
                enabled: true,
            });
        }
        self
    }

    /// Appends the structural document verbs to an Edit toolbar. Callers
    /// pass only documents whose classifier admits a save.
    pub fn document_structure(mut self, tables: bool) -> Self {
        if self
            .left
            .iter()
            .any(|b| b.action == ToolbarAction::WordBold)
        {
            self.left.extend(STRUCTURE_BUTTONS);
            if tables {
                self.left.extend(CELL_BUTTONS);
            }
        }
        self
    }

    /// Drops the formatting group from a copy-only document's Edit toolbar
    /// (#405): only an exported copy keeps formatting. Find stays — typed
    /// edits survive in a copy, and replacing is typed editing too.
    pub fn document_formatting(mut self, keeps: bool) -> Self {
        if !keeps {
            self.left.retain(|b| {
                !matches!(
                    b.action,
                    ToolbarAction::WordBold
                        | ToolbarAction::WordItalic
                        | ToolbarAction::WordUnderline
                        | ToolbarAction::WordStrikethrough
                        | ToolbarAction::WordCycleHeading
                        | ToolbarAction::WordToggleList
                )
            });
        }
        self
    }

    /// The HTML heading outline toggle, offered only when headings exist.
    pub fn html_outline(mut self, has_outline: bool, open: bool) -> Self {
        if has_outline {
            self.left.push(ToolbarButton {
                label: if open { "Hide Outline" } else { "Outline" },
                icon: ToolbarIcon::Outline,
                action: ToolbarAction::HtmlToggleOutline,
                tooltip: if open { "Hide outline" } else { "Show outline" },
                enabled: true,
            });
        }
        self
    }

    pub fn json_split(mut self, split: bool) -> Self {
        if split
            && let Some(button) = self
                .left
                .last_mut()
                .filter(|b| b.action == ToolbarAction::OpenJsonTree)
        {
            *button = ToolbarButton {
                label: "Source",
                icon: ToolbarIcon::FileText,
                action: ToolbarAction::JsonSource,
                tooltip: "Show JSON source only",
                enabled: true,
            };
        }
        self
    }

    pub const fn none() -> Self {
        Self {
            left: Vec::new(),
            views: None,
        }
    }

    /// True when the pane must render no toolbar row.
    pub fn is_empty(&self) -> bool {
        self.left.is_empty() && self.views.is_none()
    }

    pub fn left_buttons(&self) -> &[ToolbarButton] {
        &self.left
    }

    /// The right-aligned segmented Views group, `None` when the tab has a
    /// single view.
    pub fn views(&self) -> Option<&[ViewOption]> {
        self.views.as_deref()
    }
}

/// Build the contextual toolbar for a multi-view tab.
///
/// - Preview/plain mode: only the Views group, first segment active.
/// - Edit mode: the Views group with the edit segment active, plus the
///   left-aligned Save button (enabled only while there are unsaved edits).
pub fn build_tab_toolbar(kind: ToolbarViewKind, edit_mode: bool, dirty: bool) -> TabToolbar {
    let (view_label, view_icon, edit_label, edit_icon, toggle) = match kind {
        ToolbarViewKind::Markdown => (
            "Preview",
            ToolbarIcon::Eye,
            "Edit",
            ToolbarIcon::Pencil,
            ToolbarAction::MarkdownEdit,
        ),
        ToolbarViewKind::Html => (
            "Preview",
            ToolbarIcon::Eye,
            "Edit",
            ToolbarIcon::Pencil,
            ToolbarAction::HtmlEdit,
        ),
        ToolbarViewKind::Score => (
            "Preview",
            ToolbarIcon::Eye,
            "Edit",
            ToolbarIcon::Pencil,
            ToolbarAction::ScoreEdit,
        ),
        ToolbarViewKind::Word => (
            "Preview",
            ToolbarIcon::Eye,
            "Edit",
            ToolbarIcon::Pencil,
            ToolbarAction::WordToggleEdit,
        ),
        ToolbarViewKind::Spreadsheet => (
            "View",
            ToolbarIcon::Table,
            "Edit",
            ToolbarIcon::Pencil,
            ToolbarAction::SpreadsheetToggleEdit,
        ),
        ToolbarViewKind::Audio => (
            "Play",
            ToolbarIcon::Play,
            "Edit",
            ToolbarIcon::Pencil,
            ToolbarAction::AudioToggleEdit,
        ),
    };
    // The preview side of Markdown, HTML and scores is its own workspace
    // command, not a toggle; they also offer a Split segment.
    let (view_action, split) = match kind {
        ToolbarViewKind::Markdown => (
            ToolbarAction::MarkdownPreview,
            Some(ToolbarAction::MarkdownSplit),
        ),
        ToolbarViewKind::Html => (ToolbarAction::HtmlPreview, Some(ToolbarAction::HtmlSplit)),
        ToolbarViewKind::Score => (ToolbarAction::ScorePreview, Some(ToolbarAction::ScoreSplit)),
        _ => (toggle, None),
    };
    let mut views = vec![
        ViewOption {
            label: view_label,
            icon: view_icon,
            action: view_action,
            active: !edit_mode,
        },
        ViewOption {
            label: edit_label,
            icon: edit_icon,
            action: toggle,
            active: edit_mode,
        },
    ];
    if let Some(action) = split {
        views.push(ViewOption {
            label: "Split",
            icon: ToolbarIcon::FileText,
            action,
            active: false,
        });
    }
    let mut left = if edit_mode {
        vec![ToolbarButton {
            label: "Save",
            icon: ToolbarIcon::Save,
            action: ToolbarAction::Save,
            tooltip: "Save changes",
            enabled: dirty,
        }]
    } else {
        Vec::new()
    };
    if edit_mode && kind == ToolbarViewKind::Word {
        left.extend(DOCUMENT_BUTTONS);
    }
    TabToolbar {
        left,
        views: Some(views),
    }
}

const fn document_button(
    label: &'static str,
    action: ToolbarAction,
    tooltip: &'static str,
) -> ToolbarButton {
    ToolbarButton {
        label,
        icon: ToolbarIcon::None,
        action,
        tooltip,
        enabled: true,
    }
}

/// The document formatting group, in the order the registry lists it.
const DOCUMENT_BUTTONS: [ToolbarButton; 7] = [
    document_button("Bold", ToolbarAction::WordBold, "Bold"),
    document_button("Italic", ToolbarAction::WordItalic, "Italic"),
    document_button("Underline", ToolbarAction::WordUnderline, "Underline"),
    document_button(
        "Strikethrough",
        ToolbarAction::WordStrikethrough,
        "Strikethrough",
    ),
    document_button(
        "Heading",
        ToolbarAction::WordCycleHeading,
        "Cycle Heading Level",
    ),
    document_button("List", ToolbarAction::WordToggleList, "Toggle List"),
    document_button(
        "Find",
        ToolbarAction::WordFind,
        "Find and Replace in Document…",
    ),
];

const STRUCTURE_BUTTONS: [ToolbarButton; 2] = [
    document_button("Add ¶", ToolbarAction::WordAddParagraph, "Add Paragraph"),
    document_button(
        "Remove ¶",
        ToolbarAction::WordRemoveParagraph,
        "Remove Paragraph",
    ),
];

const CELL_BUTTONS: [ToolbarButton; 3] = [
    document_button("Next Cell", ToolbarAction::WordNextCell, "Next Table Cell"),
    document_button(
        "Previous Cell",
        ToolbarAction::WordPreviousCell,
        "Previous Table Cell",
    ),
    document_button(
        "Clear Cell",
        ToolbarAction::WordClearCell,
        "Clear Table Cell",
    ),
];

/// The Run toolbar for a Python editor tab (issue #340): one always-enabled
/// left-aligned Run item, no Views group.
///
/// Gating follows the language registry's path derivation and is
/// re-evaluated from the tab's *current* path on every render: only a
/// literal `.py` extension (case-insensitive) qualifies. Stub `.pyi` files
/// stay edit-only even though the registry maps them to the Python
/// language, and path-less untitled scratchpads stay chrome-free until
/// Save As renames them to a `.py` file — at which point the toolbar picks
/// the Run item up immediately, without reopening the tab.
pub fn python_editor_run_toolbar(path: Option<&std::path::Path>) -> Option<TabToolbar> {
    let is_script = path
        .and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("py"));
    is_script.then(|| TabToolbar {
        left: vec![ToolbarButton {
            label: "Run",
            icon: ToolbarIcon::Play,
            action: ToolbarAction::RunPython,
            tooltip: "Run this Python script in a terminal",
            enabled: true,
        }],
        views: None,
    })
}

/// JSON tools for file-backed documents and JSON-like scratch buffers.
pub fn json_editor_toolbar(
    path: Option<&std::path::Path>,
    sniffs_json: bool,
) -> Option<TabToolbar> {
    let is_json_file = path
        .and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    if !is_json_file && !(path.is_none() && sniffs_json) {
        return None;
    }
    let json_tools = [
        ToolbarButton {
            label: "Format",
            icon: ToolbarIcon::Format,
            action: ToolbarAction::FormatJson,
            tooltip: "Pretty-print this JSON document",
            enabled: true,
        },
        ToolbarButton {
            label: "Minify",
            icon: ToolbarIcon::Minify,
            action: ToolbarAction::MinifyJson,
            tooltip: "Strip insignificant whitespace from this JSON document",
            enabled: true,
        },
        ToolbarButton {
            label: "Validate",
            icon: ToolbarIcon::Validate,
            action: ToolbarAction::ValidateJson,
            tooltip: "Check this JSON document for syntax errors",
            enabled: true,
        },
    ];
    let mut left = json_tools.to_vec();
    left.push(ToolbarButton {
        label: "Tree",
        icon: ToolbarIcon::Tree,
        action: ToolbarAction::OpenJsonTree,
        tooltip: "Show JSON tree beside source",
        enabled: true,
    });
    Some(TabToolbar { left, views: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_preview_has_views_group_and_no_save() {
        let toolbar = build_tab_toolbar(ToolbarViewKind::Markdown, false, false);
        assert!(!toolbar.is_empty());
        assert!(toolbar.left_buttons().is_empty());
        let views = toolbar.views().expect("views group");
        assert_eq!(views.len(), 3);
        assert_eq!(views[2].action, ToolbarAction::MarkdownSplit);
        assert_eq!(views[0].label, "Preview");
        assert!(views[0].active);
        assert_eq!(views[0].action, ToolbarAction::MarkdownPreview);
        assert_eq!(views[1].label, "Edit");
        assert!(!views[1].active);
        assert_eq!(views[1].action, ToolbarAction::MarkdownEdit);
    }

    #[test]
    fn markdown_edit_mode_adds_save_gated_on_dirty() {
        let clean = build_tab_toolbar(ToolbarViewKind::Markdown, true, false);
        let left = clean.left_buttons();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].action, ToolbarAction::Save);
        assert!(!left[0].enabled, "clean buffer must disable Save");
        assert!(clean.views().expect("views")[1].active);

        let dirty = build_tab_toolbar(ToolbarViewKind::Markdown, true, true);
        assert!(dirty.left_buttons()[0].enabled);
    }

    #[test]
    fn markdown_controls_add_outline_and_split_follow_to_toolbar() {
        let bare = build_tab_toolbar(ToolbarViewKind::Markdown, false, false)
            .view_mode(true, false)
            .markdown_controls(MarkdownToolbarState {
                has_outline: false,
                outline_open: false,
                split: false,
                follow: true,
            });
        assert!(bare.left_buttons().is_empty());

        let preview = build_tab_toolbar(ToolbarViewKind::Markdown, false, false)
            .view_mode(true, false)
            .markdown_controls(MarkdownToolbarState {
                has_outline: true,
                outline_open: false,
                split: false,
                follow: true,
            });
        assert_eq!(preview.left_buttons().len(), 1);
        assert_eq!(
            preview.left_buttons()[0].action,
            ToolbarAction::MarkdownToggleOutline
        );
        assert_eq!(preview.left_buttons()[0].label, "Outline");

        let split = build_tab_toolbar(ToolbarViewKind::Markdown, true, false)
            .view_mode(false, true)
            .markdown_controls(MarkdownToolbarState {
                has_outline: true,
                outline_open: true,
                split: true,
                follow: true,
            });
        assert_eq!(split.left_buttons().len(), 3);
        assert_eq!(split.left_buttons()[0].action, ToolbarAction::Save);
        assert_eq!(split.left_buttons()[1].label, "Hide Outline");
        assert_eq!(split.left_buttons()[2].label, "Unlink");

        let unlinked = build_tab_toolbar(ToolbarViewKind::Markdown, true, false)
            .view_mode(false, true)
            .markdown_controls(MarkdownToolbarState {
                has_outline: false,
                outline_open: false,
                split: true,
                follow: false,
            });
        assert_eq!(unlinked.left_buttons().len(), 2);
        assert_eq!(unlinked.left_buttons()[1].label, "Follow");
    }

    #[test]
    fn a_score_switches_between_pages_source_and_split() {
        let toolbar = build_tab_toolbar(ToolbarViewKind::Score, true, true).view_mode(false, true);
        assert_eq!(toolbar.left_buttons()[0].action, ToolbarAction::Save);
        let views: Vec<_> = toolbar.views().unwrap().iter().collect();
        let shown: Vec<_> = views
            .iter()
            .map(|v| (v.label, v.action, v.active))
            .collect();
        assert_eq!(
            shown,
            [
                ("Preview", ToolbarAction::ScorePreview, false),
                ("Edit", ToolbarAction::ScoreEdit, false),
                ("Split", ToolbarAction::ScoreSplit, true),
            ]
        );
    }

    #[test]
    fn word_segments_are_preview_edit_with_toggle_actions() {
        for (edit_mode, active_index) in [(false, 0usize), (true, 1usize)] {
            let toolbar = build_tab_toolbar(ToolbarViewKind::Word, edit_mode, false);
            let views = toolbar.views().expect("views group");
            assert_eq!(views.len(), 2);
            assert_eq!(views[0].label, "Preview");
            assert_eq!(views[1].label, "Edit");
            for (ix, option) in views.iter().enumerate() {
                assert_eq!(option.action, ToolbarAction::WordToggleEdit);
                assert_eq!(option.active, ix == active_index);
            }
            assert_eq!(
                toolbar.left_buttons().is_empty(),
                !edit_mode,
                "Save only in edit mode"
            );
        }
    }

    #[test]
    fn spreadsheet_uses_view_label_and_save_edits_toggle() {
        let toolbar = build_tab_toolbar(ToolbarViewKind::Spreadsheet, true, true);
        let views = toolbar.views().expect("views group");
        assert_eq!(views[0].label, "View");
        assert_eq!(views[0].icon, ToolbarIcon::Table);
        assert_eq!(views[0].action, ToolbarAction::SpreadsheetToggleEdit);
        assert!(!views[0].active);
        assert!(views[1].active);
        assert_eq!(toolbar.left_buttons()[0].action, ToolbarAction::Save);
        assert!(toolbar.left_buttons()[0].enabled);
    }

    #[test]
    fn audio_uses_play_label_and_edit_segment() {
        let preview = build_tab_toolbar(ToolbarViewKind::Audio, false, false);
        let views = preview.views().expect("views group");
        assert_eq!(views[0].label, "Play");
        assert_eq!(views[0].icon, ToolbarIcon::Play);
        assert!(views[0].active);
        assert_eq!(views[1].label, "Edit");
        assert_eq!(views[1].action, ToolbarAction::AudioToggleEdit);
        assert!(preview.left_buttons().is_empty());

        let edit = build_tab_toolbar(ToolbarViewKind::Audio, true, false);
        let edit_views = edit.views().expect("views");
        assert!(!edit_views[0].active);
        assert!(edit_views[1].active);
        assert!(!edit.left_buttons()[0].enabled);
    }

    #[test]
    fn python_editor_run_toolbar_gates_on_py_extension() {
        let run = python_editor_run_toolbar(Some(std::path::Path::new("scripts/hello.py")))
            .expect("run toolbar");
        assert!(!run.is_empty());
        assert!(run.views().is_none(), "single-view editor: no Views group");
        let left = run.left_buttons();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].label, "Run");
        assert_eq!(left[0].icon, ToolbarIcon::Play);
        assert_eq!(left[0].action, ToolbarAction::RunPython);
        assert_eq!(left[0].tooltip, "Run this Python script in a terminal");
        assert!(left[0].enabled);

        // Case-insensitive match, but stub `.pyi` stays edit-only even
        // though the language registry maps it to Python.
        assert!(python_editor_run_toolbar(Some(std::path::Path::new("A.PY"))).is_some());
        assert!(python_editor_run_toolbar(Some(std::path::Path::new("stub.pyi"))).is_none());
        // Path-less scratchpads and non-Python files keep the empty descriptor.
        assert!(python_editor_run_toolbar(None).is_none());
        assert!(python_editor_run_toolbar(Some(std::path::Path::new("a.txt"))).is_none());
        // A directory literally named `x.py`-like extension on extension-less
        // paths: no extension at all means no Run item.
        assert!(python_editor_run_toolbar(Some(std::path::Path::new("Makefile"))).is_none());
    }

    #[test]
    fn json_editor_toolbar_gates_on_path_or_sniffed_scratchpad() {
        // File-backed `.json` (case-insensitive): Format, Minify, Validate
        // plus Tree — no Views group, every tool enabled.
        let file_backed =
            json_editor_toolbar(Some(std::path::Path::new("data/config.JSON")), false)
                .expect("file-backed toolbar");
        assert!(!file_backed.is_empty());
        assert!(file_backed.views().is_none(), "JSON has no Views group");
        let left = file_backed.left_buttons();
        assert_eq!(
            left.iter().map(|b| b.action).collect::<Vec<_>>(),
            [
                ToolbarAction::FormatJson,
                ToolbarAction::MinifyJson,
                ToolbarAction::ValidateJson,
                ToolbarAction::OpenJsonTree,
            ]
        );
        for button in left {
            assert!(button.enabled);
            assert!(!button.tooltip.is_empty());
        }
        assert_eq!(left[3].action, ToolbarAction::OpenJsonTree);

        // A non-JSON file never gets the toolbar, even if the content
        // would sniff as JSON.
        assert!(json_editor_toolbar(Some(std::path::Path::new("a.txt")), true).is_none());
        // A `.json`-extension path with non-sniffing content still
        // qualifies: the path is the truth for file-backed editors.
        assert!(json_editor_toolbar(Some(std::path::Path::new("data.json")), false).is_some());
        // Extension-less paths like `Makefile` and `.jsond`-style
        // near-misses stay chrome-free.
        assert!(json_editor_toolbar(Some(std::path::Path::new("Makefile")), false).is_none());
        assert!(json_editor_toolbar(Some(std::path::Path::new("notes.jsonl")), false).is_none());

        // A scratchpad shares the same in-memory tree.
        let scratchpad = json_editor_toolbar(None, true).expect("scratchpad toolbar");
        assert!(scratchpad.views().is_none());
        assert_eq!(
            scratchpad
                .left_buttons()
                .iter()
                .map(|b| b.action)
                .collect::<Vec<_>>(),
            [
                ToolbarAction::FormatJson,
                ToolbarAction::MinifyJson,
                ToolbarAction::ValidateJson,
                ToolbarAction::OpenJsonTree,
            ]
        );
        // A scratchpad whose content does not sniff as JSON stays
        // chrome-free.
        assert!(json_editor_toolbar(None, false).is_none());
    }

    #[test]
    fn empty_descriptor_exists_for_plain_tabs() {
        let none = TabToolbar::none();
        assert!(none.is_empty());
        assert!(none.left_buttons().is_empty());
        assert!(none.views().is_none());
        // The builder never produces an empty descriptor: only multi-view
        // kinds are accepted, and panes omit the call for plain tabs.
        for kind in [
            ToolbarViewKind::Markdown,
            ToolbarViewKind::Word,
            ToolbarViewKind::Spreadsheet,
            ToolbarViewKind::Audio,
        ] {
            assert!(!build_tab_toolbar(kind, false, false).is_empty());
            assert!(!build_tab_toolbar(kind, true, false).is_empty());
        }
    }
}
