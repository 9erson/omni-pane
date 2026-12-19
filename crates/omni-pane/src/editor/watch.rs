use super::*;

fn reload_allowed(
    current_path: Option<&PathBuf>,
    path: &PathBuf,
    saved: &str,
    text: &str,
    baseline: &str,
    local: &str,
) -> bool {
    current_path == Some(path) && saved == baseline && text == local
}

impl Workspace {
    fn apply_watched_reload(
        &mut self,
        doc: Id,
        disk: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(buffer) = self.buffers.get_mut(&doc) else {
            return;
        };
        buffer.saved = disk.clone();
        buffer.text = disk.clone();
        buffer.undo.clear();
        buffer.redo.clear();
        let views: Vec<_> = self
            .views
            .iter()
            .filter_map(|(id, view)| {
                if self
                    .state
                    .tabs
                    .get(id)
                    .is_some_and(|tab| tab.resource == Resource::Editor(doc))
                {
                    if let View::Editor(input) = view {
                        return Some(input.clone());
                    }
                }
                None
            })
            .collect();
        set_editor_values(views, &disk, w, cx);
        self.changed(cx);
    }

    pub(super) fn watch_document(&self, doc: Id, w: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(w, async move |weak, cx| {
            let mut observed: Option<(PathBuf, Option<(std::time::SystemTime, u64)>)> = None;
            loop {
                Timer::after(Duration::from_secs(1)).await;
                let Ok(path) = weak.update(cx, |this, _| {
                    this.buffers.get(&doc)?;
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
                    let buffer = this.buffers.get(&doc)?;
                    Some((buffer.saved.clone(), buffer.text.clone()))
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
                    let buffer = this.buffers.get(&doc)?;
                    if !reload_allowed(
                        this.state.docs.get(&doc).and_then(|d| d.path.as_ref()),
                        &path,
                        &buffer.saved,
                        &buffer.text,
                        &baseline,
                        &local,
                    ) {
                        return Some(None);
                    }
                    let disk = match text {
                        Ok(text) => text,
                        Err(error) => {
                            this.message = Some(format!(
                                "Cannot read {}: {error}. Your edits are preserved.",
                                path.display()
                            ));
                            cx.notify();
                            return None;
                        }
                    };
                    if disk == baseline {
                        return None;
                    }
                    if local != baseline {
                        let answer = w.prompt(
                            PromptLevel::Warning,
                            "File changed on disk",
                            Some("Keep your edits, reload the file, or save your edits elsewhere?"),
                            &["Keep", "Reload", "Save As"],
                            cx,
                        );
                        return Some(Some((disk, answer)));
                    }
                    this.apply_watched_reload(doc, disk, w, cx);
                    None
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
                    let Some(buffer) = this.buffers.get(&doc) else {
                        return false;
                    };
                    if current_disk.as_ref().ok() != Some(&disk)
                        || !reload_allowed(
                            this.state.docs.get(&doc).and_then(|d| d.path.as_ref()),
                            &path,
                            &buffer.saved,
                            &buffer.text,
                            &baseline,
                            &local,
                        )
                    {
                        return false;
                    }
                    this.apply_watched_reload(doc, disk, w, cx);
                    true
                });
                if !matches!(applied, Ok(true)) {
                    observed = None;
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn reload_requires_unchanged_document() {
        let path = PathBuf::from("file");
        assert!(reload_allowed(
            Some(&path),
            &path,
            "saved",
            "local",
            "saved",
            "local"
        ));
        assert!(!reload_allowed(
            Some(&path),
            &path,
            "new saved",
            "local",
            "saved",
            "local"
        ));
        assert!(!reload_allowed(
            Some(&path),
            &path,
            "saved",
            "new local",
            "saved",
            "local"
        ));
        assert!(!reload_allowed(
            None, &path, "saved", "local", "saved", "local"
        ));
    }
}
