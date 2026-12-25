//! Bounded resolution for Preview's document bundle types (#435). LPDF
//! (Apple Localized PDF) packages are directories whose localized PDFs live
//! inside `<locale>.lproj` resource folders; resolution picks the best match
//! for the requested locale, falls back to English, then to the first
//! available PDF. Everything here is GPUI-free, deterministic and bounded:
//! the walk never follows symlinks and never escapes the bundle.

use std::path::{Path, PathBuf};

/// Upper bound on entries inspected inside one bundle.
const MAX_WALKED: usize = 4096;
/// Upper bound on directory depth inside one bundle.
const MAX_DEPTH: usize = 8;

/// True when `path` is a directory carrying the `.lpdf` extension — Apple's
/// Localized PDF package layout. Regular files named `.lpdf` are not bundles.
pub fn is_lpdf_bundle(path: &Path) -> bool {
    path.is_dir()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lpdf"))
}

/// The user's preferred locale tag: the first macOS preferred language
/// (apps launched from Finder carry no `LANG`), else the process locale
/// environment (`LC_ALL` > `LC_MESSAGES` > `LANG`), defaulting to `en`.
pub fn system_locale() -> String {
    #[cfg(target_os = "macos")]
    if let Some(language) = objc2_foundation::NSLocale::preferredLanguages().firstObject() {
        let tag = normalize_locale_tag(&language.to_string());
        if !tag.is_empty() {
            return tag;
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            let tag = normalize_locale_tag(&value);
            if !tag.is_empty() {
                return tag;
            }
        }
    }
    "en".to_owned()
}

/// Language tag used for matching: lowercase, `_`-separated, codeset and
/// modifier stripped (`en_US.UTF-8` and `en-US` → `en_us`), empty when the value carries no usable
/// language subtag (`C`, empty strings).
fn normalize_locale_tag(raw: &str) -> String {
    let head = raw.split('.').next().unwrap_or(raw);
    let head = head.split('@').next().unwrap_or(head);
    let language = head.split(['_', '-']).next().unwrap_or_default();
    if language.len() < 2 || !language.chars().all(|c| c.is_ascii_alphabetic()) {
        return String::new();
    }
    match head.to_ascii_lowercase().replace('-', "_") {
        // Legacy bundles name folders `English.lproj`.
        tag if tag == "english" => "en".to_owned(),
        tag => tag,
    }
}

/// `tag` covers `locale` when they are equal after normalization or when one
/// is the bare language of the other (`en_us` matches `en` and vice versa).
fn locale_matches(tag: &str, locale: &str) -> bool {
    locale_rank(tag, locale).is_some()
}

/// Match quality of a folder tag against the requested locale, so an exact
/// tag always wins over a broader match regardless of lexical sort order:
/// `0` exact normalized tag (`en_gb` ↔ `en_GB`), `1` same language with one
/// tag's subtags a prefix of the other's (`en` ↔ `en_US`, `zh_hans` ↔
/// `zh_hans_cn`), `2` same bare language only (`zh_hans` ↔ `zh_cn`).
/// `None` when the primary language subtag differs.
fn locale_rank(tag: &str, locale: &str) -> Option<u8> {
    if tag == locale {
        return Some(0);
    }
    let lang = tag.split('_').next().unwrap_or_default();
    if lang.is_empty() || lang != locale.split('_').next().unwrap_or_default() {
        return None;
    }
    let (shorter, longer) = if tag.len() <= locale.len() {
        (tag, locale)
    } else {
        (locale, tag)
    };
    let boundary = longer.as_bytes().get(shorter.len()) == Some(&b'_');
    if longer.starts_with(shorter) && boundary {
        Some(1)
    } else {
        Some(2)
    }
}

/// The best PDF for `locale` among `with_pdf` (kept in sorted order):
/// lowest [`locale_rank`], earliest position breaking ties — exact tags win
/// over bare-language folders even when the latter sort first.
fn best_localized<'a>(
    with_pdf: &[(&'a PathBuf, PathBuf)],
    locale: &str,
    tag_of: impl Fn(&Path) -> String,
) -> Option<PathBuf> {
    with_pdf
        .iter()
        .enumerate()
        .filter_map(|(position, (lproj, pdf))| {
            locale_rank(&tag_of(lproj), locale).map(|rank| (rank, position, pdf))
        })
        .min_by_key(|(rank, position, _)| (*rank, *position))
        .map(|(_, _, pdf)| pdf.clone())
}

/// Resolve the localized PDF to open for the LPDF bundle at `bundle`,
/// preferring the `locale` match (system locale, e.g. from
/// [`system_locale`]), then English, then the first `.lproj` containing a
/// PDF, then the first PDF anywhere inside the bundle. `None` when the path
/// is not a bundle or holds no PDF within the walk bounds.
pub fn resolve_lpdf_pdf(bundle: &Path, locale: &str) -> Option<PathBuf> {
    if !is_lpdf_bundle(bundle) {
        return None;
    }
    let locale = normalize_locale_tag(locale);
    let empty = String::new();
    let locale = if locale.is_empty() { &empty } else { &locale };
    // Apple's layout keeps resources under Contents/Resources; scan the
    // whole bundle when that folder is absent (third-party writers vary).
    // A symlinked folder would lead outside the bundle, so it does not count.
    let is_real_dir = |p: &str| std::fs::symlink_metadata(bundle.join(p)).is_ok_and(|m| m.is_dir());
    let root = if is_real_dir("Contents") && is_real_dir("Contents/Resources") {
        bundle.join("Contents/Resources")
    } else {
        bundle.to_owned()
    };
    let mut lprojs: Vec<PathBuf> = Vec::new();
    walk(&root, &mut |path, is_dir| {
        if is_dir
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lproj"))
        {
            lprojs.push(path.to_owned());
        }
    });
    lprojs.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    let stem = bundle
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let pdf_in = |lproj: &Path| pdf_in_folder(lproj, &stem);
    let with_pdf: Vec<(&PathBuf, PathBuf)> = lprojs
        .iter()
        .filter_map(|lproj| pdf_in(lproj).map(|pdf| (lproj, pdf)))
        .collect();
    let tag_of = |path: &Path| {
        normalize_locale_tag(
            &path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    };
    // Locale match (exact tag over region/script over bare language,
    // regardless of lexical order), then English, then first available.
    let found = best_localized(&with_pdf, locale, &tag_of)
        .or_else(|| best_localized(&with_pdf, "en", &tag_of));
    if let Some(pdf) = found {
        return Some(pdf);
    }
    if let Some((_, pdf)) = with_pdf.first() {
        return Some(pdf.clone());
    }
    // No usable `.lproj` PDF anywhere: the first bounded PDF anywhere in the
    // bundle (the full bundle, not only Contents/Resources).
    let mut pdfs: Vec<PathBuf> = Vec::new();
    walk(bundle, &mut |path, is_dir| {
        if !is_dir
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        {
            pdfs.push(path.to_owned());
        }
    });
    pdfs.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    pdfs.into_iter().next()
}

/// Resolve the localized PDF for `bundle` using the process locale
/// environment.
pub fn resolve_lpdf_bundle(bundle: &Path) -> Option<PathBuf> {
    resolve_lpdf_pdf(bundle, &system_locale())
}

/// The PDF to open inside one `.lproj` folder: the bundle-stem-named PDF
/// when present, otherwise the first PDF in sorted order. Bounded to one
/// flat directory read.
fn pdf_in_folder(folder: &Path, stem: &str) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return None;
    };
    let mut names: Vec<_> = entries.flatten().take(MAX_WALKED).collect();
    names.sort_by_key(|e| e.file_name());
    let mut first = None;
    for entry in names {
        let Ok(ty) = entry.file_type() else {
            continue;
        };
        if ty.is_dir() || ty.is_symlink() {
            continue;
        }
        let path = entry.path();
        let is_pdf = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        if !is_pdf {
            continue;
        }
        if entry.file_name().to_string_lossy() == format!("{stem}.pdf") {
            return Some(path);
        }
        first = first.or(Some(path));
    }
    first
}

/// Bounded breadth-first walk of a bundle. Symlinks are never followed, and
/// traversal stops after `MAX_WALKED` entries or deeper than `MAX_DEPTH`.
fn walk(root: &Path, visit: &mut impl FnMut(&Path, bool)) {
    let mut queue = std::collections::VecDeque::from([(root.to_owned(), 0usize)]);
    let mut seen = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<_> = entries.flatten().take(MAX_WALKED).collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            seen += 1;
            if seen > MAX_WALKED {
                return;
            }
            let Ok(ty) = entry.file_type() else {
                continue;
            };
            if ty.is_symlink() {
                continue;
            }
            let is_dir = ty.is_dir();
            visit(&entry.path(), is_dir);
            if is_dir && depth < MAX_DEPTH {
                queue.push_back((entry.path(), depth + 1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_bundle(root: &Path, name: &str, locales: &[(&str, &[&str])]) -> PathBuf {
        let bundle = root.join(name);
        let resources = bundle.join("Contents/Resources");
        for (locale, pdfs) in locales {
            let folder = resources.join(format!("{locale}.lproj"));
            std::fs::create_dir_all(&folder).unwrap();
            for pdf in *pdfs {
                std::fs::write(folder.join(pdf), b"%PDF-1.7\n").unwrap();
            }
        }
        bundle
    }

    #[test]
    fn lpdf_resolution_prefers_locale_then_english_then_first_available() {
        let dir = tempdir().unwrap();
        let bundle = make_bundle(
            dir.path(),
            "Manual.lpdf",
            &[
                ("ja", &["Manual.pdf"]),
                ("en_US", &["Other.pdf", "Manual.pdf"]),
                ("fr", &["Guide.pdf"]),
            ],
        );
        let res = bundle.join("Contents/Resources");

        // Exact locale match, and the bundle-stem PDF wins inside the folder.
        assert_eq!(
            resolve_lpdf_pdf(&bundle, "ja_JP"),
            Some(res.join("ja.lproj/Manual.pdf"))
        );
        // Locale normalization runs through the public seam: "en_US.UTF-8"
        // matches the en_US folder just like the bare tag.
        assert_eq!(
            resolve_lpdf_pdf(&bundle, "en_US.UTF-8"),
            Some(res.join("en_US.lproj/Manual.pdf"))
        );
        // Unmatched locale falls back to English.
        assert_eq!(
            resolve_lpdf_pdf(&bundle, "de"),
            Some(res.join("en_US.lproj/Manual.pdf"))
        );
        // Bare language matches a regional folder ("en" → en_US).
        assert_eq!(
            resolve_lpdf_pdf(&bundle, "en"),
            Some(res.join("en_US.lproj/Manual.pdf"))
        );
        // Unmatched locale with no English anywhere takes the first
        // available `.lproj` (sorted: fr before ja).
        let no_english = make_bundle(
            dir.path(),
            "NoEnglish.lpdf",
            &[("ja", &["Manual.pdf"]), ("fr", &["Guide.pdf"])],
        );
        assert_eq!(
            resolve_lpdf_pdf(&no_english, "zh"),
            Some(no_english.join("Contents/Resources/fr.lproj/Guide.pdf"))
        );
    }

    #[test]
    fn lpdf_matches_macos_language_tags_and_legacy_folder_names() {
        let dir = tempdir().unwrap();
        let bundle = make_bundle(
            dir.path(),
            "Tags.lpdf",
            &[
                ("English", &["a.pdf"]),
                ("pt_BR", &["b.pdf"]),
                ("zh_CN", &["c.pdf"]),
            ],
        );
        let res = bundle.join("Contents/Resources");
        for (locale, expected) in [
            ("pt-BR", "pt_BR.lproj/b.pdf"),
            ("zh-Hans-CN", "zh_CN.lproj/c.pdf"),
            ("de-DE", "English.lproj/a.pdf"),
        ] {
            assert_eq!(resolve_lpdf_pdf(&bundle, locale), Some(res.join(expected)));
        }
    }

    #[test]
    fn lpdf_exact_locale_tag_beats_lexically_earlier_broader_folders() {
        let dir = tempdir().unwrap();
        // en_GB.lproj sorts after en.lproj, yet the exact tag must win.
        let en = make_bundle(
            dir.path(),
            "En.lpdf",
            &[("en", &["Generic.pdf"]), ("en_GB", &["British.pdf"])],
        );
        let res = en.join("Contents/Resources");
        assert_eq!(
            resolve_lpdf_pdf(&en, "en_GB"),
            Some(res.join("en_GB.lproj/British.pdf"))
        );
        // Same shape with a script subtag: zh_Hans beats the bare zh folder.
        let zh = make_bundle(
            dir.path(),
            "Zh.lpdf",
            &[("zh", &["Generic.pdf"]), ("zh_Hans", &["Simplified.pdf"])],
        );
        let res = zh.join("Contents/Resources");
        assert_eq!(
            resolve_lpdf_pdf(&zh, "zh_Hans"),
            Some(res.join("zh_Hans.lproj/Simplified.pdf"))
        );
        // A locale matching only one folder exactly wins even when the other
        // folders sort earlier and share the language.
        let exact_only = make_bundle(
            dir.path(),
            "Exact.lpdf",
            &[("zh", &["Bare.pdf"]), ("zh_Hant_TW", &["Taiwan.pdf"])],
        );
        let res = exact_only.join("Contents/Resources");
        assert_eq!(
            resolve_lpdf_pdf(&exact_only, "zh_Hant_TW"),
            Some(res.join("zh_Hant_TW.lproj/Taiwan.pdf"))
        );
        // The reverse request still degrades gracefully: a bare-language
        // locale matches an exact-tag-only folder by language, while a
        // same-language different-region folder loses to the English
        // fallback only when no better tier exists.
        assert_eq!(
            resolve_lpdf_pdf(&exact_only, "zh_CN"),
            Some(res.join("zh.lproj/Bare.pdf")),
            "bare-language tier covers zh_CN"
        );
    }

    #[test]
    fn lpdf_falls_back_to_any_bounded_pdf_and_refuses_non_bundles() {
        let dir = tempdir().unwrap();

        // No `.lproj` layout: the first PDF in byte-sorted walk order wins
        // (`Docs/…` sorts before lowercase `cover.pdf`).
        let flat = make_bundle(dir.path(), "Flat.lpdf", &[]);
        std::fs::create_dir_all(flat.join("Docs")).unwrap();
        std::fs::write(flat.join("Docs/inner.pdf"), b"%PDF").unwrap();
        std::fs::write(flat.join("cover.pdf"), b"%PDF").unwrap();
        assert_eq!(
            resolve_lpdf_pdf(&flat, "en"),
            Some(flat.join("Docs/inner.pdf"))
        );

        // An `.lproj` without PDFs does not satisfy resolution; the loose PDF
        // fallback covers it.
        let empty_lproj = make_bundle(dir.path(), "Hollow.lpdf", &[("de", &[])]);
        std::fs::write(empty_lproj.join("loose.pdf"), b"%PDF").unwrap();
        assert_eq!(
            resolve_lpdf_pdf(&empty_lproj, "en"),
            Some(empty_lproj.join("loose.pdf"))
        );

        // No PDF anywhere → None.
        let none = make_bundle(dir.path(), "Empty.lpdf", &[("de", &[])]);
        assert_eq!(resolve_lpdf_pdf(&none, "en"), None);

        // Regular file named `.lpdf` is not a bundle.
        let file = dir.path().join("NotBundle.lpdf");
        std::fs::write(&file, b"%PDF").unwrap();
        assert_eq!(resolve_lpdf_pdf(&file, "en"), None);

        // Malformed: empty `.lpdf` directory → None.
        let bare = dir.path().join("Bare.lpdf");
        std::fs::create_dir_all(&bare).unwrap();
        assert_eq!(resolve_lpdf_pdf(&bare, "en"), None);
    }

    #[test]
    fn lpdf_walk_stays_bounded_and_never_follows_symlinks() {
        let dir = tempdir().unwrap();
        let bundle = make_bundle(dir.path(), "Symlinked.lpdf", &[("de", &["Guide.pdf"])]);
        // A symlinked `.lproj` pointing outside the bundle is never followed.
        #[cfg(unix)]
        {
            let outside = dir.path().join("outside.pdf");
            std::fs::write(&outside, b"%PDF").unwrap();
            std::os::unix::fs::symlink(&outside, bundle.join("Contents/Resources/evil.lproj"))
                .unwrap();
            assert_eq!(
                resolve_lpdf_pdf(&bundle, "en"),
                Some(bundle.join("Contents/Resources/de.lproj/Guide.pdf"))
            );
        }
        // Neither a symlinked PDF nor a symlinked resources folder leads out.
        #[cfg(unix)]
        {
            let elsewhere = dir.path().join("elsewhere");
            std::fs::create_dir_all(elsewhere.join("en.lproj")).unwrap();
            std::fs::write(elsewhere.join("en.lproj/private.pdf"), b"%PDF").unwrap();
            let linked = make_bundle(dir.path(), "Linked.lpdf", &[]);
            std::fs::create_dir_all(linked.join("Contents")).unwrap();
            std::os::unix::fs::symlink(&elsewhere, linked.join("Contents/Resources")).unwrap();
            std::os::unix::fs::symlink(
                elsewhere.join("en.lproj/private.pdf"),
                linked.join("cover.pdf"),
            )
            .unwrap();
            assert_eq!(resolve_lpdf_pdf(&linked, "en"), None);
        }
        // The `.lproj` detection helper agrees on the bundle and refuses
        // lookalikes.
        assert!(is_lpdf_bundle(&bundle));
        assert!(!is_lpdf_bundle(&dir.path().join("Manual.lpdf")));
        assert!(!is_lpdf_bundle(&bundle.join("Contents")));
    }
}
