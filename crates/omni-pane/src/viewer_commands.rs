//! Per-viewer command sub-enums behind one [`crate::commands::Command::Viewer`]
//! wrapper, plus the owner-based applicability function. GPUI-free; nothing
//! user-visible consumes them yet (the migrate slices wire keybindings and
//! dispatch; the contract slice deletes the flat verbs).

/// Image viewer verbs. Zoom verbs are owned copies — zoom never shares a
/// variant across viewers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum ImageViewCommand {
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ZoomActual,
    PanUp,
    PanDown,
    PanLeft,
    PanRight,
}

/// PDF viewer verbs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum PdfCommand {
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ZoomActual,
    NextPage,
    PreviousPage,
    OpenFind,
    FindNext,
    FindPrevious,
    CloseFind,
}

/// Spreadsheet viewer verbs. Move and extend carry their row/column deltas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum SheetCommand {
    CopySelection,
    MoveSelection(i32, i32),
    ExtendSelection(i32, i32),
    ClearSelection,
    ToggleEdit,
    SaveEdits,
    ZoomIn,
    ZoomOut,
    ZoomActual,
}

/// Word document viewer verbs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum DocCommand {
    ZoomIn,
    ZoomOut,
    ZoomActual,
}

/// Audio player verbs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum AudioCommand {
    PlayPause,
    SeekBackward,
    SeekForward,
    GoToStart,
    GoToEnd,
    ToggleEdit,
}

/// The wrapped viewer command: the payload names its owning viewer by type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum ViewerCommand {
    Image(ImageViewCommand),
    Pdf(PdfCommand),
    Sheet(SheetCommand),
    Audio(AudioCommand),
    Doc(DocCommand),
}

impl ViewerCommand {
    /// Typed owning viewer kind from `omni-core`.
    pub(crate) const fn kind(&self) -> omni_core::ViewerKind {
        match self {
            Self::Image(_) => omni_core::ViewerKind::Image,
            Self::Pdf(_) => omni_core::ViewerKind::Pdf,
            Self::Sheet(_) => omni_core::ViewerKind::Sheet,
            Self::Audio(_) => omni_core::ViewerKind::Audio,
            Self::Doc(_) => omni_core::ViewerKind::Doc,
        }
    }
}

/// Whether a wrapped viewer command applies to the active tab: exactly when
/// the tab's viewer kind matches the command's owning `ViewerKind`.
pub(crate) fn viewer_command_applies(tab: Option<&crate::Tab>, command: &ViewerCommand) -> bool {
    use crate::Resource;
    matches!(
        tab,
        Some(crate::Tab {
            resource: Resource::Media { state, .. },
            ..
        }) if state.kind() == command.kind()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MediaState, Resource, Tab};
    use std::path::PathBuf;

    fn tab(resource: Resource) -> Option<Tab> {
        Some(Tab {
            resource,
            pinned: false,
            preview: false,
        })
    }

    fn media(state: MediaState) -> Option<Tab> {
        tab(Resource::Media {
            path: PathBuf::from("/tmp/asset"),
            state,
        })
    }

    #[test]
    fn every_verb_applies_exactly_to_its_owning_viewer_kind() {
        let image = media(MediaState::Image {
            zoom: Default::default(),
        });
        let pdf = media(MediaState::Pdf {
            zoom: Default::default(),
            page: 0,
        });
        let sheet = media(MediaState::Sheet {
            sheet: 0,
            zoom: Default::default(),
        });
        let doc = media(MediaState::Doc {
            zoom: Default::default(),
        });
        let audio = media(MediaState::Audio {
            position_ms: 0,
            speed: 1.0,
        });
        for command in [
            ViewerCommand::Image(ImageViewCommand::ZoomIn),
            ViewerCommand::Image(ImageViewCommand::PanRight),
        ] {
            assert!(viewer_command_applies(image.as_ref(), &command));
            assert!(!viewer_command_applies(pdf.as_ref(), &command));
            assert!(!viewer_command_applies(sheet.as_ref(), &command));
            assert!(!viewer_command_applies(audio.as_ref(), &command));
        }
        for command in [
            ViewerCommand::Pdf(PdfCommand::ZoomIn),
            ViewerCommand::Pdf(PdfCommand::NextPage),
            ViewerCommand::Pdf(PdfCommand::OpenFind),
            ViewerCommand::Pdf(PdfCommand::CloseFind),
        ] {
            assert!(viewer_command_applies(pdf.as_ref(), &command));
            assert!(!viewer_command_applies(image.as_ref(), &command));
        }
        for command in [
            ViewerCommand::Sheet(SheetCommand::CopySelection),
            ViewerCommand::Sheet(SheetCommand::MoveSelection(-1, 0)),
            ViewerCommand::Sheet(SheetCommand::ExtendSelection(0, 1)),
            ViewerCommand::Sheet(SheetCommand::ClearSelection),
            ViewerCommand::Sheet(SheetCommand::ZoomIn),
            ViewerCommand::Sheet(SheetCommand::ZoomOut),
            ViewerCommand::Sheet(SheetCommand::ZoomActual),
        ] {
            assert!(viewer_command_applies(sheet.as_ref(), &command));
            assert!(!viewer_command_applies(audio.as_ref(), &command));
        }
        for command in [
            ViewerCommand::Doc(DocCommand::ZoomIn),
            ViewerCommand::Doc(DocCommand::ZoomOut),
            ViewerCommand::Doc(DocCommand::ZoomActual),
        ] {
            assert!(viewer_command_applies(doc.as_ref(), &command));
            assert!(!viewer_command_applies(sheet.as_ref(), &command));
        }
        for command in [
            ViewerCommand::Audio(AudioCommand::PlayPause),
            ViewerCommand::Audio(AudioCommand::GoToEnd),
        ] {
            assert!(viewer_command_applies(audio.as_ref(), &command));
            assert!(!viewer_command_applies(sheet.as_ref(), &command));
        }
    }

    #[test]
    fn non_viewer_tabs_and_no_tab_never_qualify() {
        let command = ViewerCommand::Image(ImageViewCommand::ZoomFit);
        let cases = [
            tab(Resource::Editor(7)),
            tab(Resource::Terminal(PathBuf::from("/tmp"))),
            tab(Resource::Browser(String::new())),
            tab(Resource::Directory(PathBuf::from("/tmp"))),
            tab(Resource::File(PathBuf::from("/tmp/big.bin"))),
            tab(Resource::Media {
                path: PathBuf::from("/tmp/notes.md"),
                state: MediaState::Markdown {},
            }),
            tab(Resource::Media {
                path: PathBuf::from("/tmp/tree.json"),
                state: MediaState::Json {},
            }),
            None,
        ];
        for case in &cases {
            assert!(
                !viewer_command_applies(case.as_ref(), &command),
                "{case:?} must never qualify"
            );
        }
    }

    #[test]
    fn markdown_and_json_media_tabs_never_qualify() {
        // These media states build neither of the four viewers.
        for command in [
            ViewerCommand::Image(ImageViewCommand::ZoomIn),
            ViewerCommand::Pdf(PdfCommand::FindNext),
            ViewerCommand::Sheet(SheetCommand::ClearSelection),
            ViewerCommand::Audio(AudioCommand::PlayPause),
        ] {
            assert!(!viewer_command_applies(
                media(MediaState::Markdown {}).as_ref(),
                &command
            ));
            assert!(!viewer_command_applies(
                media(MediaState::Json {}).as_ref(),
                &command
            ));
        }
    }
}
