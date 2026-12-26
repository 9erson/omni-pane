//! Text and code, Markdown and HTML documents.

use gpui_kit_assets::IconName;
use omni_core::{Id, Resource};

use super::{
    Group, Place, Row, SaveRow, ToolbarDecl, ToolbarLive, ViewPlace, row, save_changes, save_copy,
    tool,
};
use crate::Workspace;
use crate::commands::Command;

pub(super) const HISTORY: Option<[Command; 2]> = Some([Command::Undo, Command::Redo]);

pub(super) const SAVE: &[SaveRow] = &[save_changes(Command::Save), save_copy(Command::SaveAs)];

/// What rewrites a text buffer.
pub(super) const TRANSFORM: Group = Group {
    id: "transform",
    label: "Transform",
    icon: IconName::WandSparkles,
    edit_only: true,
    rows: &[
        row(Command::SortLines),
        row(Command::DeduplicateLines),
        row(Command::TrimTrailingWhitespace),
        Row::Separator,
        row(Command::Base64Encode),
        row(Command::Base64Decode),
        row(Command::UrlEncode),
        row(Command::UrlDecode),
        Row::Separator,
        row(Command::ConvertTimestamp),
        Row::Separator,
        row(Command::FormatHtml),
        row(Command::HtmlEntityEncode),
        row(Command::HtmlEntityDecode),
        Row::Separator,
        row(Command::CheckSchema),
    ],
};

/// #733: the one wrap control every text toolbar carries. A toggle whose
/// on-state comes from the tab's own runtime wrap state; on tabs with a view
/// switch it shows in Edit and Split only.
pub(super) const WRAP: Place = tool(Command::ToggleWordWrap, IconName::TextWrap)
    .toggle()
    .edit_only();

const TOOLS: &[Place] = &[
    WRAP,
    tool(Command::RunPythonScript, IconName::Play),
    tool(Command::FormatJson, IconName::Braces),
    tool(Command::MinifyJson, IconName::Minimize2),
    tool(Command::ValidateJson, IconName::CircleCheck),
    tool(Command::ShowJsonTree, IconName::ListTree).off_with(Command::EditJsonSource),
];

pub(crate) static TEXT: ToolbarDecl = ToolbarDecl {
    history: HISTORY,
    tools: TOOLS,
    groups: &[TRANSFORM],
    convert: Some(&[]),
    save: SAVE,
    views: &[],
};

pub(crate) static MARKDOWN: ToolbarDecl = ToolbarDecl {
    tools: &[
        WRAP,
        tool(Command::ToggleMarkdownOutline, IconName::TableOfContents).toggle(),
        tool(Command::ToggleMarkdownFollow, IconName::Link2).toggle(),
    ],
    views: &source_views(
        Command::PreviewMarkdown,
        Command::EditMarkdownSource,
        Command::SplitMarkdown,
    ),
    ..TEXT_BASE
};

pub(crate) static HTML: ToolbarDecl = ToolbarDecl {
    tools: &[
        WRAP,
        tool(Command::ToggleHtmlOutline, IconName::TableOfContents).toggle(),
    ],
    views: &source_views(
        Command::PreviewHtml,
        Command::EditHtmlSource,
        Command::SplitHtml,
    ),
    ..TEXT_BASE
};

const TEXT_BASE: ToolbarDecl = ToolbarDecl {
    history: HISTORY,
    groups: &[TRANSFORM],
    convert: Some(&[]),
    save: SAVE,
    ..ToolbarDecl::NONE
};

/// #771: a scratch tab whose text is not recognized as JSON holds only the
/// wrap control. Recognition brings the full TEXT bar, wrap state kept.
pub(crate) static SCRATCH: ToolbarDecl = ToolbarDecl {
    tools: &[WRAP],
    ..ToolbarDecl::NONE
};

/// Preview, Edit and Split.
pub(super) const fn source_views(
    preview: Command,
    edit: Command,
    split: Command,
) -> [ViewPlace; 3] {
    [
        ViewPlace {
            label: "Preview",
            icon: IconName::Eye,
            command: preview,
        },
        ViewPlace {
            label: "Edit",
            icon: IconName::Pencil,
            command: edit,
        },
        ViewPlace {
            label: "Split",
            icon: IconName::Columns2,
            command: split,
        },
    ]
}

/// The toolbar state of an editor document. A scratch tab holds only the
/// wrap control until its content is recognized as JSON (#771).
pub(super) fn live(workspace: &Workspace, tab: Id, cx: &gpui::App) -> Option<ToolbarLive> {
    let Some(Resource::Editor(doc)) = workspace.state.tab(tab).map(|t| &t.resource) else {
        return None;
    };
    let path = workspace.path(tab);
    let preview = workspace.preview_only(tab);
    let mut active = Vec::new();
    // #733: the tab's own runtime wrap state drives the toggle's on-state.
    if workspace.tab_wrapped(tab) {
        active.push(Command::ToggleWordWrap);
    }
    let mut rows = Vec::new();
    let (decl, split) = if let Some((_, split)) = workspace.score_mode(tab) {
        if let Some(score) = workspace.score_view(tab) {
            rows.push((super::score::PARTS_ID, score.read(cx).part_toolbar_rows()));
        }
        (&super::score::DECL, split)
    } else if path.is_some_and(|p| omni_core::viewer::is_html_path(p)) {
        if workspace.html_outline_state(tab).1 {
            active.push(Command::ToggleHtmlOutline);
        }
        (&HTML, workspace.html_split(tab))
    } else if path.is_some_and(|p| omni_core::viewer::markdown_format_from_extension(p).is_some()) {
        let state = workspace.markdown_toolbar_state(tab);
        if state.outline_open {
            active.push(Command::ToggleMarkdownOutline);
        }
        if state.follow {
            active.push(Command::ToggleMarkdownFollow);
        }
        (&MARKDOWN, state.split)
    } else if path.is_none() && workspace.json_gate_languages(*doc).0 != "json" {
        // #771: a scratch tab whose text is not recognized as JSON.
        (&SCRATCH, false)
    } else {
        if workspace.json_split(tab) {
            active.push(Command::ShowJsonTree);
        }
        (&TEXT, false)
    };
    let buffer = workspace.buffers.get(*doc);
    Some(ToolbarLive {
        editing: !preview,
        can_undo: buffer.is_some_and(|b| b.can_undo()),
        can_redo: buffer.is_some_and(|b| b.can_redo()),
        view: match (preview, split) {
            (true, _) => 0,
            (_, true) => 2,
            _ => 1,
        },
        active,
        rows,
        ..ToolbarLive::new(decl)
    })
}
