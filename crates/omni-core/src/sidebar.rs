//! GPUI-free model of the Explorer sidebar's sections (#571).

use std::path::{Path, PathBuf};

/// The sidebar's sections, in display order. Every header collapses; which
/// ones are collapsed is session state of one sidebar and never persists.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum SidebarSection {
    Favorites,
    #[default]
    Workspace,
    Locations,
}

impl SidebarSection {
    /// Header label.
    pub fn title(self) -> &'static str {
        match self {
            Self::Favorites => "Favorites",
            Self::Workspace => "Workspace",
            Self::Locations => "Locations",
        }
    }
}

/// A fixed, top-level place the sidebar always offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub path: PathBuf,
    pub label: &'static str,
}

/// Home, `/`, Desktop, Documents and Downloads, in that order. Pure: whether
/// a folder exists is judged by the listing.
pub fn locations(home: &Path) -> Vec<Location> {
    let at = |path: PathBuf, label| Location { path, label };
    vec![
        at(home.to_owned(), "Home"),
        at(PathBuf::from("/"), "/"),
        at(home.join("Desktop"), "Desktop"),
        at(home.join("Documents"), "Documents"),
        at(home.join("Downloads"), "Downloads"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_are_the_five_fixed_places_in_order() {
        let rows: Vec<_> = locations(Path::new("/Users/me"))
            .into_iter()
            .map(|l| (l.label, l.path))
            .collect();
        let expected = [
            ("Home", "/Users/me"),
            ("/", "/"),
            ("Desktop", "/Users/me/Desktop"),
            ("Documents", "/Users/me/Documents"),
            ("Downloads", "/Users/me/Downloads"),
        ]
        .map(|(label, path)| (label, PathBuf::from(path)));
        assert_eq!(rows, expected);
    }
}
