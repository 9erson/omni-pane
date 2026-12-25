//! Accessibility pieces the editor and viewer surfaces share.

use gpui::{
    AccessibleAction, App, ClickEvent, InteractiveElement, ParentElement as _, Role, SharedString,
    Stateful, StatefulInteractiveElement, Styled as _, Window,
};
use gpui_component::{button::Button, live_region::LiveRegion};
use std::path::Path;
use std::rc::Rc;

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
    // Nothing can be edited or saved here, whatever the file's permissions.
    let read_only = matches!(kind, "comparison" | "font" | "3D model" | "presentation")
        || matches!(extension.as_str(), "cbz" | "cbr" | "mxl")
        || kind == "PDF" && crate::pdf::read_only_source(path);
    format!(
        "{}, {kind}{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        if read_only { ", read-only" } else { "" }
    )
}

/// Say `text` to a screen reader whenever it changes, showing nothing.
pub(crate) fn announce(id: &'static str, text: impl Into<SharedString>) -> LiveRegion {
    LiveRegion::new(id, text)
        .absolute()
        .size_0()
        .overflow_hidden()
}

/// What a viewer that draws nothing until its file is read says meanwhile.
pub(crate) fn loading() -> gpui::Div {
    gpui::div()
        .absolute()
        .size_0()
        .overflow_hidden()
        .child(gpui::text!("Loading…"))
}

/// A click, also taken from assistive technology. Without its own handler a
/// press is a synthetic click at the element's centre, which a control
/// scrolled out of view never receives, and something else may.
pub(crate) trait OnPress: Sized {
    fn on_press(self, press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self;
}

impl OnPress for Stateful<gpui::Div> {
    fn on_press(self, press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        let press = Rc::new(press);
        let click = press.clone();
        self.on_click(move |event, window, cx| click(event, window, cx))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                press(&ClickEvent::default(), window, cx)
            })
    }
}

/// Not for a button that can be disabled: the press would still run.
impl OnPress for Button {
    fn on_press(self, press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        /// GPUI Component's button has no action setter of its own.
        struct Actions(Button);
        impl InteractiveElement for Actions {
            fn interactivity(&mut self) -> &mut gpui::Interactivity {
                self.0.interactivity()
            }
        }
        impl StatefulInteractiveElement for Actions {}
        let press = Rc::new(press);
        let click = press.clone();
        Actions(self.on_click(move |event, window, cx| click(event, window, cx)))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                press(&ClickEvent::default(), window, cx)
            })
            .0
    }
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
    fn surfaces_that_cannot_be_edited_say_so() {
        let named = |file, context| surface_name(Path::new(file), context);
        assert_eq!(named("/a/b.png", "ImageViewer"), "b.png, image");
        assert_eq!(named("/a/b.cbz", "ImageViewer"), "b.cbz, image, read-only");
        assert_eq!(named("/a/b.mxl", "ScoreViewer"), "b.mxl, score, read-only");
        assert_eq!(named("/a/b.ttf", "FontViewer"), "b.ttf, font, read-only");
        assert_eq!(named("/a/b.pdf", "PdfViewer"), "b.pdf, PDF");
        assert_eq!(named("/a/b.ai", "PdfViewer"), "b.ai, PDF, read-only");
    }

    #[test]
    fn times_are_said_in_words() {
        assert_eq!(spoken_time(0), "0 seconds");
        assert_eq!(spoken_time(1_000), "1 second");
        assert_eq!(spoken_time(65_400), "1 minute 5 seconds");
        assert_eq!(spoken_time(7_200_000), "2 hours");
    }
}
