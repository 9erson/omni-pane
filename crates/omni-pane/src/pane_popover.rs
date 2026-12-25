//! Non-macOS controlled-popover presenter for the pane `⋯` menu. Where the
//! native AppKit popup (`native_menu`) is unavailable, the shared GPUI-free
//! [`MenuDescriptor`] (`pane_menu`) is presented inside a GPU-rendered
//! controlled popover anchored beneath the trigger. Its lifecycle — open,
//! close, outside-click dismissal, teardown — notifies the workspace shell
//! through the intent-named popover methods so the open-popover guard keeps
//! embedded browser views hidden for its whole duration. macOS never takes
//! this path; it presents the same descriptor through `native_menu`.

use gpui::Role;
use gpui::{AnyElement, Context, div, prelude::*, px, relative};
use gpui_base::A11yDisabledExt as _;
use gpui_component::ActiveTheme;

#[cfg(any(not(target_os = "macos"), test))]
use omni_core::pane_menu::{
    ContentRect, MenuEntry, MenuItem, PopupOrigin, TriggerRect, anchor_for,
};

use crate::Workspace;
use crate::commands::Command;

/// One flattened, GPUI-free entry of the popover, captured from the shared
/// descriptor when it opens so the live menu contents cannot shift under it.
#[derive(Clone, Debug)]
pub(crate) struct PaneMenuPopoverEntry {
    pub label: String,
    pub shortcut: Option<String>,
    /// `None` for a non-dispatchable row: a separator, or a submenu's label.
    pub command: Option<Command>,
    pub enabled: bool,
    pub checked: bool,
    /// True for a descriptor separator row: rendered as a visual divider,
    /// never clickable.
    pub is_separator: bool,
}

impl PaneMenuPopoverEntry {
    /// Shared disabled-entry presentation decision: disabled rows stay
    /// visible in their fixed position, render greyed out, and receive no
    /// click or hover handling.
    pub(crate) fn interactable(&self) -> bool {
        omni_core::pane_menu::entry_is_interactable(self.enabled)
    }
}

/// A live controlled popover: captured entries plus the window-relative
/// anchor point beneath the `⋯` trigger. Runtime-only state.
#[derive(Clone, Debug)]
pub(crate) struct PaneMenuPopover {
    pub entries: Vec<PaneMenuPopoverEntry>,
    pub anchor: (f64, f64),
    /// The tab whose toolbar opened it; its rows run as presses on that bar.
    pub toolbar: Option<omni_core::Id>,
}

impl PaneMenuPopover {
    /// Snapshot `descriptor` and anchor the popover beneath `trigger` in the
    /// window's top-left-origin coordinate space. GPUI renders top-left
    /// origin, so the content rect is the full window and the anchor is
    /// flipped via the shared pure [`anchor_for`] conversion.
    #[cfg(any(not(target_os = "macos"), test))]
    pub(crate) fn open<T: Copy>(
        descriptor: &omni_core::pane_menu::MenuDescriptor<T>,
        trigger: TriggerRect,
        window_size: (f64, f64),
        to_command: impl Fn(T) -> Command,
    ) -> Self {
        Self::open_at(
            descriptor,
            PopupOrigin::Trigger(trigger),
            window_size,
            to_command,
        )
    }

    /// Snapshot `descriptor` anchored at `origin`: beneath a trigger's
    /// bounds or exactly at the pointer position, in the window's
    /// top-left-origin coordinate space, via the shared pure [`anchor_for`]
    /// conversion. The popover's open/close lifecycle still notifies the
    /// workspace shell's open-popover guard, so embedded browser views stay
    /// hidden beneath it for the whole duration.
    #[cfg(any(not(target_os = "macos"), test))]
    pub(crate) fn open_at<T: Copy>(
        descriptor: &omni_core::pane_menu::MenuDescriptor<T>,
        origin: PopupOrigin,
        window_size: (f64, f64),
        to_command: impl Fn(T) -> Command,
    ) -> Self {
        let anchor = anchor_for(
            origin,
            ContentRect {
                x: 0.0,
                y: 0.0,
                width: window_size.0,
                height: window_size.1,
            },
            true,
        );
        Self {
            entries: descriptor
                .entries
                .iter()
                .flat_map(|entry| match entry {
                    MenuEntry::Separator => vec![PaneMenuPopoverEntry {
                        label: String::new(),
                        shortcut: None,
                        command: None,
                        enabled: false,
                        checked: false,
                        is_separator: true,
                    }],
                    MenuEntry::Item(item) => vec![item_row(item, &to_command)],
                    // The popover has one level: a submenu's items follow
                    // under its label.
                    MenuEntry::Submenu(submenu) => std::iter::once(PaneMenuPopoverEntry {
                        label: submenu.label.clone(),
                        shortcut: submenu.shortcut.clone(),
                        command: None,
                        enabled: false,
                        checked: false,
                        is_separator: false,
                    })
                    .chain(
                        submenu
                            .items
                            .iter()
                            .filter(|_| submenu.enabled)
                            .map(|item| item_row(item, &to_command)),
                    )
                    .collect(),
                })
                .collect(),
            anchor: (anchor.x, anchor.y),
            toolbar: None,
        }
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn item_row<T: Copy>(
    item: &MenuItem<T>,
    to_command: &impl Fn(T) -> Command,
) -> PaneMenuPopoverEntry {
    PaneMenuPopoverEntry {
        label: item.title(),
        shortcut: item.shortcut.clone(),
        command: Some(to_command(item.command)),
        enabled: item.enabled,
        checked: item.checked,
        is_separator: false,
    }
}

/// Render the live pane-menu popover as the topmost element of the workspace:
/// a click-away backdrop (dismissal) plus the anchored card of command rows.
pub(crate) fn render_pane_menu_popover(
    popover: &PaneMenuPopover,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let theme = cx.theme();
    let toolbar = popover.toolbar;
    let card = div()
        .id("pane-menu-popover")
        .role(Role::Menu)
        .aria_label("Tab Actions")
        .absolute()
        .left(px(popover.anchor.0 as f32))
        .top(px(popover.anchor.1 as f32))
        .min_w(px(180.))
        .max_h(relative(0.6))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .shadow_lg()
        .p_1()
        .occlude()
        .children(
            popover
                .entries
                .iter()
                .enumerate()
                .filter_map(|(ix, entry)| {
                    // Separator rows render as thin dividers; dispatchable rows keep
                    // the shared label/shortcut/disabled presentation.
                    if entry.is_separator {
                        return Some(div().h(px(1.)).my_1().bg(theme.border).into_any_element());
                    }
                    let Some(command) = entry.command else {
                        return Some(
                            div()
                                .px_2()
                                .pt_1()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .child(entry.label.clone())
                                .into_any_element(),
                        );
                    };
                    Some(
                        div()
                            .id(("pane-menu-popover-item", ix))
                            .role(Role::MenuItem)
                            .aria_label(entry.label.clone())
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .text_size(px(12.))
                            // Disabled rows: greyed out, no hover affordance, no click
                            // handler — visible in their fixed position but unclickable.
                            .when(entry.interactable(), |d| {
                                d.cursor_pointer().hover(|s| s.bg(theme.muted))
                            })
                            .when(!entry.interactable(), |d| d.opacity(0.4))
                            .flex()
                            .items_center()
                            .justify_between()
                            .when(entry.checked, |d| {
                                d.aria_toggled(true.into()).child(gpui_component::Icon::new(
                                    gpui_component::IconName::Check,
                                ))
                            })
                            .child(entry.label.clone())
                            .when_some(entry.shortcut.clone(), |d, hint| {
                                d.child(div().text_color(theme.muted_foreground).child(hint))
                            })
                            .when(entry.interactable(), |d| {
                                let choose =
                                    move |this: &mut Workspace,
                                          w: &mut gpui::Window,
                                          cx: &mut Context<Workspace>| {
                                        this.pane_menu_popover = None;
                                        this.popover_closed(w, cx);
                                        if let Some(tab) = toolbar {
                                            return this.press_tool(tab, command, w, cx);
                                        }
                                        if crate::pane_menu::pane_menu_activates(&command) {
                                            this.activate(this.state.current(), w, cx);
                                        }
                                        this.run(command, w, cx);
                                    };
                                d.on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(move |this, _, w, cx| choose(this, w, cx)),
                                )
                                .on_a11y_action(
                                    gpui::AccessibleAction::Click,
                                    crate::ui::on_press(cx, choose),
                                )
                            })
                            .a11y_disabled(!entry.interactable())
                            .into_any_element(),
                    )
                }),
        );
    // Click-away backdrop: any mouse press outside the card dismisses the
    // popover, notifying the shell (dismissal lifecycle) through
    // `popover_closed`.
    div()
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, _, w, cx| {
                this.pane_menu_popover = None;
                this.popover_closed(w, cx);
            }),
        )
        .child(card)
        .into_any_element()
}

/// Render the live popover when one is open, otherwise an empty element.
pub(crate) fn render_if_open(this: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    match &this.pane_menu_popover {
        Some(popover) => render_pane_menu_popover(popover, cx),
        None => div().into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(command: Command) -> PaneMenuPopoverEntry {
        PaneMenuPopoverEntry {
            label: "Close Tab".into(),
            shortcut: None,
            command: Some(command),
            enabled: true,
            checked: false,
            is_separator: false,
        }
    }

    #[test]
    fn popover_snapshot_flattens_descriptor_in_order() {
        use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};
        let descriptor = MenuDescriptor::new(vec![
            MenuEntry::Item(MenuItem::pane("Close Tab", None, Command::Close)),
            MenuEntry::Item(MenuItem::pane(
                "New Tab",
                Some("⌘T".into()),
                Command::NewTab,
            )),
        ]);
        let popover = PaneMenuPopover::open(
            &descriptor,
            TriggerRect {
                x: 10.0,
                y: 10.0,
                width: 20.0,
                height: 20.0,
            },
            (800.0, 600.0),
            |c| c,
        );
        let labels: Vec<_> = popover.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, vec!["Close Tab", "New Tab"]);
        assert_eq!(popover.entries[1].shortcut.as_deref(), Some("⌘T"));
    }

    #[test]
    fn a_submenu_is_listed_under_its_label() {
        use omni_core::pane_menu::{MenuDescriptor, MenuItem, MenuSubmenu, PointerPoint};
        let descriptor = MenuDescriptor::new(vec![MenuEntry::Submenu(MenuSubmenu {
            label: "Transform".into(),
            shortcut: None,
            enabled: true,
            items: vec![MenuItem::pane("Sort Lines", None, Command::SortLines)],
        })]);
        let popover = PaneMenuPopover::open_at(
            &descriptor,
            PopupOrigin::Pointer(PointerPoint { x: 0., y: 0. }),
            (800.0, 600.0),
            |c| c,
        );
        let rows: Vec<_> = popover
            .entries
            .iter()
            .map(|e| (e.label.as_str(), e.command))
            .collect();
        assert_eq!(
            rows,
            [
                ("Transform", None),
                ("Sort Lines", Some(Command::SortLines))
            ]
        );
    }

    #[test]
    fn popover_anchors_beneath_trigger() {
        use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};
        let descriptor = MenuDescriptor::new(vec![MenuEntry::Item(MenuItem::pane(
            "Close Tab",
            None,
            Command::Close,
        ))]);
        let popover = PaneMenuPopover::open(
            &descriptor,
            TriggerRect {
                x: 100.0,
                y: 50.0,
                width: 24.0,
                height: 24.0,
            },
            (800.0, 600.0),
            |c| c,
        );
        // The shared anchor conversion puts the popup directly beneath the
        // trigger bottom edge (top-left origin, flipped, content at origin).
        let (ax, ay) = popover.anchor;
        assert_eq!(ax, 100.0);
        assert_eq!(ay, 74.0);
    }

    #[test]
    fn entries_map_to_commands_with_enabled_flag() {
        use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};
        let mut item = MenuItem::pane("Close Tab", None, Command::Close);
        item.enabled = false;
        let descriptor = MenuDescriptor::new(vec![MenuEntry::Item(item)]);
        let popover = PaneMenuPopover::open(
            &descriptor,
            TriggerRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            (800.0, 600.0),
            |c| c,
        );
        assert_eq!(popover.entries[0].command, Some(Command::Close));
        assert!(!popover.entries[0].enabled);
    }

    #[test]
    fn pointer_origin_anchors_popover_at_the_point() {
        use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem, PointerPoint};
        let descriptor = MenuDescriptor::new(vec![MenuEntry::Item(MenuItem::pane(
            "Close Tab",
            None,
            Command::Close,
        ))]);
        let popover = PaneMenuPopover::open_at(
            &descriptor,
            PopupOrigin::Pointer(PointerPoint { x: 300.0, y: 450.0 }),
            (800.0, 600.0),
            |c| c,
        );
        // GPUI renders top-left origin with the window as content rect, so
        // the pointer anchor is the point itself.
        assert_eq!(popover.anchor, (300.0, 450.0));
    }

    #[test]
    fn separator_entries_snapshot_as_divider_rows() {
        use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};
        let descriptor = MenuDescriptor::new(vec![
            MenuEntry::Item(MenuItem::pane("Pin Tab", None, Command::Close)),
            MenuEntry::Separator,
            MenuEntry::Item(MenuItem::pane("Close Tab", None, Command::Close)),
        ]);
        let popover = PaneMenuPopover::open(
            &descriptor,
            TriggerRect {
                x: 0.,
                y: 0.,
                width: 1.,
                height: 1.,
            },
            (800.0, 600.0),
            |c| c,
        );
        assert_eq!(popover.entries.len(), 3);
        assert!(popover.entries[1].is_separator);
        assert!(popover.entries[1].command.is_none());
        assert!(!popover.entries[0].is_separator);
        assert!(!popover.entries[2].is_separator);
    }

    #[test]
    fn disabled_entries_are_not_interactable() {
        let mut entry = entry(Command::Close);
        assert!(entry.interactable(), "enabled rows stay clickable");
        entry.enabled = false;
        assert!(
            !entry.interactable(),
            "disabled rows are greyed and unclickable"
        );
    }
}
