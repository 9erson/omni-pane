//! GPUI-free descriptor of the toolbar docked under a tab strip (#713):
//!
//! `Undo · Redo │ tools │ groups │ Convert ▾ │ » ……… Save ▾ │ View switch`
//!
//! The shell builds one per tab from its command registry and the tab's live
//! state, and one renderer draws it. The descriptor carries the shell's own
//! command type `C` and icon type `I`, as [`crate::pane_menu`] does.

use crate::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlKind<C, I> {
    Tool(Tool<C, I>),
    Group(ToolGroup<C, I>),
}

/// One button or dropdown on the left side of the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Control<C, I> {
    pub section: Section,
    pub kind: ControlKind<C, I>,
}

impl<C, I> Control<C, I> {
    fn tools(&self) -> Vec<&Tool<C, I>> {
        match &self.kind {
            ControlKind::Tool(tool) => vec![tool],
            ControlKind::Group(group) => group.tools().collect(),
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

    /// The label of the current view.
    pub fn view(&self) -> Option<&'static str> {
        self.views.iter().find(|v| v.active).map(|v| v.label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
