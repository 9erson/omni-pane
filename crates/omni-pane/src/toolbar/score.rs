//! Scores, both the engraved pages and the MusicXML being edited beside them (#728).

use gpui_kit_assets::IconName;

use super::text::{HISTORY, SAVE, TRANSFORM, source_views};
use super::{Group, Row, ToolbarDecl, row};
use crate::commands::Command;

pub(crate) const PARTS_ID: &str = "parts";

/// These four commands stay in File > Export as well; they are an explicit
/// exception to the no-exports-in-toolbar rule (#728).
const TRANSPOSE_VOICES: Group = Group {
    id: "transpose-voices",
    label: "Transpose & Voices",
    icon: IconName::WandSparkles,
    edit_only: false,
    rows: &[
        row(Command::TransposeScore),
        row(Command::ExtractScorePart),
        Row::Separator,
        row(Command::ExplodeScore),
        row(Command::ImplodeScore),
    ],
};

const PARTS: Group = Group {
    id: PARTS_ID,
    label: "Parts",
    icon: IconName::List,
    edit_only: false,
    rows: &[],
};

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    history: HISTORY,
    groups: &[TRANSPOSE_VOICES, PARTS, TRANSFORM],
    save: SAVE,
    views: &source_views(
        Command::PreviewScore,
        Command::EditScoreSource,
        Command::SplitScore,
    ),
    ..ToolbarDecl::NONE
};

/// A packed `.mxl` score has no editable MusicXML source or view switch.
pub(crate) static PACKED: ToolbarDecl = ToolbarDecl {
    groups: &[TRANSPOSE_VOICES, PARTS],
    ..ToolbarDecl::NONE
};

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::TestAppContext;
    use omni_core::tab_toolbar::GroupRow;

    use crate::command_offer_test::{folder, open};
    use crate::commands::Command;
    use crate::score_test::{SCORE, packed};

    fn settle(cx: &mut TestAppContext) {
        for _ in 0..30 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui::test]
    fn score_toolbar_has_transpose_voices_and_parts_and_inspector_drops_toggles(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = folder(
            "score-tb",
            &[("hymn.musicxml", SCORE.as_bytes()), ("hymn.mxl", &packed())],
        );

        for name in ["hymn.musicxml", "hymn.mxl"] {
            let h = open(cx, vec![dir.join(name)]);
            settle(cx);
            let toolbar = h.toolbar(cx).expect("score toolbar");
            let group = toolbar
                .group("transpose-voices")
                .expect("Transpose & Voices group");
            assert_eq!(group.label, "Transpose & Voices");
            let commands: Vec<_> = group
                .rows()
                .iter()
                .filter_map(|row| match row {
                    GroupRow::Tool(tool) => Some(tool.command),
                    GroupRow::Separator => None,
                })
                .collect();
            assert_eq!(
                commands,
                [
                    Command::TransposeScore,
                    Command::ExtractScorePart,
                    Command::ExplodeScore,
                    Command::ImplodeScore,
                ],
                "{name}"
            );
            h.assert_toolbar_agrees(cx);

            // Packed .mxl has no source view switch.
            if name.ends_with(".mxl") {
                assert!(toolbar.views.is_empty());
            } else {
                assert_eq!(toolbar.views.len(), 3);
            }
        }
    }
}
