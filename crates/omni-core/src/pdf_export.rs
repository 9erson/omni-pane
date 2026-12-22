//! Ordered PDF page selections and no-clobber publication of finished copies.
use crate::media_transforms::PDF_EXPORT_PAGE_CAP;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// One-based UI ranges, zero-based output. Never silently clamp a typo or
/// reorder the user's selection. Bound expansion before allocating the range.
pub fn page_indices(input: &str, total: usize) -> Result<Vec<u32>, String> {
    if input.len() > 2048 {
        return Err("Page list is too long".into());
    }
    let number = |s: &str| {
        let s = s.trim();
        s.parse::<u32>()
            .ok()
            .filter(|&n| !s.starts_with('+') && n > 0 && n as usize <= total)
            .ok_or_else(|| format!("Use page numbers from 1 to {total}, e.g. 3, 1-2"))
    };
    let mut pages = Vec::new();
    for part in input.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (number(first)?, number(last)?);
        if first > last {
            return Err(
                "Use ascending ranges or list individual pages in the desired order".into(),
            );
        }
        if (last - first) as usize >= PDF_EXPORT_PAGE_CAP - pages.len() {
            return Err(format!(
                "Select up to {PDF_EXPORT_PAGE_CAP} pages per batch"
            ));
        }
        for page in first..=last {
            if pages.contains(&(page - 1)) {
                return Err(format!("Page {page} is listed more than once"));
            }
            pages.push(page - 1);
        }
    }
    Ok(pages)
}

pub fn batch_range(first: usize, total: usize) -> String {
    let end = total.min(first.saturating_add(PDF_EXPORT_PAGE_CAP - 1));
    if first == end {
        first.to_string()
    } else {
        format!("{first}-{end}")
    }
}

/// Write once, then atomically link into the first free sibling name. Even a
/// dangling symlink or a concurrent exporter can never be overwritten.
pub fn publish_copy(
    requested: &Path,
    write: impl FnOnce(&mut fs::File) -> Result<(), String>,
) -> Result<PathBuf, String> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let stem = requested.file_stem().ok_or("Missing file name")?;
    let ext = requested
        .extension()
        .and_then(|s| s.to_str())
        .ok_or("Missing extension")?;
    let temp = requested.with_file_name(format!(
        ".omni-pdf-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).map_err(|e| e.to_string())?;
    let result = (|| {
        write(&mut file)?;
        file.sync_all().map_err(|e| e.to_string())?;
        for n in 0..10_000 {
            let mut dest = requested.to_path_buf();
            if n > 0 {
                let mut name = stem.to_os_string();
                name.push(format!("-{n}.{ext}"));
                dest.set_file_name(name);
            }
            match fs::hard_link(&temp, &dest) {
                Ok(()) => return Ok(dest),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("No free export file name".into())
    })();
    let _ = fs::remove_file(temp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn ranges_preserve_order_and_reject_ambiguous_or_excessive_selections() {
        assert_eq!(page_indices("4, 1 - 2, 5", 5).unwrap(), [3, 0, 1, 4]);
        for invalid in ["", "0", "1,", "-1", "+1", "7", "3-2", "1-2-3", "1,1-3"] {
            assert!(page_indices(invalid, 6).is_err(), "{invalid}");
        }
        assert!(page_indices("1-4294967295", u32::MAX as usize).is_err());
        assert_eq!(page_indices(&batch_range(1, 150), 150).unwrap().len(), 100);
        assert_eq!(batch_range(101, 150), "101-150");
        assert_eq!(batch_range(101, 101), "101");
    }

    #[test]
    fn publishes_only_finished_copies_without_clobbering() {
        let root = std::env::temp_dir().join(format!("omni-pdf-publish-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("report.pdf");
        fs::write(&path, b"original").unwrap();
        assert!(
            publish_copy(&path, |f| {
                f.write_all(b"partial").unwrap();
                Err("cancel".into())
            })
            .is_err()
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let copy =
            publish_copy(&path, |f| f.write_all(b"copy").map_err(|e| e.to_string())).unwrap();
        assert_eq!(copy, root.join("report-1.pdf"));
        assert_eq!(fs::read(&copy).unwrap(), b"copy");
        assert_eq!(fs::read(&path).unwrap(), b"original");
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            assert_eq!(fs::metadata(&copy).unwrap().permissions().mode() & 0o077, 0);
            let dangling = root.join("gone");
            symlink(&dangling, root.join("report-2.pdf")).unwrap();
            let next = publish_copy(&path, |file| {
                file.write_all(b"second").map_err(|e| e.to_string())
            })
            .unwrap();
            assert_eq!(next, root.join("report-3.pdf"));
            assert!(!dangling.exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
