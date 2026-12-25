//! What floats over or docks under the pages: the page and zoom controls, the
//! Go to field and the problem list.

use super::*;
use crate::command_registry::palette_label;
use crate::commands::tooltip_text;
use crate::surface_a11y::OnPress as _;
use crate::text_input::SetText as _;
use gpui::ClickEvent;
use gpui::Role;
use gpui::StatefulInteractiveElement as _;
use gpui_component::{Disableable, Sizable, input::Input};
use std::time::Duration;

fn command(command: ScoreCommand) -> Command {
    Command::Viewer(ViewerCommand::Score(command))
}

impl ScoreView {
    /// Show the controls for a while.
    pub(super) fn reveal_hud(&mut self, cx: &mut Context<Self>) {
        if !self.hud_visible {
            self.hud_visible = true;
            cx.notify();
        }
        self.hud_timer = Some(cx.spawn(async move |weak, cx| {
            loop {
                let delay = Duration::from_millis(crate::pdf::HUD_FADE_DELAY_MS);
                cx.background_executor().timer(delay).await;
                let done = weak.update(cx, |this, cx| {
                    let busy = this.hud_hover || this.go_to.is_some();
                    if !busy {
                        this.hud_visible = false;
                        cx.notify();
                    }
                    !busy
                });
                if done.unwrap_or(true) {
                    return;
                }
            }
        }));
    }

    pub(super) fn open_go_to(&mut self, to: GoTo, window: &mut Window, cx: &mut Context<Self>) {
        if self.pages() == 0 {
            return;
        }
        self.go_to = Some(to);
        self.go_to_error = None;
        self.go_to_input.update(cx, |input, cx| {
            input.set_text("", window, cx);
            let hint = match to {
                GoTo::Page => "Page",
                GoTo::Measure => "Measure or mark",
            };
            input.set_placeholder(hint, window, cx);
        });
        // The palette refocuses the tab after running a command, and the
        // field must win that.
        cx.defer_in(window, |this, window, cx| {
            this.go_to_input
                .update(cx, |input, cx| input.focus(window, cx));
        });
        self.reveal_hud(cx);
        cx.notify();
    }

    pub(super) fn close_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to = None;
        self.go_to_error = None;
        window.focus(&self.shell.focus, cx);
        self.reveal_hud(cx);
        cx.notify();
    }

    pub(super) fn commit_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(to), Some(score)) = (self.go_to, self.score.clone()) else {
            return;
        };
        let entry = self.go_to_input.read(cx).value().trim().to_owned();
        let goal = match to {
            // As in the PDF viewer, numbers past the ends go to the ends.
            GoTo::Page => entry
                .parse::<usize>()
                .ok()
                .map(|page| Goal::Page(page.clamp(1, self.pages()) - 1)),
            GoTo::Measure => score
                .find_measure(&entry, self.measure.unwrap_or(0))
                .map(Goal::Measure),
        };
        if entry.is_empty() {
            return self.close_go_to(window, cx);
        }
        let Some(goal) = goal else {
            self.go_to_error = Some(match to {
                GoTo::Page => format!("“{entry}” is not a page number"),
                GoTo::Measure => format!("No measure or mark “{entry}”"),
            });
            cx.notify();
            return;
        };
        self.goal = Some(goal);
        self.close_go_to(window, cx);
    }

    fn runs(&self, to: ScoreCommand) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        self.runs_command(command(to))
    }

    fn runs_command(&self, to: Command) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let run = self.shell.workspace_run.clone();
        move |_, window, cx| {
            if let Some(run) = &run {
                run(to, window, cx);
            }
        }
    }

    /// Where a row of the problem list leads: the line to correct, or the
    /// measure on the page when the text cannot be edited here.
    pub(super) fn problem_target(&self, problem: &Problem) -> Option<Command> {
        if self.has_source() {
            return problem.line.map(Command::ShowScoreSource);
        }
        let measure = problem.measure.filter(|_| self.engraver.is_some())?;
        Some(command(ScoreCommand::ShowMeasure(measure)))
    }

    pub(super) fn render_hud(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        // A screen reader reaches the controls without a pointer: they are
        // then built while hidden, and painted clear.
        let shown = self.hud_visible || self.go_to.is_some();
        if !shown && !window.is_a11y_active() {
            return None;
        }
        let transport = self.render_transport(window, cx);
        let theme = cx.theme();
        let (border, danger) = (theme.border, theme.danger);
        let button = |id: &'static str, label: &'static str, tip: &'static str, to| {
            crate::ui::labeled_button(id, gpui_component::Size::XSmall)
                .label(label)
                .accessibility_label(tip)
                .tooltip(tooltip_text(tip, command(to), window))
                .on_click(self.runs(to))
        };
        // A label that opens the Go to field when clicked.
        let field = |id: &'static str, label: String, to| {
            div()
                .id(id)
                .role(Role::Button)
                // What it opens, then what it shows.
                .aria_label(match palette_label(&command(to)) {
                    Some(name) => format!("{name} {label}"),
                    None => label.clone(),
                })
                .cursor_pointer()
                .on_click(self.runs(to))
                .child(label)
        };
        let rule = || div().w(px(1.)).h(px(16.)).bg(border);
        let measure = self.playing_measure().or(self.measure);
        let measure = self.score.as_ref().zip(measure);
        let measure = measure.and_then(|(score, at)| score.measures.get(at));
        let input = self.go_to.map(|_| {
            div()
                .key_context(crate::command_registry::KEY_CTX_SCORE_GOTO)
                .w(px(130.))
                .child(Input::new(&self.go_to_input).aria_label("Go to").xsmall())
        });
        let pill = div()
            .id("score-hud")
            .occlude()
            .on_hover(cx.listener(|this, hovered: &bool, _, _| this.hud_hover = *hovered))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(theme.popover)
            .shadow_md()
            .text_size(px(12.))
            .child(
                button(
                    "score-previous",
                    "‹",
                    "Previous Page",
                    ScoreCommand::PreviousPage,
                )
                .disabled(self.page == 0),
            )
            .child(field(
                "score-page",
                format!("{} of {}", self.page + 1, self.pages()),
                ScoreCommand::GoToPage,
            ))
            .child(
                button("score-next", "›", "Next Page", ScoreCommand::NextPage)
                    .disabled(self.page + 1 >= self.pages()),
            )
            .children(measure.map(|measure| {
                field(
                    "score-measure",
                    format!("m. {}", measure.number),
                    ScoreCommand::GoToMeasure,
                )
            }))
            .children(input)
            .children(
                self.go_to_error
                    .clone()
                    .map(|error| div().text_color(danger).child(error)),
            )
            .child(rule())
            .child(button(
                "score-zoom-out",
                "-",
                "Zoom Out",
                ScoreCommand::ZoomOut,
            ))
            .child(self.zoom_label())
            .child(button(
                "score-zoom-in",
                "+",
                "Zoom In",
                ScoreCommand::ZoomIn,
            ))
            .child(rule())
            .child(button(
                "score-fit-width",
                "Fit Width",
                "Fit Width",
                ScoreCommand::ZoomFit,
            ))
            .child(button(
                "score-fit-page",
                "Fit Page",
                "Fit Page",
                ScoreCommand::ZoomFitPage,
            ));
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(14.))
                .when(!shown, |el| el.opacity(0.))
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .children(transport)
                .child(pill)
                .into_any_element(),
        )
    }

    pub(super) fn render_problems(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.muted);
        let rows = self.problems.iter().enumerate().map(|(index, problem)| {
            let row = div()
                .id(("score-problem", index))
                .role(Role::Button)
                .aria_label(problem.label.clone())
                .px_3()
                .py_0p5()
                .child(problem.label.clone());
            match self.problem_target(problem) {
                Some(target) => row
                    .cursor_pointer()
                    .hover(move |row| row.bg(hover))
                    .on_press(self.runs_command(target)),
                None => row,
            }
        });
        let list = div()
            .id("score-problem-list")
            .max_h(px(160.))
            .overflow_y_scroll()
            .pb_1()
            .children(rows);
        div()
            .debug_selector(|| "score-problems".into())
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_size(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_1()
                    .text_color(muted)
                    .child(gpui::text!("Problems"))
                    .child(
                        crate::ui::labeled_button(
                            "score-problems-close",
                            gpui_component::Size::XSmall,
                        )
                        .label("×")
                        .accessibility_label("Close Problems")
                        .on_click(self.runs(ScoreCommand::ToggleProblems)),
                    ),
            )
            .child(list)
            .into_any_element()
    }
}
