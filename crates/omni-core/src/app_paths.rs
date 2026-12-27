//! Where the app keeps its own data. One rule for the app, the web view's
//! profile and `omni-convert`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

const FOLDER: &str = "Omni Pane";

/// How a platform decides on the data folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Convention {
    /// `~/Library/Application Support`
    MacOs,
    /// `$XDG_DATA_HOME`, or `~/.local/share`
    Xdg,
    /// `%APPDATA%`, or the same folder below the profile
    Windows,
}

pub const HOST: Convention = if cfg!(target_os = "macos") {
    Convention::MacOs
} else if cfg!(windows) {
    Convention::Windows
} else {
    Convention::Xdg
};

/// The user's home folder, as the platform resolves it.
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }))
}

/// The folder every file of the app's own lives under.
pub fn support_dir() -> PathBuf {
    data_home().join(FOLDER)
}

/// The folder applications keep their data in.
pub fn data_home() -> PathBuf {
    data_home_for(HOST, &home(), |name| std::env::var_os(name))
}

fn data_home_for(
    convention: Convention,
    home: &Path,
    var: impl Fn(&str) -> Option<OsString>,
) -> PathBuf {
    // Both conventions say to ignore a path that is not absolute.
    let set = |name: &str| {
        var(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    match convention {
        Convention::MacOs => home.join("Library/Application Support"),
        Convention::Xdg => set("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")),
        Convention::Windows => set("APPDATA").unwrap_or_else(|| home.join("AppData/Roaming")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Absolute on the host running the test.
    fn absolute(name: &str) -> PathBuf {
        std::path::absolute(std::env::temp_dir().join(name)).unwrap()
    }

    fn folder(convention: Convention, vars: &[(&str, &Path)]) -> PathBuf {
        data_home_for(convention, Path::new("home"), |name| {
            vars.iter()
                .find(|(var, _)| *var == name)
                .map(|(_, value)| value.as_os_str().to_owned())
        })
    }

    #[test]
    fn macos_keeps_its_folder_whatever_the_environment_says() {
        let other = absolute("other");
        assert_eq!(
            folder(
                Convention::MacOs,
                &[("XDG_DATA_HOME", &other), ("APPDATA", &other)]
            ),
            Path::new("home/Library/Application Support")
        );
    }

    #[test]
    fn linux_follows_xdg_and_ignores_a_relative_folder() {
        let data = absolute("data");
        assert_eq!(folder(Convention::Xdg, &[("XDG_DATA_HOME", &data)]), data);
        let fallback = Path::new("home/.local/share");
        assert_eq!(folder(Convention::Xdg, &[]), fallback);
        for ignored in ["", "relative"] {
            let ignored = Path::new(ignored);
            assert_eq!(
                folder(Convention::Xdg, &[("XDG_DATA_HOME", ignored)]),
                fallback
            );
        }
    }

    #[test]
    fn windows_uses_appdata() {
        let roaming = absolute("Roaming");
        assert_eq!(
            folder(Convention::Windows, &[("APPDATA", &roaming)]),
            roaming
        );
        assert_eq!(
            folder(Convention::Windows, &[]),
            Path::new("home/AppData/Roaming")
        );
    }
}
