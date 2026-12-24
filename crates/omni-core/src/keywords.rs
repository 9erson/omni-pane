//! The Inspector's Keywords list: the saved set, the unsaved draft and the
//! rules a keyword must meet to survive IPTC, XMP and PDF storage.

/// IPTC IIM caps one keyword at 64 bytes.
pub const KEYWORD_MAX_BYTES: usize = 64;
pub const KEYWORD_LIMIT: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeywordDraft {
    saved: Vec<String>,
    draft: Vec<String>,
}

impl KeywordDraft {
    pub fn list(&self) -> &[String] {
        &self.draft
    }

    pub fn is_dirty(&self) -> bool {
        self.saved != self.draft
    }

    /// Adopt what the file holds. An unsaved draft survives a re-read.
    pub fn load(&mut self, saved: Vec<String>) {
        if !self.is_dirty() {
            self.draft = saved.clone();
        }
        self.saved = saved;
    }

    pub fn revert(&mut self) {
        self.draft = self.saved.clone();
    }

    /// `written` reached the file.
    pub fn mark_saved(&mut self, written: &[String]) {
        self.saved = written.to_vec();
    }

    pub fn add(&mut self, keyword: &str) -> Result<(), &'static str> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err("Type a keyword first");
        }
        if keyword.len() > KEYWORD_MAX_BYTES {
            return Err("Keywords are limited to 64 bytes");
        }
        if keyword
            .chars()
            .any(|c| c.is_control() || c == ',' || c == ';')
        {
            return Err("Keywords can't contain commas, semicolons or line breaks");
        }
        if self.draft.iter().any(|k| k == keyword) {
            return Err("That keyword is already listed");
        }
        if self.draft.len() >= KEYWORD_LIMIT {
            return Err("Keyword limit reached");
        }
        self.draft.push(keyword.to_owned());
        Ok(())
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.draft.len() {
            self.draft.remove(index);
        }
    }
}
