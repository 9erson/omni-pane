//! Scores, both the engraved pages and the MusicXML being edited beside them.

use super::ToolbarDecl;
use super::text::{HISTORY, SAVE, TRANSFORM, source_views};
use crate::commands::Command;

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    history: HISTORY,
    groups: &[TRANSFORM],
    save: SAVE,
    views: &source_views(
        Command::PreviewScore,
        Command::EditScoreSource,
        Command::SplitScore,
    ),
    ..ToolbarDecl::NONE
};
