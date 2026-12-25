//! Score tab (#667): what `omni_core::score` reads from a MusicXML file, as
//! an overview of its parts, outline and problems. The file is never changed.

use crate::{
    commands::Command,
    file_watch,
    tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs},
    viewer_shell::{ViewerMenuBuilder, ViewerShell, fill_popup_menu, render_error_card},
};
use gpui::{App, Context, Entity, FocusHandle, Focusable, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme, menu::ContextMenuExt};
use omni_core::{
    Resource,
    score::{self, Diagnostic, Score, ScoreFormat},
    tab_footer::{TabFooterInfo, TabSummary},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Rows shown per list; long scores have thousands of marks.
const MAX_ROWS: usize = 200;

pub(crate) struct ScoreView {
    shell: ViewerShell,
    format: ScoreFormat,
    score: Option<Arc<Score>>,
}

impl ScoreView {
    pub(crate) fn new(
        path: PathBuf,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            shell: ViewerShell::new(&path, run, cx),
            format: ScoreFormat::MusicXml,
            score: None,
        };
        this.reload(window, cx);
        file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            Self::reload,
        );
        this
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        self.shell.load.error = None;
        let generation = self.shell.watch.generation();
        let path = self.shell.watch.path().to_owned();
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let stamp = file_watch::Stamp::read(&path);
            let format = score::detect(&path).unwrap_or(ScoreFormat::MusicXml);
            let score = score::source_of(&path).map(|source| score::read(&source).score);
            (stamp, format, score)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, format, score) = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(stamp);
                this.shell.load.probed = true;
                this.shell.load.file_size = stamp.len;
                this.format = format;
                match score {
                    Ok(score) => this.score = Some(Arc::new(score)),
                    Err(error) => {
                        this.score = None;
                        this.shell.load.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub(crate) fn score_for_test(&self) -> Option<&Score> {
        self.score.as_deref()
    }

    fn render_overview(&self, score: &Score, cx: &App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let section = |title: String, rows: Vec<String>| {
            let hidden = rows.len().saturating_sub(MAX_ROWS);
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_color(muted).child(title))
                .children(rows.into_iter().take(MAX_ROWS))
                .when(hidden > 0, |list| {
                    list.child(
                        div()
                            .text_color(muted)
                            .child(format!("… and {hidden} more")),
                    )
                })
        };
        let heading = score
            .metadata
            .title
            .clone()
            .unwrap_or_else(|| crate::name(self.shell.watch.path()));
        let outline = score
            .outline
            .iter()
            .map(|entry| {
                let number = &score.measures[entry.measure].number;
                format!("{} · measure {number}", entry.label)
            })
            .collect::<Vec<_>>();
        div()
            .id("score-overview")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(heading),
                    )
                    .children(
                        score
                            .metadata
                            .composer()
                            .map(|name| div().text_color(muted).child(name.to_owned())),
                    ),
            )
            .child(section(
                format!("Parts · {} measures", score.measures.len()),
                score.parts.iter().map(|part| part.name.clone()).collect(),
            ))
            .when(!outline.is_empty(), |column| {
                column.child(section("Outline".into(), outline))
            })
            .when(!score.diagnostics.is_empty(), |column| {
                let rows = score.diagnostics.iter().map(problem_label).collect();
                column.child(section("Problems".into(), rows))
            })
    }
}

/// "Line 12, measure 3: …"
fn problem_label(problem: &Diagnostic) -> String {
    let measure = problem
        .measure
        .as_ref()
        .map_or_else(String::new, |number| format!(", measure {number}"));
    format!("Line {}{measure}: {}", problem.line, problem.message)
}

impl Focusable for ScoreView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for ScoreView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = crate::name(self.shell.watch.path());
        let theme = cx.theme();
        let surface = self
            .shell
            .surface("score-surface", crate::command_registry::KEY_CTX_SCORE)
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .overflow_hidden();
        let muted = theme.muted_foreground;
        let content = if let Some(error) = self.shell.load.error.as_deref() {
            render_error_card(
                &title,
                &[self.format.label().into()],
                None,
                None,
                error,
                Self::reload,
                &self.shell,
                cx,
            )
        } else if let Some(score) = self.score.clone() {
            self.render_overview(&score, cx).into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(muted)
                .child("Reading score…")
                .into_any_element()
        };
        let rows = ViewerMenuBuilder::registry(|_| false).build();
        let run = self.shell.workspace_run.clone();
        surface
            .child(content)
            .context_menu(move |menu, window, _| fill_popup_menu(menu, &rows, &run, window))
    }
}

impl TabCapabilities for Entity<ScoreView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }
    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
    }
    fn activity(&self, _: &App) -> Activity {
        Activity::Idle
    }
    fn is_oversized(&self) -> bool {
        false
    }
    fn summary(&self, _: Option<&Path>, cx: &App) -> TabSummary {
        let view = self.read(cx);
        let score = view.score.as_deref();
        TabSummary::Score {
            format: view.format.label().into(),
            title: score.and_then(|s| s.metadata.title.clone()),
            parts: score.map_or(0, |s| s.parts.len()),
            measures: score.map_or(0, |s| s.measures.len()),
            problems: score.map_or(0, |s| s.diagnostics.len()),
            file_size: view.shell.load.file_size,
        }
    }
    fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        let view = self.read(cx);
        let mut rows = vec![("Format".to_owned(), view.format.label().to_owned())];
        let Some(score) = view.score.as_deref() else {
            return rows;
        };
        let meta = &score.metadata;
        let mut row = |label: &str, value: Option<String>| {
            rows.extend(value.map(|value| (label.to_owned(), value)));
        };
        row("Title", meta.title.clone());
        row("Movement", meta.movement.clone());
        for (role, name) in &meta.creators {
            let mut label = role.clone();
            if let Some(first) = label.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            row(&label, Some(name.clone()));
        }
        row("Rights", meta.rights.clone());
        row("Parts", Some(score.parts.len().to_string()));
        row("Measures", Some(score.measures.len().to_string()));
        if let Some(first) = score.measures.first() {
            row("Key", first.key.map(|key| key.name()));
            row("Time", first.time.clone());
            row("Tempo", first.tempo.as_ref().map(|tempo| tempo.label()));
        }
        row("Software", meta.software.clone());
        row("Encoded", meta.encoded.clone());
        row("MusicXML Version", meta.version.clone());
        rows
    }
    fn footer_detail(&self, _: &TabSummary, _: &mut TabFooterInfo, cx: &App) -> Option<String> {
        self.read(cx).shell.load.error.clone()
    }
    fn live_resource(&self, _: &App) -> Option<Resource> {
        None
    }
    fn live_title(&self, _: &App) -> Option<String> {
        None
    }
    fn set_path(&self, path: PathBuf, window: &mut Window, cx: &mut App) {
        self.update(cx, |view, cx| {
            if path != view.shell.watch.path() {
                view.shell.watch.set_path(path);
                view.reload(window, cx);
            }
        });
    }
    fn toolbar_state(
        &self,
        _: &App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        None
    }
    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        Some(self.read(cx).focus_handle(cx))
    }
    fn element(&self) -> gpui::AnyElement {
        self.clone().into_any_element()
    }
}
