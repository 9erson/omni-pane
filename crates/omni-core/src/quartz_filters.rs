//! macOS Quartz filters for PDF export (#441): a local registry of `.qfilter`
//! files (system and per-user domains) and a GPUI-free applier that renders a
//! source PDF into a copy through `QuartzFilterApplyToContext`. Selection
//! logic stays pure; the applier runs on whatever thread calls it (the PDF
//! worker) and never modifies the source document. On non-macOS the registry
//! is empty and applying is rejected, so callers hide the selector gracefully.
use std::{
    fs,
    path::{Path, PathBuf},
};

/// One locally installed Quartz filter: its display name and `.qfilter` path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuartzFilter {
    pub name: String,
    pub path: PathBuf,
}

/// File-name slug for the exported sibling: "Gray Tone" -> "gray-tone".
pub fn export_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in name.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 40 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "filtered".into()
    } else {
        slug
    }
}

/// Suffix appended to the source file stem: "Gray Tone" -> "-gray-tone.pdf".
pub fn export_suffix(name: &str) -> String {
    format!("-{}.pdf", export_slug(name))
}

/// Filters visible to Quartz on this machine, sorted by display name and
/// deduplicated by path. Scans the system and per-user `.qfilter` domains;
/// empty when none exist or when not on macOS.
pub fn available_filters() -> Vec<QuartzFilter> {
    platform_filters()
}

#[cfg(target_os = "macos")]
fn platform_filters() -> Vec<QuartzFilter> {
    imp::scan_registry()
}

#[cfg(not(target_os = "macos"))]
fn platform_filters() -> Vec<QuartzFilter> {
    Vec::new()
}

/// Render `pages` of `source` (zero-based indexes) through the Quartz filter
/// at `filter_path` into `out`. Pages keep the caller's order; drawing honors
/// `cancelled` between pages so a cancelled export stops without publishing.
/// Never modifies the source.
pub fn apply_filter_to_file(
    filter_path: &Path,
    source: &Path,
    out: &mut fs::File,
    pages: &[u32],
    cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    platform_apply(filter_path, source, out, pages, cancelled)
}

#[cfg(target_os = "macos")]
fn platform_apply(
    filter_path: &Path,
    source: &Path,
    out: &mut fs::File,
    pages: &[u32],
    cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    imp::apply(filter_path, source, out, pages, cancelled)
}

#[cfg(not(target_os = "macos"))]
fn platform_apply(
    _filter_path: &Path,
    _source: &Path,
    _out: &mut fs::File,
    _pages: &[u32],
    _cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    Err("Quartz filters are only available on macOS".into())
}

#[cfg(target_os = "macos")]
mod imp {
    use super::QuartzFilter;
    use objc2_core_foundation::{CFData, CFDictionary, CFString, CFURL};
    use objc2_core_graphics::{
        CGContext, CGDataConsumer, CGDataConsumerCallbacks, CGPDFBox, CGPDFContextBeginPage,
        CGPDFContextClose, CGPDFContextCreate, CGPDFContextEndPage, CGPDFDocument, CGPDFPage,
        kCGPDFContextMediaBox,
    };
    use std::{fs, io::Write as _, path::Path, path::PathBuf, ptr};

    // QuartzFilters.framework exposes these C entry points (see the SDK
    // QuartzFilters.tbd); the framework binary itself lives in the dyld
    // shared cache on current macOS. Link the umbrella Quartz framework —
    // sub-framework tbds are not on the linker's default search path.
    #[link(name = "Quartz", kind = "framework")]
    unsafe extern "C" {
        fn QuartzFilterCreateWithURL(url: &CFURL) -> *mut std::ffi::c_void;
        fn QuartzFilterGetName(filter: *mut std::ffi::c_void) -> *const CFString;
        fn QuartzFilterApplyToContext(filter: *mut std::ffi::c_void, context: &CGContext) -> bool;
        fn QuartzFilterRelease(filter: *mut std::ffi::c_void);
    }

    /// Domains Quartz filters may live in, in Quartz's own order.
    pub(super) fn filter_domains() -> Vec<PathBuf> {
        let mut domains = vec![PathBuf::from("/System/Library/Filters")];
        if let Some(home) = std::env::var_os("HOME") {
            domains.push(PathBuf::from(home).join("Library/Filters"));
        }
        domains
    }

    pub(super) fn scan_registry() -> Vec<QuartzFilter> {
        let mut filters = Vec::new();
        for domain in filter_domains() {
            let Ok(entries) = fs::read_dir(&domain) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let is_qfilter = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("qfilter"));
                if !is_qfilter || !path.is_file() {
                    continue;
                }
                let stem = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
                    .to_owned();
                if stem.is_empty() {
                    continue;
                }
                let name = display_name(&path).filter(|name| !name.trim().is_empty());
                filters.push(QuartzFilter {
                    name: name.unwrap_or_else(|| stem.clone()),
                    path,
                });
            }
        }
        filters.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
        filters.dedup_by(|a, b| a.path == b.path);
        filters
    }

    /// Quartz's display name for a `.qfilter`; `None` when the filter cannot
    /// be instantiated, so callers fall back to the file name.
    fn display_name(path: &Path) -> Option<String> {
        let url = CFURL::from_file_path(path)?;
        // SAFETY: plain C entry points; the filter reference is released here
        // and `GetName` hands back a borrowed CF string copied before release.
        unsafe {
            let filter = QuartzFilterCreateWithURL(&url);
            if filter.is_null() {
                return None;
            }
            let name_ref = QuartzFilterGetName(filter);
            let name = (!name_ref.is_null())
                .then(|| (*name_ref).to_string())
                .filter(|name| !name.trim().is_empty());
            QuartzFilterRelease(filter);
            name
        }
    }

    /// `&mut File` handed to CoreGraphics as an opaque consumer context.
    struct FileSink<'a> {
        file: &'a mut fs::File,
        failed: bool,
    }

    /// # Safety
    ///
    /// `info` must point at a live `FileSink` for the consumer's whole life.
    unsafe extern "C-unwind" fn put_bytes(
        info: *mut std::ffi::c_void,
        bytes: ptr::NonNull<std::ffi::c_void>,
        count: usize,
    ) -> usize {
        // SAFETY: the sink outlives the CGPDFContext it feeds (dropped last).
        let sink = unsafe { &mut *info.cast::<FileSink<'_>>() };
        let bytes = unsafe { std::slice::from_raw_parts(bytes.cast::<u8>().as_ptr(), count) };
        match sink.file.write_all(bytes) {
            Ok(()) => count,
            Err(_) => {
                sink.failed = true;
                0
            }
        }
    }

    unsafe extern "C-unwind" fn release_sink(_info: *mut std::ffi::c_void) {}

    pub(super) fn apply(
        filter_path: &Path,
        source: &Path,
        out: &mut fs::File,
        pages: &[u32],
        cancelled: impl Fn() -> bool,
    ) -> Result<(), String> {
        if pages.is_empty() {
            return Err("Select pages to export".into());
        }
        let filter_url = CFURL::from_file_path(filter_path).ok_or("Missing Quartz filter")?;
        let source_url = CFURL::from_file_path(source).ok_or("Missing PDF")?;
        let doc = CGPDFDocument::with_url(Some(&source_url)).ok_or("Cannot read PDF")?;
        if !CGPDFDocument::is_unlocked(Some(&doc)) {
            return Err("Protected PDF is view only".into());
        }
        // SAFETY: C entry point; the reference is released on every exit path.
        let filter = unsafe { QuartzFilterCreateWithURL(&filter_url) };
        if filter.is_null() {
            return Err("Cannot load Quartz filter".into());
        }
        let result = render(&doc, filter, out, pages, cancelled);
        // SAFETY: balances the create above; nothing uses `filter` after.
        unsafe { QuartzFilterRelease(filter) };
        result
    }

    fn render(
        doc: &CGPDFDocument,
        filter: *mut std::ffi::c_void,
        out: &mut fs::File,
        pages: &[u32],
        cancelled: impl Fn() -> bool,
    ) -> Result<(), String> {
        let total = CGPDFDocument::number_of_pages(Some(doc));
        let mut sink = FileSink {
            file: out,
            failed: false,
        };
        let callbacks = CGDataConsumerCallbacks {
            putBytes: Some(put_bytes),
            releaseConsumer: Some(release_sink),
        };
        // SAFETY: `sink` outlives the context and consumer created here; the
        // callbacks only touch the sink until the drops below.
        let consumer = unsafe {
            CGDataConsumer::new(ptr::addr_of_mut!(sink).cast(), ptr::addr_of!(callbacks))
        }
        .ok_or("Cannot open PDF writer")?;
        // A null media box lets every page declare its own box in `pageInfo`.
        // SAFETY: pure C entry point over the consumer built above.
        let context = unsafe { CGPDFContextCreate(Some(&consumer), ptr::null(), None) }
            .ok_or("Cannot create PDF context")?;
        if !unsafe { QuartzFilterApplyToContext(filter, &context) } {
            return Err("Cannot apply Quartz filter to this PDF".into());
        }
        for &page in pages {
            if cancelled() {
                return Err("Export cancelled".into());
            }
            let number = page as usize + 1;
            if number > total {
                return Err(format!("Page {number} is missing from the PDF"));
            }
            let page = CGPDFDocument::page(Some(doc), number)
                .ok_or(format!("Page {number} is missing from the PDF"))?;
            let box_rect = CGPDFPage::box_rect(Some(&page), CGPDFBox::MediaBox);
            if box_rect.size.width <= 0. || box_rect.size.height <= 0. {
                return Err(format!("Page {number} has no usable media box"));
            }
            let box_bytes = box_rect_cf_bytes(&box_rect);
            // SAFETY: CFDataCreate copies the box bytes into the store.
            let box_data =
                unsafe { CFData::new(None, box_bytes.as_ptr(), box_bytes.len() as isize) }
                    .ok_or("Cannot describe page box")?;
            // SAFETY: extern static from CoreGraphics, constant data.
            let media_box_key: &CFString = unsafe { kCGPDFContextMediaBox };
            let page_info =
                CFDictionary::<CFString, CFData>::from_slices(&[media_box_key], &[&box_data]);
            // SAFETY: pages are drawn on the context created above.
            unsafe { CGPDFContextBeginPage(Some(&context), Some(page_info.as_opaque())) };
            CGContext::draw_pdf_page(Some(&context), Some(&page));
            CGPDFContextEndPage(Some(&context));
        }
        CGPDFContextClose(Some(&context));
        drop(context);
        drop(consumer);
        if sink.failed {
            Err("Cannot write filtered PDF copy".into())
        } else {
            Ok(())
        }
    }

    /// CGRect bytes in CoreFoundation's native (host) byte order; the
    /// `kCGPDFContextMediaBox` CFData payload is "a CGRect stored by value".
    pub(super) fn box_rect_cf_bytes(rect: &objc2_core_foundation::CGRect) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        for (slot, value) in bytes.chunks_exact_mut(8).zip([
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        ]) {
            slot.copy_from_slice(&value.to_ne_bytes());
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_and_suffix_derive_from_filter_names() {
        assert_eq!(export_slug("Gray Tone"), "gray-tone");
        assert_eq!(export_slug("Reduce File Size"), "reduce-file-size");
        assert_eq!(export_suffix("Black & White"), "-black-white.pdf");
        assert_eq!(export_suffix("Sepia Tone"), "-sepia-tone.pdf");
        // Punctuation, runs of separators and trailing separators collapse.
        assert_eq!(export_slug("  A  / B -- C  "), "a-b-c");
        assert_eq!(export_suffix("!!!"), "-filtered.pdf");
        // Over-long names truncate to a bounded suffix.
        assert_eq!(export_slug(&"X".repeat(100)).len(), 40);
    }

    #[cfg(target_os = "macos")]
    mod macos_tests {
        use super::*;
        use imp::box_rect_cf_bytes;
        use objc2_core_foundation::{
            CFData, CFDictionary, CFString, CFURL, CGPoint, CGRect, CGSize,
        };
        use objc2_core_graphics::{
            CGPDFBox, CGPDFContextBeginPage, CGPDFContextClose, CGPDFContextCreateWithURL,
            CGPDFContextEndPage, CGPDFDocument, CGPDFPage, kCGPDFContextMediaBox,
        };
        use std::path::Path;

        /// A minimal valid multi-page PDF written through CGPDFContext, so the
        /// filter pipeline has a real source without needing the PDF engine.
        fn write_pdf(page_boxes: &[(f64, f64)], path: &Path) {
            let url = CFURL::from_file_path(path).unwrap();
            // SAFETY: test-only CGPDFContext drawing on a fresh context.
            let context = unsafe {
                CGPDFContextCreateWithURL(Some(&url), std::ptr::null(), None)
                    .expect("create test PDF")
            };
            for (w, h) in page_boxes {
                let media_box = CGRect::new(CGPoint::new(0., 0.), CGSize::new(*w, *h));
                let box_data = box_rect_cf_bytes(&media_box);
                // SAFETY: CFDataCreate copies the box bytes into the store.
                let box_cf = unsafe {
                    CFData::new(None, box_data.as_ptr(), box_data.len() as isize).unwrap()
                };
                let media_box_key: &CFString = unsafe { kCGPDFContextMediaBox };
                let info =
                    CFDictionary::<CFString, CFData>::from_slices(&[media_box_key], &[&box_cf]);
                unsafe {
                    CGPDFContextBeginPage(Some(&context), Some(info.as_opaque()));
                    CGPDFContextEndPage(Some(&context));
                }
            }
            CGPDFContextClose(Some(&context));
            assert!(fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false));
        }

        /// QuartzFilterManager's `filtersInDomains:` is Quartz's own registry
        /// view; reading it keeps our directory scan honest. Every pointer is
        /// treated as borrowed (+0) inside the pool — nothing is retained, so
        /// the pool keeps sole ownership and drains cleanly.
        fn manager_filter_paths() -> std::collections::BTreeSet<PathBuf> {
            let Some(cls) = objc2::runtime::AnyClass::get(c"QuartzFilterManager") else {
                // macOS ships QuartzFilterManager; a missing class must not
                // turn the parity check into a self-comparison.
                panic!("QuartzFilterManager class missing on this Mac");
            };
            objc2::rc::autoreleasepool(|_pool| {
                // SAFETY: borrowed (+0) reads inside the pool; the manager's
                // array and its URLs stay alive until the pool drains.
                unsafe {
                    let filters: *mut objc2::runtime::AnyObject = objc2::msg_send![
                        cls,
                        filtersInDomains: std::ptr::null::<objc2::runtime::AnyObject>()
                    ];
                    let count: usize = objc2::msg_send![filters, count];
                    let mut paths = std::collections::BTreeSet::new();
                    for index in 0..count {
                        let filter: *mut objc2::runtime::AnyObject =
                            objc2::msg_send![filters, objectAtIndex: index];
                        let url: *mut objc2_foundation::NSURL = objc2::msg_send![filter, url];
                        let path: *mut objc2_foundation::NSString = objc2::msg_send![url, path];
                        if !path.is_null() {
                            paths.insert(PathBuf::from((*path).to_string()));
                        }
                    }
                    paths
                }
            })
        }

        #[test]
        fn registry_lists_local_filters_with_parity_to_quartz_filter_manager() {
            let filters = available_filters();
            assert!(
                filters.len() >= 4,
                "expected the standard system filters, got: {:?}",
                filters.iter().map(|f| &f.name).collect::<Vec<_>>()
            );
            for documented in ["Reduce File Size", "Gray Tone", "Black", "Sepia"] {
                assert!(
                    filters.iter().any(|f| f.name.contains(documented)),
                    "registry is missing {documented}: {:?}",
                    filters.iter().map(|f| &f.name).collect::<Vec<_>>()
                );
            }
            // Sorted by display name for a stable menu order.
            assert!(filters.windows(2).all(|w| w[0].name <= w[1].name));
            // Parity: our scan covers exactly the filters Quartz enumerates.
            let registry_paths: std::collections::BTreeSet<_> =
                filters.iter().map(|f| f.path.clone()).collect();
            assert_eq!(registry_paths, manager_filter_paths());
        }

        #[test]
        fn gray_tone_filter_produces_a_readable_pdf_copy() {
            let dir = std::env::temp_dir().join(format!("omni-quartz-test-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let source = dir.join("source.pdf");
            write_pdf(&[(612., 792.), (300., 400.)], &source);
            let before = fs::read(&source).unwrap();
            let Some(gray_tone) = available_filters()
                .into_iter()
                .find(|f| f.name.contains("Gray Tone"))
            else {
                panic!("Gray Tone missing from registry");
            };

            // Out-of-order pages keep the caller's order in the filtered copy.
            let out_path = dir.join("out.pdf");
            let mut out = fs::File::create(&out_path).unwrap();
            apply_filter_to_file(&gray_tone.path, &source, &mut out, &[1, 0], || false).unwrap();
            drop(out);
            let copy = fs::read(&out_path).unwrap();
            assert!(copy.starts_with(b"%PDF"));
            assert_ne!(copy, before, "filtered copy must differ from the source");
            // Reopen the copy: two pages in exported order, boxes intact.
            let url = CFURL::from_file_path(&out_path).unwrap();
            let reopened = CGPDFDocument::with_url(Some(&url)).expect("copy reopens");
            assert_eq!(CGPDFDocument::number_of_pages(Some(&reopened)), 2);
            let first = CGPDFDocument::page(Some(&reopened), 1).unwrap();
            let first_box = CGPDFPage::box_rect(Some(&first), CGPDFBox::MediaBox);
            assert_eq!(
                (first_box.size.width, first_box.size.height),
                (300., 400.),
                "exported page order must follow the selection"
            );
            // The source is untouched.
            assert_eq!(fs::read(&source).unwrap(), before);

            // Cancellation stops the render. CoreGraphics flushes a partial
            // stream when the cancelled context drops, so the sink alone
            // cannot prove anything — the caller (publish_copy) only links
            // named copies after a full write, which is what keeps a
            // cancelled run from ever publishing a sibling.
            let mut out = fs::File::create(dir.join("cancelled.pdf")).unwrap();
            let reason = apply_filter_to_file(&gray_tone.path, &source, &mut out, &[0, 1], || true)
                .unwrap_err();
            assert!(reason.contains("cancel"), "unexpected reason: {reason}");
            drop(out);

            fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn filter_application_rejects_bad_inputs_without_touching_the_sink() {
            let dir = std::env::temp_dir().join(format!("omni-quartz-bad-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let source = dir.join("source.pdf");
            write_pdf(&[(200., 200.)], &source);
            let not_pdf = dir.join("not.txt");
            fs::write(&not_pdf, b"hello").unwrap();
            let missing = dir.join("missing.qfilter");
            let sink = dir.join("sink.bin");
            let mut out = fs::File::create(&sink).unwrap();

            assert!(
                apply_filter_to_file(&missing, &source, &mut out, &[0], || false)
                    .err()
                    .unwrap()
                    .contains("filter")
            );
            assert!(
                apply_filter_to_file(&not_pdf, &source, &mut out, &[0], || false)
                    .err()
                    .unwrap()
                    .contains("filter")
            );
            assert!(
                apply_filter_to_file(&source, &not_pdf, &mut out, &[0], || false)
                    .err()
                    .is_some()
            );
            drop(out);
            assert_eq!(fs::metadata(&sink).unwrap().len(), 0, "sink untouched");
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn registry_is_empty_and_apply_rejects_off_macos() {
        assert!(available_filters().is_empty());
        let mut out = fs::File::create(std::env::temp_dir().join("omni-quartz-none")).unwrap();
        assert!(
            apply_filter_to_file(
                Path::new("x.qfilter"),
                Path::new("x.pdf"),
                &mut out,
                &[0],
                || false
            )
            .is_err()
        );
    }
}
