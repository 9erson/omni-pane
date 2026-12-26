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

/// In-memory text and undo/redo history for one open document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Buffer {
    metrics: crate::tab_footer::TextMetrics,
    text: String,
    saved: String,
    baseline_revision: u64,
    scratch: bool,
    revision: u64,
    undo: Vec<String>,
    redo: Vec<String>,
}

impl Buffer {
    pub fn new(text: String, saved: String, scratch: bool) -> Self {
        Self {
            metrics: crate::tab_footer::TextMetrics::from_text(&text),
            text,
            saved,
            baseline_revision: 1,
            scratch,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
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

    /// Whether the buffer differs from its saved baseline.
    pub fn is_dirty(&self) -> bool {
        self.text != self.saved
    }

    /// Whether closing the tab should prompt to save (differs from baseline, or
    /// non-empty scratchpad).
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

    /// Replace the buffer text as one undo entry, clearing redo. In-session
    /// undo history is unbounded; external reloads clear it. Returns `false`
    /// when `text` is unchanged.
    pub fn apply_edit(&mut self, text: String) -> bool {
        if self.text == text {
            return false;
        }
        self.undo.push(std::mem::replace(&mut self.text, text));
        self.metrics = crate::tab_footer::TextMetrics::from_text(&self.text);
        self.revision = self.revision.wrapping_add(1);
        self.redo.clear();
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Step backward one undo entry, returning the restored text if available.
    pub fn undo(&mut self) -> Option<&str> {
        let previous = self.undo.pop()?;
        self.revision = self.revision.wrapping_add(1);
        self.redo.push(std::mem::replace(&mut self.text, previous));
        self.metrics = crate::tab_footer::TextMetrics::from_text(&self.text);
        Some(&self.text)
    }

    /// Step forward one redo entry, returning the restored text if available.
    pub fn redo(&mut self) -> Option<&str> {
        let next = self.redo.pop()?;
        self.revision = self.revision.wrapping_add(1);
        self.undo.push(std::mem::replace(&mut self.text, next));
        self.metrics = crate::tab_footer::TextMetrics::from_text(&self.text);
        Some(&self.text)
    }

    /// Replace both text and saved baseline with reloaded disk content and
    /// clear undo/redo history.
    pub fn apply_reload(&mut self, disk: &str) {
        self.baseline_revision += 1;
        self.saved = disk.to_owned();
        self.revision = self.revision.wrapping_add(1);
        self.text = disk.to_owned();
        self.metrics = crate::tab_footer::TextMetrics::from_text(&self.text);
        self.undo.clear();
        self.redo.clear();
    }

    /// Record the current buffer text as saved on disk.
    pub fn mark_saved(&mut self) {
        self.baseline_revision += 1;
        self.saved = self.text.clone();
        self.scratch = false;
    }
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

    pub fn recovery(&self, doc: Id) -> Option<(String, String)> {
        self.entries.get(&doc).and_then(Buffer::recovery)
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

        assert!(buffers.apply_edit(1, "ab".into()));
        assert!(buffers.apply_edit(1, "abc".into()));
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
    fn reload_clears_history_and_resets_baseline() {
        let mut buffer = Buffer::new("local".into(), "saved".into(), false);
        assert!(buffer.apply_edit("edited".into()));
        buffer.apply_reload("disk content");
        assert_eq!(buffer.text(), "disk content");
        assert_eq!(buffer.saved(), "disk content");
        assert!(!buffer.is_dirty());
        assert!(buffer.undo().is_none());
        assert!(buffer.redo().is_none());
    }

    #[test]
    fn stage_replacement_marks_document_dirty_over_disk_baseline() {
        let mut buffers = DocumentBuffers::new();
        buffers.stage_replacement(4, "new".into(), "old".into());
        assert!(buffers.contains(4));
        assert!(buffers.is_dirty(4));
        assert_eq!(buffers.text(4), Some("new"));
        assert_eq!(buffers.recovery(4), Some(("new".into(), "old".into())));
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
