//! The Convert menu, last among the groups on every type that has it (#716).

use gpui_kit_assets::IconName;

use super::{Row, row};
use crate::commands::Command;

pub(super) const ID: &str = "convert";
pub(super) const LABEL: &str = "Convert";
pub(super) const ICON: IconName = IconName::ArrowRightLeft;

/// The whole-file commands every type shares. The gate leaves out those that
/// don't apply; a declaration adds its own after them, and the user's presets
/// and pipelines come last.
pub(super) const ROWS: &[Row] = &[
    row(Command::Convert),
    row(Command::Optimize),
    Row::Separator,
    row(Command::OptimizeSvg),
    row(Command::TraceImage),
    row(Command::WatermarkImage),
    Row::Separator,
    row(Command::GenerateThumbnail),
    row(Command::CreateContactSheet),
    Row::Separator,
];
