//! The editable draft of a document: the shared model, its flattened text
//! and one undo history covering typing, formatting and structure alike.
//! The text field a viewer shows is a projection; [`DocumentDraft::sync`]
//! folds what was typed there back into the styled model.

use crate::document_text::{
    Block, Document, Run, Source, plain_text, replace_all, replace_range, text_change,
};
use std::ops::Range;

/// Undo steps kept before the oldest drops off.
const MAX_STEPS: usize = 500;

/// One undoable change: the blocks it replaced and the caret around it.
#[derive(Debug, Clone)]
struct Step {
    at: usize,
    removed: Vec<Block>,
    inserted: Vec<Block>,
    before: Range<usize>,
    after: Range<usize>,
    /// Caret offset where continued typing extends this step.
    typing: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct DocumentDraft {
    doc: Document,
    text: String,
    undo: Vec<Step>,
    redo: Vec<Step>,
    refusal: Option<String>,
}

/// Every provenance pointer of a block, in order.
fn sources(block: &Block) -> Vec<Source> {
    let mut out = vec![block.source()];
    let mut push = |runs: &[Run]| out.extend(runs.iter().map(|run| run.style().source));
    match block {
        Block::Table { rows, .. } => {
            for paragraph in rows.iter().flatten().flat_map(|cell| &cell.paragraphs) {
                push(&paragraph.runs);
            }
        }
        block => push(block.runs().unwrap_or_default()),
    }
    out
}

/// Equal content from equal places.
fn identical(a: &Block, b: &Block) -> bool {
    a == b
        && sources(a)
            .into_iter()
            .zip(sources(b))
            .all(|(a, b)| a.same(b))
}

impl DocumentDraft {
    pub fn new(doc: Document) -> Self {
        Self {
            text: plain_text(&doc),
            doc,
            ..Default::default()
        }
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    /// The flattened text of the last accepted edit.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Why the text field's current content cannot be saved, when it holds
    /// an edit the model refused.
    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Folds the text field's content into the model. A refused edit leaves
    /// the model alone and is retried against the next content, so undoing
    /// it in the field clears the refusal.
    pub fn sync(&mut self, text: &str, caret: usize) -> Result<(), String> {
        let Some((range, inserted)) = text_change(&self.text, text, caret) else {
            self.refusal = None;
            return Ok(());
        };
        let inserted = inserted.to_owned();
        let after = range.start + inserted.len();
        let continues = self.redo.is_empty()
            && range.is_empty()
            && !inserted.contains(char::is_whitespace)
            && self
                .undo
                .last()
                .is_some_and(|step| step.typing == Some(range.start));
        let previous = self.undo.len();
        let result = self.edit(range.clone(), |doc| {
            replace_range(doc, range.clone(), &inserted)?;
            Ok(after..after)
        });
        if let Err(reason) = &result {
            self.refusal = Some(reason.clone());
            return result;
        }
        if self.undo.len() > previous || previous == MAX_STEPS {
            if let Some(step) = self.undo.last_mut() {
                step.typing = range.is_empty().then_some(after);
            }
            if continues {
                self.join_last_steps();
            }
        }
        Ok(())
    }

    /// Joins the newest step into the one before it when both replaced the
    /// same blocks.
    fn join_last_steps(&mut self) {
        let [.., first, second] = self.undo.as_mut_slice() else {
            return;
        };
        if first.at == second.at && first.inserted.len() == second.removed.len() {
            first.inserted = std::mem::take(&mut second.inserted);
            first.after = second.after.clone();
            first.typing = second.typing;
            self.undo.pop();
        }
    }

    /// Runs one model operation as a single undo step. `selection` is the
    /// selection before it; the operation returns the one after it. An
    /// operation that changes nothing records no step.
    pub fn edit(
        &mut self,
        selection: Range<usize>,
        operation: impl FnOnce(&mut Document) -> Result<Range<usize>, String>,
    ) -> Result<(), String> {
        let mut doc = self.doc.clone();
        let after = operation(&mut doc)?;
        self.refusal = None;
        let (old, new) = (&self.doc.blocks, &doc.blocks);
        let same = |a: &Block, b: &Block| identical(a, b);
        let at = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
        let tail = old[at..]
            .iter()
            .rev()
            .zip(new[at..].iter().rev())
            .take_while(|(a, b)| same(a, b))
            .count();
        let removed = old[at..old.len() - tail].to_vec();
        let inserted = new[at..new.len() - tail].to_vec();
        if removed.is_empty() && inserted.is_empty() {
            return Ok(());
        }
        self.undo.push(Step {
            at,
            removed,
            inserted,
            before: selection,
            after,
            typing: None,
        });
        if self.undo.len() > MAX_STEPS {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.replace_document(doc);
        Ok(())
    }

    /// Replaces every given match as one undo step.
    pub fn replace_all(
        &mut self,
        selection: Range<usize>,
        matches: &[Range<usize>],
        text: &str,
    ) -> Result<(), String> {
        self.edit(selection, |doc| {
            replace_all(doc, matches, text)?;
            let caret = matches.first().map_or(0, |range| range.start) + text.len();
            Ok(caret..caret)
        })
    }

    fn replace_document(&mut self, doc: Document) {
        self.text = plain_text(&doc);
        self.doc = doc;
        self.refusal = None;
    }

    /// Reverts the newest step and returns the selection it started from.
    pub fn undo(&mut self) -> Option<Range<usize>> {
        let mut step = self.undo.pop()?;
        step.typing = None;
        let mut doc = std::mem::take(&mut self.doc);
        doc.blocks.splice(
            step.at..step.at + step.inserted.len(),
            step.removed.iter().cloned(),
        );
        self.replace_document(doc);
        let selection = step.before.clone();
        self.redo.push(step);
        Some(selection)
    }

    /// Reapplies the newest undone step and returns the selection after it.
    pub fn redo(&mut self) -> Option<Range<usize>> {
        let step = self.redo.pop()?;
        let mut doc = std::mem::take(&mut self.doc);
        doc.blocks.splice(
            step.at..step.at + step.removed.len(),
            step.inserted.iter().cloned(),
        );
        self.replace_document(doc);
        let selection = step.after.clone();
        self.undo.push(step);
        Some(selection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_text::{Paragraph, toggle_bold};

    fn doc(paragraphs: &[&str]) -> Document {
        Document {
            blocks: paragraphs
                .iter()
                .map(|text| {
                    Block::Paragraph(Paragraph {
                        runs: vec![Run::plain(*text)],
                        ..Default::default()
                    })
                })
                .collect(),
        }
    }

    #[test]
    fn typing_groups_by_word_and_undoes_with_formatting_in_one_history() {
        let original = doc(&["one", "two"]);
        let mut draft = DocumentDraft::new(original.clone());
        draft.sync("oneX\n\ntwo", 4).unwrap();
        draft.sync("oneXY\n\ntwo", 5).unwrap();
        draft
            .edit(0..5, |doc| {
                toggle_bold(doc, 0..5);
                Ok(0..5)
            })
            .unwrap();
        let bold = draft.document().clone();
        assert_eq!(draft.undo(), Some(0..5));
        assert_eq!(draft.document(), &doc(&["oneXY", "two"]));
        assert_eq!(draft.undo(), Some(3..3), "both letters undo together");
        assert_eq!(draft.document(), &original);
        assert_eq!(draft.undo(), None);
        assert_eq!(draft.redo(), Some(5..5));
        assert_eq!(draft.redo(), Some(0..5));
        assert_eq!(draft.document(), &bold);
        assert!(!draft.can_redo());
        // New typing drops the redo branch.
        draft.undo();
        draft.sync("oneXY\n\ntwo!", 11).unwrap();
        assert!(!draft.can_redo());
    }

    #[test]
    fn a_refused_edit_keeps_the_model_until_the_text_recovers() {
        let original = doc(&["one"]);
        let mut draft = DocumentDraft::new(original.clone());
        assert!(draft.sync("one\u{7}", 4).is_err());
        assert!(draft.refusal().is_some());
        assert_eq!(draft.document(), &original);
        draft.sync("one", 3).unwrap();
        assert!(draft.refusal().is_none());
        assert!(!draft.can_undo());
    }

    #[test]
    fn an_operation_without_effect_records_no_step() {
        let mut draft = DocumentDraft::new(doc(&["one"]));
        draft
            .edit(1..1, |doc| {
                toggle_bold(doc, 1..1);
                Ok(1..1)
            })
            .unwrap();
        assert!(!draft.can_undo());
    }

    #[test]
    fn replace_all_is_exactly_one_undo_step() {
        use crate::document_text::find_matches;
        let original = doc(&["a cat", "a cat and a cat"]);
        let mut draft = DocumentDraft::new(original.clone());
        let matches = find_matches(draft.text(), "cat", false);
        assert_eq!(matches.len(), 3);
        draft.replace_all(2..2, &matches, "dog").unwrap();
        assert_eq!(draft.text(), "a dog\n\na dog and a dog");
        assert_eq!(draft.undo(), Some(2..2));
        assert_eq!(draft.document(), &original);
        assert!(!draft.can_undo());
        draft.redo();
        assert_eq!(draft.text(), "a dog\n\na dog and a dog");
        // A refused replacement leaves every match alone.
        let matches = find_matches(draft.text(), "dog", false);
        assert!(draft.replace_all(0..0, &matches, "\u{7}").is_err());
        assert_eq!(draft.text(), "a dog\n\na dog and a dog");
    }
}
