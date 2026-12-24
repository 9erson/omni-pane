//! Read-only filesystem permission formatting and macOS Finder extended
//! attribute parsing (`_kMDItemUserTags`, `kMDItemFinderComment`) for the
//! Inspector (#515). Pure, GPUI-free, strictly read-only — never writes.

use std::path::Path;

/// Format POSIX mode bits as an `rwxr-xr-x (0755)` string.
pub fn format_unix_mode(mode: u32) -> String {
    let bits = mode & 0o7777;
    let perm = mode & 0o777;
    let mut s = String::with_capacity(9);
    s.push(if perm & 0o400 != 0 { 'r' } else { '-' });
    s.push(if perm & 0o200 != 0 { 'w' } else { '-' });
    s.push(match (perm & 0o100 != 0, bits & 0o4000 != 0) {
        (true, true) => 's',
        (false, true) => 'S',
        (true, false) => 'x',
        (false, false) => '-',
    });
    s.push(if perm & 0o040 != 0 { 'r' } else { '-' });
    s.push(if perm & 0o020 != 0 { 'w' } else { '-' });
    s.push(match (perm & 0o010 != 0, bits & 0o2000 != 0) {
        (true, true) => 's',
        (false, true) => 'S',
        (true, false) => 'x',
        (false, false) => '-',
    });
    s.push(if perm & 0o004 != 0 { 'r' } else { '-' });
    s.push(if perm & 0o002 != 0 { 'w' } else { '-' });
    s.push(match (perm & 0o001 != 0, bits & 0o1000 != 0) {
        (true, true) => 't',
        (false, true) => 'T',
        (true, false) => 'x',
        (false, false) => '-',
    });
    format!("{s} ({bits:04o})")
}

/// Parse macOS `com.apple.metadata:_kMDItemUserTags` plist bytes into clean
/// tag names (stripping any trailing `\n<color>` Finder index). Any malformed
/// or non-array plist degrades silently to an empty list.
pub fn parse_finder_tags_plist(bytes: &[u8]) -> Vec<String> {
    let Ok(value) = plist::from_bytes::<plist::Value>(bytes) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.as_string())
        .map(|raw| raw.split('\n').next().unwrap_or("").trim())
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parse macOS `com.apple.metadata:kMDItemFinderComment` xattr bytes into a
/// trimmed comment string. Supports binary/XML plist string encoding and
/// plain UTF-8 strings; malformed binary plists degrade silently to `None`.
pub fn parse_finder_comment(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    if let Ok(comment) = plist::from_bytes::<String>(bytes) {
        let trimmed = comment.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if bytes.starts_with(b"bplist") {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Read-only Finder tags and comment for `path` on macOS. Returns empty on
/// other platforms, on missing attributes, or on malformed data.
#[cfg(target_os = "macos")]
pub fn read_finder_xattrs(path: &Path) -> (Vec<String>, Option<String>) {
    const TAGS_ATTR: &[u8] = b"com.apple.metadata:_kMDItemUserTags\0";
    const COMMENT_ATTR: &[u8] = b"com.apple.metadata:kMDItemFinderComment\0";
    let tags = read_xattr_bounded(path, TAGS_ATTR)
        .map(|bytes| parse_finder_tags_plist(&bytes))
        .unwrap_or_default();
    let comment =
        read_xattr_bounded(path, COMMENT_ATTR).and_then(|bytes| parse_finder_comment(&bytes));
    (tags, comment)
}

#[cfg(not(target_os = "macos"))]
pub fn read_finder_xattrs(_path: &Path) -> (Vec<String>, Option<String>) {
    (Vec::new(), None)
}

#[cfg(target_os = "macos")]
fn read_xattr_bounded(path: &Path, attr_nul: &[u8]) -> Option<Vec<u8>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    const MAX_XATTR_BYTES: usize = 64 * 1024;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let c_attr = attr_nul.as_ptr().cast();
    // SAFETY: `c_path` and `c_attr` are valid NUL-terminated strings;
    // passing a null buffer queries the attribute's size without writing.
    let size = unsafe { macos_getxattr(c_path.as_ptr(), c_attr, std::ptr::null_mut(), 0, 0, 0) };
    if size <= 0 || (size as usize) > MAX_XATTR_BYTES {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` has length `size`, and `macos_getxattr` writes at most
    // `buf.len()` bytes into it.
    let read = unsafe {
        macos_getxattr(
            c_path.as_ptr(),
            c_attr,
            buf.as_mut_ptr().cast(),
            buf.len(),
            0,
            0,
        )
    };
    if read <= 0 {
        return None;
    }
    buf.truncate(read as usize);
    Some(buf)
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    #[link_name = "getxattr"]
    fn macos_getxattr(
        path: *const std::ffi::c_char,
        name: *const std::ffi::c_char,
        value: *mut std::ffi::c_void,
        size: usize,
        position: u32,
        options: std::ffi::c_int,
    ) -> isize;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary_plist_bytes(value: &plist::Value) -> Vec<u8> {
        let mut out = Vec::new();
        plist::to_writer_binary(&mut out, value).unwrap();
        out
    }

    #[test]
    fn unix_mode_formats_rwx_and_special_bits() {
        assert_eq!(format_unix_mode(0o100644), "rw-r--r-- (0644)");
        assert_eq!(format_unix_mode(0o040755), "rwxr-xr-x (0755)");
        assert_eq!(format_unix_mode(0o100400), "r-------- (0400)");
        assert_eq!(format_unix_mode(0o104755), "rwsr-xr-x (4755)");
        assert_eq!(format_unix_mode(0o041777), "rwxrwxrwt (1777)");
    }

    #[test]
    fn finder_tags_plist_parses_single_and_multi_tags_stripping_color_codes() {
        let one = binary_plist_bytes(&plist::Value::Array(vec![plist::Value::String(
            "Work\n6".into(),
        )]));
        assert_eq!(parse_finder_tags_plist(&one), vec!["Work"]);

        let multi = binary_plist_bytes(&plist::Value::Array(vec![
            plist::Value::String("Red\n6".into()),
            plist::Value::String("Important".into()),
            plist::Value::String("  \n2".into()),
        ]));
        assert_eq!(parse_finder_tags_plist(&multi), vec!["Red", "Important"]);
    }

    #[test]
    fn malformed_or_non_array_tags_plist_degrades_to_empty() {
        assert!(parse_finder_tags_plist(b"not a plist at all").is_empty());
        assert!(parse_finder_tags_plist(b"bplist00corrupt").is_empty());
        let dict = binary_plist_bytes(&plist::Value::Dictionary(plist::Dictionary::new()));
        assert!(parse_finder_tags_plist(&dict).is_empty());
    }

    #[test]
    fn finder_comment_handles_plist_plain_utf8_and_corrupt_bplist() {
        let encoded = binary_plist_bytes(&plist::Value::String("Draft notes ".into()));
        assert_eq!(
            parse_finder_comment(&encoded),
            Some("Draft notes".to_string())
        );
        assert_eq!(
            parse_finder_comment(b"Plain UTF-8 comment"),
            Some("Plain UTF-8 comment".to_string())
        );
        assert_eq!(parse_finder_comment(b"   "), None);
        assert_eq!(parse_finder_comment(b"bplist00truncated"), None);
    }
}
