use super::LargeFile;
use crate::{Workspace, files::OperationGuard, tab_view::TabView};
use futures::{StreamExt, channel::mpsc};
use gpui::{App, Context, Entity, PathPromptOptions, Window};
use omni_core::{
    archive_extract,
    pager::{Mode, Request},
};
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

    /// The enabled member names of the visible listing, in listing order —
    /// the selectable slice for [`Self::archive_row_clicked`].
    pub(crate) fn archive_selectable(&self) -> Vec<PathBuf> {
        self.preview
            .as_ref()
            .filter(|view| view.mode == Mode::Archive(None))
            .map(|view| {
                view.choices
                    .iter()
                    .filter(|(_, key)| !key.is_empty())
                    .map(|(_, key)| PathBuf::from(key))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// One click on a listing row (#414). ⌘ toggles the row and ⇧ extends
    /// from the anchor without navigating; a plain click collapses to the
    /// row and opens the member, as before.
    pub(crate) fn archive_row_clicked(
        &mut self,
        key: &str,
        platform: bool,
        shift: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.archive_listing() {
            return;
        }
        let selectable = self.archive_selectable();
        let path = PathBuf::from(key);
        if platform {
            self.selection.toggle(&path, &selectable);
            cx.notify();
        } else if shift {
            self.selection.extend_to(&path, &selectable);
            cx.notify();
        } else {
            self.selection.select_single(&path, &selectable);
            self.query
                .update(cx, |state, cx| state.set_value("", w, cx));
            self.load(
                Request {
                    mode: Mode::Archive(Some(key.into())),
                    ..Request::default()
                },
                w,
                cx,
            );
        }
    }

    /// ⌘A on the listing: select every enabled entry of the visible page.
    pub(crate) fn archive_select_all(&mut self) {
        self.selection.select_all(&self.archive_selectable());
    }

    /// The view's own text-input handles — the only elements whose
    /// ordinary ⌘A select-all must not be stolen by the listing (#414).
    pub(crate) fn archive_input_focuses(&self, cx: &App) -> [gpui::FocusHandle; 3] {
        use gpui::Focusable as _;
        [
            self.input.read(cx).focus_handle(cx),
            self.location.read(cx).focus_handle(cx),
            self.query.read(cx).focus_handle(cx),
        ]
    }

    /// The selected member names across listing pages, for extraction.
    pub(crate) fn archive_selected_names(&self) -> Vec<String> {
        self.selection
            .all_selected()
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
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
        self.extract_archive_run(here, Vec::new(), w, cx);
    }

    /// Selected-entries extraction (#414): same destination picking, guard
    /// and progress plumbing as the whole-archive flow, but only the
    /// listing's selected members are written. Refuses before picking a
    /// destination when the selection is empty.
    pub(crate) fn extract_selected_archive(
        &mut self,
        here: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.archive_listing_active(cx) else {
            return;
        };
        let selection = view.read(cx).archive_selected_names();
        if selection.is_empty() {
            self.report_toast("Select entries in the listing first", cx);
            return;
        }
        self.extract_archive_run(here, selection, w, cx);
    }

    fn extract_archive_run(
        &mut self,
        here: bool,
        selection: Vec<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                self.start_extraction(view, parent.to_owned(), guard, selection, cx);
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
                    this.start_extraction(view, destination, guard, selection, cx);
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
        selection: Vec<String>,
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
            // Empty selection: the whole-listing run; otherwise only the
            // selected members, under the same numbered-sibling policy.
            let result = if selection.is_empty() {
                archive_extract::extract_whole(&path, &destination, &cancelled, &mut |done| {
                    let _ = tx.try_send(done);
                })
            } else {
                archive_extract::extract_selected(
                    &path,
                    &destination,
                    &selection,
                    &cancelled,
                    &mut |done| {
                        let _ = tx.try_send(done);
                    },
                )
            };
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
