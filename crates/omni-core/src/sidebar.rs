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
    Volumes,
}

impl SidebarSection {
    /// Header label.
    pub fn title(self) -> &'static str {
        match self {
            Self::Favorites => "Favorites",
            Self::Workspace => "Workspace",
            Self::Locations => "Locations",
            Self::Volumes => "Mounted Volumes",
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
    let mut all = vec![
        at(home.to_owned(), "Home"),
        at(PathBuf::from("/"), "/"),
        at(home.join("Desktop"), "Desktop"),
        at(home.join("Documents"), "Documents"),
        at(home.join("Downloads"), "Downloads"),
    ];
    // Windows has no single root; its drives are listed as volumes.
    all.retain(|place| !cfg!(windows) || place.label != "/");
    all
}

/// A mounted volume as the system reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub path: PathBuf,
    pub name: String,
    /// Hidden or not browsable: a system volume the sidebar leaves out.
    pub hidden: bool,
}

/// The volumes the sidebar lists: hidden ones dropped, the startup volume
/// (`/`) first, then ordered by name.
pub fn listed_volumes(mut volumes: Vec<Volume>) -> Vec<Volume> {
    volumes.retain(|v| !v.hidden);
    volumes.sort_by_cached_key(|v| {
        (
            v.path != Path::new("/"),
            v.name.to_lowercase(),
            v.name.clone(),
            v.path.clone(),
        )
    });
    volumes
}

/// Mount points listed `before` and gone `after`.
pub fn ejected_volumes(before: &[Volume], after: &[Volume]) -> Vec<PathBuf> {
    before
        .iter()
        .filter(|old| !after.iter().any(|new| new.path == old.path))
        .map(|old| old.path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_list_startup_first_then_by_name_without_hidden_ones() {
        let volume = |path: &str, name: &str, hidden| Volume {
            path: path.into(),
            name: name.into(),
            hidden,
        };
        let listed: Vec<_> = listed_volumes(vec![
            volume("/Volumes/zip", "zip", false),
            volume("/System/Volumes/VM", "VM", true),
            volume("/Volumes/Backup", "Backup", false),
            volume("/", "Macintosh HD", false),
            volume("/Volumes/archive", "archive", false),
        ])
        .into_iter()
        .map(|v| v.name)
        .collect();
        assert_eq!(listed, ["Macintosh HD", "archive", "Backup", "zip"]);
    }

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
