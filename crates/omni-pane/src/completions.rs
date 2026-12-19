//! Local in-buffer completion provider for Python buffers.
//!
//! Implements the editor component's `CompletionProvider` over
//! `omni_core::python_completions`, which computes candidates from the
//! document text plus a static vocabulary — no language server, no network,
//! no external binary. The component drives all popup rendering, positioning
//! and keyboard handling; this module only answers queries.

use std::cell::RefCell;
use std::rc::Rc;

use anyhow::Result;
use gpui::{Context, Task, Window};
use gpui_component::input::{CompletionProvider, InputState, RopeExt};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, TextEdit,
};
use ropey::Rope;

use omni_core::python_completions;

/// Per-editor state for the ≥3-character trigger rule. The component calls
/// `is_completion_trigger` from inside its own update, so the document cannot
/// be read there; the word length is instead tracked by offset continuity
/// across consecutive identifier keystrokes.
#[derive(Default)]
struct WordTracker {
    /// Cursor offset after the last identifier keystroke, if it continued the
    /// tracked word.
    last_end: Option<usize>,
    /// Length in bytes of the identifier typed so far.
    len: usize,
}

impl WordTracker {
    /// Record an identifier keystroke spanning `[start, end)` and answer
    /// whether the tracked word has reached the trigger length.
    fn record_and_should_trigger(&mut self, start: usize, inserted: &str, end: usize) -> bool {
        let continued = self.last_end.is_some_and(|prev| prev == start);
        self.len = if continued {
            self.len + inserted.len()
        } else {
            inserted.len()
        };
        self.last_end = Some(end);
        self.len >= python_completions::MIN_QUERY_LEN
    }
}

/// Provider attached only to Python-buffer editors. One instance per editor.
pub(crate) struct PythonCompletionProvider {
    word: RefCell<WordTracker>,
}

/// Build completion items from the document rope at the cursor offset. Each
/// item carries a `text_edit` covering exactly the word being typed, so the
/// component replaces the typed query instead of inserting the label after it.
fn items_for(rope: &Rope, offset: usize) -> Vec<CompletionItem> {
    let offset = offset.min(rope.len());
    let document = rope.to_string();
    let Some(word) = python_completions::word_before(&document, offset) else {
        return Vec::new();
    };
    let (start, end) = (offset - word.len(), offset);
    python_completions::completions(&document, word)
        .into_iter()
        .map(|label| {
            let range =
                lsp_types::Range::new(rope.offset_to_position(start), rope.offset_to_position(end));
            CompletionItem {
                label: label.clone(),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range,
                    new_text: label,
                })),
                ..CompletionItem::default()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_carry_word_replacing_edit() {
        let rope = Rope::from("def greet(name):\n    ret");
        let items = items_for(&rope, rope.len());
        assert!(!items.is_empty());
        let first = &items[0];
        assert_eq!(first.label, "return");
        let Some(CompletionTextEdit::Edit(edit)) = first.text_edit.as_ref() else {
            panic!("item must carry a replacing text_edit");
        };
        // The edit's range must cover exactly the typed word.
        assert_eq!(edit.range.start, rope.offset_to_position(rope.len() - 3));
        assert_eq!(edit.range.end, rope.offset_to_position(rope.len()));
        assert_eq!(edit.new_text, "return");
    }

    #[test]
    fn items_empty_below_three_chars() {
        let rope = Rope::from("def greet(name):\n    na");
        assert!(items_for(&rope, rope.len()).is_empty());
    }

    #[test]
    fn word_tracker_requires_contiguous_typing() {
        let mut t = WordTracker::default();
        assert!(!t.record_and_should_trigger(10, "n", 11));
        assert!(!t.record_and_should_trigger(11, "a", 12));
        assert!(t.record_and_should_trigger(12, "m", 13));
        // A jump in offset (new word elsewhere) restarts the count.
        assert!(!t.record_and_should_trigger(40, "p", 41));
    }
}

impl CompletionProvider for PythonCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        window: &mut Window,
        cx: &mut Context<InputState>,
    ) -> Task<Result<CompletionResponse>> {
        // The items are pure and cheap, but the task must not be ready
        // synchronously: the component awaits the provider inside its own
        // update and resumes `editor.update_in` on completion; a spawned task
        // resumes from the executor instead of inline.
        let items = items_for(text, offset);
        cx.spawn_in(window, async move |_, _| {
            Ok(CompletionResponse::Array(items))
        })
    }

    /// Only identifier keystrokes trigger the menu machinery, and only once
    /// three contiguous identifier characters have been typed. This hook runs
    /// while the component's InputState update is on the stack, so neither
    /// the entity nor the document may be read here; the word length is
    /// tracked by offset continuity.
    fn is_completion_trigger(
        &self,
        offset: usize,
        new_text: &str,
        _: &mut Context<InputState>,
    ) -> bool {
        let Some(last) = new_text.chars().next_back() else {
            return false;
        };
        if !python_completions::is_word_char(last) {
            self.word.borrow_mut().last_end = None;
            return false;
        }
        let start = offset.saturating_sub(new_text.len());
        self.word
            .borrow_mut()
            .record_and_should_trigger(start, new_text, offset)
    }
}

/// The provider to attach to a Python editor's `InputState`.
pub(crate) fn provider() -> Rc<dyn CompletionProvider> {
    Rc::new(PythonCompletionProvider {
        word: RefCell::default(),
    })
}
