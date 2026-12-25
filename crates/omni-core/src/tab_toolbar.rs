//! GPUI-free descriptor of the toolbar docked under a tab strip (#713):
//!
//! `Undo · Redo │ tools │ groups │ Convert ▾ │ » ……… Save ▾ │ View switch`
//!
//! The shell builds one per tab from its command registry and the tab's live
//! state, and one renderer draws it. The descriptor carries the shell's own
//! command type `C` and icon type `I`, as [`crate::pane_menu`] does.

use crate::pane_menu::{MenuDescriptor, MenuEntry, MenuItem, MenuSubmenu};

/// One command on the toolbar or in one of its menus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool<C, I> {
    pub command: C,
    pub label: String,
    /// Present on direct tools; menu rows show their label alone.
    pub icon: Option<I>,
    /// Whether the tool is on, for tools that stay on.
    pub active: Option<bool>,
    /// Why the tool cannot run right now. It stays in place, grayed out.
    pub unavailable: Option<String>,
}

impl<C, I> Tool<C, I> {
    pub fn is_available(&self) -> bool {
        self.unavailable.is_none()
    }
}

/// A row of a dropdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupRow<C, I> {
    Tool(Tool<C, I>),
    Separator,
}

/// A named dropdown of related commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolGroup<C, I> {
    /// Stable name for element ids.
    pub id: &'static str,
    pub label: &'static str,
    pub icon: I,
    rows: Vec<GroupRow<C, I>>,
}

impl<C, I> ToolGroup<C, I> {
    /// `None` when no row is left. Separators survive only between rows.
    pub fn new(
        id: &'static str,
        label: &'static str,
        icon: I,
        rows: impl IntoIterator<Item = GroupRow<C, I>>,
    ) -> Option<Self> {
        let mut kept: Vec<GroupRow<C, I>> = Vec::new();
        let mut separate = false;
        for row in rows {
            match row {
                GroupRow::Separator => separate = !kept.is_empty(),
                tool => {
                    if std::mem::take(&mut separate) {
                        kept.push(GroupRow::Separator);
                    }
                    kept.push(tool);
                }
            }
        }
        (!kept.is_empty()).then_some(Self {
            id,
            label,
            icon,
            rows: kept,
        })
    }

    pub fn rows(&self) -> &[GroupRow<C, I>] {
        &self.rows
    }

    pub fn tools(&self) -> impl Iterator<Item = &Tool<C, I>> {
        self.rows.iter().filter_map(|row| match row {
            GroupRow::Tool(tool) => Some(tool),
            GroupRow::Separator => None,
        })
    }
}

impl<C: Clone, I> ToolGroup<C, I> {
    /// The dropdown as the shared menu descriptor.
    pub fn menu(&self, shortcut: &mut dyn FnMut(&C) -> Option<String>) -> MenuDescriptor<C> {
        MenuDescriptor::new(
            self.rows
                .iter()
                .map(|row| match row {
                    GroupRow::Tool(tool) => MenuEntry::Item(menu_item(tool, shortcut)),
                    GroupRow::Separator => MenuEntry::Separator,
                })
                .collect(),
        )
    }
}

fn menu_item<C: Clone, I>(
    tool: &Tool<C, I>,
    shortcut: &mut dyn FnMut(&C) -> Option<String>,
) -> MenuItem<C> {
    MenuItem {
        enabled: tool.is_available(),
        checked: tool.active == Some(true),
        reason: tool.unavailable.clone(),
        ..MenuItem::pane(
            tool.label.clone(),
            shortcut(&tool.command),
            tool.command.clone(),
        )
    }
}

/// The part of the bar a control sits in. A divider separates the parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// Undo and Redo.
    History,
    Tools,
    Groups,
    Convert,
}

/// One selectable value in the shared Style picker (#720, #722).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleChoice<V, C> {
    pub value: V,
    pub label: String,
    pub command: C,
    pub active: bool,
    pub unavailable: Option<String>,
}

/// The shared Style picker for markup color, fill, line width and text size
/// (#720, #722), used by images and PDFs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleControl<C> {
    pub id: &'static str,
    pub label: &'static str,
    pub colors: Vec<StyleChoice<crate::pdf_markup::MarkupColor, C>>,
    pub fills: Vec<StyleChoice<Option<crate::pdf_markup::MarkupColor>, C>>,
    pub widths: Vec<StyleChoice<u8, C>>,
    pub font_sizes: Vec<StyleChoice<u8, C>>,
    /// Why the whole picker is unavailable right now, if it is.
    pub unavailable: Option<String>,
}

impl<C> StyleControl<C> {
    pub fn is_available(&self) -> bool {
        self.unavailable.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlKind<C, I> {
    Tool(Tool<C, I>),
    Group(ToolGroup<C, I>),
    Style(StyleControl<C>),
}

/// One button or dropdown on the left side of the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Control<C, I> {
    pub section: Section,
    /// The lowest priority moves into the `»` menu first.
    pub priority: u8,
    pub kind: ControlKind<C, I>,
}

impl<C, I> Control<C, I> {
    fn tools(&self) -> Vec<&Tool<C, I>> {
        match &self.kind {
            ControlKind::Tool(tool) => vec![tool],
            ControlKind::Group(group) => group.tools().collect(),
            ControlKind::Style(_) => Vec::new(),
        }
    }
}

/// The Save button, and the menu beside it when there is more than one way
/// to keep the work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveControl<C, I> {
    pub save: Tool<C, I>,
    /// Every way to save, including the button's own.
    pub menu: Option<ToolGroup<C, I>>,
}

/// One segment of the view switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewOption<C, I> {
    pub label: &'static str,
    pub icon: I,
    pub command: C,
    pub active: bool,
}

/// The toolbar of one tab. Empty means the pane renders no toolbar row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabToolbar<C, I> {
    pub controls: Vec<Control<C, I>>,
    pub save: Option<SaveControl<C, I>>,
    pub views: Vec<ViewOption<C, I>>,
}

impl<C, I> TabToolbar<C, I> {
    pub fn is_empty(&self) -> bool {
        self.controls.is_empty() && self.save.is_none() && self.views.is_empty()
    }

    /// Every command on the bar and in its menus, in order, without the view
    /// switch. Save appears once even when it also leads its menu.
    pub fn tools(&self) -> Vec<&Tool<C, I>> {
        let mut tools: Vec<_> = self.controls.iter().flat_map(Control::tools).collect();
        if let Some(save) = &self.save {
            match &save.menu {
                Some(menu) => tools.extend(menu.tools()),
                None => tools.push(&save.save),
            }
        }
        tools
    }

    /// The dropdown called `id`.
    pub fn group(&self, id: &str) -> Option<&ToolGroup<C, I>> {
        self.controls
            .iter()
            .find_map(|control| match &control.kind {
                ControlKind::Group(group) if group.id == id => Some(group),
                _ => None,
            })
    }

    /// The shared Style picker called `id`.
    pub fn style(&self, id: &str) -> Option<&StyleControl<C>> {
        self.controls
            .iter()
            .find_map(|control| match &control.kind {
                ControlKind::Style(style) if style.id == id => Some(style),
                _ => None,
            })
    }

    /// The label of the current view.
    pub fn view(&self) -> Option<&'static str> {
        self.views.iter().find(|v| v.active).map(|v| v.label)
    }
}

/// The `»` menu: what did not fit, in the bar's order. A dropdown becomes a
/// submenu, and its rows keep their state, shortcut and reason.
pub fn overflow_menu<'a, C: Clone + 'a, I: 'a>(
    controls: impl IntoIterator<Item = &'a Control<C, I>>,
    shortcut: &mut dyn FnMut(&C) -> Option<String>,
) -> MenuDescriptor<C> {
    let mut entries = Vec::new();
    let mut section = None;
    for control in controls {
        if section.is_some_and(|last| last != control.section) {
            entries.push(MenuEntry::Separator);
        }
        section = Some(control.section);
        entries.push(match &control.kind {
            ControlKind::Tool(tool) => MenuEntry::Item(menu_item(tool, shortcut)),
            ControlKind::Group(group) => MenuEntry::Submenu(MenuSubmenu {
                label: group.label.to_owned(),
                shortcut: None,
                enabled: true,
                items: group
                    .tools()
                    .map(|tool| menu_item(tool, shortcut))
                    .collect(),
            }),
            ControlKind::Style(style) => {
                let mut items = Vec::new();
                let push_choice = |items: &mut Vec<MenuItem<C>>,
                                   prefix: &str,
                                   label: &str,
                                   command: &C,
                                   active: bool,
                                   unavailable: &Option<String>| {
                    let reason = style.unavailable.clone().or_else(|| unavailable.clone());
                    items.push(MenuItem {
                        enabled: reason.is_none(),
                        checked: active,
                        reason,
                        ..MenuItem::pane(format!("{prefix}: {label}"), None, command.clone())
                    });
                };
                for c in &style.colors {
                    push_choice(
                        &mut items,
                        "Color",
                        &c.label,
                        &c.command,
                        c.active,
                        &c.unavailable,
                    );
                }
                for c in &style.fills {
                    push_choice(
                        &mut items,
                        "Fill",
                        &c.label,
                        &c.command,
                        c.active,
                        &c.unavailable,
                    );
                }
                for c in &style.widths {
                    push_choice(
                        &mut items,
                        "Width",
                        &c.label,
                        &c.command,
                        c.active,
                        &c.unavailable,
                    );
                }
                for c in &style.font_sizes {
                    push_choice(
                        &mut items,
                        "Text Size",
                        &c.label,
                        &c.command,
                        c.active,
                        &c.unavailable,
                    );
                }
                MenuEntry::Submenu(MenuSubmenu {
                    label: style.label.to_owned(),
                    shortcut: None,
                    enabled: style.is_available(),
                    items,
                })
            }
        });
    }
    MenuDescriptor::new(entries)
}

/// What [`fit`] needs to know about one control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub width: f32,
    pub priority: u8,
    pub section: Section,
}

/// The widths [`fit`] shares out, in one unit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    /// The whole row, inside its padding.
    pub total: f32,
    pub divider: f32,
    /// The `»` button.
    pub more: f32,
    /// Save and the view switch, with their labels.
    pub trailing: f32,
}

/// What the row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fit {
    /// Whether each control stays on the row; the rest are in the `»` menu.
    pub shown: Vec<bool>,
    /// Save and the view switch drop their labels. They never leave the row.
    pub compact: bool,
}

/// Share out the row: controls leave by ascending priority, the last of equals
/// first, until the rest fits. Only when no control is left and the row is
/// still too narrow do Save and the view switch drop their labels.
pub fn fit(slots: &[Slot], room: Room) -> Fit {
    let mut shown = vec![true; slots.len()];
    let width = |shown: &[bool]| {
        let mut width = room.trailing;
        let mut section = None;
        for (slot, _) in slots.iter().zip(shown).filter(|(_, shown)| **shown) {
            if section.is_some_and(|last| last != slot.section) {
                width += room.divider;
            }
            section = Some(slot.section);
            width += slot.width;
        }
        if shown.contains(&false) {
            width += room.more;
        }
        width
    };
    while width(&shown) > room.total {
        let Some(leaving) = (0..slots.len())
            .filter(|&index| shown[index])
            .min_by_key(|&index| (slots[index].priority, std::cmp::Reverse(index)))
        else {
            return Fit {
                shown,
                compact: true,
            };
        };
        shown[leaving] = false;
    }
    Fit {
        shown,
        compact: false,
    }
}

#[cfg(test)]
mod fit_tests {
    use super::*;

    const ROOM: Room = Room {
        total: 1000.,
        divider: 5.,
        more: 20.,
        trailing: 100.,
    };

    fn slot(section: Section, priority: u8, width: f32) -> Slot {
        Slot {
            width,
            priority,
            section,
        }
    }

    /// Undo, Redo, two tools and two groups: 240 wide, 10 of it dividers.
    fn bar() -> Vec<Slot> {
        vec![
            slot(Section::History, 90, 20.),
            slot(Section::History, 90, 20.),
            slot(Section::Tools, 60, 20.),
            slot(Section::Tools, 60, 20.),
            slot(Section::Groups, 40, 75.),
            slot(Section::Groups, 40, 75.),
        ]
    }

    fn at(total: f32) -> Fit {
        fit(&bar(), Room { total, ..ROOM })
    }

    #[test]
    fn a_wide_row_shows_everything() {
        for total in [340., 1000.] {
            let fit = at(total);
            assert_eq!(fit.shown, [true; 6], "{total}");
            assert!(!fit.compact);
        }
    }

    #[test]
    fn controls_leave_by_priority_and_the_last_of_equals_first() {
        assert_eq!(at(339.).shown, [true, true, true, true, true, false]);
        // 285 = trailing, four small ones, a group, dividers and the menu.
        assert_eq!(at(285.).shown, [true, true, true, true, true, false]);
        assert_eq!(at(284.).shown, [true, true, true, true, false, false]);
        assert_eq!(at(204.).shown, [true, true, true, false, false, false]);
        assert_eq!(at(184.).shown, [true, true, false, false, false, false]);
    }

    #[test]
    fn a_higher_priority_outlasts_its_position() {
        let mut bar = bar();
        bar[5].priority = 95;
        let fit = fit(
            &bar,
            Room {
                total: 200.,
                ..ROOM
            },
        );
        assert_eq!(fit.shown, [false, false, false, false, false, true]);
    }

    #[test]
    fn too_narrow_for_any_tool_keeps_save_and_the_view_switch() {
        let fit = at(120.);
        assert_eq!(fit.shown, [false; 6]);
        assert!(!fit.compact, "the menu button and the labels still fit");
        let fit = at(119.);
        assert_eq!(fit.shown, [false; 6]);
        assert!(fit.compact);
        assert_eq!(at(0.).shown, [false; 6]);
    }

    #[test]
    fn widening_brings_everything_back() {
        let widths = (0..400).map(|total| {
            let fit = at(total as f32);
            fit.shown.iter().filter(|shown| **shown).count()
        });
        let counts: Vec<_> = widths.collect();
        assert!(counts.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(counts.last(), Some(&6));
    }

    #[test]
    fn a_row_without_controls_needs_no_menu() {
        let fit = fit(
            &[],
            Room {
                total: 100.,
                ..ROOM
            },
        );
        assert!(fit.shown.is_empty() && !fit.compact);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overflow_menu_keeps_groups_and_sections() {
        let mut blocked = tool("blocked");
        blocked.unavailable = Some("Locked".into());
        let controls = [
            Control {
                section: Section::Tools,
                priority: 0,
                kind: ControlKind::Tool(blocked),
            },
            Control {
                section: Section::Groups,
                priority: 0,
                kind: ControlKind::Group(
                    ToolGroup::new("t", "T", (), [row("a"), GroupRow::Separator, row("bb")])
                        .unwrap(),
                ),
            },
        ];
        let menu = overflow_menu(&controls, &mut |_| Some("⌘K".into()));
        assert_eq!(menu.entries.len(), 3);
        let item = menu.items().next().unwrap();
        assert_eq!(item.reason.as_deref(), Some("Locked"));
        assert_eq!(item.shortcut.as_deref(), Some("⌘K"));
        assert_eq!(menu.entries[1], MenuEntry::Separator);
        let group = menu.submenus().next().unwrap();
        assert_eq!(group.label, "T");
        let labels: Vec<_> = group.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["a", "bb"]);
    }

    fn tool(label: &str) -> Tool<u8, ()> {
        Tool {
            command: label.len() as u8,
            label: label.into(),
            icon: None,
            active: None,
            unavailable: None,
        }
    }

    fn row(label: &str) -> GroupRow<u8, ()> {
        GroupRow::Tool(tool(label))
    }

    #[test]
    fn a_group_keeps_separators_only_between_rows() {
        let group = ToolGroup::new(
            "t",
            "T",
            (),
            [
                GroupRow::Separator,
                row("a"),
                GroupRow::Separator,
                GroupRow::Separator,
                row("b"),
                GroupRow::Separator,
            ],
        )
        .unwrap();
        assert_eq!(group.rows(), [row("a"), GroupRow::Separator, row("b")]);
    }

    #[test]
    fn a_group_without_commands_is_not_shown() {
        assert!(ToolGroup::<u8, ()>::new("t", "T", (), [GroupRow::Separator]).is_none());
    }

    #[test]
    fn menu_rows_carry_state_reason_and_shortcut() {
        let mut on = tool("on");
        on.active = Some(true);
        let mut blocked = tool("blocked");
        blocked.unavailable = Some("Locked".into());
        let group =
            ToolGroup::new("t", "T", (), [GroupRow::Tool(on), GroupRow::Tool(blocked)]).unwrap();
        let menu = group.menu(&mut |command| (*command == 2).then(|| "⌘O".to_owned()));
        let items: Vec<_> = menu.items().collect();
        assert!(items[0].enabled && items[0].checked);
        assert_eq!(items[0].shortcut.as_deref(), Some("⌘O"));
        assert!(!items[1].enabled && !items[1].checked);
        assert_eq!(items[1].reason.as_deref(), Some("Locked"));
    }

    #[test]
    fn save_is_listed_once_among_the_tools() {
        let save = |menu| TabToolbar {
            controls: vec![Control {
                section: Section::History,
                priority: 0,
                kind: ControlKind::Tool(tool("undo")),
            }],
            save: Some(SaveControl {
                save: tool("save"),
                menu,
            }),
            views: Vec::new(),
        };
        let labels = |bar: &TabToolbar<u8, ()>| -> Vec<String> {
            bar.tools().iter().map(|t| t.label.clone()).collect()
        };
        assert_eq!(labels(&save(None)), ["undo", "save"]);
        let menu = ToolGroup::new("save", "Save", (), [row("save"), row("copy")]);
        assert_eq!(labels(&save(menu)), ["undo", "save", "copy"]);
    }

    #[test]
    fn style_control_looks_up_and_overflows_with_state_and_reasons() {
        let color = crate::pdf_markup::DEFAULT_COLOR;
        let style = StyleControl {
            id: "style",
            label: "Style",
            colors: vec![StyleChoice {
                value: color,
                label: "Yellow".into(),
                command: 10u8,
                active: true,
                unavailable: None,
            }],
            fills: vec![StyleChoice {
                value: None,
                label: "None".into(),
                command: 20,
                active: false,
                unavailable: Some("Not used".into()),
            }],
            widths: vec![StyleChoice {
                value: 2,
                label: "2 pt".into(),
                command: 30,
                active: true,
                unavailable: None,
            }],
            font_sizes: vec![StyleChoice {
                value: 14,
                label: "14 pt".into(),
                command: 40,
                active: false,
                unavailable: None,
            }],
            unavailable: None,
        };
        let control = Control {
            section: Section::Groups,
            priority: 40,
            kind: ControlKind::Style(style),
        };
        let bar: TabToolbar<u8, ()> = TabToolbar {
            controls: vec![control],
            save: None,
            views: Vec::new(),
        };
        assert!(bar.style("style").is_some());
        assert!(bar.tools().is_empty());
        let menu = overflow_menu(&bar.controls, &mut |_| None);
        let sub = menu.submenus().next().unwrap();
        assert_eq!(sub.label, "Style");
        assert!(sub.enabled);
        assert_eq!(sub.items.len(), 4);
        assert!(sub.items[0].checked && sub.items[0].enabled);
        assert_eq!(sub.items[1].reason.as_deref(), Some("Not used"));
        assert!(!sub.items[1].enabled);
        assert_eq!(sub.items[2].label, "Width: 2 pt");
        assert_eq!(sub.items[3].label, "Text Size: 14 pt");
    }
}
