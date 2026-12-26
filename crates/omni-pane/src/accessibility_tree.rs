//! What a screen reader receives from a window, for tests.
//!
//! ```ignore
//! let (window, workspace) = accessibility_tree::open_workspace(vec![path], cx);
//! let tree = AccessibilityTree::connect(window, cx);
//! let explorer = tree.within(Role::Region, "Explorer");
//! explorer.node(Role::TreeItem, "notes.txt");
//! explorer.assert_actionable_nodes_are_named();
//! ```
//!
//! A tree is a snapshot. After the interface changes, call
//! [`AccessibilityTree::read`] for a new one. A surface that uses one element
//! id twice, or claims focus twice, panics in GPUI while it is being read.
//!
//! GPUI offers tests no way to send an action to a node. Check that the node
//! offers it ([`Node::offers`]) and test the command it runs.

use gpui::{
    AnyWindowHandle, AppContext as _, Entity, Role, TestAppContext, VisualTestContext, WindowHandle,
};
use gpui_component::Root;
use omni_core::{Session, Store};
use serde_json::Value;
use std::path::PathBuf;

use crate::{Database, Preferences, Workspace};

#[derive(Clone)]
pub(crate) struct AccessibilityTree {
    nodes: serde_json::Map<String, Value>,
    root: String,
    focus: Option<String>,
    /// The keyboard is on an element that has no node.
    focus_is_lost: bool,
}

impl AccessibilityTree {
    /// Connect a screen reader to `window` and return what it is given.
    pub(crate) fn connect(window: impl Into<AnyWindowHandle>, cx: &mut TestAppContext) -> Self {
        let window = window.into();
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        Self::read(window, cx)
    }

    /// The tree of the window as it is now, for a connected screen reader.
    pub(crate) fn read(window: impl Into<AnyWindowHandle>, cx: &mut TestAppContext) -> Self {
        let window = window.into();
        cx.run_until_parked();
        window.update(cx, |_, window, _| window.refresh()).unwrap();
        cx.run_until_parked();
        Self::built(window, cx).expect("no screen reader is connected")
    }

    /// The last tree the window built, or `None` when it never built one.
    pub(crate) fn built(
        window: impl Into<AnyWindowHandle>,
        cx: &mut TestAppContext,
    ) -> Option<Self> {
        let (json, has_focus) = window
            .into()
            .update(cx, |_, window, cx| {
                (window.debug_a11y_tree_json(), window.focused(cx).is_some())
            })
            .unwrap();
        let json = json?;
        let mut json: Value = serde_json::from_str(&json).unwrap();
        let id = |value: &Value| value.as_str().map(str::to_owned);
        Some(Self {
            root: id(&json["root"]).unwrap(),
            focus_is_lost: has_focus && json["gpui_focus"].is_null(),
            focus: id(&json["active_descendant_focus"]).or_else(|| id(&json["gpui_focus"])),
            nodes: match json["nodes"].take() {
                Value::Object(nodes) => nodes,
                other => panic!("unexpected nodes: {other}"),
            },
        })
    }

    pub(crate) fn root(&self) -> Node<'_> {
        self.get(&self.root)
    }

    /// The node assistive technology treats as focused: the active descendant
    /// where a container reports one.
    pub(crate) fn focused(&self) -> Option<Node<'_>> {
        self.focus.as_ref().map(|id| self.get(id))
    }

    /// Every node in reading order, starting with the root.
    pub(crate) fn nodes(&self) -> Vec<Node<'_>> {
        fn walk<'a>(node: Node<'a>, found: &mut Vec<Node<'a>>) {
            found.push(node);
            for child in node.children() {
                walk(child, found);
            }
        }
        let mut found = Vec::new();
        walk(self.root(), &mut found);
        found
    }

    pub(crate) fn all(&self, role: Role) -> Vec<Node<'_>> {
        let mut nodes = self.nodes();
        nodes.retain(|node| node.is(role));
        nodes
    }

    pub(crate) fn find(&self, role: Role, name: &str) -> Option<Node<'_>> {
        let mut nodes = self.all(role);
        nodes.retain(|node| node.name().as_deref() == Some(name));
        assert!(
            nodes.len() < 2,
            "{} nodes are {role:?} {name:?}:\n{}",
            nodes.len(),
            self.outline()
        );
        nodes.pop()
    }

    /// The one node with this role and name.
    pub(crate) fn node(&self, role: Role, name: &str) -> Node<'_> {
        self.find(role, name)
            .unwrap_or_else(|| panic!("no {role:?} {name:?} in:\n{}", self.outline()))
    }

    /// The part of the tree at and below one node.
    pub(crate) fn within(&self, role: Role, name: &str) -> Self {
        let root = self.node(role, name).id.to_owned();
        Self {
            root,
            ..self.clone()
        }
    }

    /// Everything a user can act on needs a name to be announced by. A glyph
    /// such as `×` is not one: it is read as a symbol, or not at all.
    pub(crate) fn assert_actionable_nodes_are_named(&self) {
        let spoken = |name: String| name.chars().any(char::is_alphanumeric);
        self.assert_no_node("actionable nodes without a spoken name", |node| {
            node.is_actionable() && !node.name().is_some_and(spoken)
        });
    }

    /// Controls beside each other need names that tell them apart. Rows and
    /// metadata are left out: they are named by the user's files.
    pub(crate) fn assert_sibling_controls_are_distinct(&self) {
        let rows = [
            Role::TreeItem,
            Role::Row,
            Role::ListBoxOption,
            Role::ListItem,
        ];
        let mut repeated = Vec::new();
        for parent in self.nodes() {
            let mut seen = std::collections::HashSet::new();
            for child in parent.children() {
                let role = child.property("role").as_str().unwrap_or_default();
                let is_fact = child
                    .name()
                    .is_some_and(|name| name.ends_with(", copyable"));
                if child.is_actionable()
                    && !is_fact
                    && !rows.into_iter().any(|row| child.is(row))
                    && !seen.insert((role.to_owned(), child.name()))
                {
                    repeated.push(child.describe());
                }
            }
        }
        assert!(
            repeated.is_empty(),
            "sibling controls with the same name:\n{}",
            repeated.join("\n")
        );
    }

    fn assert_no_node(&self, problem: &str, is_bad: impl Fn(&Node) -> bool) {
        let bad: Vec<_> = self
            .nodes()
            .iter()
            .filter(|node| is_bad(node))
            .map(Node::describe)
            .collect();
        assert!(bad.is_empty(), "{problem}:\n{}", bad.join("\n"));
    }

    /// A screen reader told of no focused element announces the whole window.
    pub(crate) fn assert_focus_is_in_the_tree(&self) {
        assert!(
            !self.focus_is_lost,
            "the focused element has no node:\n{}",
            self.outline()
        );
    }

    /// Everything the tree says in text: labels, headings and live regions.
    pub(crate) fn text(&self) -> String {
        let read = [Role::Label, Role::Heading, Role::Status];
        self.nodes()
            .iter()
            .filter(|node| read.into_iter().any(|role| node.is(role)))
            .filter_map(Node::name)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// One indented line per node, for failure messages.
    pub(crate) fn outline(&self) -> String {
        fn walk(node: Node, depth: usize, out: &mut String) {
            out.push_str(&format!("{}{}\n", "  ".repeat(depth), node.describe()));
            for child in node.children() {
                walk(child, depth + 1, out);
            }
        }
        let mut out = String::new();
        walk(self.root(), 0, &mut out);
        out
    }

    fn get<'a>(&'a self, id: &str) -> Node<'a> {
        let (id, json) = self.nodes.get_key_value(id).unwrap();
        Node {
            tree: self,
            id,
            json,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Node<'a> {
    tree: &'a AccessibilityTree,
    id: &'a str,
    json: &'a Value,
}

impl<'a> Node<'a> {
    /// A property under the name GPUI's tree dump gives it: `value`,
    /// `description`, `keyboard_shortcut`, `selected`, `expanded`, `toggled`,
    /// `level`, `position_in_set`, `size_of_set`, `numeric_value`, and so on.
    /// `Null` when the node does not report it. The dump leaves out live
    /// regions and the disabled state.
    pub(crate) fn property(&self, key: &str) -> &'a Value {
        &self.json["aria"][key]
    }

    pub(crate) fn is(&self, role: Role) -> bool {
        self.property("role") == format!("{role:?}").as_str()
    }

    /// The name as AccessKit computes it: the label, the text of a text node,
    /// or the text inside a button-like control.
    pub(crate) fn name(&self) -> Option<String> {
        let text = |node: &Node, key| {
            let text = node.property(key).as_str()?.trim();
            (!text.is_empty()).then(|| text.to_owned())
        };
        if let Some(label) = text(self, "label") {
            return Some(label);
        }
        if self.is(Role::Label) {
            return text(self, "value");
        }
        let named_by_content = [
            Role::Button,
            Role::CheckBox,
            Role::DefaultButton,
            Role::Link,
            Role::MenuItem,
            Role::MenuItemCheckBox,
            Role::MenuItemRadio,
            Role::RadioButton,
        ];
        if !named_by_content.into_iter().any(|role| self.is(role)) {
            return None;
        }
        let parts: Vec<_> = self
            .children()
            .iter()
            .filter(|child| child.is(Role::Label) || child.is(Role::Image))
            .filter_map(Node::name)
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// Whether the focused node is this one or one inside it.
    pub(crate) fn contains_focus(&self) -> bool {
        self.tree.focus.as_deref() == Some(self.id)
            || self.children().iter().any(Node::contains_focus)
    }

    pub(crate) fn children(&self) -> Vec<Node<'a>> {
        self.json["children"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|id| self.tree.get(id.as_str().unwrap()))
            .collect()
    }

    /// Whether assistive technology can ask for `action`, such as `Click`.
    pub(crate) fn offers(&self, action: gpui::AccessibleAction) -> bool {
        self.actions().any(|name| name == format!("{action:?}"))
    }

    pub(crate) fn is_actionable(&self) -> bool {
        self.actions().next().is_some()
    }

    fn actions(&self) -> impl Iterator<Item = &'a str> {
        let actions = self.property("on_action").as_array();
        actions.into_iter().flatten().filter_map(Value::as_str)
    }

    fn describe(&self) -> String {
        let role = self.property("role").as_str().unwrap_or_default();
        let name = self.name().unwrap_or_default();
        let actions = self.actions().collect::<Vec<_>>().join(", ");
        let source = self.json["source_location"].as_str().unwrap_or_default();
        format!("{role} {name:?} [{actions}] {source}")
    }
}

/// A real workspace window with a tab for each path.
pub(crate) fn open_workspace(
    paths: Vec<PathBuf>,
    cx: &mut TestAppContext,
) -> (WindowHandle<Root>, Entity<Workspace>) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let mut opened = None;
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), paths, window, cx));
        opened = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    (window, opened.unwrap())
}

/// Run `command` through the workspace, without waiting for it to settle.
pub(crate) fn run_in_window(
    window: &WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
    command: crate::commands::Command,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run(command, window, cx);
            });
        })
        .unwrap();
}

/// The non-empty values of every status node.
pub(crate) fn announcements(tree: &AccessibilityTree) -> Vec<String> {
    tree.all(Role::Status)
        .iter()
        .filter_map(|node| node.property("value").as_str())
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A workspace window over files kept in a scratch directory.
pub(crate) type Opened = (tempfile::TempDir, WindowHandle<Root>, Entity<Workspace>);
