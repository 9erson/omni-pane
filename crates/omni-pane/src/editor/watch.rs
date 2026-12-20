use super::{Id, Resource, Workspace, set_editor_values};
use gpui::{Context, PromptLevel, Timer, Window};
use omni_core::buffers::{ReloadContext, ReloadDecision};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

impl Workspace {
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
            let mut observed: Option<(PathBuf, Option<(std::time::SystemTime, u64)>)> = None;
            loop {
                Timer::after(Duration::from_secs(1)).await;
                let Ok(path) = weak.update(cx, |this, _| {
                    this.buffers.get(doc)?;
                    Some(this.state.docs.get(&doc)?.path.clone())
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
                    .spawn(async move {
                        fs::metadata(&disk_path)
                            .ok()
                            .and_then(|m| Some((m.modified().ok()?, m.len())))
                    })
                    .await;
                if observed.as_ref() == Some(&(path.clone(), stamp)) {
                    continue;
                }
                let Ok(Some((baseline, local))) = weak.update(cx, |this, _| {
                    if this.state.docs.get(&doc)?.path.as_ref() != Some(&path) {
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
                            this.report_toast(
                                format!(
                                    "Cannot read {}: {error}. Your edits are preserved.",
                                    path.display()
                                ),
                                cx,
                            );
                            cx.notify();
                            return None;
                        }
                    };
                    let reload = ReloadContext {
                        current_path: this.state.docs.get(&doc).and_then(|d| d.path.as_deref()),
                        watched_path: &path,
                        saved: buffer.saved(),
                        text: buffer.text(),
                        baseline: &baseline,
                        local: &local,
                    };
                    match reload.decide(disk != baseline) {
                        ReloadDecision::Ignore => Some(None),
                        ReloadDecision::SilentReload => {
                            this.apply_watched_reload(doc, disk, w, cx);
                            None
                        }
                        ReloadDecision::Prompt => {
                            let answer = w.prompt(
                                PromptLevel::Warning,
                                "File changed on disk",
                                Some(
                                    "Keep your edits, reload the file, or save your edits elsewhere?",
                                ),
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
                let Ok(choice) = answer.await else { continue };
                if choice == 2 {
                    let _ = weak.update_in(cx, |this, w, cx| {
                        if this.state.docs.get(&doc).and_then(|d| d.path.as_ref()) != Some(&path) {
                            return;
                        }
                        if let Some(tab) = this.state.tabs.iter().find_map(|(&id, tab)| {
                            (tab.resource == Resource::Editor(doc)).then_some(id)
                        }) {
                            this.save(tab, true, false, w, cx);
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
                    let reload = ReloadContext {
                        current_path: this.state.docs.get(&doc).and_then(|d| d.path.as_deref()),
                        watched_path: &path,
                        saved: buffer.saved(),
                        text: buffer.text(),
                        baseline: &baseline,
                        local: &local,
                    };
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
