//! Bracket and quote auto-pairing (#507): what typing one character should do
//! to the text. GPUI-free; offsets are bytes.

use std::ops::Range;

/// The fixed pair set.
const PAIRS: [(char, char); 5] = [('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\'')];

/// Whether typing `typed` can open, wrap or skip a pair.
pub fn is_pair_char(typed: char) -> bool {
    PAIRS
        .iter()
        .any(|&(open, close)| typed == open || typed == close)
}

/// The edit that replaces ordinary insertion of the typed character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairEdit {
    /// Range of the old text to replace; empty with an empty `insert` when
    /// the keystroke only skips over a closer.
    pub replace: Range<usize>,
    pub insert: String,
    /// Selection in the new text.
    pub select: Range<usize>,
}

/// Auto-inserted closers of one editor view that can still be skipped.
#[derive(Debug, Default)]
pub struct AutoPairs {
    /// `(closer, bytes from the closer to the end of the text)`: typing
    /// inside a pair keeps that distance, so nested typing still skips.
    pending: Vec<(char, usize)>,
}

impl AutoPairs {
    /// Plan typing `typed` over `selection`; `None` leaves it to the editor.
    pub fn type_char(
        &mut self,
        text: &str,
        selection: Range<usize>,
        typed: char,
    ) -> Option<PairEdit> {
        let Range { start, end } = selection;
        let after = text.get(end..)?;
        text.get(start..end)?;
        // Drop closers that were deleted or that the caret has moved past.
        self.pending.retain(|&(closer, tail)| {
            tail <= after.len()
                && text
                    .get(text.len() - tail..)
                    .is_some_and(|rest| rest.starts_with(closer))
        });
        if start == end
            && after.starts_with(typed)
            && self.pending.last() == Some(&(typed, after.len()))
        {
            self.pending.pop();
            let cursor = start + typed.len_utf8();
            return Some(PairEdit {
                replace: start..start,
                insert: String::new(),
                select: cursor..cursor,
            });
        }
        let (_, closer) = PAIRS.into_iter().find(|(open, _)| *open == typed)?;
        let inner = &text[start..end];
        // An apostrophe or quote touching a word is punctuation, not a pair.
        let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        if inner.is_empty()
            && typed == closer
            && (word(text[..start].chars().next_back()) || word(after.chars().next()))
        {
            return None;
        }
        if inner.is_empty() {
            self.pending.push((closer, after.len() + closer.len_utf8()));
        }
        let cursor = start + typed.len_utf8();
        Some(PairEdit {
            replace: start..end,
            insert: format!("{typed}{inner}{closer}"),
            select: cursor..cursor + inner.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_into(
        pairs: &mut AutoPairs,
        text: &mut String,
        selection: Range<usize>,
        c: char,
    ) -> Range<usize> {
        match pairs.type_char(text, selection.clone(), c) {
            Some(edit) => {
                text.replace_range(edit.replace, &edit.insert);
                edit.select
            }
            None => {
                text.replace_range(selection.clone(), &c.to_string());
                let cursor = selection.start + c.len_utf8();
                cursor..cursor
            }
        }
    }

    #[test]
    fn every_opener_inserts_its_closer_with_the_caret_between() {
        for (open, close) in PAIRS {
            let mut text = String::new();
            let caret = type_into(&mut AutoPairs::default(), &mut text, 0..0, open);
            assert_eq!(text, format!("{open}{close}"));
            assert_eq!(caret, 1..1);
        }
        assert_eq!(AutoPairs::default().type_char("", 0..0, '<'), None);
    }

    #[test]
    fn a_selection_is_wrapped_and_stays_selected() {
        let mut text = String::from("a héllo z");
        let selected = type_into(&mut AutoPairs::default(), &mut text, 2..8, '[');
        assert_eq!(text, "a [héllo] z");
        assert_eq!(&text[selected], "héllo");
    }

    #[test]
    fn typing_the_closer_skips_it_even_after_typing_inside() {
        let mut pairs = AutoPairs::default();
        let mut text = String::new();
        let mut caret = type_into(&mut pairs, &mut text, 0..0, '(');
        for c in ['"', 'h', 'i', '"', ')'] {
            caret = type_into(&mut pairs, &mut text, caret, c);
        }
        assert_eq!(text, "(\"hi\")");
        assert_eq!(caret, 6..6);
    }

    #[test]
    fn a_closer_the_user_did_not_get_from_a_pair_is_typed_normally() {
        assert_eq!(AutoPairs::default().type_char("()", 1..1, ')'), None);
    }

    #[test]
    fn a_deleted_inner_pair_does_not_block_skipping_the_outer_closer() {
        let mut pairs = AutoPairs::default();
        let mut text = String::new();
        let caret = type_into(&mut pairs, &mut text, 0..0, '(');
        let caret = type_into(&mut pairs, &mut text, caret, '[');
        assert_eq!((text.as_str(), caret), ("([])", 2..2));
        text.replace_range(1..3, "");
        type_into(&mut pairs, &mut text, 1..1, ')');
        assert_eq!(text, "()");
    }

    #[test]
    fn apostrophes_inside_words_stay_single() {
        assert_eq!(AutoPairs::default().type_char("don", 3..3, '\''), None);
        assert_eq!(AutoPairs::default().type_char("word", 0..0, '"'), None);
    }
}
