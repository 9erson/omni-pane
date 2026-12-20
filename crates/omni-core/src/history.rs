//! Pure, GPUI-free session-lifetime undo/redo action registry.
//!
//! Workflows (and future features) can register custom reversible actions
//! implementing [`UndoableAction`] with [`ActionHistory`] without modifying
//! `omni-core`.

use std::sync::Arc;

/// A single reversible action recorded in a session's [`ActionHistory`].
pub trait UndoableAction: std::fmt::Debug + Send + Sync {
    /// Short human-readable label describing the action (e.g. `"Split pane"`).
    fn label(&self) -> &str;
    /// Revert the action.
    fn undo(&self);
    /// Re-apply the action after it was undone.
    fn redo(&self);
}

/// Unbounded, session-lifetime undo/redo history (runtime-only, not persisted).
#[derive(Clone, Debug, Default)]
pub struct ActionHistory {
    undo_stack: Vec<Arc<dyn UndoableAction>>,
    redo_stack: Vec<Arc<dyn UndoableAction>>,
}

impl PartialEq for ActionHistory {
    fn eq(&self, other: &Self) -> bool {
        self.undo_stack.len() == other.undo_stack.len()
            && self.redo_stack.len() == other.redo_stack.len()
            && self.last_undo_label() == other.last_undo_label()
            && self.last_redo_label() == other.last_redo_label()
    }
}

impl ActionHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a newly performed action and clear the redo stack.
    pub fn push(&mut self, action: Arc<dyn UndoableAction>) {
        self.undo_stack.push(action);
        self.redo_stack.clear();
    }

    /// Step backward one action, invoking its `undo` handler.
    pub fn undo(&mut self) -> Option<&str> {
        let action = self.undo_stack.pop()?;
        action.undo();
        self.redo_stack.push(action);
        self.redo_stack.last().map(|a| a.label())
    }

    /// Step forward one action, invoking its `redo` handler.
    pub fn redo(&mut self) -> Option<&str> {
        let action = self.redo_stack.pop()?;
        action.redo();
        self.undo_stack.push(action);
        self.undo_stack.last().map(|a| a.label())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn last_undo_label(&self) -> Option<&str> {
        self.undo_stack.last().map(|a| a.label())
    }

    pub fn last_redo_label(&self) -> Option<&str> {
        self.redo_stack.last().map(|a| a.label())
    }

    /// Clear both undo and redo stacks.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct DeltaAction {
        label: String,
        delta: i32,
        target: Arc<Mutex<i32>>,
    }

    impl UndoableAction for DeltaAction {
        fn label(&self) -> &str {
            &self.label
        }

        fn undo(&self) {
            *self.target.lock().expect("lock") -= self.delta;
        }

        fn redo(&self) {
            *self.target.lock().expect("lock") += self.delta;
        }
    }

    #[test]
    fn action_history_supports_unbounded_undo_redo_and_clears_redo_on_push() {
        let value = Arc::new(Mutex::new(0));
        let mut history = ActionHistory::new();
        assert!(!history.can_undo());
        assert!(!history.can_redo());

        for i in 1..=250 {
            *value.lock().expect("lock") += 1;
            history.push(Arc::new(DeltaAction {
                label: format!("inc-{i}"),
                delta: 1,
                target: Arc::clone(&value),
            }));
        }
        assert_eq!(history.undo_len(), 250);
        assert_eq!(history.last_undo_label(), Some("inc-250"));
        assert_eq!(*value.lock().expect("lock"), 250);

        for _ in 0..250 {
            assert!(history.undo().is_some());
        }
        assert_eq!(*value.lock().expect("lock"), 0);
        assert!(!history.can_undo());
        assert_eq!(history.redo_len(), 250);
        assert_eq!(history.last_redo_label(), Some("inc-1"));

        for _ in 0..3 {
            assert!(history.redo().is_some());
        }
        assert_eq!(*value.lock().expect("lock"), 3);

        // New action clears redo.
        *value.lock().expect("lock") += 10;
        history.push(Arc::new(DeltaAction {
            label: "jump".into(),
            delta: 10,
            target: Arc::clone(&value),
        }));
        assert!(!history.can_redo());
        assert_eq!(history.redo_len(), 0);
        assert_eq!(history.last_undo_label(), Some("jump"));
        assert_eq!(history.undo().as_deref(), Some("jump"));
        assert_eq!(*value.lock().expect("lock"), 3);
    }

    #[test]
    fn clear_empties_both_stacks() {
        let value = Arc::new(Mutex::new(0));
        let mut history = ActionHistory::new();
        history.push(Arc::new(DeltaAction {
            label: "one".into(),
            delta: 1,
            target: Arc::clone(&value),
        }));
        history.push(Arc::new(DeltaAction {
            label: "two".into(),
            delta: 1,
            target: Arc::clone(&value),
        }));
        history.undo();
        history.clear();
        assert!(!history.can_undo());
        assert!(!history.can_redo());
        assert_eq!(history.undo_len(), 0);
        assert_eq!(history.redo_len(), 0);
    }
}
