mod input;
mod paint;
mod session;

use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use gpui::Role;
use gpui_component::live_region::LiveRegion;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use std::{env, path::PathBuf, time::Duration};

use alacritty_terminal::{
    event::{Event, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as GridPoint, Side},
    selection::{Selection, SelectionType},
    term::TermMode,
};
use gpui::{
    App, Bounds, ClipboardItem, Context, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, ScrollEvent, Size, Task, Window, canvas, div,
    font, prelude::*, px, size,
};
use gpui_component::ActiveTheme;
use session::{Session, Size as GridSize};

pub struct Terminal {
    focus: FocusHandle,
    session: Option<Session>,
    events: Option<Task<()>>,
    monitor: Option<Task<()>>,
    cwd: PathBuf,
    shell: String,
    title: String,
    busy: bool,
    exit: Option<String>,
    started: std::time::Instant,
    bounds: Bounds<Pixels>,
    cell: Size<Pixels>,
    size: GridSize,
    scroll: f32,
    /// Runtime-only command typed into the PTY once the shell is up
    /// (the Run Python Script seed). Never persisted: the resource and
    /// session restore carry only the working directory.
    pending_seed: Option<String>,
    prompt_seen: bool,
}

impl Terminal {
    pub fn new(cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        cx.on_focus(&focus, window, |this, _, cx| this.focus_changed(true, cx))
            .detach();
        cx.on_blur(&focus, window, |this, _, cx| this.focus_changed(false, cx))
            .detach();
        let mut terminal = Self {
            focus,
            session: None,
            events: None,
            monitor: None,
            cwd,
            shell: env::var("SHELL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "/bin/zsh".into()),
            title: String::new(),
            busy: false,
            exit: None,
            started: std::time::Instant::now(),
            bounds: Bounds::default(),
            cell: size(px(8.), px(18.)),
            size: GridSize(WindowSize {
                num_lines: 24,
                num_cols: 80,
                cell_width: 8,
                cell_height: 18,
            }),
            scroll: 0.,
            pending_seed: None,
            prompt_seen: false,
        };
        terminal.start(cx);
        terminal
    }

    pub fn title(&self) -> String {
        if !self.title.is_empty() {
            return self.title.clone();
        }
        self.cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Terminal".into())
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Shell".into(), self.shell.clone()),
            ("Directory".into(), self.cwd.display().to_string()),
            (
                "Size".into(),
                format!("{} × {}", self.size.columns(), self.size.screen_lines()),
            ),
            (
                "Status".into(),
                self.exit
                    .clone()
                    .unwrap_or_else(|| if self.busy() { "Running" } else { "Ready" }.into()),
            ),
        ];
        if self.exit.is_none()
            && let Some(session) = &self.session
        {
            let secs = self.started.elapsed().as_secs();
            rows.push((
                "Session age".into(),
                format!("{}m {}s", secs / 60, secs % 60),
            ));
            rows.push(("Shell PID".into(), session.pid().to_string()));
        }
        rows
    }

    pub(super) fn selected_output(&self) -> Option<String> {
        self.session
            .as_ref()?
            .grid
            .lock()
            .selection_to_string()
            .filter(|s| !s.is_empty())
    }

    /// Whether there is selected output, without copying it.
    pub(super) fn has_selection(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            let grid = session.grid.lock();
            grid.selection
                .as_ref()
                .is_some_and(|selection| selection.to_range(&grid).is_some())
        })
    }

    #[cfg(test)]
    pub(super) fn select_all_for_test(&self, cx: &mut Context<Self>) {
        let mut grid = self.session.as_ref().unwrap().grid.lock();
        let mut selection = Selection::new(
            SelectionType::Lines,
            GridPoint::new(Line(0), Column(0)),
            alacritty_terminal::index::Side::Left,
        );
        selection.update(
            GridPoint::new(Line(1), Column(0)),
            alacritty_terminal::index::Side::Right,
        );
        grid.selection = Some(selection);
        cx.notify();
    }

    pub fn cwd(&self) -> PathBuf {
        self.cwd.clone()
    }

    pub(super) fn footer_status(&self) -> Option<&str> {
        self.exit.as_deref().or(self.busy.then_some("Running"))
    }

    #[cfg(test)]
    pub(super) fn write_for_test(&self, text: &str) {
        self.session.as_ref().unwrap().write(text.into());
    }

    pub fn busy(&self) -> bool {
        self.exit.is_none() && self.session.as_ref().is_some_and(Session::busy)
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.events = None;
        self.monitor = None;
        self.session = None;
        self.title.clear();
        self.busy = false;
        self.scroll = 0.;
        self.exit = None;
        self.started = std::time::Instant::now();
        self.pending_seed = None;
        self.prompt_seen = false;
        let (session, rx) = match Session::start(&self.cwd, &self.shell, self.size) {
            Ok(pair) => pair,
            Err(err) => {
                omni_core::observability::error(
                    "omni_pane::terminal",
                    "pty_spawn_error",
                    format!("Failed to spawn PTY: {err}"),
                    Some(serde_json::json!({
                        "cwd": self.cwd.display().to_string(),
                        "shell": &self.shell,
                        "error": err.to_string(),
                    })),
                );
                self.exit = Some(format!("Couldn’t start shell · {err}"));
                return;
            }
        };
        self.session = Some(session);
        self.events = Some(cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut batch = vec![first];
                while batch.len() < 512
                    && let Ok(event) = rx.try_recv()
                {
                    batch.push(event);
                }
                let running = this.update(cx, |this, cx| {
                    for event in batch {
                        this.event(event, cx);
                    }
                    cx.notify();
                    this.exit.is_none()
                });
                if !running.unwrap_or(false) {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
            }
        }));
        self.monitor = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        let Some(session) = &this.session else {
                            return false;
                        };
                        if this.exit.is_some() {
                            return false;
                        }
                        let cwd = session.cwd();
                        let busy = session.busy();
                        if busy != this.busy || cwd.as_ref().is_some_and(|p| p != &this.cwd) {
                            if let Some(cwd) = cwd {
                                this.cwd = cwd;
                            }
                            this.busy = busy;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        }));
    }

    /// Queue a command to be typed into the running PTY as shell input once
    /// the shell has produced its first output. The command line-disciplines
    /// in the tty and executes at the prompt; the tab stays open afterwards.
    pub fn seed(&mut self, command: String, cx: &mut Context<Self>) {
        if self.exit.is_some() {
            return;
        }
        self.pending_seed = Some(command);
        cx.spawn(async move |this, cx| {
            // Wait for the shell's prompt (its first output); a bounded
            // fallback keeps a silent shell from swallowing the seed.
            for _ in 0..50 {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if this.update(cx, |this, _| this.prompt_seen).unwrap_or(true) {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if let Some(command) = this.pending_seed.take()
                    && this.exit.is_none()
                    && let Some(session) = &this.session
                {
                    session.write(command);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn event(&mut self, event: Event, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        match event {
            Event::Wakeup => self.prompt_seen = true,
            Event::Title(title) => {
                self.title = title
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(256)
                    .collect()
            }
            Event::ResetTitle => self.title.clear(),
            Event::ChildExit(status) => self.exit = Some(format!("Shell exited · {status}")),
            Event::Exit if self.exit.is_none() => self.exit = Some("Shell exited".into()),
            Event::PtyWrite(text) => session.write(text),
            Event::TextAreaSizeRequest(format) => session.write(format(self.size.0)),
            Event::ColorRequest(index, format) => {
                let color = paint::query_color(index, session.grid.lock().colors(), cx.theme());
                session.write(format(color));
            }
            _ => {}
        }
    }

    fn focus_changed(&self, focused: bool, cx: &mut Context<Self>) {
        if let Some(session) = &self.session
            && session.grid.lock().mode().contains(TermMode::FOCUS_IN_OUT)
        {
            session.write(if focused { "\x1b[I" } else { "\x1b[O" }.into());
        }
        cx.notify();
    }

    fn layout(&mut self, bounds: Bounds<Pixels>, window: &Window, cx: &App) {
        self.bounds = bounds;
        let text = window.text_system();
        let font = font(cx.theme().mono_font_family.clone());
        let font_size = cx.theme().mono_font_size;
        let width = text
            .advance(text.resolve_font(&font), font_size, 'M')
            .map(|s| s.width)
            .unwrap_or(px(8.))
            .max(px(1.));
        self.cell = size(width, (font_size * 1.4).ceil().max(px(1.)));
        if bounds.size.width < width * 2. || bounds.size.height < self.cell.height {
            return;
        }
        let cols = (bounds.size.width / width) as u16;
        let lines = (bounds.size.height / self.cell.height) as u16;
        if cols == self.size.0.num_cols && lines == self.size.0.num_lines {
            return;
        }
        self.size = GridSize(WindowSize {
            num_cols: cols,
            num_lines: lines,
            cell_width: f32::from(width).round() as u16,
            cell_height: f32::from(self.cell.height) as u16,
        });
        if let Some(session) = &self.session {
            session.resize(self.size);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let stroke = &event.keystroke;
        let mode = *session.grid.lock().mode();
        let text = if stroke.modifiers.platform {
            match stroke.key.as_str() {
                "c" => {
                    if let Some(text) = session.grid.lock().selection_to_string() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                    None
                }
                "v" => cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .map(|text| input::paste(&text, mode)),
                "a" => {
                    let mut grid = session.grid.lock();
                    let mut sel = Selection::new(
                        SelectionType::Simple,
                        GridPoint::new(grid.topmost_line(), Column(0)),
                        Side::Left,
                    );
                    sel.update(
                        GridPoint::new(grid.bottommost_line(), grid.last_column()),
                        Side::Right,
                    );
                    grid.selection = Some(sel);
                    None
                }
                _ => return,
            }
        } else if stroke.modifiers.shift && matches!(stroke.key.as_str(), "pageup" | "pagedown") {
            session
                .grid
                .lock()
                .scroll_display(if stroke.key == "pageup" {
                    Scroll::PageUp
                } else {
                    Scroll::PageDown
                });
            None
        } else {
            let Some(text) = input::encode(stroke, mode) else {
                return;
            };
            Some(text)
        };
        if let Some(text) = text
            && self.exit.is_none()
        {
            let mut grid = session.grid.lock();
            grid.selection = None;
            grid.scroll_display(Scroll::Bottom);
            drop(grid);
            session.write(text);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn position(&self, pos: Point<Pixels>, offset: usize) -> (GridPoint, Side) {
        let p = pos - self.bounds.origin;
        let col = (p.x / self.cell.width).clamp(0., self.size.columns() as f32 - 0.01);
        let row = (p.y / self.cell.height).clamp(0., self.size.screen_lines() as f32 - 1.);
        let side = if col.fract() < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        (
            GridPoint::new(Line(row as i32 - offset as i32), Column(col as usize)),
            side,
        )
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let Some(session) = &self.session else { return };
        let mut grid = session.grid.lock();
        let (point, side) = self.position(event.position, grid.grid().display_offset());
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            3.. => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        grid.selection = Some(Selection::new(kind, point, side));
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !event.dragging() {
            return;
        }
        let Some(session) = &self.session else { return };
        let mut grid = session.grid.lock();
        let (point, side) = self.position(event.position, grid.grid().display_offset());
        if let Some(selection) = grid.selection.as_mut() {
            selection.update(point, side);
            cx.notify();
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        self.scroll += event.delta.pixel_delta(self.cell.height).y / self.cell.height;
        let lines = self.scroll.trunc() as i32;
        self.scroll -= lines as f32;
        if lines == 0 {
            return;
        }
        let mut grid = session.grid.lock();
        if grid
            .mode()
            .contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
        {
            let key = if lines > 0 { "\x1bOA" } else { "\x1bOB" };
            session.write(key.repeat(lines.unsigned_abs().min(100) as usize));
        } else {
            grid.scroll_display(Scroll::Delta(lines));
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl TabCapabilities for gpui::Entity<Terminal> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        !matches!(command, crate::commands::Command::TerminalExport(_))
            || self.read(cx).has_selection()
    }

    fn activity(&self, cx: &gpui::App) -> Activity {
        if self.read(cx).busy() {
            Activity::Busy
        } else {
            Activity::Idle
        }
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        TabSummary::Terminal {
            cwd: self.read(cx).cwd().display().to_string(),
        }
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        info: &mut TabFooterInfo,
        cx: &gpui::App,
    ) -> Option<String> {
        if let Some(status) = self.read(cx).footer_status() {
            info.prepend(status);
        }
        None
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(omni_core::Resource::Terminal(self.read(cx).cwd()))
    }

    fn live_title(&self, cx: &gpui::App) -> Option<String> {
        Some(self.read(cx).title())
    }

    fn set_path(&self, _: std::path::PathBuf, _: &mut gpui::Window, _: &mut gpui::App) {}

    fn toolbar_state(
        &self,
        _: &gpui::App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        None
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl Focusable for Terminal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Terminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let layout = view.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .id("terminal")
            .role(Role::Terminal)
            .aria_label(format!("{}, terminal", self.title()))
            .track_focus(&self.focus)
            .key_context("Terminal")
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(8.))
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                    .on_mouse_move(cx.listener(Self::mouse_move))
                    .on_scroll(cx.listener(Self::scroll))
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                layout.update(cx, |this, cx| this.layout(bounds, window, cx))
                            },
                            move |bounds, _, window, cx| {
                                view.update(cx, |this, cx| this.paint(bounds, window, cx))
                            },
                        )
                        .size_full(),
                    ),
            )
            .when_some(self.exit.clone(), |el, exit| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .p_2()
                        .gap_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .text_sm()
                        .child(LiveRegion::new("terminal-exit", exit))
                        .child(
                            crate::ui::labeled_button("restart", gpui_component::Size::Small)
                                .label("Restart")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start(cx);
                                    this.focus.focus(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
            })
    }
}
