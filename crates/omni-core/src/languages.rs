//! The per-language definition table and the language derivation shared by
//! the editor and its tests: adding a language is exactly one
//! [`LANGUAGES`] entry.

/// One language's definition: the highlighter id the editor component
/// understands, the file extensions that map to it (lowercase), and the
/// two behavior flags the editor gates on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Language {
    pub id: &'static str,
    pub extensions: &'static [&'static str],
    /// Local in-buffer completions are enabled.
    pub completions: bool,
    /// Enter is intercepted (auto-indent applies).
    pub enter_intercepted: bool,
}

/// The single per-language registry. JSON is an ordinary entry — the
/// palette gates it separately by active language, with completions off
/// and Enter not intercepted. Python's pure rule engines (the indent
/// heuristic and the completion computation) stay in their own modules;
/// this table is the registry that points at them via its flags.
pub const LANGUAGES: &[Language] = &[
    Language {
        id: "rust",
        extensions: &["rs"],
        completions: false,
        enter_intercepted: false,
    },
    Language {
        id: "python",
        extensions: &["py", "pyi"],
        completions: true,
        enter_intercepted: true,
    },
    Language {
        id: "javascript",
        extensions: &["js"],
        completions: false,
        enter_intercepted: false,
    },
    Language {
        id: "typescript",
        extensions: &["ts"],
        completions: false,
        enter_intercepted: false,
    },
    Language {
        id: "markdown",
        extensions: &["md", "markdown"],
        completions: false,
        enter_intercepted: false,
    },
    Language {
        id: "html",
        extensions: &["html", "htm", "xhtml"],
        completions: false,
        enter_intercepted: false,
    },
    Language {
        id: "bash",
        extensions: &["sh"],
        completions: false,
        enter_intercepted: false,
    },
    Language {
        id: "json",
        extensions: &["json"],
        completions: false,
        enter_intercepted: false,
    },
];

/// The table entry for a file extension, folding case so classification
/// and editor highlighting agree.
fn table_lookup(extension: &str) -> Option<&'static str> {
    let lower = extension.to_lowercase();
    LANGUAGES
        .iter()
        .find(|l| l.extensions.iter().any(|e| *e == lower))
        .map(|l| l.id)
}

/// The table entry whose id matches `id`.
pub fn language_by_id(id: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.id == id)
}

/// Map a file extension to the editor language id. Known extensions map
/// through the table case-insensitively so classification (which folds
/// case) and editor highlighting agree; unknown extensions pass through
/// unchanged so the code editor can still try them as highlighter
/// languages.
pub fn extension_language(extension: &str) -> &str {
    match table_lookup(extension) {
        Some(id) => id,
        None => extension,
    }
}

/// A document's current language, derived from its current path exactly as
/// detection works today: known extensions map through the table
/// (including stub `.pyi` → Python), unknown extensions pass through
/// unchanged, and extension-less paths or path-less scratch documents
/// resolve to plain text.
pub fn current_language(path: Option<&std::path::Path>) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    match path.and_then(|p| p.extension()).and_then(|e| e.to_str()) {
        Some(ext) => match table_lookup(ext) {
            Some(id) => Cow::Borrowed(id),
            None => Cow::Owned(ext.to_string()),
        },
        None => Cow::Borrowed("text"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn known_extensions_map() {
        assert_eq!(extension_language("rs"), "rust");
        assert_eq!(extension_language("py"), "python");
        assert_eq!(extension_language("pyi"), "python");
        assert_eq!(extension_language("js"), "javascript");
        assert_eq!(extension_language("ts"), "typescript");
        assert_eq!(extension_language("md"), "markdown");
        assert_eq!(extension_language("markdown"), "markdown");
        assert_eq!(extension_language("MD"), "markdown");
        assert_eq!(extension_language("Markdown"), "markdown");
        assert_eq!(extension_language("sh"), "bash");
        for ext in ["html", "htm", "xhtml", "HTML", "Htm", "XHtml"] {
            assert_eq!(extension_language(ext), "html", "{ext}");
        }
    }

    #[test]
    fn html_derives_from_the_path_case_insensitively() {
        for path in ["a.html", "a.HTM", "/x/y.XHTML"] {
            assert_eq!(current_language(Some(Path::new(path))), "html", "{path}");
        }
        assert_eq!(current_language(Some(Path::new("a.html.txt"))), "txt");
        let html = language_by_id("html").unwrap();
        assert!(!html.completions && !html.enter_intercepted);
    }

    #[test]
    fn the_table_is_complete_and_json_is_an_ordinary_entry() {
        for language in LANGUAGES {
            assert!(!language.id.is_empty(), "every entry declares an id");
            assert!(
                !language.extensions.is_empty(),
                "every entry declares extensions"
            );
        }
        let python = LANGUAGES.iter().find(|l| l.id == "python").unwrap();
        assert!(python.completions && python.enter_intercepted);
        assert!(
            python.extensions.contains(&"pyi"),
            "stub .pyi maps to Python"
        );
        let json = LANGUAGES.iter().find(|l| l.id == "json").unwrap();
        assert!(!json.completions && !json.enter_intercepted);
    }

    #[test]
    fn current_language_derives_from_the_current_path() {
        // Known mappings, including the stub and markdown pair.
        assert_eq!(current_language(Some(Path::new("a.rs"))), "rust");
        assert_eq!(current_language(Some(Path::new("a.py"))), "python");
        assert_eq!(current_language(Some(Path::new("a.pyi"))), "python");
        assert_eq!(current_language(Some(Path::new("a.markdown"))), "markdown");
        assert_eq!(current_language(Some(Path::new("a.json"))), "json");
        assert_eq!(current_language(Some(Path::new("a.SH"))), "bash");
        // Unknown extensions pass through unchanged, case included.
        assert_eq!(current_language(Some(Path::new("a.mdown"))), "mdown");
        assert_eq!(current_language(Some(Path::new("a.TXT"))), "TXT");
        // Extension-less and path-less documents resolve to plain text.
        assert_eq!(current_language(Some(Path::new("README"))), "text");
        assert_eq!(current_language(None), "text");
    }

    #[test]
    fn unknown_extensions_pass_through() {
        assert_eq!(extension_language("txt"), "txt");
        assert_eq!(extension_language("mdown"), "mdown");
    }

    #[test]
    fn python_paths_resolve_through_the_accessor() {
        assert_eq!(current_language(Some(Path::new("scratch.py"))), "python");
        assert_eq!(current_language(Some(Path::new("types.pyi"))), "python");
        assert_eq!(current_language(Some(Path::new("notes.txt"))), "txt");
        assert_eq!(current_language(Some(Path::new("noext"))), "text");
        assert_eq!(current_language(Some(Path::new("dir.PYI.bak"))), "bak");
    }
}
