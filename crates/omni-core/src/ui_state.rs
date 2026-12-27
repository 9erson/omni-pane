/// Runtime-only Zen sidebar snapshot: entering snapshots the explorer and
/// inspector visibility; exiting hands the snapshot back for restoration and
/// clears it, so entering again snapshots afresh.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZenSidebar {
    snapshot: Option<(bool, bool)>,
}

impl ZenSidebar {
    /// Enter Zen: snapshot the current sidebar visibility.
    pub fn enter(&mut self, explorer: bool, inspector: bool) {
        self.snapshot = Some((explorer, inspector));
    }

    /// Exit Zen: the pre-Zen sidebar visibility to restore, if Zen was on.
    pub fn exit(&mut self) -> Option<(bool, bool)> {
        self.snapshot.take()
    }

    /// Whether Zen is currently on.
    pub fn is_on(&self) -> bool {
        self.snapshot.is_some()
    }
}

/// A typed action a toast's clickable button runs. The payload is an
/// opaque id the app resolves, so the toast stays decoupled from
/// filesystem details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToastAction {
    /// Undo the filesystem operation the payload id names.
    Undo(u64),
    /// Show the update the toast announced.
    ShowUpdate,
}

/// One floating toast pill: an id the UI dismisses by, its report text,
/// the clock epoch (milliseconds) it appeared at, an optional clickable
/// action (label + typed payload), and its own lifetime in milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub appeared: u64,
    pub action_label: Option<String>,
    pub action: Option<ToastAction>,
    pub lifetime_ms: u64,
    /// A failure that needs attention: assistive technology is interrupted.
    pub urgent: bool,
}

/// The toast pill stack: a pure model driving the window's floating
/// transient reports. Newest appends last so the stack reads oldest to
/// newest; a fourth pill drops the oldest; each pill expires
/// [`ToastStack::LIFETIME_MS`] after it appeared; clicking removes the
/// targeted pill; Esc removes the newest. Time is injected — callers pass
/// the current clock epoch, so tests drive time without sleeps.
#[derive(Default)]
pub struct ToastStack {
    toasts: Vec<Toast>,
    next_id: u64,
}

impl ToastStack {
    /// How long a pill stays on screen by default.
    pub const LIFETIME_MS: u64 = 4_000;
    /// How long a Trash undo pill stays clickable.
    pub const TRASH_UNDO_LIFETIME_MS: u64 = 6_000;
    /// How many pills the stack holds; the oldest drops beyond this.
    pub const CAP: usize = 3;

    /// Append a report newest-last; a fourth pill drops the oldest.
    /// Returns the new pill's id.
    pub fn push(&mut self, text: impl Into<String>, now: u64) -> u64 {
        self.push_with_action(text, None::<String>, None, Self::LIFETIME_MS, now)
    }

    /// [`Self::push`] for a failure that needs attention.
    pub fn push_failure(&mut self, text: impl Into<String>, now: u64) -> u64 {
        let id = self.push(text, now);
        if let Some(toast) = self.toasts.last_mut() {
            toast.urgent = true;
        }
        id
    }

    /// Append a report newest-last with an optional clickable action and an
    /// explicit per-toast lifetime. Returns the new pill's id.
    pub fn push_with_action(
        &mut self,
        text: impl Into<String>,
        action_label: Option<impl Into<String>>,
        action: Option<ToastAction>,
        lifetime_ms: u64,
        now: u64,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.toasts.push(Toast {
            id,
            text: text.into(),
            appeared: now,
            action_label: action_label.map(Into::into),
            action,
            lifetime_ms,
            urgent: false,
        });
        if self.toasts.len() > Self::CAP {
            self.toasts.remove(0);
        }
        id
    }

    /// Remove exactly the pills whose lifetime has elapsed.
    pub fn expire(&mut self, now: u64) {
        self.toasts
            .retain(|toast| now.saturating_sub(toast.appeared) < toast.lifetime_ms);
    }

    /// Click dismissal: remove the targeted pill.
    pub fn dismiss(&mut self, id: u64) -> bool {
        match self.toasts.iter().position(|toast| toast.id == id) {
            Some(index) => {
                self.toasts.remove(index);
                true
            }
            None => false,
        }
    }

    /// Esc dismissal: remove the newest pill.
    pub fn dismiss_newest(&mut self) -> bool {
        if self.toasts.is_empty() {
            false
        } else {
            self.toasts.pop();
            true
        }
    }

    /// The live pills, oldest to newest.
    pub fn toasts(&self) -> &[Toast] {
        &self.toasts
    }
}

#[cfg(test)]
mod toast_urgency_tests {
    use super::*;

    #[test]
    fn only_a_failure_is_urgent() {
        let mut stack = ToastStack::default();
        stack.push("Saved", 0);
        stack.push_failure("Cannot save", 0);
        let urgent: Vec<bool> = stack.toasts().iter().map(|t| t.urgent).collect();
        assert_eq!(urgent, [false, true]);
    }
}
