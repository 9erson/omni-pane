//! Local in-buffer completion provider for Python buffers.
//!
//! Implements the editor component's `CompletionProvider` over
//! `omni_core::python_completions`, which computes candidates from the
//! document text plus a static vocabulary — no language server, no network,
//! no external binary. The component drives all popup rendering, positioning
//! and keyboard handling; this module only answers queries.

use std::rc::Rc;

use anyhow::Result;
use gpui::{Context, Task, Window};
use gpui_component::input::{CompletionProvider, InputState};
use lsp_types::{CompletionContext, CompletionItem, CompletionResponse};
use ropey::Rope;

use omni_core::python_completions;

/// Provider attached only to Python-buffer editors. Stateless: every query
/// is answered from the rope the component hands back.
pub(crate) struct PythonCompletionProvider;

/// Build completion items from the document rope at the cursor offset.
fn items_for(rope: &Rope, offset: usize) -> Vec<CompletionItem> {
    let document = rope.to_string();
    let Some(word) = python_completions::word_before(&document, offset.min(document.len())) else {
        return Vec::new();
    };
    python_completions::completions(&document, word)
        .into_iter()
        .map(|label| CompletionItem {
            label,
            ..CompletionItem::default()
        })
        .collect()
}

impl CompletionProvider for PythonCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut Context<InputState>,
    ) -> Task<Result<CompletionResponse>> {
        Task::ready(Ok(CompletionResponse::Array(items_for(text, offset))))
    }

    /// Only identifier keystrokes trigger the popup, and only once the word
    /// under the cursor is at least three characters long.
    fn is_completion_trigger(
        &self,
        offset: usize,
        new_text: &str,
        cx: &mut Context<InputState>,
    ) -> bool {
        if !new_text
            .chars()
            .next_back()
            .is_some_and(python_completions::is_word_char)
        {
            return false;
        }
        let word_end = offset.saturating_add(new_text.len());
        let document = cx.entity().read(cx).value().to_string();
        python_completions::word_before(&document, word_end.min(document.len()))
            .is_some_and(|word| word.chars().count() >= python_completions::MIN_QUERY_LEN)
    }
}

/// The provider to attach to a Python editor's `InputState`.
pub(crate) fn provider() -> Rc<dyn CompletionProvider> {
    Rc::new(PythonCompletionProvider)
}
