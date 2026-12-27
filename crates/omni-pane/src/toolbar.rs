//! The toolbar docked under a tab strip (#713): one component for every file
//! type, built from registered commands and one answer about each of them.
//!
//! Every kind of tab declares where its commands sit in its own file here, as
//! a [`ToolbarDecl`]: the direct tools, the dropdown groups, the ways to save
//! and the view switch. These tables are the registry's record of a command's
//! toolbar place; labels, scopes and export marks stay in
//! [`crate::command_registry::PALETTE_COMMANDS`], and a test holds the two
//! together. A view supplies only live state, as a [`ToolbarLive`].
//!
//! [`Workspace::tab_toolbar`] turns both into the GPUI-free descriptor of
//! `omni_core::tab_toolbar`, asking the shared [`CommandGate`] about every
//! command, and [`view`] renders it. To give a kind its tools: fill in its
//! `DECL`, return the live state from its view's `TabCapabilities::toolbar`,
//! and answer `TabCapabilities::unavailable` for tools that should stay in
//! place, grayed out, when they cannot run.

use gpui::{App, Window};
use gpui_kit_assets::IconName;
use omni_core::Id;
use omni_core::tab_toolbar::{
    Control, ControlKind, GroupRow, SaveControl, Section, TabToolbar, Tool, ToolGroup, ViewOption,
};

use crate::Workspace;
use crate::commands::{Answer, Command, CommandGate};

pub(crate) mod audio;
#[cfg(test)]
mod audio_video_test;
mod convert;
#[cfg(test)]
mod convert_test;
pub(crate) mod directory;
pub(crate) mod doc;
#[cfg(test)]
mod doc_test;
pub(crate) mod image;
#[cfg(test)]
mod image_test;
#[cfg(test)]
mod inspector_test;
#[cfg(test)]
mod keyboard_test;
pub(crate) mod model3d;
pub(crate) mod pdf;
#[cfg(test)]
mod pdf_test;
pub(crate) mod reader;
pub(crate) mod row;
pub(crate) mod score;
pub(crate) mod sheet;
#[cfg(test)]
mod sheet_test;
pub(crate) mod style_popover;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod text;
#[cfg(test)]
mod text_test;
#[cfg(test)]
mod toggle_test;
pub(crate) mod video;
pub(crate) mod view;

/// Let background work and its redraws land in a toolbar test.
#[cfg(test)]
fn settle(cx: &mut gpui::TestAppContext) {
    for _ in 0..30 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub(crate) type Toolbar = TabToolbar<Command, IconName>;

/// Where one command sits, and how it behaves there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    command: Command,
    icon: Option<IconName>,
    toggle: bool,
    off: Option<Command>,
    edit_only: bool,
    priority: u8,
}

/// What stays on a narrow row longest. Among equals the last leaves first, so
/// a declaration's own order is usually all it needs.
mod priority {
    pub(super) const HISTORY: u8 = 90;
    pub(super) const TOOL: u8 = 60;
    pub(super) const GROUP: u8 = 40;
    pub(super) const CONVERT: u8 = 30;
}

impl Place {
    const fn new(command: Command, icon: Option<IconName>) -> Self {
        Self {
            command,
            icon,
            toggle: false,
            off: None,
            edit_only: false,
            priority: priority::TOOL,
        }
    }

    /// Shown only while the tab edits, for tabs with a view switch.
    pub(crate) const fn edit_only(mut self) -> Self {
        self.edit_only = true;
        self
    }

    /// A tool that stays on; the view lists it in [`ToolbarLive::active`]
    /// while it is.
    pub(crate) const fn toggle(mut self) -> Self {
        self.toggle = true;
        self
    }

    /// The command that turns a toggle off, when it is not the same one.
    pub(crate) const fn off_with(mut self, command: Command) -> Self {
        self.off = Some(command);
        self.toggle()
    }
}

/// A direct tool: an icon button named by the command's registry label.
pub(crate) const fn tool(command: Command, icon: IconName) -> Place {
    Place::new(command, Some(icon))
}

/// A row of a dropdown.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Row {
    Command(Place),
    Separator,
}

pub(crate) const fn row(command: Command) -> Row {
    Row::Command(Place::new(command, None))
}

/// A dropdown row that shows a check mark while it is on.
pub(crate) const fn toggle_row(command: Command) -> Row {
    Row::Command(Place::new(command, None).toggle())
}

/// A named dropdown.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Group {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) icon: IconName,
    /// Hidden outside Edit, for tabs with a view switch.
    pub(crate) edit_only: bool,
    pub(crate) rows: &'static [Row],
}

/// One way to keep the work. The first of a declaration is the Save button.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SaveRow {
    command: Command,
    needs_changes: bool,
}

/// Grayed out while there is nothing unsaved.
pub(crate) const fn save_changes(command: Command) -> SaveRow {
    SaveRow {
        command,
        needs_changes: true,
    }
}

/// Available with or without unsaved changes, as a copy is.
pub(crate) const fn save_copy(command: Command) -> SaveRow {
    SaveRow {
        command,
        needs_changes: false,
    }
}

/// One segment of the view switch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ViewPlace {
    pub(crate) label: &'static str,
    pub(crate) icon: IconName,
    pub(crate) command: Command,
}

/// Where a kind of tab puts its commands.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ToolbarDecl {
    /// Undo and Redo.
    pub(crate) history: Option<[Command; 2]>,
    pub(crate) tools: &'static [Place],
    pub(crate) groups: &'static [Group],
    /// `Some` shows the Convert menu, with rows of the kind's own after the
    /// shared ones, and takes the presets and pipelines from the Inspector.
    pub(crate) convert: Option<&'static [Row]>,
    pub(crate) save: &'static [SaveRow],
    pub(crate) views: &'static [ViewPlace],
}

impl ToolbarDecl {
    /// Nothing placed: no toolbar, and the Inspector keeps its rows.
    pub(crate) const NONE: Self = Self {
        history: None,
        tools: &[],
        groups: &[],
        convert: None,
        save: &[],
        views: &[],
    };

    /// The rows of the Convert menu, empty without one.
    fn convert_rows(&self) -> impl Iterator<Item = &'static Row> + use<> {
        self.convert
            .into_iter()
            .flat_map(|own| convert::ROWS.iter().chain(own))
    }

    #[cfg(test)]
    fn places(&self) -> impl Iterator<Item = Place> {
        let rows = self.groups.iter().flat_map(|group| group.rows);
        let rows = rows.chain(self.convert_rows());
        self.tools
            .iter()
            .copied()
            .chain(rows.filter_map(|row| match row {
                Row::Command(place) => Some(*place),
                Row::Separator => None,
            }))
    }

    /// Every command declared here, except the view switch's.
    #[cfg(test)]
    pub(crate) fn commands(&self) -> Vec<Command> {
        self.history
            .into_iter()
            .flatten()
            .chain(
                self.places()
                    .flat_map(|place| [Some(place.command), place.off])
                    .flatten(),
            )
            .chain(self.save.iter().map(|row| row.command))
            .collect()
    }
}

/// A row only the live tab knows, such as one part of a score.
#[derive(Clone, Debug)]
pub(crate) struct LiveRow {
    pub(crate) label: String,
    pub(crate) command: Command,
    /// `Some` for a choice that is on or off.
    pub(crate) active: Option<bool>,
}

/// What a tab says about itself for its toolbar. Whether a command applies
/// is the gate's answer, never part of this.
#[derive(Clone, Debug)]
pub(crate) struct ToolbarLive {
    pub(crate) decl: &'static ToolbarDecl,
    /// `false` hides the bar, for a file that could not be opened.
    pub(crate) shown: bool,
    /// The tab is in Edit, or has no modes.
    pub(crate) editing: bool,
    pub(crate) can_undo: bool,
    pub(crate) can_redo: bool,
    /// The current segment of the view switch.
    pub(crate) view: usize,
    /// The toggles that are on.
    pub(crate) active: Vec<Command>,
    /// Labels that depend on the tab's state, in place of the registry's.
    pub(crate) labels: Vec<(Command, String)>,
    /// Rows added at the end of the group with that id.
    pub(crate) rows: Vec<(&'static str, Vec<LiveRow>)>,
    /// Shared Style picker (#720, #722), placed right after the `markup`
    /// group when present, else at the end of `Section::Groups`.
    pub(crate) style: Option<omni_core::tab_toolbar::StyleControl<Command>>,
}

impl ToolbarLive {
    /// A tab without modes, history or toggles.
    pub(crate) fn new(decl: &'static ToolbarDecl) -> Self {
        Self {
            decl,
            shown: true,
            editing: true,
            can_undo: false,
            can_redo: false,
            view: 0,
            active: Vec::new(),
            labels: Vec::new(),
            rows: Vec::new(),
            style: None,
        }
    }
}

struct Builder<'a> {
    live: &'a ToolbarLive,
    gate: &'a CommandGate<'a>,
    dirty: bool,
    presets: Vec<(String, Command)>,
}

impl Builder<'_> {
    fn label(&self, command: &Command) -> String {
        self.live
            .labels
            .iter()
            .find(|(labelled, _)| labelled == command)
            .map(|(_, label)| label.clone())
            .or_else(|| crate::command_registry::palette_label(command).map(str::to_owned))
            .unwrap_or_default()
    }

    /// The tool as the gate answers for it: `None` when it is not for this
    /// file.
    fn command(&self, command: Command, icon: Option<IconName>) -> Option<Tool<Command, IconName>> {
        let unavailable = match self.gate.answer(&command) {
            Answer::Offered => None,
            Answer::Unavailable(reason) => Some(reason),
            Answer::Never => return None,
        };
        Some(Tool {
            label: self.label(&command),
            command,
            icon,
            active: None,
            unavailable,
        })
    }

    fn place(&self, place: Place) -> Option<Tool<Command, IconName>> {
        if place.edit_only && !self.live.editing {
            return None;
        }
        let mut tool = self.command(place.command, place.icon)?;
        if place.toggle {
            let on = self.live.active.contains(&place.command);
            tool.active = Some(on);
            if let Some(off) = place.off.filter(|_| on) {
                tool.command = off;
            }
        }
        Some(tool)
    }

    fn history(&self) -> impl Iterator<Item = Tool<Command, IconName>> {
        let [undo, redo] = self.live.decl.history.map_or([None, None], |c| c.map(Some));
        [
            (undo, IconName::Undo2, self.live.can_undo, "Nothing to undo"),
            (redo, IconName::Redo2, self.live.can_redo, "Nothing to redo"),
        ]
        .into_iter()
        .filter_map(|(command, icon, can, reason)| {
            let mut tool = self.command(command?, Some(icon))?;
            if !can {
                tool.unavailable.get_or_insert_with(|| reason.into());
            }
            Some(tool)
        })
    }

    fn group(&self, group: &Group) -> Option<ToolGroup<Command, IconName>> {
        if group.edit_only && !self.live.editing {
            return None;
        }
        let live = self.live.rows.iter().filter(|(id, _)| *id == group.id);
        let live = live.flat_map(|(_, rows)| rows).map(|row| {
            GroupRow::Tool(Tool {
                command: row.command,
                label: row.label.clone(),
                icon: None,
                active: row.active,
                unavailable: None,
            })
        });
        let declared = group.rows.iter().filter_map(|row| self.row(row));
        ToolGroup::new(
            group.id,
            group.label,
            group.icon,
            declared.chain([GroupRow::Separator]).chain(live),
        )
    }

    fn row(&self, row: &Row) -> Option<GroupRow<Command, IconName>> {
        match row {
            Row::Command(place) => self.place(*place).map(GroupRow::Tool),
            Row::Separator => Some(GroupRow::Separator),
        }
    }

    fn convert(&self) -> Option<ToolGroup<Command, IconName>> {
        let presets = self.presets.iter().map(|(label, command)| {
            GroupRow::Tool(Tool {
                command: *command,
                label: label.clone(),
                icon: None,
                active: None,
                unavailable: None,
            })
        });
        let declared = self.live.decl.convert_rows();
        ToolGroup::new(
            convert::ID,
            convert::LABEL,
            convert::ICON,
            declared
                .filter_map(|row| self.row(row))
                .chain([GroupRow::Separator])
                .chain(presets),
        )
    }

    fn save(&self) -> Option<SaveControl<Command, IconName>> {
        let tools: Vec<_> = self
            .live
            .decl
            .save
            .iter()
            .filter_map(|row| {
                let mut tool = self.command(row.command, None)?;
                if row.needs_changes && !self.dirty {
                    tool.unavailable
                        .get_or_insert_with(|| "No unsaved changes".into());
                }
                Some(tool)
            })
            .collect();
        let save = Tool {
            icon: Some(IconName::Save),
            ..tools.first()?.clone()
        };
        let menu = (tools.len() > 1)
            .then(|| {
                let rows = tools.into_iter().map(GroupRow::Tool);
                ToolGroup::new("save", "Save", IconName::Save, rows)
            })
            .flatten();
        Some(SaveControl { save, menu })
    }

    fn build(&self) -> Toolbar {
        let decl = self.live.decl;
        // Undo and Save stay in reach of a draft that is being previewed.
        let keeps_work = self.live.editing || self.dirty;
        let history = keeps_work.then(|| self.history()).into_iter().flatten();
        let mut groups: Vec<Control<Command, IconName>> = decl
            .groups
            .iter()
            .filter_map(|group| self.group(group))
            .map(|group| Control {
                section: Section::Groups,
                priority: priority::GROUP,
                kind: ControlKind::Group(group),
            })
            .collect();
        if let Some(style) = self.live.style.clone() {
            let control = Control {
                section: Section::Groups,
                priority: priority::GROUP,
                kind: ControlKind::Style(style),
            };
            let at = groups
                .iter()
                .position(|c| matches!(&c.kind, ControlKind::Group(g) if g.id == "markup"))
                .map_or(groups.len(), |i| i + 1);
            groups.insert(at, control);
        }
        let controls = history
            .map(|tool| Control {
                section: Section::History,
                priority: priority::HISTORY,
                kind: ControlKind::Tool(tool),
            })
            .chain(decl.tools.iter().filter_map(|place| {
                Some(Control {
                    section: Section::Tools,
                    priority: place.priority,
                    kind: ControlKind::Tool(self.place(*place)?),
                })
            }))
            .chain(groups)
            .chain(self.convert().map(|group| Control {
                section: Section::Convert,
                priority: priority::CONVERT,
                kind: ControlKind::Group(group),
            }))
            .collect();
        Toolbar {
            controls,
            save: keeps_work.then(|| self.save()).flatten(),
            views: decl
                .views
                .iter()
                .enumerate()
                .filter(|(_, view)| crate::platform::offers(&view.command))
                .map(|(index, view)| ViewOption {
                    label: view.label,
                    icon: view.icon,
                    command: view.command,
                    active: index == self.live.view,
                })
                .collect(),
        }
    }
}

impl Workspace {
    /// What `tab` says about itself for its toolbar: its view's answer, or
    /// the workspace's for a text document.
    pub(crate) fn toolbar_live(&self, tab: Id, cx: &App) -> Option<ToolbarLive> {
        let view = self.views.get(&tab)?;
        if view.is_large() || view.is_error() {
            return None;
        }
        let mut live = view
            .capabilities()
            .toolbar(cx)
            .or_else(|| text::live(self, tab, cx))?;
        // #733: wherever a declaration places the wrap control, its on-state
        // is this tab's own runtime wrap state.
        if self.tab_wrapped(tab)
            && !live
                .active
                .contains(&crate::commands::Command::ToggleWordWrap)
        {
            live.active.push(crate::commands::Command::ToggleWordWrap);
        }
        Some(live)
    }

    /// Whether `tab` shows a toolbar in its pane.
    pub(crate) fn has_toolbar(&self, tab: Id, cx: &App) -> bool {
        let panes = self.state.layout().panes();
        let pane = panes.iter().find(|pane| pane.tabs.contains(&tab));
        pane.is_some_and(|pane| !self.toolbar_hidden(pane.tabs.len()))
            && self.toolbar_live(tab, cx).is_some_and(|live| live.shown)
    }

    /// The toolbar of `tab`, or `None` when it has nothing to show. Which
    /// commands it holds is the declaration's part, which of those apply the
    /// gate's.
    pub(crate) fn tab_toolbar(&self, tab: Id, w: &Window, cx: &App) -> Option<Toolbar> {
        let live = self.toolbar_live(tab, cx).filter(|live| live.shown)?;
        let outer = self.toolbar_scope.replace(true);
        let gate = self.command_gate_for(tab, w, cx);
        let toolbar = Builder {
            live: &live,
            gate: &gate,
            dirty: self.dirty(tab, cx),
            presets: match live.decl.convert {
                Some(_) => self.preset_rows_of(tab, cx),
                None => Vec::new(),
            },
        }
        .build();
        self.toolbar_scope.set(outer);
        (!toolbar.is_empty()).then_some(toolbar)
    }
}
