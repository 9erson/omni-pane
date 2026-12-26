//! Browser downloads that may replace a file. WebKit only writes to a path
//! that is free, so a replacement is written to a temporary folder beside the
//! old file and renamed over it once complete.

use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Downloads in progress. WebKit's callbacks name only the address, so those
/// of one address settle together, when the last of them ends: which one a
/// callback is about cannot be told, and a partial file must never replace a
/// complete one.
#[derive(Default)]
pub struct Downloads {
    running: HashMap<String, Group>,
}

#[derive(Default)]
struct Group {
    ended: usize,
    failed: bool,
    downloads: Vec<Download>,
}

struct Download {
    destination: PathBuf,
    /// Holds the new file until it replaces the old one; removed on drop.
    staging: Option<TempDir>,
}

/// How a download ended.
#[derive(Debug, PartialEq, Eq)]
pub struct Finished {
    pub destination: PathBuf,
    pub result: Result<(), String>,
}

impl Downloads {
    /// Track a download of `url` to `destination` and return the path to
    /// write it to.
    pub fn start(&mut self, url: &str, destination: &Path) -> Result<PathBuf> {
        let name = destination.file_name().context("no file name")?;
        let parent = destination.parent().context("no folder")?;
        let mut target = destination.to_owned();
        let mut staging = None;
        if let Ok(existing) = std::fs::symlink_metadata(destination) {
            ensure!(!existing.is_dir(), "a folder has that name");
            let folder = tempfile::Builder::new()
                .prefix(".omni-pane-download-")
                .tempdir_in(parent)?;
            target = folder.path().join(name);
            staging = Some(folder);
        }
        let group = self.running.entry(url.to_owned()).or_default();
        group.downloads.push(Download {
            destination: destination.to_owned(),
            staging,
        });
        Ok(target)
    }

    /// A download of `url` ended. Returns every download this settles: none
    /// while another of that address runs, or when none was started, as after
    /// the save panel is cancelled.
    pub fn finish(&mut self, url: &str, success: bool) -> Vec<Finished> {
        let Some(group) = self.running.get_mut(url) else {
            return Vec::new();
        };
        group.ended += 1;
        group.failed |= !success;
        if group.ended < group.downloads.len() {
            return Vec::new();
        }
        let Some(Group {
            failed, downloads, ..
        }) = self.running.remove(url)
        else {
            return Vec::new();
        };
        let reason = if downloads.len() == 1 {
            "the download did not finish"
        } else {
            "one of the downloads from this address did not finish"
        };
        downloads
            .into_iter()
            .map(|download| Finished {
                result: match failed {
                    true => Err(reason.to_owned()),
                    false => download.publish().map_err(|error| error.to_string()),
                },
                destination: download.destination,
            })
            .collect()
    }
}

impl Download {
    fn publish(&self) -> std::io::Result<()> {
        match (&self.staging, self.destination.file_name()) {
            (Some(folder), Some(name)) => {
                std::fs::rename(folder.path().join(name), &self.destination)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.com/report.pdf";

    /// A folder holding `report.pdf`, whose content is "old".
    fn old_file() -> (TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.pdf");
        std::fs::write(&file, "old").unwrap();
        (dir, file)
    }

    fn content(file: &Path) -> String {
        std::fs::read_to_string(file).unwrap()
    }

    fn entries(dir: &TempDir) -> usize {
        std::fs::read_dir(dir.path()).unwrap().count()
    }

    #[test]
    fn a_new_file_is_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new.pdf");
        let mut downloads = Downloads::default();
        assert_eq!(downloads.start(URL, &file).unwrap(), file);
        std::fs::write(&file, "new").unwrap();
        let finished = downloads.finish(URL, true);
        assert_eq!(finished[0].result, Ok(()));
        assert_eq!(content(&file), "new");
    }

    #[test]
    fn a_replacement_lands_only_once_complete() {
        let (dir, file) = old_file();
        let mut downloads = Downloads::default();
        let target = downloads.start(URL, &file).unwrap();
        assert!(!target.exists(), "WebKit refuses an existing path");
        std::fs::write(&target, "new").unwrap();
        assert_eq!(content(&file), "old");
        let finished = downloads.finish(URL, true);
        assert_eq!(finished[0].destination, file);
        assert_eq!(finished[0].result, Ok(()));
        assert_eq!(content(&file), "new");
        assert_eq!(entries(&dir), 1);
    }

    #[test]
    fn a_failed_replacement_keeps_the_old_file() {
        let (dir, file) = old_file();
        let mut downloads = Downloads::default();
        // Failed part way, then reported complete without a file.
        for success in [false, true] {
            let target = downloads.start(URL, &file).unwrap();
            if !success {
                std::fs::write(&target, "ne").unwrap();
            }
            assert!(downloads.finish(URL, success)[0].result.is_err());
            assert_eq!(content(&file), "old");
            assert_eq!(entries(&dir), 1);
        }
    }

    #[test]
    fn downloads_of_one_address_settle_together() {
        let (dir, file) = old_file();
        let mut downloads = Downloads::default();
        for last_succeeds in [false, true] {
            let first = downloads.start(URL, &file).unwrap();
            let second = downloads.start(URL, &file).unwrap();
            std::fs::write(&first, "new").unwrap();
            std::fs::write(&second, "new").unwrap();
            assert_eq!(downloads.finish(URL, true), []);
            assert_eq!(content(&file), "old", "either may still be partial");
            let finished = downloads.finish(URL, last_succeeds);
            assert_eq!(finished.len(), 2);
            assert!(finished.iter().all(|f| f.result.is_ok() == last_succeeds));
        }
        assert_eq!(content(&file), "new");
        assert_eq!(entries(&dir), 1);
    }

    #[test]
    fn an_end_without_a_start_settles_nothing() {
        assert_eq!(Downloads::default().finish(URL, false), []);
    }

    #[test]
    fn a_folder_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let mut downloads = Downloads::default();
        assert!(downloads.start(URL, dir.path()).is_err());
        assert_eq!(downloads.finish(URL, false), []);
    }
}
