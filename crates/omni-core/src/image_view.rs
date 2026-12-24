//! GPUI-free decisions behind the image viewer: folder stepping today; view
//! state the shell and the viewer share lands here so it stays testable.

use std::path::{Path, PathBuf};

/// Which neighbor a folder step asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderStep {
    Next,
    Previous,
}

/// The image `step` away from `current` among `entries`, wrapping at both
/// ends. `entries` are the folder's visible files in listing order and must
/// include `current`; `is_image` filters the rest. `None` when the folder
/// holds no other image or `current` is not listed.
pub fn folder_neighbor(
    current: &Path,
    entries: &[PathBuf],
    step: FolderStep,
    is_image: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let at = entries.iter().position(|entry| entry == current)?;
    let len = entries.len();
    (1..len)
        .map(|offset| match step {
            FolderStep::Next => &entries[(at + offset) % len],
            FolderStep::Previous => &entries[(at + len - offset) % len],
        })
        .find(|entry| is_image(entry))
        .cloned()
}

/// Runtime-only transport of an animated image. It is never persisted: a
/// reopened animation plays from the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transport {
    pub playing: bool,
    pub frame: usize,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            playing: true,
            frame: 0,
        }
    }
}

impl Transport {
    /// Pause on the current frame and move `delta` frames, wrapping.
    pub fn step(&mut self, delta: isize, frame_count: usize) {
        self.playing = false;
        if frame_count > 0 {
            self.frame = (self.frame as isize + delta).rem_euclid(frame_count as isize) as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn image(path: &Path) -> bool {
        path.extension().is_some_and(|e| e != "txt")
    }

    fn step(current: &str, names: &[&str], step: FolderStep) -> Option<PathBuf> {
        folder_neighbor(Path::new(current), &entries(names), step, image)
    }

    #[test]
    fn neighbors_follow_listing_order_and_wrap() {
        let all = ["a.png", "b.svg", "c.jpg"];
        assert_eq!(step("a.png", &all, FolderStep::Next), Some("b.svg".into()));
        assert_eq!(
            step("b.svg", &all, FolderStep::Previous),
            Some("a.png".into())
        );
        assert_eq!(step("c.jpg", &all, FolderStep::Next), Some("a.png".into()));
        assert_eq!(
            step("a.png", &all, FolderStep::Previous),
            Some("c.jpg".into())
        );
    }

    #[test]
    fn stepping_pauses_and_wraps() {
        let mut transport = Transport::default();
        assert!(transport.playing);
        transport.step(-1, 3);
        assert_eq!((transport.playing, transport.frame), (false, 2));
        transport.step(1, 3);
        assert_eq!(transport.frame, 0);
        transport.step(1, 0);
        assert_eq!(transport.frame, 0);
    }

    #[test]
    fn non_images_are_skipped() {
        let all = ["a.png", "notes.txt", "c.jpg"];
        assert_eq!(step("a.png", &all, FolderStep::Next), Some("c.jpg".into()));
        assert_eq!(
            step("a.png", &all, FolderStep::Previous),
            Some("c.jpg".into())
        );
    }

    #[test]
    fn a_single_image_folder_has_no_neighbor() {
        let all = ["a.png", "notes.txt"];
        assert_eq!(step("a.png", &all, FolderStep::Next), None);
        assert_eq!(step("a.png", &all, FolderStep::Previous), None);
        assert_eq!(step("gone.png", &all, FolderStep::Next), None);
    }
}
