//! GPUI-free Copy Name formatting helpers for the Explorer context menu
//! (#307). The final component of each selected path — extension and
//! leading dots preserved — newline-joined for a multi-selection.

use std::path::Path;

/// The display name for one path: its final component with the extension
/// and any leading dots intact. The filesystem root (`/`) has no final
/// component, so the whole path string is used instead.
pub fn file_name_for(path: &Path) -> String {
    match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => name.to_string(),
        None => path.to_string_lossy().into_owned(),
    }
}

/// Format the selected paths' names for the clipboard: one name per line.
/// Empty input is a quiet no-op.
pub fn format_names<P: AsRef<Path>>(paths: &[P]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let names: Vec<String> = paths.iter().map(|p| file_name_for(p.as_ref())).collect();
    Some(names.join("\n"))
}

/// Toast message: `Name copied` for a single item, `N names copied` for a
/// multi-selection (#335).
pub fn name_toast_message(count: usize) -> String {
    match count {
        1 => "Name copied".to_string(),
        n => format!("{n} names copied"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn keeps_the_extension_of_a_standard_file() {
        assert_eq!(file_name_for(Path::new("/tmp/report.pdf")), "report.pdf");
    }

    #[test]
    fn preserves_leading_dots_on_dotfiles() {
        assert_eq!(file_name_for(Path::new("/home/u/.zshrc")), ".zshrc");
        assert_eq!(
            file_name_for(Path::new("/home/u/.config.toml")),
            ".config.toml"
        );
    }

    #[test]
    fn names_a_folder_by_its_final_component() {
        assert_eq!(
            file_name_for(Path::new("/Users/gerson/Projects")),
            "Projects"
        );
    }

    #[test]
    fn filesystem_root_falls_back_to_its_path() {
        assert_eq!(file_name_for(Path::new("/")), "/");
    }

    #[test]
    fn relative_paths_use_their_last_component() {
        assert_eq!(file_name_for(Path::new("notes.md")), "notes.md");
    }

    #[test]
    fn format_names_returns_none_for_empty_selection() {
        let empty: Vec<PathBuf> = Vec::new();
        assert_eq!(format_names(&empty), None);
    }

    #[test]
    fn format_names_returns_a_single_name_without_newline() {
        let paths = [PathBuf::from("/tmp/only.txt")];
        assert_eq!(format_names(&paths), Some("only.txt".to_string()));
    }

    #[test]
    fn format_names_newline_joins_a_multi_selection() {
        let paths = [
            PathBuf::from("/a/one.rs"),
            PathBuf::from("/b/two .md"),
            PathBuf::from("/c/.hidden"),
        ];
        assert_eq!(
            format_names(&paths),
            Some("one.rs\ntwo .md\n.hidden".to_string())
        );
    }

    #[test]
    fn format_names_handles_a_root_among_regular_files() {
        let paths = [PathBuf::from("/"), PathBuf::from("/tmp/x.txt")];
        assert_eq!(format_names(&paths), Some("/\nx.txt".to_string()));
    }

    #[test]
    fn toast_says_name_copied_for_a_single_item() {
        assert_eq!(name_toast_message(1), "Name copied");
    }

    #[test]
    fn toast_counts_a_multi_selection() {
        assert_eq!(name_toast_message(3), "3 names copied");
    }
}
