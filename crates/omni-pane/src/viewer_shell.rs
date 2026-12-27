//! The shared viewer frame: the per-viewer state every media viewer
//! embeds (focus handle, file watch, the owning tab's dispatch callback),
//! plus the frame pieces that were previously hand-copied per viewer —
//! the surface wrapper, the load-failure error card and the context
//! menu. Context menus are generated from [`crate::command_registry::PALETTE_COMMANDS`]
//! rows (the same rows the palette and shortcuts show), so palette,
//! shortcuts and right-click menus share one ordering and labeling truth
//! and cannot drift apart; the #326 `Show in Finder` / `Open With…`
//! external-handoff tail is appended here, once.
//!
//! Menu generation is GPUI-free: [`viewer_menu_rows`] emits a plain
//! descriptor and [`fill_popup_menu`] is the only GPUI-touching step,
//! mirroring the descriptor/presenter split the pane and explorer menus
//! use.

use gpui::Role;
use std::path::Path;
use std::sync::Arc;

use gpui::{App, Context, Div, FocusHandle, Window, div, prelude::*};
use gpui_component::{
    ActiveTheme,
    menu::{PopupMenu, PopupMenuItem},
};

use crate::commands::Command;
use crate::file_watch::FileWatch;

/// The load-side state every editable viewer used to re-declare (spec
/// #473): the probe-completed flag, the load error, the file size and the
/// export-in-flight cancel flag — declared once on the shell and consumed
/// by the viewers.
#[derive(Default)]
pub(crate) struct LoadState {
    /// `true` once the first background probe for the current file finished
    /// (successfully or not); viewers render a blank surface until then.
    pub(crate) probed: bool,
    /// The load failure reason, when the current file could not load.
    pub(crate) error: Option<String>,
    /// The loaded file's byte size, reported by the tab footer.
    pub(crate) file_size: u64,
    /// The in-flight export job id, while the originating tab is open.
    pub(crate) exporting: Option<omni_core::jobs::JobId>,
    /// When the current load began, for the delayed Loading… text
    /// (spec #776). Cleared by [`crate::surface_a11y::loading_due`] once
    /// the load finishes.
    pub(crate) loading_since: Option<std::time::Instant>,
}

/// The embedded per-viewer frame state. Viewers keep their own content
/// and behavior; everything shared across viewer surfaces lives here.
pub(crate) struct ViewerShell {
    /// The surface's focus handle, tracked by [`ViewerShell::surface`].
    pub(crate) focus: FocusHandle,
    /// The watched-file lifecycle for the viewer's document.
    pub(crate) watch: FileWatch,
    /// The owning tab's dispatch path: activation-before-dispatch on this
    /// tab, so surface menus act on their own tab in background panes.
    pub(crate) workspace_run: Option<Arc<dyn Fn(Command, &mut Window, &mut App)>>,
    /// The shared save flow (spec #473): the saving flag every editable
    /// viewer used to keep as a private bool, plus the dispatch entries in
    /// [`ViewerShell::run_save`] / [`ViewerShell::run_save_with`].
    pub(crate) flow: crate::save_flow::SaveFlow,
    /// The load-side fields every viewer used to re-declare (spec #473).
    pub(crate) load: LoadState,
    /// What the workspace knows about the file that the view cannot, for
    /// building menus without reading the workspace (#692).
    pub(crate) facts: crate::offer::SharedFacts,
}

impl ViewerShell {
    pub(crate) fn new<V: 'static>(
        path: &Path,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        cx: &mut Context<V>,
    ) -> Self {
        Self {
            focus: cx.focus_handle(),
            watch: FileWatch::for_path(path.to_path_buf()),
            workspace_run: Some(on_command),
            flow: Default::default(),
            load: Default::default(),
            facts: Default::default(),
        }
    }

    /// The shell-owned watch-reload predicate (spec #473): auto-reload is
    /// skipped while the viewer is dirty or saving, so unsaved edits
    /// survive external changes and a save is never raced by a reload.
    /// The per-viewer change-detected step consults this instead of an
    /// inline dirty/saving closure.
    pub(crate) fn skip_reload(&self, dirty: bool) -> bool {
        dirty || self.flow.is_saving()
    }

    /// The owning tab's dispatch callback, for windowed tests that
    /// invoke a viewer exactly as its context menu does.
    #[cfg(test)]
    pub(crate) fn dispatch_callback(&self) -> Option<Arc<dyn Fn(Command, &mut Window, &mut App)>> {
        self.workspace_run.clone()
    }

    /// The base surface element: stable element id, the viewer's key
    /// context and the tracked focus handle. Viewers chain their own
    /// listeners, styling and children onto the returned element.
    pub(crate) fn surface(
        &self,
        id: &'static str,
        key_context: &'static str,
    ) -> gpui::Stateful<Div> {
        div()
            .id(id)
            .key_context(key_context)
            .track_focus(&self.focus)
            .role(Role::Group)
            .aria_label(crate::surface_a11y::surface_name(
                self.watch.path(),
                key_context,
            ))
            .size_full()
    }
}

/// One generated menu row: the registry's label paired with its command.
/// Plain data, so menu generation is unit-testable without GPUI.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ViewerMenuRow {
    pub(crate) label: String,
    pub(crate) command: Command,
}

/// One slot in a generated menu: a row or a group separator.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ViewerMenuEntry {
    Row(ViewerMenuRow),
    Separator,
}

/// Assembles a viewer's context-menu descriptor. Rows come from the
/// registry (`registry`) — the same rows the palette and shortcuts show —
/// and a viewer may add its own rows (verbs with bindings but no palette
/// row, like the PDF zoom verbs), group with [`Self::separator`], and
/// gate any row through its filter or `row_when`. The #326 tail is
/// appended by [`Self::build`].
pub(crate) struct ViewerMenuBuilder {
    entries: Vec<ViewerMenuEntry>,
    tail: bool,
}

impl ViewerMenuBuilder {
    /// Start from the `PALETTE_COMMANDS` rows the filter admits, in
    /// registry order.
    pub(crate) fn registry(filter: impl Fn(&Command) -> bool) -> Self {
        Self {
            entries: crate::command_registry::PALETTE_COMMANDS
                .iter()
                .filter(|spec| filter(&spec.command))
                .map(|spec| {
                    ViewerMenuEntry::Row(ViewerMenuRow {
                        label: spec.label.to_owned(),
                        command: spec.command,
                    })
                })
                .collect(),
            tail: true,
        }
    }

    /// A viewer-supplied row for a command that has no palette row.
    pub(crate) fn row(mut self, label: &'static str, command: Command) -> Self {
        self.entries.push(ViewerMenuEntry::Row(ViewerMenuRow {
            label: label.to_owned(),
            command,
        }));
        self
    }

    /// Insert a group separator immediately before the registry row for
    /// `command` (the Word menu's Review/Export groups). A no-op when the
    /// command has no row or a separator already precedes it.
    pub(crate) fn separator_before(mut self, command: Command) -> Self {
        for index in 0..self.entries.len() {
            if let ViewerMenuEntry::Row(row) = &self.entries[index]
                && row.command == command
                && !matches!(
                    index.checked_sub(1).and_then(|i| self.entries.get(i)),
                    Some(ViewerMenuEntry::Separator)
                )
            {
                self.entries.insert(index, ViewerMenuEntry::Separator);
                break;
            }
        }
        self
    }

    /// Replace a registry row's label with a state-dependent one (the
    /// spreadsheet's Edit/View toggle). A no-op when the command has no
    /// row.
    pub(crate) fn label_for(mut self, command: Command, label: String) -> Self {
        for entry in &mut self.entries {
            if let ViewerMenuEntry::Row(row) = entry
                && row.command == command
            {
                row.label = label;
                break;
            }
        }
        self
    }

    pub(crate) fn separator(mut self) -> Self {
        self.entries.push(ViewerMenuEntry::Separator);
        self
    }

    /// Append the external-handoff tail (after one separator) and return
    /// the finished descriptor. Never doubles a separator.
    pub(crate) fn build(mut self) -> Vec<ViewerMenuEntry> {
        if self.tail {
            if !matches!(self.entries.last(), Some(ViewerMenuEntry::Separator) | None) {
                self.entries.push(ViewerMenuEntry::Separator);
            }
            for command in EXTERNAL_HANDOFF_TAIL
                .into_iter()
                .filter(crate::platform::offers)
            {
                self.entries.push(ViewerMenuEntry::Row(ViewerMenuRow {
                    label: match command {
                        Command::ShowInFinder => crate::platform::SHOW_IN_FILE_MANAGER,
                        Command::OpenWith => "Open With…",
                        Command::OpenInDefaultBrowser => "Open in Default Browser",
                        Command::Share => "Share…",
                        Command::ExportMetadata => "Export Metadata as JSON…",
                        _ => unreachable!("tail is fixed"),
                    }
                    .to_owned(),
                    command,
                }));
            }
        }
        self.entries
    }
}

/// The #326 external-handoff rows every viewer context menu appends.
/// #464 adds the native Share Sheet to the same tail.
pub(crate) const EXTERNAL_HANDOFF_TAIL: [Command; 5] = [
    Command::ExportMetadata,
    Command::ShowInFinder,
    Command::OpenWith,
    Command::OpenInDefaultBrowser,
    Command::Share,
];

/// The presenter: turn the descriptor into a real popup menu, resolving
/// shortcut hints live from the keymap and dispatching every row through
/// the owning tab's activation-before-dispatch callback.
pub(crate) fn fill_popup_menu(
    mut menu: PopupMenu,
    entries: &[ViewerMenuEntry],
    run: &Option<Arc<dyn Fn(Command, &mut Window, &mut App)>>,
    window: &mut Window,
) -> PopupMenu {
    let mut pending_separator = false;
    for entry in entries {
        match entry {
            ViewerMenuEntry::Separator => pending_separator = !menu.is_empty(),
            ViewerMenuEntry::Row(row) => {
                if pending_separator {
                    menu = menu.separator();
                    pending_separator = false;
                }
                let run = run.clone();
                let command = row.command;
                menu = menu.item(
                    PopupMenuItem::new(crate::commands::shortcut_label(
                        &row.label,
                        row.command,
                        window,
                    ))
                    .on_click(move |_, window, cx| {
                        if let Some(run) = &run {
                            run(command, window, cx);
                        }
                    }),
                );
            }
        }
    }
    menu
}

/// A sheet tab or rail row: the neutral hover fill, and for the chosen one the
/// selected treatment with a heavier label, so colour is not the only cue.
pub(crate) fn rail_item<E: gpui::Styled + gpui::InteractiveElement + gpui::IntoElement>(
    item: E,
    chosen: bool,
    cx: &gpui::App,
) -> E {
    use gpui::prelude::FluentBuilder as _;
    let hover = crate::ui::hover_fill(cx);
    item.border_1()
        .border_color(gpui::transparent_black())
        .when(chosen, |item| {
            crate::ui::selected_surface(item, cx).font_weight(gpui::FontWeight::SEMIBOLD)
        })
        .when(!chosen, |item| item.hover(move |style| style.bg(hover)))
}

/// The shared load-failure card: document name, metadata lines, the
/// failure reason in the theme's danger color, an optional viewer-built
/// recovery element (the PDF's encrypted-password input), an optional
/// edit-status line, and the #326 Retry / Show in Finder / Open With…
/// triple. Generic over the owning view so the retry closure stays a
/// plain listener; the layout and button wiring are the shell's, not the
/// viewer's.
pub(crate) fn render_error_card<V: 'static>(
    title: &str,
    meta_lines: &[String],
    extra: Option<gpui::AnyElement>,
    status: Option<String>,
    reason: &str,
    retry: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    shell: &ViewerShell,
    cx: &mut Context<V>,
) -> gpui::AnyElement {
    let retry = Arc::new(retry);
    let (reveal, open_with) = (shell.workspace_run.clone(), shell.workspace_run.clone());
    let mut actions = vec![
        crate::ui::labeled_button("viewer-retry", gpui_component::Size::Small)
            .label("Retry")
            .on_click(cx.listener({
                let retry = retry.clone();
                move |this, _, window, cx| retry(this, window, cx)
            }))
            .into_any_element(),
        crate::ui::labeled_button("viewer-reveal", gpui_component::Size::Small)
            .label(crate::platform::SHOW_IN_FILE_MANAGER)
            .on_click(move |_, window, cx| {
                ViewerShell::run_for_listener(&reveal, Command::ShowInFinder, window, cx)
            })
            .into_any_element(),
        crate::ui::labeled_button("viewer-open-with", gpui_component::Size::Small)
            .label("Open With…")
            .on_click(move |_, window, cx| {
                ViewerShell::run_for_listener(&open_with, Command::OpenWith, window, cx)
            })
            .into_any_element(),
    ];
    if !crate::platform::offers(&Command::OpenWith) {
        actions.pop();
    }
    error_card_body(title, meta_lines, extra, status, reason, actions, cx).into_any_element()
}

/// The card's body, shared by [`render_error_card`] and the error tab
/// (spec #776): the caller brings its own action buttons — a view embeds
/// them with `cx.listener`, a bare tab with captured closures.
pub(crate) fn error_card_body(
    title: &str,
    meta_lines: &[String],
    extra: Option<gpui::AnyElement>,
    status: Option<String>,
    reason: &str,
    actions: Vec<gpui::AnyElement>,
    cx: &App,
) -> gpui::Div {
    let theme = cx.theme();
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .child(
            div()
                .max_w(gpui::px(420.))
                .p_4()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(gpui::Text::new(
                            "viewer-error-title".into(),
                            title.to_owned().into(),
                        )),
                )
                .children(meta_lines.iter().enumerate().map(|(index, line)| {
                    div()
                        .text_size(gpui::px(12.))
                        .text_color(theme.muted_foreground)
                        .child(gpui::Text::new(
                            ("viewer-error-line", index).into(),
                            line.clone().into(),
                        ))
                }))
                .child(div().text_color(theme.danger).child(gpui::Text::new(
                    "viewer-error-reason".into(),
                    reason.to_owned().into(),
                )))
                .when_some(extra, |el, extra| el.child(extra))
                .when_some(status, |el, status| {
                    el.child(gpui::Text::new("viewer-error-status".into(), status.into()))
                })
                .child(div().mt_1().flex().items_center().gap_2().children(actions)),
        )
}

/// Ask, over the window showing `view`, whether a save may replace the
/// read-only file at `path`. Without a window there is nobody to agree.
async fn agrees_to_overwrite(
    view: gpui::EntityId,
    path: &std::path::Path,
    cx: &mut gpui::AsyncApp,
) -> bool {
    let answer = cx.update(|cx| {
        cx.with_window(view, |window, cx| {
            window.prompt(
                gpui::PromptLevel::Warning,
                &format!("“{}” is read-only", crate::name(path)),
                Some(&format!(
                    "{} is protected against changes. Overwrite it anyway?",
                    path.display()
                )),
                &["Overwrite", "Cancel"],
                cx,
            )
        })
    });
    match answer {
        Some(answer) => matches!(answer.await, Ok(0)),
        None => false,
    }
}

impl ViewerShell {
    /// Bridge from a GPUI listener context (`&mut App`) to the dispatch
    /// callback, for the error card's fixed buttons.
    fn run_for_listener(
        run: &Option<Arc<dyn Fn(Command, &mut Window, &mut App)>>,
        command: Command,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(run) = run {
            run(command, window, cx);
        }
    }

    /// The bytes entry of the shared save flow (spec #473): serialize →
    /// flow publish → completion judgment → the viewer's completion hook.
    /// `expected` is the viewer's load/save-time stamp — the conflict
    /// guard's baseline; the flow owns everything else. The plan carries
    /// the viewer's busy/stale/closed wording plus any serializer-owned
    /// re-verification re-run immediately before the rename.
    pub(crate) fn run_save<V: 'static>(
        &mut self,
        cx: &mut Context<V>,
        shell_mut: impl Fn(&mut V) -> &mut ViewerShell + Copy + 'static,
        expected: Option<crate::file_watch::Stamp>,
        plan: crate::save_flow::SavePlan,
        serialize: impl FnOnce() -> Result<Vec<u8>, crate::save_flow::SaveFailure> + Send + 'static,
        complete: impl FnOnce(
            &mut V,
            &mut Context<V>,
            Result<crate::save_flow::SaveOutcome, crate::save_flow::SaveFailure>,
        ) -> Result<(), String>
        + 'static,
    ) -> gpui::Task<Result<(), String>> {
        let path = self.watch.path().to_path_buf();
        let reverify = plan.reverify.clone();
        self.run_save_with(
            cx,
            shell_mut,
            plan,
            move || {
                let bytes = serialize()?;
                let reverify = reverify
                    .as_ref()
                    .map(|f| f.as_ref() as &dyn Fn() -> Result<(), crate::save_flow::SaveFailure>);
                let (stamp, bytes) =
                    crate::save_flow::publish_bytes(&path, bytes, expected, reverify)?;
                Ok((crate::save_flow::SaveOutcome { stamp, bytes }, stamp))
            },
            |this, cx, result| complete(this, cx, result.map(|(outcome, _)| outcome)),
        )
    }

    /// The custom-writer entry for formats whose writer stages and renames
    /// itself inside the serializer (the ODT package's verify-by-reparse,
    /// the DOCX raw-copy rewrite). The flow still owns the saving flag,
    /// the background dispatch, the completion-time target re-check
    /// and the watch-stamp observation; the viewer's `work` closure owns
    /// only its format's bytes.
    pub(crate) fn run_save_with<V: 'static, T: Send + 'static>(
        &mut self,
        cx: &mut Context<V>,
        shell_mut: impl Fn(&mut V) -> &mut ViewerShell + Copy + 'static,
        plan: crate::save_flow::SavePlan,
        work: impl FnOnce() -> Result<(T, crate::file_watch::Stamp), crate::save_flow::SaveFailure>
        + Send
        + 'static,
        complete: impl FnOnce(
            &mut V,
            &mut Context<V>,
            Result<(T, crate::file_watch::Stamp), crate::save_flow::SaveFailure>,
        ) -> Result<(), String>
        + 'static,
    ) -> gpui::Task<Result<(), String>> {
        self.run_save_reply(
            cx,
            shell_mut,
            plan,
            |cx| cx.background_executor().spawn(async move { work() }),
            complete,
        )
    }

    /// [`Self::run_save_with`] for a writer that answers later instead of
    /// returning: `start` hands the work over (to the PDF worker's thread)
    /// and returns the reply to wait for, so the UI thread never blocks.
    /// It runs only once the saving flag is taken, so a refused second
    /// save never reaches the writer. Every in-place save passes here, so
    /// this is where a read-only file asks before it is overwritten.
    pub(crate) fn run_save_reply<V: 'static, T: 'static, F>(
        &mut self,
        cx: &mut Context<V>,
        shell_mut: impl Fn(&mut V) -> &mut ViewerShell + Copy + 'static,
        plan: crate::save_flow::SavePlan,
        start: impl FnOnce(&mut Context<V>) -> F + 'static,
        complete: impl FnOnce(
            &mut V,
            &mut Context<V>,
            Result<(T, crate::file_watch::Stamp), crate::save_flow::SaveFailure>,
        ) -> Result<(), String>
        + 'static,
    ) -> gpui::Task<Result<(), String>>
    where
        F: Future<Output = Result<(T, crate::file_watch::Stamp), crate::save_flow::SaveFailure>>
            + 'static,
    {
        if let Err(message) = self.flow.try_begin(&plan.busy) {
            return gpui::Task::ready(Err(message));
        }
        cx.notify();
        let target = self.watch.target();
        let path = self.watch.path().to_path_buf();
        let reply = if omni_core::store::asks_before_overwrite(&path) {
            Err(start)
        } else {
            Ok(start(cx))
        };
        let stale = plan.stale.clone();
        let closed = plan.closed.clone();
        cx.spawn(async move |weak, cx| {
            let result = match reply {
                Ok(reply) => reply.await,
                Err(start) if agrees_to_overwrite(weak.entity_id(), &path, cx).await => {
                    match weak.update(cx, |_, cx| start(cx)) {
                        Ok(reply) => reply.await,
                        Err(_) => return Err(closed),
                    }
                }
                Err(_) => Err(crate::save_flow::SaveFailure::refused(format!(
                    "Not saved: “{}” is read-only",
                    crate::name(&path)
                ))),
            };
            weak.update(cx, |this, cx| {
                let judged = {
                    let shell = shell_mut(this);
                    crate::save_flow::judge_completion(
                        &mut shell.flow,
                        &mut shell.watch,
                        target,
                        &stale,
                        result,
                    )
                };
                cx.notify();
                complete(this, cx, judged)
            })
            .unwrap_or_else(|_| Err(closed))
        })
    }

    /// Write a copy beside the document. It keeps its own never-overwrite
    /// publish step and never touches the watch, but holds the saving flag
    /// so no other save runs meanwhile.
    pub(crate) fn run_copy<V: 'static, T: 'static, F>(
        &mut self,
        cx: &mut Context<V>,
        shell_mut: impl Fn(&mut V) -> &mut ViewerShell + Copy + 'static,
        plan: crate::save_flow::SavePlan,
        start: impl FnOnce(&mut Context<V>) -> F,
        complete: impl FnOnce(
            &mut V,
            &mut Context<V>,
            Result<T, crate::save_flow::SaveFailure>,
        ) -> Result<(), String>
        + 'static,
    ) -> gpui::Task<Result<(), String>>
    where
        F: Future<Output = Result<T, crate::save_flow::SaveFailure>> + 'static,
    {
        if let Err(message) = self.flow.try_begin(&plan.busy) {
            return gpui::Task::ready(Err(message));
        }
        cx.notify();
        let target = self.watch.target();
        let reply = start(cx);
        cx.spawn(async move |weak, cx| {
            let result = reply.await;
            weak.update(cx, |this, cx| {
                let shell = shell_mut(this);
                let judged = crate::save_flow::judge_copy(
                    &mut shell.flow,
                    &shell.watch,
                    target,
                    &plan.stale,
                    result,
                );
                cx.notify();
                complete(this, cx, judged)
            })
            .unwrap_or_else(|_| Err(plan.closed))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer_commands::{AudioCommand, ViewerCommand};

    fn is_audio(command: &Command) -> bool {
        matches!(command, Command::Viewer(ViewerCommand::Audio(_)))
    }

    fn rows_of(entries: &[ViewerMenuEntry]) -> Vec<ViewerMenuRow> {
        entries
            .iter()
            .filter_map(|entry| match entry {
                ViewerMenuEntry::Row(row) => Some(row.clone()),
                ViewerMenuEntry::Separator => None,
            })
            .collect()
    }

    #[test]
    fn rows_come_in_registry_order_with_the_tail_last() {
        let rows = rows_of(&ViewerMenuBuilder::registry(is_audio).build());
        // Every registry audio row plus the five tail rows (#644 adds the report).
        let registry_audio_count = crate::command_registry::PALETTE_COMMANDS
            .iter()
            .filter(|spec| matches!(spec.command, Command::Viewer(ViewerCommand::Audio(_))))
            .count();
        assert_eq!(rows.len(), registry_audio_count + 5);
        // Registry order: the audio rows appear in the same relative order
        // as the registry lists them.
        let mut registry_labels = crate::command_registry::PALETTE_COMMANDS
            .iter()
            .filter(|spec| matches!(spec.command, Command::Viewer(ViewerCommand::Audio(_))))
            .map(|spec| spec.label);
        for row in &rows[..registry_audio_count] {
            assert_eq!(Some(row.label.as_str()), registry_labels.next());
        }
        // The tail closes the menu, after exactly one separator.
        let entries = ViewerMenuBuilder::registry(is_audio).build();
        assert_eq!(entries[entries.len() - 6], ViewerMenuEntry::Separator);
        assert_eq!(rows[rows.len() - 1].command, Command::Share);
        assert_eq!(rows[rows.len() - 2].command, Command::OpenInDefaultBrowser);
    }

    #[test]
    fn build_never_doubles_a_trailing_separator() {
        let entries = ViewerMenuBuilder::registry(is_audio).separator().build();
        assert!(matches!(
            entries[entries.len() - 6],
            ViewerMenuEntry::Separator
        ));
        assert!(!matches!(
            entries[entries.len() - 7],
            ViewerMenuEntry::Separator
        ));
    }

    #[test]
    fn the_filter_admits_only_its_own_viewer() {
        // The viewer's own verbs pass, so the menu can never list a
        // command that dispatches to a different viewer.
        assert!(is_audio(&Command::Viewer(ViewerCommand::Audio(
            AudioCommand::ExportWav
        ))));
        assert!(!is_audio(&Command::Viewer(
            crate::viewer_commands::ViewerCommand::Pdf(
                crate::viewer_commands::PdfCommand::NextPage
            )
        )));
    }

    struct Saver {
        shell: ViewerShell,
        told: Vec<Result<(), &'static str>>,
    }

    type Reply = futures::channel::oneshot::Sender<
        Result<((), crate::file_watch::Stamp), crate::save_flow::SaveFailure>,
    >;

    /// Start a save whose writer answers when the test says so.
    fn save_later(saver: &gpui::Entity<Saver>, cx: &mut gpui::TestAppContext) -> Option<Reply> {
        let sent = std::rc::Rc::new(std::cell::Cell::new(None));
        let sender = sent.clone();
        saver.update(cx, |saver, cx| {
            let plan =
                crate::save_flow::SavePlan::new("busy".into(), "moved".into(), "closed".into());
            saver
                .shell
                .run_save_reply(
                    cx,
                    |saver: &mut Saver| &mut saver.shell,
                    plan,
                    move |_| {
                        let (reply, rx) = futures::channel::oneshot::channel();
                        sender.set(Some(reply));
                        async move {
                            rx.await.unwrap_or_else(|_| {
                                Err(crate::save_flow::SaveFailure::failed("gone"))
                            })
                        }
                    },
                    |saver, _, result| {
                        use crate::save_flow::SaveFailure::*;
                        saver.told.push(match &result {
                            Ok(_) => Ok(()),
                            Err(Conflict(_)) => Err("conflict"),
                            Err(Refused(_)) => Err("refused"),
                            Err(Failed(_)) => Err("failed"),
                        });
                        result.map(|_| ()).map_err(|failure| failure.message())
                    },
                )
                .detach();
        });
        cx.run_until_parked();
        sent.take()
    }

    /// #694: a save that waits for a worker's reply stays the only save
    /// until the reply arrives, and every way it can end is reported once.
    #[gpui::test]
    fn a_save_waits_for_its_workers_reply(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, "saved").unwrap();
        let stamp = crate::file_watch::Stamp::read(&path);
        let saver = cx.new(|cx| Saver {
            shell: ViewerShell::new(&path, Arc::new(|_, _, _| {}), cx),
            told: Vec::new(),
        });

        let reply = save_later(&saver, cx).expect("the writer starts");
        assert!(saver.read_with(cx, |s, _| s.told.is_empty() && s.shell.skip_reload(false)));
        assert!(
            save_later(&saver, cx).is_none(),
            "a second save never starts"
        );
        saver.update(cx, |s, _| s.shell.watch.bump());
        reply.send(Ok(((), stamp))).unwrap();
        cx.run_until_parked();
        saver.read_with(cx, |s, _| {
            assert_eq!(s.told, [Ok(())], "a refresh does not lose the result");
            assert_eq!(s.shell.watch.observed(), Some(stamp));
            assert!(!s.shell.skip_reload(false));
        });

        let conflict = crate::save_flow::SaveFailure::Conflict("changed on disk".into());
        let reply = save_later(&saver, cx).unwrap();
        reply.send(Err(conflict)).unwrap();
        cx.run_until_parked();
        drop(save_later(&saver, cx).expect("a failed save can be retried"));
        cx.run_until_parked();
        let reply = save_later(&saver, cx).expect("so can one whose worker vanished");
        saver.update(cx, |s, _| s.shell.watch.set_path("other.pdf".into()));
        reply.send(Ok(((), stamp))).unwrap();
        cx.run_until_parked();
        saver.read_with(cx, |s, _| {
            assert_eq!(
                s.told,
                [Ok(()), Err("conflict"), Err("failed"), Err("failed")]
            );
            assert_eq!(
                s.shell.watch.observed(),
                None,
                "the new file is not touched"
            );
        });
    }

    /// Spec #473: the shell-owned watch-reload predicate skips auto-reload
    /// while the viewer is dirty or saving, and the shell-hosted load
    /// state starts clean.
    #[gpui::test]
    fn skip_reload_predicate_and_load_state_live_on_the_shell(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mut shell = ViewerShell {
                focus: cx.focus_handle(),
                watch: FileWatch::for_path("watched".into()),
                workspace_run: None,
                flow: Default::default(),
                load: Default::default(),
                facts: Default::default(),
            };
            assert!(!shell.skip_reload(false));
            assert!(shell.skip_reload(true), "a dirty viewer declines reload");
            shell.flow.try_begin("busy").unwrap();
            assert!(shell.skip_reload(false), "a saving viewer declines reload");
            shell.flow.finish();
            assert!(!shell.skip_reload(false));
            assert!(!shell.load.probed);
            assert!(shell.load.error.is_none());
            assert_eq!(shell.load.file_size, 0);
            assert!(shell.load.exporting.is_none());
        });
    }
}
