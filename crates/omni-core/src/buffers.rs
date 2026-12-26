use crate::Id;
use std::collections::BTreeMap;
use std::path::Path;

/// Maximum editable file size in bytes (16 MiB). Text loading admits files up
/// to this size inclusive; transforms skip buffers at or above it.
pub const MAX_EDITABLE_BYTES: usize = 16 * 1024 * 1024;

/// Whether a buffer of `len` bytes hits the transform cap and must be skipped.
pub fn exceeds_transform_cap(len: usize) -> bool {
    len >= MAX_EDITABLE_BYTES
}

/// Whether buffer content sniffs as JSON: the first non-whitespace character
/// is `{` or `[`. Used by untitled scratchpads for JSON palette commands.
pub fn json_content_sniffs(content: &str) -> bool {
    content.trim_start().starts_with(['{', '['])
}

/// Convert a UTF-16 code-unit offset in `text` to a UTF-8 byte offset, clamped
/// to `text.len()`.
pub fn utf16_offset_to_byte(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (byte_index, ch) in text.char_indices() {
        if units >= utf16 {
            return byte_index;
        }
        units += ch.len_utf16();
    }
    text.len()
}

/// Where the caret belongs after `old` became `new`: the end of what changed.
/// A byte offset in `new`.
pub fn caret_after_change(old: &str, new: &str) -> usize {
    let same_end: usize = {
        let same_start: usize = old
            .chars()
            .zip(new.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum();
        old[same_start..]
            .chars()
            .rev()
            .zip(new[same_start..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum()
    };
    new.len() - same_end
}

/// What may join an undo step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepKind {
    /// A run of typed characters: one word and the space after it.
    Typing,
    /// The same for characters deleted one at a time.
    Deleting,
    /// The file on disk replaced the text.
    Reload,
    /// Stands alone.
    Other,
}

/// One undo step: the span that changed, not the whole text.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    /// Byte offset of the change, the same before and after it.
    at: usize,
    removed: String,
    inserted: String,
    kind: StepKind,
}

/// Length of the common prefix. Compares blocks first: this runs over the
/// whole document on every keystroke.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 4096;
    let mut same = 0;
    for (a, b) in a.chunks_exact(BLOCK).zip(b.chunks_exact(BLOCK)) {
        if a != b {
            break;
        }
        same += BLOCK;
    }
    same + a[same..]
        .iter()
        .zip(&b[same..])
        .take_while(|(a, b)| a == b)
        .count()
}

fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 4096;
    let mut same = 0;
    for (a, b) in a.rchunks_exact(BLOCK).zip(b.rchunks_exact(BLOCK)) {
        if a != b {
            break;
        }
        same += BLOCK;
    }
    let (a, b) = (&a[..a.len() - same], &b[..b.len() - same]);
    same + a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(a, b)| a == b)
        .count()
}

/// The one span in which `old` and `new` differ: a byte offset shared by
/// both, then the length replaced in `old` and its replacement's in `new`.
/// Always on character boundaries. Among equal answers it is the last.
pub fn changed_span(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = common_prefix(old.as_bytes(), new.as_bytes());
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = common_suffix(&old.as_bytes()[start..], &new.as_bytes()[start..]);
    while !old.is_char_boundary(old.len() - end) || !new.is_char_boundary(new.len() - end) {
        end -= 1;
    }
    (start, old.len() - end - start, new.len() - end - start)
}

/// The text's only character, if it has exactly one.
fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// Whether `next`, in reading order right after `last`, still belongs to the
/// same undo step: a step ends where a new word or line begins.
fn same_word(last: char, next: char) -> bool {
    last != '\n' && next != '\n' && (next.is_whitespace() || !last.is_whitespace())
}

impl Step {
    fn between(old: &str, new: &str, kind: StepKind) -> Self {
        let (at, removed, inserted) = changed_span(old, new);
        Self {
            at,
            removed: old[at..at + removed].to_owned(),
            inserted: new[at..at + inserted].to_owned(),
            kind,
        }
    }

    /// An ordinary edit, which single characters may later join.
    fn edit(old: &str, new: &str) -> Self {
        let mut step = Self::between(old, new, StepKind::Other);
        if single_char(&step.inserted).is_some() {
            step.kind = StepKind::Typing;
        } else if step.inserted.is_empty() && single_char(&step.removed).is_some() {
            step.kind = StepKind::Deleting;
        }
        step
    }

    fn apply(&self, text: &mut String) {
        text.replace_range(self.at..self.at + self.removed.len(), &self.inserted);
    }

    fn revert(&self, text: &mut String) {
        text.replace_range(self.at..self.at + self.inserted.len(), &self.removed);
    }

    /// Take in the edit `next`, made right after this one, if both are one
    /// run of typing or deleting. `old` is the text between the two and
    /// `new` the text after both.
    fn join(&mut self, next: &Step, old: &str, new: &str) -> bool {
        match (self.kind, next.kind) {
            (StepKind::Typing, StepKind::Typing) if next.removed.is_empty() => {
                // Next to equal characters the diff cannot tell where the
                // caret was: "l" typed into "hel|lo" reads as either place.
                let end = self.at + self.inserted.len();
                let len = next.inserted.len();
                if end > next.at
                    || new.as_bytes()[end + len..next.at + len] != old.as_bytes()[end..next.at]
                    || !new.is_char_boundary(end + len)
                {
                    return false;
                }
                let typed = &new[end..end + len];
                let joins = self
                    .inserted
                    .chars()
                    .next_back()
                    .zip(typed.chars().next())
                    .is_some_and(|(last, next)| same_word(last, next));
                if joins {
                    self.inserted.push_str(typed);
                }
                joins
            }
            (StepKind::Deleting, StepKind::Deleting) => {
                let len = next.removed.len();
                let removed_at = |at: usize| {
                    at <= next.at
                        && old.is_char_boundary(at)
                        && old.is_char_boundary(at + len)
                        && old.as_bytes()[at..next.at] == old.as_bytes()[at + len..next.at + len]
                };
                let (Some(first), Some(last)) = (
                    self.removed.chars().next(),
                    self.removed.chars().next_back(),
                ) else {
                    return false;
                };
                // Backspace takes what stands before the gap.
                if let Some(at) = self.at.checked_sub(len).filter(|&at| removed_at(at)) {
                    let taken = &old[at..at + len];
                    let joins = taken.chars().next().is_some_and(|c| same_word(c, first));
                    if joins {
                        self.removed.insert_str(0, taken);
                        self.at = at;
                    }
                    return joins;
                }
                // Forward delete takes what stands after it.
                if removed_at(self.at) {
                    let taken = &old[self.at..self.at + len];
                    let joins = taken.chars().next().is_some_and(|c| same_word(last, c));
                    if joins {
                        self.removed.push_str(taken);
                    }
                    return joins;
                }
                false
            }
            _ => false,
        }
    }
}

/// In-memory text and undo/redo history for one open document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Buffer {
    metrics: crate::tab_footer::TextMetrics,
    text: String,
    saved: String,
    baseline_revision: u64,
    scratch: bool,
    /// The document's file is gone, so this text is its only copy.
    file_missing: bool,
    revision: u64,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// The last step is complete: the next edit starts its own.
    step_closed: bool,
}

impl Buffer {
    pub fn new(text: String, saved: String, scratch: bool) -> Self {
        Self {
            metrics: crate::tab_footer::TextMetrics::from_text(&text),
            text,
            saved,
            baseline_revision: 1,
            scratch,
            file_missing: false,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            step_closed: false,
        }
    }

    pub fn metrics(&self) -> crate::tab_footer::TextMetrics {
        self.metrics
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Session-local generation of the last loaded or saved baseline.
    pub fn baseline_revision(&self) -> u64 {
        self.baseline_revision
    }

    pub fn saved(&self) -> &str {
        &self.saved
    }

    pub fn is_scratch(&self) -> bool {
        self.scratch
    }

    /// Whether the text is not on disk: it differs from its saved baseline,
    /// or the file that held the baseline is gone.
    pub fn is_dirty(&self) -> bool {
        self.file_missing || self.text != self.saved
    }

    /// Note whether the document's file is gone. Saving and reloading clear
    /// it. Returns `false` when nothing changed.
    pub fn set_file_missing(&mut self, missing: bool) -> bool {
        std::mem::replace(&mut self.file_missing, missing) != missing
    }

    /// Whether closing the tab should prompt to save (dirty, or a non-empty
    /// scratchpad).
    pub fn is_close_dirty(&self) -> bool {
        self.is_dirty() || (self.scratch && !self.text.is_empty())
    }

    /// Recovery snapshot persisted for scratchpads and dirty buffers.
    pub fn recovery(&self) -> Option<(String, String)> {
        if self.scratch || self.is_dirty() {
            Some((self.text.clone(), self.saved.clone()))
        } else {
            None
        }
    }

    /// Replace the buffer text, clearing redo. Characters typed or deleted
    /// one after another share an undo step per word; any other change is a
    /// step of its own. History is unbounded within the session and holds
    /// only what changed. Returns `false` when `text` is unchanged.
    pub fn apply_edit(&mut self, text: String) -> bool {
        self.edit(text, false)
    }

    /// Like [`Self::apply_edit`], never sharing the step.
    pub fn apply_rewrite(&mut self, text: String) -> bool {
        self.edit(text, true)
    }

    fn edit(&mut self, text: String, alone: bool) -> bool {
        if self.text == text {
            return false;
        }
        let mut step = Step::edit(&self.text, &text);
        if alone {
            step.kind = StepKind::Other;
        }
        let joined = !self.step_closed
            && self
                .undo
                .last_mut()
                .is_some_and(|last| last.join(&step, &self.text, &text));
        if !joined {
            self.undo.push(step);
        }
        self.redo.clear();
        self.set_text(text);
        self.step_closed = false;
        true
    }

    fn set_text(&mut self, text: String) {
        self.text = text;
        self.text_changed();
    }

    fn text_changed(&mut self) {
        self.metrics = crate::tab_footer::TextMetrics::from_text(&self.text);
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Step backward one undo entry, returning the restored text if available.
    pub fn undo(&mut self) -> Option<&str> {
        let step = self.undo.pop()?;
        step.revert(&mut self.text);
        self.redo.push(step);
        self.step_closed = true;
        self.text_changed();
        Some(&self.text)
    }

    /// Step forward one redo entry, returning the restored text if available.
    pub fn redo(&mut self) -> Option<&str> {
        let step = self.redo.pop()?;
        step.apply(&mut self.text);
        self.undo.push(step);
        self.step_closed = true;
        self.text_changed();
        Some(&self.text)
    }

    /// Replace both text and saved baseline with reloaded disk content. With
    /// edits or history at stake the reload is one undo step, so what it
    /// replaced can come back; reloads in a row share that step.
    pub fn apply_reload(&mut self, disk: &str) {
        let dirty = self.is_dirty();
        if self.text != disk && (dirty || self.can_undo()) {
            let mut before = self.text.clone();
            if !dirty && let Some(last) = self.undo.pop_if(|step| step.kind == StepKind::Reload) {
                last.revert(&mut before);
            }
            if before != disk {
                self.undo
                    .push(Step::between(&before, disk, StepKind::Reload));
            }
        }
        self.redo.clear();
        self.step_closed = true;
        self.baseline_revision += 1;
        self.saved = disk.to_owned();
        self.file_missing = false;
        self.set_text(disk.to_owned());
    }

    /// Record the current buffer text as saved on disk.
    pub fn mark_saved(&mut self) {
        self.step_closed = true;
        self.baseline_revision += 1;
        self.saved = self.text.clone();
        self.scratch = false;
        self.file_missing = false;
    }
}

/// Keep how the file is encoded through an edit that turned `old` into
/// `new`: a leading byte order mark stays the first character, and line
/// feeds put into a CRLF document become CRLF. `caret` is the selection in
/// `new`; the result is the text to use instead and the selection in it, or
/// `None` when `new` stands.
pub fn keep_encoding(
    old: &str,
    new: &str,
    caret: std::ops::Range<usize>,
) -> Option<(String, std::ops::Range<usize>)> {
    const BOM: char = '\u{feff}';
    let (at, _, len) = changed_span(old, new);
    let inserted = &new[at..at + len];
    let mut fixed = String::new();
    let mut map = caret.clone();

    let mark = old.starts_with(BOM) && !new.starts_with(BOM);
    if mark {
        fixed.push(BOM);
        map = map.start + BOM.len_utf8()..map.end + BOM.len_utf8();
    }
    let bare = |i: usize| new.as_bytes()[i] == b'\n' && (i == 0 || new.as_bytes()[i - 1] != b'\r');
    let ends_crlf = inserted.contains('\n') && (at..at + len).any(bare) && uses_crlf(old);
    if !mark && !ends_crlf {
        return None;
    }
    fixed.push_str(&new[..at]);
    for (i, c) in inserted.char_indices().map(|(i, c)| (at + i, c)) {
        if c == '\n' && ends_crlf && bare(i) {
            fixed.push('\r');
            map.start += usize::from(i < caret.start);
            map.end += usize::from(i < caret.end);
        }
        fixed.push(c);
    }
    let rest = &new[at + len..];
    match rest.strip_prefix(BOM).filter(|_| mark) {
        // The mark that text was put in front of; it now stands first.
        Some(rest) => {
            fixed.push_str(rest);
            let moved = |mapped: usize, original: usize| {
                if original > at + len {
                    mapped - BOM.len_utf8()
                } else {
                    mapped
                }
            };
            map = moved(map.start, caret.start)..moved(map.end, caret.end);
        }
        None => fixed.push_str(rest),
    }
    Some((fixed, map))
}

/// Whether most line ends in `text` are CRLF.
fn uses_crlf(text: &str) -> bool {
    let all = text.matches('\n').count();
    all > 0 && text.matches("\r\n").count() * 2 > all
}

/// Action the file-watch loop should take after sampling a watched document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadDecision {
    SilentReload,
    Prompt,
    Ignore,
}

/// Snapshot comparing a watched document's live buffer and path against the
/// baseline captured before reading from disk.
#[derive(Clone, Copy, Debug)]
pub struct ReloadContext<'a> {
    pub current_path: Option<&'a Path>,
    pub watched_path: &'a Path,
    pub saved: &'a str,
    pub text: &'a str,
    pub baseline: &'a str,
    pub local: &'a str,
}

impl<'a> ReloadContext<'a> {
    /// True when the document still points to `watched_path` and neither its
    /// saved baseline nor live text moved since sampling began.
    pub fn is_consistent(&self) -> bool {
        self.current_path == Some(self.watched_path)
            && self.saved == self.baseline
            && self.text == self.local
    }

    /// Decide whether to silently reload, prompt the user, or ignore this cycle.
    pub fn decide(&self, disk_differs: bool) -> ReloadDecision {
        if !self.is_consistent() || !disk_differs {
            return ReloadDecision::Ignore;
        }
        if self.local != self.baseline {
            ReloadDecision::Prompt
        } else {
            ReloadDecision::SilentReload
        }
    }

    /// True when an offered reload confirmed by the user still matches both the
    /// current disk content and the document's live state.
    pub fn post_prompt_applies(&self, current_disk: Option<&str>, offered: &str) -> bool {
        current_disk == Some(offered) && self.is_consistent()
    }
}

/// Per-window store of live document buffers keyed by document ID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentBuffers {
    entries: BTreeMap<Id, Buffer>,
}

impl DocumentBuffers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, doc: Id) -> Option<&Buffer> {
        self.entries.get(&doc)
    }

    pub fn contains(&self, doc: Id) -> bool {
        self.entries.contains_key(&doc)
    }

    pub fn insert(&mut self, doc: Id, buffer: Buffer) {
        self.entries.insert(doc, buffer);
    }

    pub fn remove(&mut self, doc: Id) -> Option<Buffer> {
        self.entries.remove(&doc)
    }

    pub fn iter(&self) -> impl Iterator<Item = (Id, &Buffer)> {
        self.entries.iter().map(|(&id, buffer)| (id, buffer))
    }

    pub fn text(&self, doc: Id) -> Option<&str> {
        self.entries.get(&doc).map(Buffer::text)
    }

    pub fn revision(&self, doc: Id) -> Option<u64> {
        self.entries.get(&doc).map(Buffer::revision)
    }

    pub fn is_dirty(&self, doc: Id) -> bool {
        self.entries.get(&doc).is_some_and(Buffer::is_dirty)
    }

    /// Stage a replacement for a document without a live buffer: replaced text
    /// over the disk baseline so it stays dirty until explicitly saved.
    pub fn stage_replacement(&mut self, doc: Id, replaced: String, baseline: String) {
        self.entries
            .insert(doc, Buffer::new(replaced, baseline, false));
    }

    pub fn apply_edit(&mut self, doc: Id, text: String) -> bool {
        self.entries
            .get_mut(&doc)
            .is_some_and(|buffer| buffer.apply_edit(text))
    }

    pub fn apply_rewrite(&mut self, doc: Id, text: String) -> bool {
        self.entries
            .get_mut(&doc)
            .is_some_and(|buffer| buffer.apply_rewrite(text))
    }

    pub fn undo(&mut self, doc: Id) -> Option<&str> {
        self.entries.get_mut(&doc)?.undo()
    }

    pub fn redo(&mut self, doc: Id) -> Option<&str> {
        self.entries.get_mut(&doc)?.redo()
    }

    pub fn apply_reload(&mut self, doc: Id, disk: &str) -> bool {
        let Some(buffer) = self.entries.get_mut(&doc) else {
            return false;
        };
        buffer.apply_reload(disk);
        true
    }

    /// [`Buffer::set_file_missing`]; `false` also without a live buffer.
    pub fn set_file_missing(&mut self, doc: Id, missing: bool) -> bool {
        self.entries
            .get_mut(&doc)
            .is_some_and(|buffer| buffer.set_file_missing(missing))
    }

    pub fn mark_saved(&mut self, doc: Id) -> bool {
        let Some(buffer) = self.entries.get_mut(&doc) else {
            return false;
        };
        buffer.mark_saved();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_caret_lands_at_the_end_of_the_change() {
        // Undoing typed text, then redoing it.
        assert_eq!(caret_after_change("one two", "one"), 3);
        assert_eq!(caret_after_change("one", "one two"), 7);
        // A change in the middle, with repeated characters around it.
        assert_eq!(caret_after_change("a xx b", "a x b"), 3);
        assert_eq!(caret_after_change("a b", "a xy b"), 5);
        assert_eq!(caret_after_change("né!", "nö!"), "nö".len());
        assert_eq!(caret_after_change("same", "same"), 4);
        assert_eq!(caret_after_change("gone", ""), 0);
    }

    #[test]
    fn baseline_revision_only_advances_on_save_and_reload() {
        let mut b = Buffer::new("a".into(), "a".into(), false);
        b.apply_edit("b".into());
        assert_eq!(b.baseline_revision(), 1);
        b.mark_saved();
        b.apply_reload("c");
        assert_eq!(b.baseline_revision(), 3);
    }
    #[test]
    fn preview_revisions_advance_for_edits_undo_redo_and_reload_only() {
        let mut buffer = Buffer::new("a".into(), "a".into(), false);
        assert!(!buffer.apply_edit("a".into()));
        assert_eq!(buffer.revision(), 0);
        buffer.apply_edit("b".into());
        buffer.mark_saved();
        assert_eq!(buffer.revision(), 1);
        buffer.undo();
        assert_eq!(buffer.revision(), 2);
        buffer.redo();
        assert_eq!(buffer.revision(), 3);
        buffer.apply_reload("disk");
        assert_eq!(buffer.revision(), 4);
    }

    #[test]
    fn edit_undo_redo_and_noop_semantics() {
        let mut buffers = DocumentBuffers::new();
        buffers.insert(1, Buffer::new("a".into(), "a".into(), false));
        assert!(!buffers.is_dirty(1));
        assert!(!buffers.apply_edit(1, "a".into()));
        assert!(buffers.undo(1).is_none());

        assert!(buffers.apply_rewrite(1, "ab".into()));
        assert!(buffers.apply_rewrite(1, "abc".into()));
        assert!(buffers.is_dirty(1));
        assert_eq!(buffers.text(1), Some("abc"));

        assert_eq!(buffers.undo(1), Some("ab"));
        assert_eq!(buffers.undo(1), Some("a"));
        assert!(!buffers.is_dirty(1));
        assert!(buffers.undo(1).is_none());

        assert_eq!(buffers.redo(1), Some("ab"));
        // A new edit clears redo.
        assert!(buffers.apply_edit(1, "ax".into()));
        assert!(buffers.redo(1).is_none());
        assert_eq!(buffers.undo(1), Some("ab"));
    }

    #[test]
    fn undo_retains_unbounded_in_session_history_and_redo() {
        let mut buffer = Buffer::new("0".into(), "0".into(), false);
        let total = 150;
        for i in 1..=total {
            assert!(buffer.apply_edit(i.to_string()));
        }
        let mut steps = 0;
        while buffer.undo().is_some() {
            steps += 1;
        }
        assert_eq!(steps, total);
        assert_eq!(buffer.text(), "0");

        let mut redos = 0;
        while buffer.redo().is_some() {
            redos += 1;
        }
        assert_eq!(redos, total);
        assert_eq!(buffer.text(), total.to_string());

        let chunk = "x".repeat(8 * 1024 * 1024 + 10);
        let mut large = Buffer::new(chunk.clone(), chunk.clone(), false);
        assert!(large.apply_edit("after-1".into()));
        assert!(large.apply_edit("after-2".into()));
        assert_eq!(large.undo(), Some("after-1"));
        assert_eq!(large.undo(), Some(chunk.as_str()));
        assert!(large.undo().is_none());
    }

    #[test]
    fn recovery_and_close_dirty_distinguish_scratchpads_and_saved_files() {
        let clean_file = Buffer::new("hi".into(), "hi".into(), false);
        assert_eq!(clean_file.recovery(), None);
        assert!(!clean_file.is_close_dirty());

        let dirty_file = Buffer::new("bye".into(), "hi".into(), false);
        assert_eq!(dirty_file.recovery(), Some(("bye".into(), "hi".into())));
        assert!(dirty_file.is_close_dirty());

        let empty_scratch = Buffer::new(String::new(), String::new(), true);
        assert_eq!(
            empty_scratch.recovery(),
            Some((String::new(), String::new()))
        );
        assert!(!empty_scratch.is_close_dirty());

        let mut typed_scratch = Buffer::new("note".into(), String::new(), true);
        assert!(typed_scratch.is_close_dirty());
        typed_scratch.mark_saved();
        assert!(!typed_scratch.is_scratch());
        assert!(!typed_scratch.is_close_dirty());
        assert_eq!(typed_scratch.recovery(), None);
    }

    #[test]
    fn a_buffer_whose_file_is_gone_is_unsaved_until_the_file_is_back() {
        let mut buffer = Buffer::new("hi".into(), "hi".into(), false);
        assert!(buffer.set_file_missing(true));
        assert!(!buffer.set_file_missing(true), "no change to report");
        assert!(buffer.is_dirty() && buffer.is_close_dirty());
        assert_eq!(buffer.recovery(), Some(("hi".into(), "hi".into())));

        assert!(buffer.set_file_missing(false));
        assert!(!buffer.is_dirty());
        assert_eq!(buffer.recovery(), None);

        buffer.set_file_missing(true);
        buffer.mark_saved();
        assert!(!buffer.is_dirty(), "a save writes the file again");
    }

    #[test]
    fn a_file_that_returns_different_can_be_undone_to_the_kept_text() {
        let mut buffer = Buffer::new("mine".into(), "mine".into(), false);
        buffer.set_file_missing(true);
        buffer.apply_reload("theirs");
        assert!(!buffer.is_dirty());
        assert_eq!(buffer.undo(), Some("mine"));
        assert!(buffer.is_dirty());
    }

    /// The text after each undo, back to the first.
    fn undo_all(buffer: &mut Buffer) -> Vec<String> {
        std::iter::from_fn(|| buffer.undo().map(str::to_owned)).collect()
    }

    /// Type each character of `typed` at `at` and onwards.
    fn type_at(buffer: &mut Buffer, mut at: usize, typed: &str) {
        for c in typed.chars() {
            let mut text = buffer.text().to_owned();
            text.insert(at, c);
            at += c.len_utf8();
            assert!(buffer.apply_edit(text));
        }
    }

    #[test]
    fn typing_undoes_word_by_word() {
        let mut buffer = Buffer::new(String::new(), String::new(), true);
        type_at(&mut buffer, 0, "né two\nx");
        assert_eq!(undo_all(&mut buffer), ["né two\n", "né two", "né ", ""]);
        while buffer.redo().is_some() {}
        assert_eq!(buffer.text(), "né two\nx");
    }

    #[test]
    fn typing_next_to_equal_characters_stays_one_step() {
        let mut buffer = Buffer::new("a lo".into(), "a lo".into(), false);
        type_at(&mut buffer, 2, "lll");
        assert_eq!(undo_all(&mut buffer), ["a lo"]);
    }

    #[test]
    fn typing_elsewhere_or_after_a_save_starts_a_new_step() {
        let mut buffer = Buffer::new("one two".into(), "one two".into(), false);
        type_at(&mut buffer, 3, "x");
        type_at(&mut buffer, 0, "y");
        buffer.mark_saved();
        type_at(&mut buffer, 1, "z");
        assert_eq!(buffer.undo(), Some("yonex two"));
        assert!(!buffer.is_dirty());
        assert_eq!(undo_all(&mut buffer), ["onex two", "one two"]);
    }

    #[test]
    fn deleting_undoes_word_by_word_in_both_directions() {
        let start = "ab cd ef";
        let mut back = Buffer::new(start.into(), start.into(), false);
        for keep in (3..start.len()).rev() {
            assert!(back.apply_edit(start[..keep].into()));
        }
        assert_eq!(undo_all(&mut back), ["ab cd ", start]);

        let mut forward = Buffer::new(start.into(), start.into(), false);
        for gone in 1..=5 {
            assert!(forward.apply_edit(start[gone..].into()));
        }
        assert_eq!(undo_all(&mut forward), ["cd ef", start]);
    }

    #[test]
    fn typing_over_a_selection_and_rewrites_undo_whole() {
        let mut buffer = Buffer::new("old text".into(), "old text".into(), false);
        assert!(buffer.apply_edit("n text".into()));
        type_at(&mut buffer, 1, "ew");
        assert!(buffer.apply_rewrite("new texts".into()));
        type_at(&mut buffer, 9, "!");
        assert_eq!(undo_all(&mut buffer), ["new texts", "new text", "old text"]);
    }

    #[test]
    fn history_holds_what_changed_rather_than_the_document() {
        let start = "line of text\n".repeat(80_000);
        let mut buffer = Buffer::new(start.clone(), start.clone(), false);
        type_at(&mut buffer, 13, &"word ".repeat(10));
        let held: usize = buffer
            .undo
            .iter()
            .map(|step| step.removed.len() + step.inserted.len())
            .sum();
        assert_eq!((buffer.undo.len(), held), (10, 50));
        assert_eq!(undo_all(&mut buffer).last(), Some(&start));
    }

    #[test]
    fn changed_spans_end_on_character_boundaries() {
        // é and è share their first byte, é and ĩ their last.
        assert_eq!(changed_span("aéb", "aèb"), (1, 2, 2));
        assert_eq!(changed_span("aéb", "aĩb"), (1, 2, 2));
        assert_eq!(changed_span("aa", "aaa"), (2, 0, 1));
        assert_eq!(changed_span("same", "same"), (4, 0, 0));
        let (old, mut new) = ("x".repeat(10_000), "x".repeat(10_000));
        new.replace_range(5_000..5_001, "yz");
        assert_eq!(changed_span(&old, &new), (5_000, 1, 2));
    }

    #[test]
    fn a_reload_over_edits_can_be_undone() {
        let mut buffer = Buffer::new("local".into(), "saved".into(), false);
        buffer.apply_reload("disk");
        buffer.apply_reload("disk again");
        assert_eq!(buffer.saved(), "disk again");
        assert!(!buffer.is_dirty());
        assert_eq!(buffer.undo(), Some("local"));
        assert!(buffer.is_dirty());
        assert_eq!(buffer.redo(), Some("disk again"));

        assert!(buffer.apply_edit("disk again, edited".into()));
        buffer.apply_reload("later");
        assert_eq!(
            undo_all(&mut buffer),
            ["disk again, edited", "disk again", "local"]
        );
    }

    #[test]
    fn a_reload_with_nothing_at_stake_leaves_nothing_to_undo() {
        let mut buffer = Buffer::new("same".into(), "same".into(), false);
        buffer.apply_reload("disk");
        assert_eq!(buffer.text(), "disk");
        assert!(!buffer.is_dirty() && !buffer.can_undo() && !buffer.can_redo());
    }

    #[test]
    fn line_feeds_put_into_a_crlf_document_become_crlf() {
        let fix = |old: &str, new: &str, caret: usize| {
            keep_encoding(old, new, caret..caret).map(|(text, caret)| (text, caret.start))
        };
        // Return in the middle of a line, with an indent.
        assert_eq!(
            fix("ab\r\n", "a\n  b\r\n", 4),
            Some(("a\r\n  b\r\n".into(), 5))
        );
        // End leaves the caret between the two halves of a line end.
        assert_eq!(fix("a\r\nb", "a\r\n\nb", 3), Some(("a\r\n\r\nb".into(), 3)));
        // Pasted lines, one already CRLF.
        assert_eq!(
            fix("a\r\n", "a\r\n1\n2\r\n3", 8),
            Some(("a\r\n1\r\n2\r\n3".into(), 9))
        );
        assert_eq!(fix("a\nb", "a\n\nb", 2), None);
        assert_eq!(fix("ab", "a\nb", 2), None);
        assert_eq!(fix("a\r\nb", "a\r\nbc", 5), None);
    }

    #[test]
    fn a_byte_order_mark_stays_first() {
        let fix =
            |new: &str, caret: std::ops::Range<usize>| keep_encoding("\u{feff}ab", new, caret);
        assert_eq!(fix("x\u{feff}ab", 1..1), Some(("\u{feff}xab".into(), 4..4)));
        assert_eq!(fix("x\u{feff}ab", 0..6), Some(("\u{feff}xab".into(), 3..6)));
        // Typing over everything keeps the file's encoding.
        assert_eq!(fix("x", 1..1), Some(("\u{feff}x".into(), 4..4)));
        assert_eq!(fix("\u{feff}xab", 4..4), None);
    }

    #[test]
    fn stage_replacement_marks_document_dirty_over_disk_baseline() {
        let mut buffers = DocumentBuffers::new();
        buffers.stage_replacement(4, "new".into(), "old".into());
        assert!(buffers.contains(4));
        assert!(buffers.is_dirty(4));
        assert_eq!(buffers.text(4), Some("new"));
        assert_eq!(
            buffers.entries.get(&4).and_then(Buffer::recovery),
            Some(("new".into(), "old".into()))
        );
    }

    #[test]
    fn reload_context_decisions_and_post_prompt_checks() {
        let path = PathBuf::from("file.rs");
        let base = ReloadContext {
            current_path: Some(&path),
            watched_path: &path,
            saved: "saved",
            text: "local",
            baseline: "saved",
            local: "local",
        };
        assert!(base.is_consistent());
        assert_eq!(base.decide(false), ReloadDecision::Ignore);
        assert_eq!(base.decide(true), ReloadDecision::Prompt);

        let clean = ReloadContext {
            saved: "same",
            text: "same",
            baseline: "same",
            local: "same",
            ..base
        };
        assert_eq!(clean.decide(true), ReloadDecision::SilentReload);
        assert_eq!(clean.decide(false), ReloadDecision::Ignore);

        for invalid in [
            ReloadContext {
                current_path: None,
                ..base
            },
            ReloadContext {
                saved: "other-saved",
                ..base
            },
            ReloadContext {
                text: "other-local",
                ..base
            },
        ] {
            assert!(!invalid.is_consistent());
            assert_eq!(invalid.decide(true), ReloadDecision::Ignore);
            assert!(!invalid.post_prompt_applies(Some("offered"), "offered"));
        }

        assert!(base.post_prompt_applies(Some("offered"), "offered"));
        assert!(!base.post_prompt_applies(Some("newer"), "offered"));
        assert!(!base.post_prompt_applies(None, "offered"));
    }

    #[test]
    fn transform_cap_json_sniff_and_utf16_offsets() {
        assert!(!exceeds_transform_cap(MAX_EDITABLE_BYTES - 1));
        assert!(exceeds_transform_cap(MAX_EDITABLE_BYTES));
        assert!(exceeds_transform_cap(MAX_EDITABLE_BYTES + 1));

        assert!(json_content_sniffs("{\n  \"a\": 1\n}"));
        assert!(json_content_sniffs("   \t [1, 2]"));
        assert!(!json_content_sniffs("print('hello')"));
        assert!(!json_content_sniffs("   "));

        assert_eq!(utf16_offset_to_byte("abc", 1), 1);
        assert_eq!(utf16_offset_to_byte("𐐷x", 2), 4);
        assert_eq!(utf16_offset_to_byte("𐐷x", 3), 5);
        assert_eq!(utf16_offset_to_byte("é", 1), 2);
        assert_eq!(utf16_offset_to_byte("abc", 99), 3);
    }
}
