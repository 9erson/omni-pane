//! GPUI-free model of the Explorer sidebar's sections (#571).

/// The sidebar's sections, in display order. Every header collapses; which
/// ones are collapsed is session state of one sidebar and never persists.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum SidebarSection {
    Favorites,
    #[default]
    Workspace,
}

impl SidebarSection {
    /// Header label.
    pub fn title(self) -> &'static str {
        match self {
            Self::Favorites => "Favorites",
            Self::Workspace => "Workspace",
        }
    }
}
