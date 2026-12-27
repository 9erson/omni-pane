//! The system's open and save dialogs. On Linux they belong to a desktop
//! portal that may not be installed; asking then fails at once, and the reason
//! is shown whatever the caller does with it.

use std::path::{Path, PathBuf};

use futures::channel::oneshot;
use gpui::{App, PathPromptOptions};

type Answer<T> = oneshot::Receiver<gpui::Result<Option<T>>>;

pub(crate) fn paths(cx: &App, options: PathPromptOptions) -> Answer<Vec<PathBuf>> {
    reported(cx, cx.prompt_for_paths(options))
}

pub(crate) fn new_path(cx: &App, folder: &Path, name: Option<&str>) -> Answer<PathBuf> {
    reported(cx, cx.prompt_for_new_path(folder, name))
}

/// macOS's own panels do not fail to open.
#[cfg(target_os = "macos")]
fn reported<T: 'static>(_: &App, answer: Answer<T>) -> Answer<T> {
    answer
}

#[cfg(not(target_os = "macos"))]
fn reported<T: 'static>(cx: &App, answer: Answer<T>) -> Answer<T> {
    let (tell, told) = oneshot::channel();
    cx.spawn(async move |cx| {
        let Ok(answer) = answer.await else { return };
        if let Err(error) = &answer {
            let text = if cfg!(target_os = "linux") {
                format!(
                    "Cannot show the file dialog. It needs the package xdg-desktop-portal and one \
                     for your desktop, such as xdg-desktop-portal-gtk. ({error:#})"
                )
            } else {
                format!("Cannot show the file dialog: {error:#}")
            };
            cx.update(|cx| {
                let window = cx
                    .active_window()
                    .or_else(|| cx.windows().into_iter().next());
                if let Some(window) = window {
                    let _ = window.update(cx, |_, w, cx| {
                        if let Some(workspace) = crate::quit::workspace(w, cx) {
                            workspace.update(cx, |ws, cx| ws.report_failure(text, cx));
                        }
                    });
                }
            });
        }
        let _ = tell.send(answer);
    })
    .detach();
    told
}
