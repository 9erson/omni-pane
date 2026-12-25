//! Accessibility pieces the editor and viewer surfaces share.

use gpui::StatefulInteractiveElement;

/// GPUI has no disabled setter (#251), so an element drawn by the app marks
/// its own node.
pub(crate) trait A11yDisabled: StatefulInteractiveElement {
    fn a11y_disabled(self) -> Self {
        self.a11y_synthetic_children(|builder| builder.parent_node().set_disabled())
    }
}

impl<E: StatefulInteractiveElement> A11yDisabled for E {}
