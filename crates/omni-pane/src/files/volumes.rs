//! The mounted-volume seam behind the sidebar's Mounted Volumes section
//! (#571), mirroring the directory source seam.

use omni_core::sidebar::Volume;

/// Injectable source of the mounted volumes, unfiltered and unordered.
pub(crate) trait VolumeSource: Send + Sync {
    fn volumes(&self) -> Vec<Volume>;
}

/// The file manager's mounted-volume list; empty on Linux.
pub(crate) struct SystemVolumes;

#[cfg(target_os = "macos")]
impl VolumeSource for SystemVolumes {
    fn volumes(&self) -> Vec<Volume> {
        use objc2_foundation::{
            NSArray, NSFileManager, NSNumber, NSString, NSURLVolumeIsBrowsableKey,
            NSURLVolumeLocalizedNameKey, NSVolumeEnumerationOptions,
        };
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: immutable Foundation string constants.
            let (name_key, browsable_key) =
                unsafe { (NSURLVolumeLocalizedNameKey, NSURLVolumeIsBrowsableKey) };
            let keys = NSArray::from_slice(&[name_key, browsable_key]);
            let Some(urls) = NSFileManager::defaultManager()
                .mountedVolumeURLsIncludingResourceValuesForKeys_options(
                    Some(&keys),
                    NSVolumeEnumerationOptions::SkipHiddenVolumes,
                )
            else {
                return Vec::new();
            };
            urls.iter()
                .filter_map(|url| {
                    let path = url.to_file_path()?;
                    let value = |key| {
                        let mut value = None;
                        // SAFETY: both keys yield the object types read below.
                        unsafe { url.getResourceValue_forKey_error(&mut value, key) }.ok()?;
                        value
                    };
                    let name = value(name_key)
                        .and_then(|v| v.downcast::<NSString>().ok())
                        .map(|name| name.to_string())
                        .unwrap_or_else(|| crate::name(&path));
                    let hidden = value(browsable_key)
                        .and_then(|v| v.downcast::<NSNumber>().ok())
                        .is_some_and(|browsable| !browsable.boolValue());
                    Some(Volume { path, name, hidden })
                })
                .collect()
        })
    }
}

/// The drives, by letter.
#[cfg(windows)]
impl VolumeSource for SystemVolumes {
    fn volumes(&self) -> Vec<Volume> {
        // SAFETY: takes nothing and returns one bit per letter.
        let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        (b'A'..=b'Z')
            .filter(|letter| drives & (1 << (letter - b'A')) != 0)
            .map(|letter| {
                let name = format!("{}:", char::from(letter));
                Volume {
                    path: format!("{name}\\").into(),
                    name,
                    hidden: false,
                }
            })
            .collect()
    }
}

#[cfg(target_os = "linux")]
impl VolumeSource for SystemVolumes {
    fn volumes(&self) -> Vec<Volume> {
        Vec::new()
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn the_system_lists_the_startup_volume_by_name() {
        let volumes = omni_core::sidebar::listed_volumes(SystemVolumes.volumes());
        let startup = &volumes[0];
        assert_eq!(startup.path, std::path::Path::new("/"));
        assert!(!startup.name.is_empty() && startup.name != "/");
    }

    /// Mount a scratch volume and set `OMNI_TEST_VOLUME` to its mount point.
    #[test]
    #[ignore = "needs a mounted scratch volume"]
    fn a_mounted_volume_is_listed() {
        let mounted = std::path::PathBuf::from(std::env::var("OMNI_TEST_VOLUME").unwrap());
        let volumes = omni_core::sidebar::listed_volumes(SystemVolumes.volumes());
        println!("{volumes:#?}");
        assert!(volumes.iter().any(|v| v.path == mounted));
    }
}
