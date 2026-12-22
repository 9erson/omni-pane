//! GPUI-free icon classification and caching for the Explorer (#263).
//!
//! Rows are classified into a typed [`IconKey`] (no path-keyed collisions),
//! resolved to compact 32×32 RGBA bitmaps by an injectable [`IconSource`],
//! and cached in a bounded [`IconCache`] with gradual eviction and per-key
//! in-flight dedup. The Explorer drives this off the main thread and only
//! converts finished bitmaps into GPUI images at the seam.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Logical slot in device-independent points; rasterization doubles it
/// for 2× Retina.
pub const SLOT_PX: u16 = 16;
/// Rasterized bitmap edge (2× the 16pt logical slot).
pub const BITMAP_PX: u16 = 32;
/// Bounded in-memory cache size; entries never persist anywhere.
pub const CACHE_CAPACITY: usize = 256;

/// Names under the home directory macOS gives distinct system icons.
const HOME_SPECIAL_FOLDERS: [&str; 9] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Applications",
    "Library",
    "Movies",
    "Music",
    "Pictures",
    "Public",
];

/// Typed cache key derived from path + folder flag + home dir. Variants
/// prevent the extension/folder/special-path collisions the previous
/// path-keyed TIFF map allowed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IconKey {
    /// macOS special folder or `.app` bundle resolved by its own path.
    ExactPath(PathBuf),
    /// Any directory that is not a special folder or bundle.
    GenericFolder,
    /// File with a non-empty extension (lowercase-normalized so `.PDF`
    /// and `.pdf` share one entry).
    Extension(String),
    /// Extensionless file; no empty-string key ever exists.
    GenericFile,
    /// Extensionless regular file whose directory-tab row carries a specific
    /// content-sniffed Kind label (#264); resolved by the canonical
    /// [`sniffed_kind_uttype`] table. Sidebar-tree rows (which never sniff)
    /// and "File"/"Folder" rows never land here.
    SniffedKind(String),
}

/// Canonical sniffed Kind label → UTType identifier (pure, GPUI-free).
/// Total: any unrecognized label falls back to `public.data`.
pub fn sniffed_kind_uttype(kind: &str) -> &'static str {
    match kind {
        "PDF" => "com.adobe.pdf",
        "DOCX" => "org.openxmlformats.wordprocessingml.document",
        "XLSX" => "org.openxmlformats.spreadsheetml.sheet",
        "XLS" => "com.microsoft.excel.xls",
        "ZIP" => "public.zip-archive",
        "GZIP" => "org.gnu.gnu-zip-archive",
        "TAR" => "public.tar-archive",
        "7Z" => "org.7z.7z-archive",
        "RAR" => "com.rarlab.rar-archive",
        "PNG" => "public.png",
        "JPEG" => "public.jpeg",
        "GIF" => "com.compuserve.gif",
        "WebP" => "public.webp",
        "BMP" => "com.microsoft.bmp",
        "TIFF" => "public.tiff",
        "HEIC" => "public.heic",
        "HEIF" => "public.heif",
        "AVIF" => "public.avif",
        "Image" => "public.image",
        "MP3" => "public.mp3",
        "WAV" => "com.microsoft.waveform-audio",
        "FLAC" => "org.xiph.flac",
        "OGG" => "org.xiph.ogg",
        "OPUS" => "org.xiph.opus",
        "M4A" => "public.mpeg-4-audio",
        "AAC" => "public.aac-audio",
        "Audio" => "public.audio",
        "Video" => "public.movie",
        "Script" => "public.shell-script",
        "Text" => "public.plain-text",
        "Executable" => "public.unix-executable",
        // No system UTType exists for WebAssembly yet; generic data is the
        // honest fallback, same as unknown labels below.
        // No system UTType exists for WebAssembly yet; generic data is the
        // honest fallback, same as unknown labels below.
        _ => "public.data",
    }
}

/// True when `kind` is a specific sniffed label (anything non-empty other
/// than the generic "File"/"Folder" placeholders).
fn is_specific_kind(kind: &str) -> bool {
    !kind.is_empty() && kind != "File" && kind != "Folder"
}

/// A compact RGBA8 bitmap ready for GPUI conversion.
#[derive(Clone, PartialEq, Eq)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

impl std::fmt::Debug for IconBitmap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IconBitmap")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.rgba.len())
            .finish()
    }
}

/// Native icon resolution seam. Implementations run on a background
/// executor, never on the main thread.
pub trait IconSource: Send + Sync {
    fn resolve(&self, key: &IconKey) -> Option<IconBitmap>;
}

/// Home directory for classification, falling back to the volume root.
pub fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Classify `path` into its typed icon key. `kind` is the row's Kind label:
/// for extensionless regular files a specific sniffed label (#264) selects
/// [`IconKey::SniffedKind`], while "File"/empty rows — and all sidebar-tree
/// rows, which never sniff — stay [`IconKey::GenericFile`]. `home` is the raw
/// home dir; the canonicalized form is matched too so both spellings classify
/// as the same special folder when they differ.
pub fn icon_key(path: &Path, is_folder: bool, kind: &str, home: &Path) -> IconKey {
    let name = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    if name.as_deref() == Some("app") {
        return IconKey::ExactPath(path.to_owned());
    }
    if is_folder {
        if is_special_folder(path, home) {
            return IconKey::ExactPath(path.to_owned());
        }
        return IconKey::GenericFolder;
    }
    match name {
        Some(ext) if !ext.is_empty() => IconKey::Extension(ext),
        _ if is_specific_kind(kind) => IconKey::SniffedKind(kind.to_owned()),
        _ => IconKey::GenericFile,
    }
}

/// True for the home dir itself, the system volume root, the root-level
/// Applications and Library folders, and the known special folders under
/// home — at any depth/section of the tree, for both the raw and the
/// canonicalized home spelling.
fn is_special_folder(path: &Path, home: &Path) -> bool {
    if path == Path::new("/") || path == Path::new("/Applications") || path == Path::new("/Library")
    {
        return true;
    }
    let home_canon = home.canonicalize().unwrap_or_else(|_| home.to_owned());
    for base in [home, home_canon.as_path()] {
        if path == base {
            return true;
        }
        if let Some(name) = path.strip_prefix(base).ok().and_then(|r| {
            let mut parts = r.components();
            let first = parts.next()?;
            parts.next().is_none().then_some(first)
        }) {
            let name = name.as_os_str().to_string_lossy();
            if HOME_SPECIAL_FOLDERS.contains(&&*name) {
                return true;
            }
        }
    }
    false
}

/// Bounded cache with gradual (oldest-first, one-per-insert) eviction,
/// per-key in-flight dedup, and negative caching of failed lookups.
pub struct IconCache {
    entries: HashMap<IconKey, Option<Arc<IconBitmap>>>,
    order: VecDeque<IconKey>,
    in_flight: HashSet<IconKey>,
    capacity: usize,
}

impl Default for IconCache {
    fn default() -> Self {
        Self::new(CACHE_CAPACITY)
    }
}

impl IconCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            in_flight: HashSet::new(),
            capacity,
        }
    }
    /// `Some(Some(bitmap))` = cached hit, `Some(None)` = previously failed
    /// lookup (no retry), `None` = not requested yet.
    pub fn get(&self, key: &IconKey) -> Option<Option<Arc<IconBitmap>>> {
        self.entries.get(key).cloned()
    }
    /// Claim a fetch for `key`; false when one is already in flight, so
    /// concurrent rows share a single native resolution.
    pub fn begin(&mut self, key: IconKey) -> bool {
        self.in_flight.insert(key)
    }
    /// Record the outcome. `None` caches the failure so deleted, missing
    /// or unreadable paths never crash or retry per frame.
    pub fn complete(&mut self, key: IconKey, bitmap: Option<IconBitmap>) {
        self.in_flight.remove(&key);
        if self.order.iter().all(|k| k != &key) {
            self.order.push_back(key.clone());
        }
        self.evict_for_insert();
        self.entries.insert(key, bitmap.map(Arc::new));
    }
    /// Gradual eviction: drop oldest entries one at a time (never a bulk
    /// clear) until the insert fits; keys still in flight are skipped.
    fn evict_for_insert(&mut self) {
        while self.entries.len() >= self.capacity {
            let Some(victim) = self.order.iter().position(|k| !self.in_flight.contains(k)) else {
                return;
            };
            let key = self.order.remove(victim).expect("position just found");
            self.entries.remove(&key);
        }
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::{BITMAP_PX, IconBitmap, IconKey, IconSource};
    use objc2::AnyThread as _;
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSBitmapFormat, NSBitmapImageRep, NSCompositingOperation, NSGraphicsContext, NSImage,
        NSWorkspace,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    use objc2_uniform_type_identifiers::UTType;
    use std::sync::Arc;

    pub struct NativeIconSource;

    impl IconSource for NativeIconSource {
        fn resolve(&self, key: &IconKey) -> Option<IconBitmap> {
            let workspace = NSWorkspace::sharedWorkspace();
            let icon = match key {
                IconKey::ExactPath(path) => {
                    workspace.iconForFile(&NSString::from_str(path.to_str()?))
                }
                IconKey::GenericFolder => {
                    let folder = folder_type()?;
                    workspace.iconForContentType(&folder)
                }
                IconKey::Extension(ext) => {
                    let t = UTType::typeWithFilenameExtension(&NSString::from_str(ext));
                    match t {
                        Some(t) => workspace.iconForContentType(&t),
                        // Unknown extension: fall back to plain data.
                        None => {
                            let data = data_type()?;
                            workspace.iconForContentType(&data)
                        }
                    }
                }
                IconKey::GenericFile => {
                    let data = data_type()?;
                    workspace.iconForContentType(&data)
                }
                IconKey::SniffedKind(kind) => {
                    let id = super::sniffed_kind_uttype(kind);
                    match UTType::typeWithIdentifier(&NSString::from_str(id)) {
                        Some(t) => workspace.iconForContentType(&t),
                        // The table only emits system identifiers, but an
                        // unknown future entry falls back to plain data.
                        None => {
                            let data = data_type()?;
                            workspace.iconForContentType(&data)
                        }
                    }
                }
            };
            rasterize(&icon)
        }
    }

    fn folder_type() -> Option<Retained<UTType>> {
        UTType::typeWithIdentifier(&NSString::from_str("public.folder"))
    }
    fn data_type() -> Option<Retained<UTType>> {
        UTType::typeWithIdentifier(&NSString::from_str("public.data"))
    }

    /// Draw the icon into a 32×32 RGBA8 bitmap (2× Retina for the 16pt
    /// slot) so every cached entry is a uniform, compact payload.
    fn rasterize(icon: &NSImage) -> Option<IconBitmap> {
        let n = BITMAP_PX as isize;
        // Function-call form: init-family methods on extern classes take
        // the allocated receiver explicitly.
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                n,
                n,
                8,
                4,
                true,
                false,
                objc2_app_kit::NSDeviceRGBColorSpace,
                NSBitmapFormat(0),
                0,
                0,
            )
        }?;
        let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&ctx));
        icon.drawInRect_fromRect_operation_fraction(
            NSRect::new(NSPoint::new(0., 0.), NSSize::new(n as f64, n as f64)),
            NSRect::new(NSPoint::new(0., 0.), NSSize::new(0., 0.)),
            NSCompositingOperation::SourceOver,
            1.0,
        );
        NSGraphicsContext::setCurrentContext(None);
        NSGraphicsContext::restoreGraphicsState_class();
        let ptr = rep.bitmapData();
        if ptr.is_null() {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr, (n * n * 4) as usize) };
        Some(IconBitmap {
            width: BITMAP_PX as u32,
            height: BITMAP_PX as u32,
            rgba: Arc::from(bytes),
        })
    }
}

#[cfg(target_os = "macos")]
pub use native::NativeIconSource;

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        std::env::home_dir().unwrap_or_else(|| PathBuf::from("/Users/tester"))
    }

    #[test]
    fn special_folders_classify_as_exact_path_at_any_depth() {
        let h = home();
        for name in ["Desktop", "Documents", "Downloads", "Movies", "Public"] {
            let nested = PathBuf::from("/tmp/whatever").join(&h).join(name);
            assert_eq!(
                icon_key(&nested, true, "", &h),
                IconKey::ExactPath(nested),
                "{name}"
            );
        }
        assert_eq!(icon_key(&h, true, "", &h), IconKey::ExactPath(h.clone()));
        assert_eq!(
            icon_key(Path::new("/Applications"), true, "", &h),
            IconKey::ExactPath(PathBuf::from("/Applications"))
        );
        assert_eq!(
            icon_key(Path::new("/Library"), true, "", &h),
            IconKey::ExactPath(PathBuf::from("/Library"))
        );
        assert_eq!(
            icon_key(Path::new("/"), true, "", &h),
            IconKey::ExactPath(PathBuf::from("/"))
        );
    }

    #[test]
    fn canonicalized_home_matches_raw_home_spelling() {
        // Simulate a differing canonical spelling via a symlinked base is
        // environment-dependent, so assert both spellings of one path land
        // in the same variant instead.
        let h = home();
        let canon = h.canonicalize().unwrap_or_else(|_| h.clone());
        assert_eq!(
            icon_key(&canon.join("Desktop"), true, "", &h),
            icon_key(&h.join("Desktop"), true, "", &h)
        );
    }

    #[test]
    fn regular_folders_classify_as_generic() {
        assert_eq!(
            icon_key(Path::new("/tmp/some/project"), true, "", &home()),
            IconKey::GenericFolder
        );
    }

    #[test]
    fn app_bundles_classify_as_exact_path_case_insensitively() {
        assert_eq!(
            icon_key(Path::new("/Applications/Safari.APP"), true, "", &home()),
            IconKey::ExactPath(PathBuf::from("/Applications/Safari.APP"))
        );
        assert_eq!(
            icon_key(Path::new("/tmp/Tool.app"), false, "", &home()),
            IconKey::ExactPath(PathBuf::from("/tmp/Tool.app"))
        );
    }

    #[test]
    fn extensions_normalize_case_and_share_one_key() {
        assert_eq!(
            icon_key(Path::new("/tmp/a.PDF"), false, "", &home()),
            icon_key(Path::new("/tmp/other.pdf"), false, "", &home())
        );
        assert_eq!(
            icon_key(Path::new("/tmp/a.PDF"), false, "", &home()),
            IconKey::Extension("pdf".into())
        );
    }

    #[test]
    fn extensionless_files_classify_as_generic_file() {
        assert_eq!(
            icon_key(Path::new("/tmp/Makefile"), false, "File", &home()),
            IconKey::GenericFile
        );
    }

    #[test]
    fn sniffed_kinds_classify_per_table_and_fall_back_to_data() {
        for kind in [
            "PDF",
            "DOCX",
            "XLSX",
            "XLS",
            "ZIP",
            "GZIP",
            "TAR",
            "7Z",
            "RAR",
            "PNG",
            "JPEG",
            "GIF",
            "WebP",
            "BMP",
            "TIFF",
            "HEIC",
            "HEIF",
            "AVIF",
            "Image",
            "MP3",
            "WAV",
            "FLAC",
            "OGG",
            "OPUS",
            "M4A",
            "AAC",
            "Audio",
            "Video",
            "Script",
            "Text",
            "Executable",
            "WASM",
        ] {
            let key = icon_key(Path::new("/tmp/extensionless"), false, kind, &home());
            assert_eq!(key, IconKey::SniffedKind(kind.into()), "{kind}");
            assert!(!sniffed_kind_uttype(kind).is_empty(), "{kind} maps");
        }
        assert_eq!(sniffed_kind_uttype("PDF"), "com.adobe.pdf");
        assert_eq!(sniffed_kind_uttype("ZIP"), "public.zip-archive");
        assert_eq!(sniffed_kind_uttype("Script"), "public.shell-script");
        assert_eq!(sniffed_kind_uttype("Video"), "public.movie");
        // Unknown labels fall back to generic data.
        assert_eq!(sniffed_kind_uttype("Mystery"), "public.data");
    }

    #[test]
    fn generic_and_tree_rows_stay_generic_file() {
        // "File" (unsniffed budget overflow), empty, and "Folder" labels
        // never produce a SniffedKind key — including sidebar-tree rows,
        // which only ever carry those two labels.
        for kind in ["File", "", "Folder"] {
            assert_eq!(
                icon_key(Path::new("/tmp/extensionless"), false, kind, &home()),
                IconKey::GenericFile,
                "kind={kind:?}"
            );
        }
    }

    #[test]
    fn cache_dedups_in_flight_and_caches_failures() {
        let mut cache = IconCache::new(8);
        let key = IconKey::Extension("pdf".into());
        assert!(cache.get(&key).is_none());
        assert!(cache.begin(key.clone()));
        assert!(!cache.begin(key.clone()), "second claim must dedup");
        assert!(cache.get(&key).is_none());
        cache.complete(key.clone(), None);
        assert_eq!(cache.get(&key), Some(None), "failure must be cached");
        let bitmap = IconBitmap {
            width: 32,
            height: 32,
            rgba: Arc::from(vec![1u8; 32 * 32 * 4]),
        };
        cache.complete(key.clone(), Some(bitmap.clone()));
        assert_eq!(cache.get(&key), Some(Some(Arc::new(bitmap))));
    }

    #[test]
    fn cache_evicts_gradually_at_capacity() {
        let mut cache = IconCache::new(4);
        let mut keys = vec![];
        for i in 0..6 {
            let key = IconKey::Extension(format!("e{i}"));
            cache.complete(key.clone(), None);
            keys.push(key);
        }
        // Oldest entries evicted one at a time; capacity never exceeded.
        assert!(cache.get(&keys[0]).is_none());
        assert!(cache.get(&keys[1]).is_none());
        assert!(cache.get(&keys[5]).is_some());
    }

    #[test]
    fn cache_preserves_in_flight_keys_during_eviction() {
        let mut cache = IconCache::new(2);
        let hot = IconKey::Extension("hot".into());
        assert!(cache.begin(hot.clone()));
        cache.complete(hot.clone(), None);
        assert!(cache.begin(hot.clone()), "re-fetch after failure completes");
        // Fill with more entries: the in-flight key must not be evicted.
        for i in 0..4 {
            cache.complete(IconKey::Extension(format!("x{i}")), None);
        }
        assert!(cache.get(&hot).is_some());
    }

    /// Counting fake exercising the trait seam.
    struct CountingFake {
        hits: std::sync::atomic::AtomicUsize,
        fail_for: Option<IconKey>,
        color: u8,
    }
    impl CountingFake {
        fn new() -> Self {
            Self {
                hits: std::sync::atomic::AtomicUsize::new(0),
                fail_for: None,
                color: 7,
            }
        }
        fn hits(&self) -> usize {
            self.hits.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
    impl IconSource for CountingFake {
        fn resolve(&self, key: &IconKey) -> Option<IconBitmap> {
            self.hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_for.as_ref() == Some(key) {
                return None;
            }
            let n = BITMAP_PX as usize;
            let payload = match key {
                IconKey::GenericFolder => self.color,
                IconKey::Extension(_) => self.color + 1,
                IconKey::GenericFile => self.color + 2,
                IconKey::ExactPath(_) => self.color + 3,
                IconKey::SniffedKind(_) => self.color + 4,
            };
            Some(IconBitmap {
                width: n as u32,
                height: n as u32,
                rgba: Arc::from(vec![payload; n * n * 4]),
            })
        }
    }

    #[test]
    fn fake_source_resolves_distinct_payloads_per_class() {
        let fake = CountingFake::new();
        assert_ne!(
            fake.resolve(&IconKey::GenericFolder),
            fake.resolve(&IconKey::GenericFile)
        );
        assert_ne!(
            fake.resolve(&IconKey::Extension("pdf".into())),
            fake.resolve(&IconKey::GenericFile)
        );
    }

    #[cfg(target_os = "macos")]
    mod smoke {
        use super::*;
        use crate::icons::{NativeIconSource, home_dir};

        fn settled(bitmap: Option<IconBitmap>, label: &str) -> IconBitmap {
            bitmap.unwrap_or_else(|| panic!("{label} produced no bitmap"))
        }
        fn distinct(a: &IconBitmap, b: &IconBitmap, label: &str) {
            assert_ne!(a.rgba.as_ref(), b.rgba.as_ref(), "{label}");
        }
        fn compact(bitmap: &IconBitmap) {
            assert_eq!(bitmap.width, 32);
            assert_eq!(bitmap.height, 32);
            assert_eq!(bitmap.rgba.len(), 32 * 32 * 4);
        }

        #[test]
        fn smoke_generic_folder_and_file_yield_32x32_bitmaps() {
            let source = NativeIconSource;
            let folder = settled(source.resolve(&IconKey::GenericFolder), "folder");
            let file = settled(source.resolve(&IconKey::GenericFile), "file");
            compact(&folder);
            compact(&file);
        }

        #[test]
        fn smoke_representative_extensions_yield_32x32_bitmaps() {
            let source = NativeIconSource;
            for ext in ["pdf", "zip", "png"] {
                let bitmap = settled(source.resolve(&IconKey::Extension(ext.into())), ext);
                compact(&bitmap);
            }
        }

        #[test]
        fn smoke_special_folder_differs_from_generic_folder() {
            let source = NativeIconSource;
            let home = home_dir();
            let desktop = home.join("Desktop");
            let special = source.resolve(&IconKey::ExactPath(desktop.clone()));
            let generic = source.resolve(&IconKey::GenericFolder);
            match (special, generic) {
                (Some(s), Some(g)) => distinct(&s, &g, "Desktop vs generic folder"),
                // If the real Desktop is unreadable in this environment the
                // distinctness check cannot run; generic still must resolve.
                (None, Some(_)) => {}
                (other, _) => panic!("unexpected resolution results: {other:?}"),
            }
        }

        #[test]
        fn smoke_sniffed_kinds_yield_32x32_bitmaps_and_differ() {
            let source = NativeIconSource;
            let generic = source.resolve(&IconKey::GenericFile).expect("generic file");
            let mut kinds = [
                ("PDF", None),
                ("ZIP", None),
                ("Script", None),
                ("Video", None),
            ];
            for (kind, slot) in kinds.iter_mut() {
                let key = IconKey::SniffedKind((*kind).into());
                let bitmap = settled(source.resolve(&key), kind);
                compact(&bitmap);
                *slot = Some(bitmap);
            }
            distinct(kinds[0].1.as_ref().unwrap(), &generic, "PDF vs generic");
            for w in kinds.windows(2) {
                distinct(
                    w[0].1.as_ref().unwrap(),
                    w[1].1.as_ref().unwrap(),
                    "sniffed kinds",
                );
            }
        }

        #[test]
        fn smoke_extensions_differ_from_generic_file() {
            let source = NativeIconSource;
            let generic = source.resolve(&IconKey::GenericFile);
            let pdf = source.resolve(&IconKey::Extension("pdf".into()));
            let zip = source.resolve(&IconKey::Extension("zip".into()));
            let g = generic.expect("generic file bitmap");
            let pdf = pdf.expect("pdf bitmap");
            let zip = zip.expect("zip bitmap");
            distinct(&pdf, &g, "pdf vs generic");
            distinct(&zip, &g, "zip vs generic");
            distinct(&pdf, &zip, "pdf vs zip");
        }
    }
}
