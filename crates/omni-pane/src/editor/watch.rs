use super::{Id, Resource, View, Workspace, set_editor_values};
use gpui::{Context, PromptLevel, Timer, Window};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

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

/// What the watch loop should do after sampling a watched file. Keep,
/// Reload and Save As are prompt outcomes the transport applies, not
/// decision variants; read errors stay transport-side messaging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReloadDecision {
    /// Apply the disk text without asking.
    SilentReload,
    /// Offer Keep / Reload / Save As.
    Prompt,
    /// Do nothing this cycle.
    Ignore,
}

/// The watched-file reload policy as one pure decision over plain snapshot
/// data: whether the document still resolves to the watched path, whether
/// the saved snapshot equals the baseline, whether the text equals the
/// local snapshot, and whether the disk text differs from the baseline.
/// The three-clause guard predicate is the composition point — the
/// decision composes it rather than reimplementing it.
/// The post-prompt staleness verdict: the disk text re-read after the
/// dialog must still match what was offered, and the guard must still
/// hold on refreshed inputs. True when the offered reload applies.
fn post_prompt_applies(
    current_disk: Option<&str>,
    offered: &str,
    current_path: Option<&PathBuf>,
    path: &PathBuf,
    saved: &str,
    text: &str,
    baseline: &str,
    local: &str,
) -> bool {
    // The disk text must still match what was offered, and the guard must
    // still hold on refreshed inputs.
    current_disk == Some(offered)
        && reload_allowed(current_path, path, saved, text, baseline, local)
}

fn reload_decision(
    current_path: Option<&PathBuf>,
    path: &PathBuf,
    saved: &str,
    text: &str,
    baseline: &str,
    local: &str,
    disk_differs: bool,
) -> ReloadDecision {
    // Any guard clause failing wins as Ignore.
    if !reload_allowed(current_path, path, saved, text, baseline, local) {
        return ReloadDecision::Ignore;
    }
    // Disk equal to baseline: nothing to reload.
    if !disk_differs {
        return ReloadDecision::Ignore;
    }
    // Local differing from baseline: ask before clobbering.
    if local != baseline {
        return ReloadDecision::Prompt;
    }
    ReloadDecision::SilentReload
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
        buffer.apply_reload(&disk);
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
                    let disk = match text {
                        Ok(text) => text,
                        Err(error) => {
                            // Read errors stay transport-side messaging,
                            // not a decision variant.
                            this.message = Some(format!(
                                "Cannot read {}: {error}. Your edits are preserved.",
                                path.display()
                            ));
                            cx.notify();
                            return None;
                        }
                    };
                    let disk_differs = disk != baseline;
                    match reload_decision(
                        this.state.docs.get(&doc).and_then(|d| d.path.as_ref()),
                        &path,
                        &buffer.saved,
                        &buffer.text,
                        &baseline,
                        &local,
                        disk_differs,
                    ) {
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
                    let Some(buffer) = this.buffers.get(&doc) else {
                        return false;
                    };
                    // Refreshed inputs: a document that changed while the
                    // dialog was open declines instead of applying a stale
                    // reload.
                    let current_disk = current_disk.as_ref().ok().map(|t| t.as_str());
                    post_prompt_applies(
                        current_disk,
                        &disk,
                        this.state.docs.get(&doc).and_then(|d| d.path.as_ref()),
                        &path,
                        &buffer.saved,
                        &buffer.text,
                        &baseline,
                        &local,
                    ) && {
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

#[cfg(test)]
mod tests {
    use super::{ReloadDecision, post_prompt_applies, reload_allowed, reload_decision};
    use crate::editor::set_editor_values;
    use crate::{Buffer, Id, Resource, View, Workspace, name};
    use anyhow::{Result, anyhow as _anyhow};
    use gpui::{App, Context, Entity, PromptLevel, Timer, Window};
    use gpui_component::input::InputState;
    use std::path::PathBuf;
    use std::time::Duration;
    use std::{fs, process};

    #[::core::prelude::v1::test]
    fn reload_decision_pins_the_full_mapping() {
        let path = PathBuf::from("file");
        let cp = Some(&path);
        // Each guard clause failing alone: Ignore.
        for (cp, saved, text) in [
            (None, "saved", "local"),   // doc left the watched path
            (cp, "new saved", "local"), // saved snapshot diverged
            (cp, "saved", "new local"), // text diverged from local
        ] {
            assert_eq!(
                reload_decision(cp, &path, saved, text, "saved", "local", true),
                ReloadDecision::Ignore,
                "a guard failure overrides every other condition"
            );
        }
        // All clauses holding, disk equal to baseline: Ignore.
        assert_eq!(
            reload_decision(cp, &path, "saved", "local", "saved", "local", false),
            ReloadDecision::Ignore
        );
        // Disk differing with local matching baseline: SilentReload.
        assert_eq!(
            reload_decision(cp, &path, "same", "same", "same", "same", true),
            ReloadDecision::SilentReload
        );
        // Local differing from baseline: Prompt.
        assert_eq!(
            reload_decision(cp, &path, "saved", "edited", "saved", "edited", true),
            ReloadDecision::Prompt
        );
        // Disk-equals-baseline overrides the local-differs prompt.
        assert_eq!(
            reload_decision(cp, &path, "saved", "edited", "saved", "edited", false),
            ReloadDecision::Ignore
        );
    }

    #[::core::prelude::v1::test]
    fn post_prompt_verdict_declines_stale_and_fresh_applies() {
        let path = PathBuf::from("file");
        let cp = Some(&path);
        let offered = "offered content";
        // Fresh disk text matching the offer and guards holding: applies.
        assert!(post_prompt_applies(
            Some(offered),
            offered,
            cp,
            &path,
            "saved",
            "local",
            "saved",
            "local"
        ));
        // The disk changed again while the dialog was open: declines.
        assert!(!post_prompt_applies(
            Some("changed again"),
            offered,
            cp,
            &path,
            "saved",
            "local",
            "saved",
            "local"
        ));
        // The disk went unreadable: declines.
        assert!(!post_prompt_applies(
            None, offered, cp, &path, "saved", "local", "saved", "local"
        ));
        // A guard clause no longer holds: declines.
        assert!(!post_prompt_applies(
            Some(offered),
            offered,
            None,
            &path,
            "saved",
            "local",
            "saved",
            "local"
        ));
        assert!(!post_prompt_applies(
            Some(offered),
            offered,
            cp,
            &path,
            "new saved",
            "local",
            "saved",
            "local"
        ));
    }

    #[::core::prelude::v1::test]
    fn reload_buffer_transition_sets_content_and_clears_history() {
        let mut b = Buffer {
            text: "local".to_owned(),
            saved: "saved".to_owned(),
            scratch: false,
            undo: vec!["u1".to_owned(), "u2".to_owned()],
            redo: vec!["r1".to_owned()],
        };
        b.apply_reload("disk content");
        assert_eq!(b.saved, "disk content");
        assert_eq!(b.text, "disk content");
        assert!(b.undo.is_empty());
        assert!(b.redo.is_empty());
    }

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
