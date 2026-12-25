//! Accessibility pieces the editor and viewer surfaces share.

use gpui::{Role, SharedString, StatefulInteractiveElement, Styled as _};
use gpui_component::live_region::LiveRegion;
use std::path::Path;

/// GPUI has no disabled setter (#251), so an element drawn by the app marks
/// its own node.
pub(crate) trait A11yDisabled: StatefulInteractiveElement {
    fn a11y_disabled(self) -> Self {
        self.a11y_synthetic_children(|builder| builder.parent_node().set_disabled())
    }
}

impl<E: StatefulInteractiveElement> A11yDisabled for E {}

/// What a viewer's surface is called: its file and what kind of viewer it is.
pub(crate) fn surface_name(path: &Path, key_context: &str) -> String {
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let kind = match key_context.split_whitespace().next().unwrap_or_default() {
        "ImageViewer" => "image",
        "PdfViewer" | "PdfFormSurface" => "PDF",
        "DocViewer" if extension == "odt" => "ODT document",
        "DocViewer" => "Word document",
        "EpubReader" => "EPUB book",
        "SheetViewer" => "spreadsheet",
        "SlidesViewer" => "presentation",
        "CompareViewer" => "comparison",
        "FontViewer" => "font",
        "Model3dViewer" => "3D model",
        "ScoreViewer" => "score",
        "AudioViewer" => "audio",
        "VideoViewer" => "video",
        _ => "viewer",
    };
    format!(
        "{}, {kind}",
        path.file_name().unwrap_or_default().to_string_lossy()
    )
}

/// Say `text` to a screen reader whenever it changes, showing nothing.
pub(crate) fn announce(id: &'static str, text: impl Into<SharedString>) -> LiveRegion {
    LiveRegion::new(id, text)
        .absolute()
        .size_0()
        .overflow_hidden()
}

/// A clickable row the app draws itself, one of `size` in a list.
pub(crate) fn option_row<E: StatefulInteractiveElement>(
    row: E,
    name: impl Into<SharedString>,
    selected: bool,
    index: usize,
    size: usize,
) -> E {
    row.role(Role::ListBoxOption)
        .aria_label(name.into())
        .aria_selected(selected)
        .aria_position_in_set(index + 1)
        .aria_size_of_set(size)
}

/// A time in words, so a screen reader does not read `1:05` as a ratio.
pub(crate) fn spoken_time(ms: u64) -> String {
    let seconds = ms / 1000;
    let part = |count: u64, unit: &str| {
        let plural = if count == 1 { "" } else { "s" };
        (count > 0).then(|| format!("{count} {unit}{plural}"))
    };
    let parts: Vec<_> = [
        part(seconds / 3600, "hour"),
        part(seconds / 60 % 60, "minute"),
        part(seconds % 60, "second"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        "0 seconds".into()
    } else {
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_said_in_words() {
        assert_eq!(spoken_time(0), "0 seconds");
        assert_eq!(spoken_time(1_000), "1 second");
        assert_eq!(spoken_time(65_400), "1 minute 5 seconds");
        assert_eq!(spoken_time(7_200_000), "2 hours");
    }
}
