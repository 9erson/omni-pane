//! Where the bundled score-engraving files live (#666): the Verovio library,
//! its engraving data and the Bravura music font.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngravingAssets {
    /// `libverovio.dylib`.
    pub library: PathBuf,
    /// Verovio's resource folder: its fonts and glyph metadata.
    pub data: PathBuf,
    /// `Bravura.otf`, for music symbols inside SVG text.
    pub bravura: PathBuf,
}

/// The candidate layouts for an executable, best first: the app bundle, then
/// `target/verovio` (from `scripts/fetch-verovio.sh`) above a dev or test
/// binary. The working directory is never searched, so opening a folder
/// cannot make the app load a library from it.
pub fn candidates(exe: &Path) -> Vec<EngravingAssets> {
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    if let Some(contents) = dir.parent() {
        found.push(EngravingAssets {
            library: contents.join("Frameworks/libverovio.dylib"),
            data: contents.join("Resources/verovio"),
            bravura: contents.join("Resources/fonts/Bravura.otf"),
        });
    }
    found.extend(dir.ancestors().map(|root| {
        let cache = root.join("target/verovio");
        EngravingAssets {
            library: cache.join("libverovio.dylib"),
            data: cache.join("data"),
            bravura: cache.join("fonts/Bravura.otf"),
        }
    }));
    found
}

/// The engraving files for this process, or `None` when they are missing.
pub fn installed() -> Option<&'static EngravingAssets> {
    static INSTALLED: LazyLock<Option<EngravingAssets>> = LazyLock::new(|| {
        let exe = std::env::current_exe().ok()?;
        let exe = exe.canonicalize().unwrap_or(exe);
        candidates(&exe)
            .into_iter()
            .find(|a| a.library.is_file() && a.data.is_dir() && a.bravura.is_file())
    });
    INSTALLED.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundle_comes_before_a_development_build() {
        let found = candidates(Path::new(
            "/w/target/Omni Pane.app/Contents/MacOS/omni-pane",
        ));
        let contents = Path::new("/w/target/Omni Pane.app/Contents");
        assert_eq!(
            found[0],
            EngravingAssets {
                library: contents.join("Frameworks/libverovio.dylib"),
                data: contents.join("Resources/verovio"),
                bravura: contents.join("Resources/fonts/Bravura.otf"),
            }
        );
        assert!(
            found[1..]
                .iter()
                .any(|a| a.library == Path::new("/w/target/verovio/libverovio.dylib"))
        );
    }

    #[test]
    fn a_test_binary_finds_the_fetched_build() {
        let found = candidates(Path::new("/w/target/debug/deps/omni_core-1"));
        assert!(
            found
                .iter()
                .any(|a| a.data == Path::new("/w/target/verovio/data"))
        );
    }
}
