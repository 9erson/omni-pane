//! The one renderer of a [`Toolbar`].

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, Context, Pixels, Role, SharedString, Window, canvas, div, prelude::*, px,
};
use gpui_base::A11yDisabledExt as _;
use gpui_component::{ActiveTheme as _, Icon, tooltip::Tooltip};
use gpui_kit_assets::IconName;
use omni_core::Id;
use omni_core::pane_menu::TriggerRect;
use omni_core::tab_toolbar::{ControlKind, SaveControl, Tool, ToolGroup, ViewOption};

use super::Toolbar;
use crate::Workspace;
use crate::commands::{self, Command};
use crate::viewer_commands::{
    DocCommand, ImageViewCommand, PdfCommand, SheetCommand, ViewerCommand,
};

/// The id of the Save menu, which sits apart from the other groups.
const SAVE_MENU: &str = "save";

/// The shortcut that runs `command`. ⌘Z, ⌘⇧Z and ⌘S are bound to the shared
/// verbs, which each viewer's own rows stand for.
pub(crate) fn shortcut(command: &Command, w: &Window) -> Option<String> {
    let shared = match command {
        Command::Viewer(
            ViewerCommand::Doc(DocCommand::SaveEdits)
            | ViewerCommand::Sheet(SheetCommand::SaveEdits)
            | ViewerCommand::Pdf(PdfCommand::SaveDocument)
            | ViewerCommand::Image(ImageViewCommand::SaveEdits),
        ) => Some(Command::Save),
        Command::Viewer(
            ViewerCommand::Doc(DocCommand::Undo)
            | ViewerCommand::Sheet(SheetCommand::Undo)
            | ViewerCommand::Pdf(PdfCommand::Undo)
            | ViewerCommand::Image(ImageViewCommand::Undo)
            | ViewerCommand::Audio(crate::viewer_commands::AudioCommand::Undo),
        ) => Some(Command::Undo),
        Command::Viewer(
            ViewerCommand::Doc(DocCommand::Redo)
            | ViewerCommand::Sheet(SheetCommand::Redo)
            | ViewerCommand::Pdf(PdfCommand::Redo)
            | ViewerCommand::Image(ImageViewCommand::Redo)
            | ViewerCommand::Audio(crate::viewer_commands::AudioCommand::Redo),
        ) => Some(Command::Redo),
        _ => None,
    };
    commands::resolved_shortcut(*command, w)
        .or_else(|| shared.and_then(|command| commands::resolved_shortcut(command, w)))
}

/// What a tool's tooltip and spoken description say: its name, its current
/// shortcut, and why it is unavailable.
pub(crate) fn describe(tool: &Tool<Command, IconName>, w: &Window) -> String {
    let text = crate::tooltip::format_tooltip(&tool.label, shortcut(&tool.command, w).as_deref());
    match &tool.unavailable {
        Some(reason) => format!("{text} · {reason}"),
        None => text,
    }
}

fn icon(name: IconName) -> Icon {
    Icon::new(name).size(px(14.)).flex_shrink_0()
}

fn divider(cx: &gpui::App) -> AnyElement {
    div()
        .w(px(1.))
        .h(px(14.))
        .mx_1()
        .flex_shrink_0()
        .bg(cx.theme().border)
        .into_any_element()
}

/// The shared look of a button on the bar.
fn button(id: String) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id)
        .role(Role::Button)
        .h(px(22.))
        .px_1p5()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .rounded_sm()
        .whitespace_nowrap()
}

impl Workspace {
    /// Run a toolbar command on `tab`, which may be in a background pane.
    pub(super) fn press_tool(
        &mut self,
        tab: Id,
        command: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.activate(tab, w, cx);
        self.run(command, w, cx);
    }

    /// Open the dropdown `id` of `tab`'s toolbar beneath its button.
    fn open_tool_group(
        &mut self,
        tab: Id,
        id: &'static str,
        bounds: Bounds<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let Some(toolbar) = self.tab_toolbar(tab, w, cx) else {
            return;
        };
        let group = match &toolbar.save {
            Some(SaveControl {
                menu: Some(menu), ..
            }) if id == SAVE_MENU => Some(menu),
            _ => toolbar.group(id),
        };
        let Some(group) = group else { return };
        let menu = group.menu(&mut |command| shortcut(command, w));
        let trigger = TriggerRect {
            x: bounds.origin.x.to_f64(),
            y: bounds.origin.y.to_f64(),
            width: bounds.size.width.to_f64(),
            height: bounds.size.height.to_f64(),
        };
        crate::ui::present_pane_header_menu(self, menu, trigger, tab, w, cx);
    }

    fn tool_button(
        &self,
        tab: Id,
        tool: &Tool<Command, IconName>,
        text: Option<&'static str>,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let command = tool.command;
        let tip = describe(tool, w);
        let available = tool.is_available();
        button(format!("toolbar-{}-{tab}", tool.label))
            .children(tool.icon.map(icon))
            .children(text)
            .aria_label(tool.label.clone())
            .aria_description(tip.clone())
            .when_some(tool.active, |el, on| {
                el.aria_toggled(crate::ui::toggled(on)).when(on, |el| {
                    el.bg(cx.theme().accent)
                        .text_color(cx.theme().accent_foreground)
                })
            })
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .map(|el| {
                if available {
                    let hover = cx.theme().background;
                    crate::ui::pressable(
                        el.cursor_pointer().when(tool.active != Some(true), |el| {
                            el.hover(move |style| style.bg(hover))
                        }),
                        cx,
                        move |this, w, cx| this.press_tool(tab, command, w, cx),
                    )
                } else {
                    el.text_color(cx.theme().muted_foreground).opacity(0.5)
                }
            })
            .a11y_disabled(!available)
            .into_any_element()
    }

    fn group_button(
        &self,
        tab: Id,
        group: &ToolGroup<Command, IconName>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = group.id;
        let (name, text) = if id == SAVE_MENU {
            ("Save Options", None)
        } else {
            (group.label, Some((icon(group.icon), group.label)))
        };
        let bounds: Rc<Cell<Bounds<Pixels>>> = Default::default();
        let hover = cx.theme().background;
        let el = button(format!("toolbar-group-{id}-{tab}"))
            .relative()
            .when(id == SAVE_MENU, |el| el.px_0p5())
            .child(
                canvas(
                    {
                        let bounds = bounds.clone();
                        move |painted, _, _| bounds.set(painted)
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .when_some(text, |el, (icon, label)| el.child(icon).child(label))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(10.))
                    .flex_shrink_0(),
            )
            .aria_label(name)
            .aria_description("Menu")
            .aria_expanded(false)
            .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
            .cursor_pointer()
            .hover(move |style| style.bg(hover));
        crate::ui::pressable(el, cx, move |this, w, cx| {
            this.open_tool_group(tab, id, bounds.get(), w, cx)
        })
        .into_any_element()
    }

    fn view_segment(
        &self,
        tab: Id,
        view: &ViewOption<Command, IconName>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let command = view.command;
        let el = button(format!("toolbar-view-{}-{tab}", view.label))
            .h(px(20.))
            .role(Role::RadioButton)
            .child(icon(view.icon))
            .child(view.label)
            .aria_label(view.label)
            .aria_toggled(crate::ui::toggled(view.active));
        // Neutral emphasis on the current segment, never the accent.
        if view.active {
            el.bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .into_any_element()
        } else {
            let hover = cx.theme().background;
            crate::ui::pressable(
                el.cursor_pointer()
                    .text_color(cx.theme().muted_foreground)
                    .hover(move |style| style.bg(hover)),
                cx,
                move |this, w, cx| this.press_tool(tab, command, w, cx),
            )
            .into_any_element()
        }
    }

    /// The controls on the left, with a divider between their sections.
    fn toolbar_controls(
        &self,
        tab: Id,
        toolbar: &Toolbar,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut controls = Vec::new();
        let mut section = None;
        for control in &toolbar.controls {
            if section.is_some_and(|last| last != control.section) {
                controls.push(divider(cx));
            }
            section = Some(control.section);
            controls.push(match &control.kind {
                ControlKind::Tool(tool) => self.tool_button(tab, tool, None, w, cx),
                ControlKind::Group(group) => self.group_button(tab, group, cx),
            });
        }
        controls
    }

    /// The Save button and its menu, then the view switch.
    fn toolbar_trailing(
        &self,
        tab: Id,
        toolbar: &Toolbar,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let views: Vec<_> = toolbar
            .views
            .iter()
            .map(|view| self.view_segment(tab, view, cx))
            .collect();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .when_some(toolbar.save.as_ref(), |el, save| {
                el.child(self.tool_button(tab, &save.save, Some("Save"), w, cx))
                    .children(
                        save.menu
                            .as_ref()
                            .map(|menu| self.group_button(tab, menu, cx)),
                    )
            })
            .when(!views.is_empty(), |el| {
                el.when(toolbar.save.is_some(), |el| el.child(divider(cx)))
                    .child(
                        div()
                            .id(("toolbar-views", tab))
                            .role(Role::RadioGroup)
                            .aria_label("View")
                            .flex()
                            .items_center()
                            .gap_0p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(cx.theme().border)
                            .children(views),
                    )
            })
            .into_any_element()
    }

    /// The toolbar row beneath the tab strip, for the pane's active tab.
    pub(crate) fn render_tab_toolbar(
        &self,
        tab: Id,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let toolbar = self.tab_toolbar(tab, w, cx)?;
        Some(
            div()
                .id(("tab-toolbar", tab))
                .debug_selector(move || format!("tab-toolbar-{tab}"))
                .role(Role::Toolbar)
                .aria_label("Tools")
                .h(px(28.))
                .flex_shrink_0()
                .px_1()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_size(px(12.))
                .bg(cx.theme().muted)
                .border_b_1()
                .border_color(cx.theme().border)
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .children(self.toolbar_controls(tab, &toolbar, w, cx)),
                )
                .child(self.toolbar_trailing(tab, &toolbar, w, cx))
                .into_any_element(),
        )
    }
}
