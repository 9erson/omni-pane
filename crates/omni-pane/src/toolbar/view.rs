//! The one renderer of a [`Toolbar`].

use std::rc::Rc;

use gpui::{
    AnyElement, Context, KeyDownEvent, Role, SharedString, Window, canvas, div, prelude::*, px,
};
use gpui_base::A11yDisabledExt as _;
use gpui_component::{ActiveTheme as _, Icon, tooltip::Tooltip};
use gpui_kit_assets::IconName;
use omni_core::Id;
use omni_core::pane_menu::{MenuDescriptor, TriggerRect};
use omni_core::tab_toolbar::{ControlKind, Tool, ToolGroup, ViewOption, overflow_menu};

use super::Toolbar;
use super::row::{RowControl, Stop, ToolbarNav, ToolbarRow, Trailing};
use crate::Workspace;
use crate::commands::{self, Command};
use crate::viewer_commands::{
    DocCommand, ImageViewCommand, PdfCommand, SheetCommand, ViewerCommand,
};

/// The id of the Save menu, which sits apart from the other groups.
const SAVE_MENU: &str = "save";

/// The id of the `»` menu.
const MORE: &str = "more";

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

fn chevron(name: IconName) -> AnyElement {
    Icon::new(name)
        .size(px(10.))
        .flex_shrink_0()
        .into_any_element()
}

/// How the keyboard and the `»` menu refer to a control.
fn stop_of(kind: &ControlKind<Command, IconName>) -> Stop {
    match kind {
        ControlKind::Tool(tool) => Stop::Tool(tool.command),
        ControlKind::Group(group) => Stop::Group(group.id),
        ControlKind::Style(style) => Stop::Style(style.id),
    }
}

fn divider(cx: &gpui::App) -> AnyElement {
    div()
        .px_1()
        .child(div().w(px(1.)).h(px(14.)).bg(cx.theme().border))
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
        .border_1()
        .border_color(gpui::transparent_black())
        .whitespace_nowrap()
}

/// How the controls of one frame are drawn.
struct Bar<'a> {
    tab: Id,
    nav: &'a Rc<ToolbarNav>,
    /// The control the keyboard is on, while the toolbar has focus.
    highlighted: Option<Stop>,
}

impl Bar<'_> {
    /// Mark `el` as the control the keyboard is on, if it is.
    fn highlight(
        &self,
        el: gpui::Stateful<gpui::Div>,
        stop: Stop,
        cx: &gpui::App,
    ) -> gpui::Stateful<gpui::Div> {
        el.when(self.highlighted == Some(stop), |el| {
            el.aria_active_descendant().border_color(cx.theme().ring)
        })
    }
}

impl Workspace {
    /// Run a toolbar command on `tab`, which may be in a background pane.
    pub(crate) fn press_tool(
        &mut self,
        tab: Id,
        command: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.activate(tab, w, cx);
        let outer = self.toolbar_scope.replace(true);
        self.run(command, w, cx);
        self.toolbar_scope.set(outer);
    }

    /// The dropdown `id` of `tab`'s toolbar as it is now, as a menu.
    pub(super) fn tool_menu(
        &self,
        tab: Id,
        id: &str,
        w: &Window,
        cx: &gpui::App,
    ) -> Option<MenuDescriptor<Command>> {
        let toolbar = self.tab_toolbar(tab, w, cx)?;
        let mut shortcut = |command: &Command| shortcut(command, w);
        if id == MORE {
            let nav = self.toolbar_nav.borrow().get(&tab)?.clone();
            let hidden = nav.hidden.borrow();
            let controls = toolbar
                .controls
                .iter()
                .filter(|control| hidden.contains(&stop_of(&control.kind)));
            return Some(overflow_menu(controls, &mut shortcut));
        }
        let group = match &toolbar.save {
            Some(save) if id == SAVE_MENU => save.menu.as_ref(),
            _ => toolbar.group(id),
        };
        Some(group?.menu(&mut shortcut))
    }

    /// Open the dropdown `id` of `tab`'s toolbar beneath its button.
    fn open_tool_menu(
        &mut self,
        tab: Id,
        id: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let bounds = self
            .toolbar_nav
            .borrow()
            .get(&tab)
            .and_then(|nav| nav.bounds.borrow().get(id).copied());
        let (Some(menu), Some(bounds)) = (self.tool_menu(tab, id, w, cx), bounds) else {
            return;
        };
        let trigger = TriggerRect {
            x: bounds.origin.x.to_f64(),
            y: bounds.origin.y.to_f64(),
            width: bounds.size.width.to_f64(),
            height: bounds.size.height.to_f64(),
        };
        crate::ui::present_tool_menu(self, menu, trigger, tab, w, cx);
    }

    /// Open the shared Style popover `id` beneath its button.
    fn open_style_popover(
        &mut self,
        tab: Id,
        id: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let bounds = self
            .toolbar_nav
            .borrow()
            .get(&tab)
            .and_then(|nav| nav.bounds.borrow().get(id).copied());
        let Some(toolbar) = self.tab_toolbar(tab, w, cx) else {
            return;
        };
        let (Some(style), Some(bounds)) = (toolbar.style(id).cloned(), bounds) else {
            return;
        };
        if !style.is_available() {
            return;
        }
        let trigger = TriggerRect {
            x: bounds.origin.x.to_f64(),
            y: bounds.origin.y.to_f64(),
            width: bounds.size.width.to_f64(),
            height: bounds.size.height.to_f64(),
        };
        self.teardown_pane_menu_popover(w, cx);
        let size = w.viewport_size();
        self.style_popover = Some(super::style_popover::StylePopover::open(
            tab,
            style,
            trigger,
            (size.width.to_f64(), size.height.to_f64()),
        ));
        self.popover_opened(w, cx);
    }

    /// Do what a click on the highlighted control does.
    fn press_stop(&mut self, tab: Id, stop: Stop, w: &mut Window, cx: &mut Context<Self>) {
        let Some(toolbar) = self.tab_toolbar(tab, w, cx) else {
            return;
        };
        match stop {
            Stop::Group(id) => self.open_tool_menu(tab, id, w, cx),
            Stop::Style(id) => self.open_style_popover(tab, id, w, cx),
            Stop::Tool(command) => {
                let available = toolbar.controls.iter().any(|control| match &control.kind {
                    ControlKind::Tool(tool) => tool.command == command && tool.is_available(),
                    ControlKind::Group(_) | ControlKind::Style(_) => false,
                });
                if available {
                    self.press_tool(tab, command, w, cx);
                }
            }
            Stop::Save => {
                if let Some(save) = toolbar.save.filter(|save| save.save.is_available()) {
                    self.press_tool(tab, save.save.command, w, cx);
                }
            }
            Stop::View(index) => {
                if let Some(view) = toolbar.views.get(index).filter(|view| !view.active) {
                    self.press_tool(tab, view.command, w, cx);
                }
            }
        }
    }

    /// Arrow keys move along the bar, Return and Space press, Down opens a
    /// menu, and Escape goes back to the content.
    fn on_toolbar_key(
        &mut self,
        tab: Id,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        let Some(nav) = self.toolbar_nav.borrow().get(&tab).cloned() else {
            return;
        };
        match keystroke.key.as_str() {
            "left" => nav.step(-1),
            "right" => nav.step(1),
            "home" => nav.go_to_end(false),
            "end" => nav.go_to_end(true),
            "escape" => self.activate(tab, w, cx),
            key @ ("enter" | "space" | "down") => match nav.current.get() {
                Some(stop @ (Stop::Group(_) | Stop::Style(_))) => self.press_stop(tab, stop, w, cx),
                Some(stop) if key != "down" => self.press_stop(tab, stop, w, cx),
                _ => {}
            },
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Put the keyboard on the active tab's toolbar.
    pub(crate) fn focus_toolbar(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let tab = self.state.current();
        let nav = self
            .toolbar_nav
            .borrow()
            .get(&tab)
            .filter(|_| self.has_toolbar(tab, cx))
            .cloned();
        if let Some(nav) = nav {
            nav.go_to_end(false);
            w.focus(&nav.focus, cx);
            cx.notify();
        }
    }

    fn tool_button(
        &self,
        bar: &Bar<'_>,
        stop: Stop,
        tool: &Tool<Command, IconName>,
        text: Option<&'static str>,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = bar.tab;
        let command = tool.command;
        let tip = describe(tool, w);
        let available = tool.is_available();
        button(format!("toolbar-{}-{tab}", tool.label))
            .children(tool.icon.map(icon))
            .children(text)
            .map(|el| bar.highlight(el, stop, cx))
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

    fn menu_button(
        &self,
        bar: &Bar<'_>,
        id: &'static str,
        name: &'static str,
        face: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = bar.tab;
        let nav = bar.nav.clone();
        let hover = cx.theme().background;
        let el = button(format!("toolbar-group-{id}-{tab}"))
            .relative()
            .when(face.len() == 1, |el| el.px_0p5())
            .child(
                canvas(
                    move |painted, _, _| {
                        nav.bounds.borrow_mut().insert(id, painted);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .children(face)
            .map(|el| bar.highlight(el, Stop::Group(id), cx))
            .aria_label(name)
            .aria_description("Menu")
            .aria_expanded(false)
            .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
            .cursor_pointer()
            .hover(move |style| style.bg(hover));
        crate::ui::pressable(el, cx, move |this, w, cx| {
            this.open_tool_menu(tab, id, w, cx)
        })
        .into_any_element()
    }

    fn group_button(
        &self,
        bar: &Bar<'_>,
        group: &ToolGroup<Command, IconName>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let face = vec![
            icon(group.icon).into_any_element(),
            group.label.into_any_element(),
            chevron(IconName::ChevronDown),
        ];
        self.menu_button(bar, group.id, group.label, face, cx)
    }

    fn style_button(
        &self,
        bar: &Bar<'_>,
        style: &omni_core::tab_toolbar::StyleControl<Command>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = bar.tab;
        let nav = bar.nav.clone();
        let id = style.id;
        let available = style.is_available();
        let tip = match &style.unavailable {
            Some(reason) => format!("{} · {reason}", style.label),
            None => style.label.to_owned(),
        };
        let open = self
            .style_popover
            .as_ref()
            .is_some_and(|popover| popover.tab == tab && popover.style.id == id);
        let el = button(format!("toolbar-style-{id}-{tab}"))
            .relative()
            .child(
                canvas(
                    move |painted, _, _| {
                        nav.bounds.borrow_mut().insert(id, painted);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(icon(IconName::Palette))
            .child(style.label)
            .child(chevron(IconName::ChevronDown))
            .map(|el| bar.highlight(el, Stop::Style(id), cx))
            .aria_label(style.label)
            .aria_description(tip.clone())
            .aria_expanded(open)
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
        if available {
            let hover = cx.theme().background;
            crate::ui::pressable(
                el.cursor_pointer().hover(move |s| s.bg(hover)),
                cx,
                move |this, w, cx| this.open_style_popover(tab, id, w, cx),
            )
            .a11y_disabled(false)
            .into_any_element()
        } else {
            el.text_color(cx.theme().muted_foreground)
                .opacity(0.5)
                .a11y_disabled(true)
                .into_any_element()
        }
    }

    fn view_segment(
        &self,
        bar: &Bar<'_>,
        index: usize,
        view: &ViewOption<Command, IconName>,
        labelled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = bar.tab;
        let command = view.command;
        let name = view.label;
        let el = button(format!("toolbar-view-{name}-{tab}"))
            .h(px(20.))
            .role(Role::RadioButton)
            .child(icon(view.icon))
            .children(labelled.then_some(name))
            .when(!labelled, |el| {
                el.px_0p5()
                    .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
            })
            .aria_label(name)
            .aria_toggled(crate::ui::toggled(view.active));
        // Neutral emphasis on the current segment, never the accent.
        if view.active {
            let el = el.bg(cx.theme().background).border_color(cx.theme().border);
            bar.highlight(el, Stop::View(index), cx).into_any_element()
        } else {
            let hover = cx.theme().background;
            crate::ui::pressable(
                bar.highlight(el, Stop::View(index), cx)
                    .cursor_pointer()
                    .text_color(cx.theme().muted_foreground)
                    .hover(move |style| style.bg(hover)),
                cx,
                move |this, w, cx| this.press_tool(tab, command, w, cx),
            )
            .into_any_element()
        }
    }

    /// The Save button and its menu, then the view switch.
    fn toolbar_trailing(
        &self,
        bar: &Bar<'_>,
        toolbar: &Toolbar,
        labelled: bool,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = bar.tab;
        let views: Vec<_> = toolbar
            .views
            .iter()
            .enumerate()
            .map(|(index, view)| self.view_segment(bar, index, view, labelled, cx))
            .collect();
        let text = labelled.then_some("Save");
        let save = toolbar
            .save
            .as_ref()
            .map(|save| self.tool_button(bar, Stop::Save, &save.save, text, w, cx));
        let menu = toolbar
            .save
            .as_ref()
            .and_then(|save| save.menu.as_ref())
            .map(|_| {
                let face = vec![chevron(IconName::ChevronDown)];
                self.menu_button(bar, SAVE_MENU, "Save Options", face, cx)
            });
        div()
            // Both variants are measured each frame.
            .id(SharedString::from(format!("toolbar-trailing-{labelled}")))
            .flex()
            .flex_shrink_0()
            .items_center()
            // Keeps the last tool apart from Save.
            .when(!toolbar.controls.is_empty(), |el| el.pl_2())
            .children(save)
            .children(menu)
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
        let nav = self
            .toolbar_nav
            .borrow_mut()
            .entry(tab)
            .or_insert_with(|| ToolbarNav::new(cx))
            .clone();
        let bar = Bar {
            tab,
            nav: &nav,
            highlighted: nav.current.get().filter(|_| nav.focus.is_focused(w)),
        };
        let controls = toolbar
            .controls
            .iter()
            .map(|control| {
                let stop = stop_of(&control.kind);
                RowControl {
                    section: control.section,
                    priority: control.priority,
                    stop,
                    element: match &control.kind {
                        ControlKind::Tool(tool) => self.tool_button(&bar, stop, tool, None, w, cx),
                        ControlKind::Group(group) => self.group_button(&bar, group, cx),
                        ControlKind::Style(style) => self.style_button(&bar, style, cx),
                    },
                }
            })
            .collect();
        let save = toolbar.save.as_ref().map(|save| {
            let menu = save.menu.as_ref().map(|_| Stop::Group(SAVE_MENU));
            [Some(Stop::Save), menu]
        });
        let row = ToolbarRow {
            controls,
            more: self.menu_button(
                &bar,
                MORE,
                "More Tools",
                vec![icon(IconName::ChevronsRight).into_any_element()],
                cx,
            ),
            more_stop: Stop::Group(MORE),
            trailing: Trailing {
                full: self.toolbar_trailing(&bar, &toolbar, true, w, cx),
                compact: self.toolbar_trailing(&bar, &toolbar, false, w, cx),
                stops: save
                    .into_iter()
                    .flatten()
                    .flatten()
                    .chain((0..toolbar.views.len()).map(Stop::View))
                    .collect(),
            },
            divider: Box::new(divider),
            nav: nav.clone(),
        };
        Some(
            div()
                .id(("tab-toolbar", tab))
                .debug_selector(move || format!("tab-toolbar-{tab}"))
                .role(Role::Toolbar)
                .aria_label("Tools")
                .track_focus(&nav.focus.clone().tab_stop(true))
                .on_key_down(
                    cx.listener(move |this, event, w, cx| this.on_toolbar_key(tab, event, w, cx)),
                )
                // A click on the bar leaves the keyboard where it was.
                .on_mouse_down(gpui::MouseButton::Left, |_, w, _| w.prevent_default())
                .h(px(28.))
                .w_full()
                .flex_shrink_0()
                .px_1()
                .text_size(px(12.))
                .bg(cx.theme().muted)
                .border_b_1()
                .border_color(cx.theme().border)
                .overflow_hidden()
                .child(row)
                .into_any_element(),
        )
    }
}
