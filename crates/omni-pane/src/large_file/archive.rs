use super::LargeFile;
use crate::{Workspace, files::OperationGuard, tab_view::TabView};
use futures::{StreamExt, channel::mpsc};
use gpui::{App, Context, Entity, PathPromptOptions, Window};
use omni_core::{archive_extract, pager::Mode};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

pub(super) struct Progress {
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) completed: usize,
}

impl LargeFile {
    pub(super) fn archive_listing(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|view| view.mode == Mode::Archive(None))
            && !self.shows_book_overview()
    }
}

impl Workspace {
    pub(crate) fn archive_listing_active(&self, cx: &App) -> Option<Entity<LargeFile>> {
        let TabView::Large(view) = self.views.get(&self.state.current())? else {
            return None;
        };
        view.read(cx).archive_listing().then(|| view.clone())
    }

    pub(crate) fn extract_archive(&mut self, here: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.archive_listing_active(cx) else {
            return;
        };
        let Some(guard) = OperationGuard::acquire(cx, true) else {
            self.report_toast("Another file operation is in progress", cx);
            return;
        };
        let path = view.read(cx).watch.path().to_owned();
        if here {
            if let Some(parent) = path.parent() {
                self.start_extraction(view, parent.to_owned(), guard, cx);
            }
            return;
        }
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Extract".into()),
        });
        let view = view.downgrade();
        cx.spawn_in(w, async move |weak, cx| {
            let answer = answer.await;
            let _ = weak.update(cx, |this, cx| {
                let destination = match answer {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    Ok(Ok(None)) => None,
                    _ => {
                        this.report_toast("Could not open the extraction folder picker", cx);
                        return;
                    }
                };
                if let Some(destination) = destination
                    && let Some(view) = view.upgrade()
                    && view.read(cx).archive_listing()
                    && view.read(cx).watch.path() == path
                {
                    this.start_extraction(view, destination, guard, cx);
                }
            });
        })
        .detach();
    }

    fn start_extraction(
        &mut self,
        view: Entity<LargeFile>,
        destination: PathBuf,
        guard: OperationGuard,
        cx: &mut Context<Self>,
    ) {
        let path = view.read(cx).watch.path().to_owned();
        let cancelled = Arc::new(AtomicBool::new(false));
        view.update(cx, |this, cx| {
            this.extraction = Some(Progress {
                cancelled: cancelled.clone(),
                completed: 0,
            });
            cx.notify();
        });
        let view = view.downgrade();
        // Coalesce progress when the UI is busy. Never queue an update per file.
        let (mut tx, mut rx) = mpsc::channel(1);
        let work = cx.background_executor().spawn(async move {
            let result =
                archive_extract::extract_whole(&path, &destination, &cancelled, &mut |done| {
                    let _ = tx.try_send(done);
                });
            (result, guard)
        });
        cx.spawn(async move |weak, cx| {
            while let Some(completed) = rx.next().await {
                let _ = view.update(cx, |this, cx| {
                    if let Some(progress) = &mut this.extraction {
                        progress.completed = completed;
                        cx.notify();
                    }
                });
            }
            let (result, _guard) = work.await;
            let _ = view.update(cx, |this, cx| {
                this.extraction = None;
                cx.notify();
            });
            let _ = weak.update(cx, |this, cx| {
                let message = match result {
                    Ok(run) => archive_extract::completion_message(&run),
                    Err(e) => format!("Extraction stopped · {e}"),
                };
                this.report_toast(message, cx);
                for files in this.favorites_surfaces() {
                    files.update(cx, |files, cx| files.refresh(cx));
                }
            });
        })
        .detach();
    }
}
