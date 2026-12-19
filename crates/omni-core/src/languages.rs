//! Extension-to-language mapping shared by the editor and its tests.

/// Map a file extension to the editor language id. Unknown extensions pass
/// through unchanged so the code editor can still try them as highlighter
/// languages. Python stub files are Python.
pub fn extension_language(extension: &str) -> &str {
    // Known extensions map case-insensitively so classification (which
    // folds case) and editor highlighting agree; unknown extensions pass
    // through unchanged.
    match extension.to_lowercase().as_str() {
        "rs" => "rust",
        "py" | "pyi" => "python",
        "js" => "javascript",
        "ts" => "typescript",
        "md" | "markdown" => "markdown",
        "sh" => "bash",
        _ => extension,
    }
}

/// The editor language id for a path: its extension mapped, or `"text"` when
/// the path has no usable extension.
pub fn path_language(path: &std::path::Path) -> &str {
    path.extension()
        .and_then(|s| s.to_str())
        .map(extension_language)
        .unwrap_or("text")
}

/// Whether a file path should edit as Python.
pub fn path_is_python(path: &std::path::Path) -> bool {
    path_language(path) == "python"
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
    }

    #[test]
    fn unknown_extensions_pass_through() {
        assert_eq!(extension_language("json"), "json");
        assert_eq!(extension_language("txt"), "txt");
    }

    #[test]
    fn python_paths() {
        assert!(path_is_python(Path::new("scratch.py")));
        assert!(path_is_python(Path::new("types.pyi")));
        assert!(!path_is_python(Path::new("notes.txt")));
        assert!(!path_is_python(Path::new("noext")));
        assert!(!path_is_python(Path::new("dir.PYI.bak")));
    }
}
