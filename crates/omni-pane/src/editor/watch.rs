use super::{Id, Resource, Workspace, set_editor_values};
use gpui::{Context, PromptLevel, Window};
use omni_core::buffers::{ReloadContext, ReloadDecision};
use std::path::PathBuf;
use std::time::Duration;

impl Workspace {
    fn reload_context<'a>(
        &'a self,
        doc: Id,
        watched_path: &'a PathBuf,
        buffer: &'a omni_core::buffers::Buffer,
        baseline: &'a str,
        local: &'a str,
    ) -> ReloadContext<'a> {
        ReloadContext {
            current_path: self.state.doc(doc).and_then(|d| d.path.as_deref()),
            watched_path: watched_path.as_path(),
            saved: buffer.saved(),
            text: buffer.text(),
            baseline,
            local,
        }
    }

    fn apply_watched_reload(
        &mut self,
        doc: Id,
        disk: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.buffers.apply_reload(doc, &disk) {
            return;
        }
        let views = self.editor_views_of(doc);
        set_editor_values(views, &disk, w, cx);
        self.changed(cx);
    }

    pub(super) fn watch_document(&self, doc: Id, w: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(w, async move |weak, cx| {
            let mut observed: Option<(PathBuf, crate::file_watch::Stamp)> = None;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok(path) = weak.update(cx, |this, _| {
                    this.buffers.get(doc)?;
                    Some(this.state.doc(doc)?.path.clone())
                }) else {
                    break;
                };
                let Some(path) = path else { break };
                let Some(path) = path else {
                    observed = None;
                    continue;
                };
                let disk_path = path.clone();
                let stamp = cx
                    .background_executor()
                    .spawn(async move { crate::file_watch::Stamp::read(&disk_path) })
                    .await;
                if observed.as_ref() == Some(&(path.clone(), stamp)) {
                    continue;
                }
                let Ok(Some((baseline, local))) = weak.update(cx, |this, _| {
                    if this.state.doc(doc)?.path.as_ref() != Some(&path) {
                        return None;
                    }
                    let buffer = this.buffers.get(doc)?;
                    Some((buffer.saved().to_owned(), buffer.text().to_owned()))
                }) else {
                    observed = None;
                    continue;
                };
                let disk_path = path.clone();
                let text = cx
                    .background_executor()
                    .spawn(
                        async move { omni_core::read_text(&disk_path).map_err(|e| e.to_string()) },
                    )
                    .await;
                observed = Some((path.clone(), stamp));
                let result = weak.update_in(cx, |this, w, cx| {
                    let buffer = this.buffers.get(doc)?;
                    let disk = match text {
                        Ok(text) => text,
                        Err(error) => {
                            let message = if stamp.exists {
                                format!(
                                    "Cannot read {}: {error}. Your edits are preserved.",
                                    path.display()
                                )
                            } else {
                                // The buffer is now the only copy. After a
                                // rename the old path means nothing.
                                if this.doc_path(doc) == Some(&path)
                                    && this.buffers.set_file_missing(doc, true)
                                {
                                    this.changed(cx);
                                }
                                format!(
                                    "{} was moved or deleted. Its text is still here: save to write the file again.",
                                    path.display()
                                )
                            };
                            this.report_failure(message, cx);
                            cx.notify();
                            return None;
                        }
                    };
                    let reload = this.reload_context(doc, &path, buffer, &baseline, &local);
                    if reload.is_consistent() && disk != baseline && disk == local {
                        // Another tab on this path (a Duplicate Tab clone)
                        // saved the same text: only the baseline moved.
                        this.buffers.mark_saved(doc);
                        this.changed(cx);
                        return None;
                    }
                    let consistent = reload.is_consistent();
                    let decision = reload.decide(disk != baseline);
                    // The file is back. A silent reload clears this itself,
                    // after keeping the text it replaces for undo.
                    if consistent
                        && decision != ReloadDecision::SilentReload
                        && this.buffers.set_file_missing(doc, false)
                    {
                        this.changed(cx);
                    }
                    match decision {
                        ReloadDecision::Ignore => Some(None),
                        ReloadDecision::SilentReload => {
                            this.apply_watched_reload(doc, disk, w, cx);
                            None
                        }
                        // One question at a time; ask again on the next look.
                        ReloadDecision::Prompt
                            if this.editor_prompt || crate::quit::shows_sheet(w) =>
                        {
                            Some(None)
                        }
                        ReloadDecision::Prompt => {
                            this.activate_document(doc, w, cx);
                            this.editor_prompt = true;
                            let answer = w.prompt(
                                PromptLevel::Warning,
                                &format!("“{}” changed on disk", crate::name(&path)),
                                Some(&format!(
                                    "{} was changed outside this editor, and you have unsaved edits. Keep your edits, reload the file, or save your edits elsewhere? Undo brings your edits back after a reload.",
                                    path.display()
                                )),
                                &["Keep", "Reload", "Save As"],
                                cx,
                            );
                            Some(Some((disk, answer)))
                        }
                    }
                });
                let Ok(result) = result else { continue };
                let Some(prompt) = result else { continue };
                let Some((disk, answer)) = prompt else {
                    observed = None;
                    continue;
                };
                let choice = answer.await;
                let _ = weak.update(cx, |this, _| this.editor_prompt = false);
                let Ok(choice) = choice else { continue };
                if choice == 2 {
                    let _ = weak.update_in(cx, |this, w, cx| {
                        if this.state.doc(doc).and_then(|d| d.path.as_ref()) != Some(&path) {
                            return;
                        }
                        if let Some(tab) = this.state.tabs().iter().find_map(|(&id, tab)| {
                            (tab.resource == Resource::Editor(doc)).then_some(id)
                        }) {
                            this.save(tab, true, false, w, cx).detach();
                        }
                    });
                    continue;
                }
                if choice != 1 {
                    continue;
                }
                let disk_path = path.clone();
                let current_disk = cx
                    .background_executor()
                    .spawn(async move { omni_core::read_text(&disk_path) })
                    .await;
                let applied = weak.update_in(cx, |this, w, cx| {
                    let Some(buffer) = this.buffers.get(doc) else {
                        return false;
                    };
                    let reload = this.reload_context(doc, &path, buffer, &baseline, &local);
                    let current_disk = current_disk.as_ref().ok().map(String::as_str);
                    reload.post_prompt_applies(current_disk, &disk) && {
                        this.apply_watched_reload(doc, disk, w, cx);
                        true
                    }
                });
                if !matches!(applied, Ok(true)) {
                    observed = None;
                }
            }
        })
        .detach();
    }
}
