//! Lazy, stamp-keyed, bounded SHA-256 checksum engine for the Inspector (#516).
//!
//! Pure decision logic and stamp comparison are unit-testable without hashing
//! large files. Hashing is backed by `ring::digest::SHA256` (hardware-
//! accelerated on ARMv8/Apple Silicon when available).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Maximum file size eligible for automatic SHA-256 hashing in the Inspector
/// (128 MiB). Larger files report an explicit bounded oversize label instead.
pub const CHECKSUM_MAX_BYTES: u64 = 128 * 1024 * 1024;

/// Disk stamp matching the Inspector's detected-kind cache: `(path, mtime, size)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub len: u64,
}

/// Pure decision returned by [`ChecksumCache::decide`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChecksumDecision {
    /// Cached digest matches the current stamp; no re-hash needed.
    UseCached(String),
    /// A background hash for this exact stamp is already running.
    InFlight,
    /// File exceeds the size cap; display this explicit bounded label.
    Oversize(String),
    /// Caller should spawn a background hash for this stamp.
    Compute,
}

/// Single-slot window-runtime checksum cache keyed on [`FileStamp`].
#[derive(Default)]
pub struct ChecksumCache {
    cached: Option<(FileStamp, String)>,
    in_flight: Option<FileStamp>,
}

impl ChecksumCache {
    /// Decide whether to reuse, wait, refuse as oversize, or compute.
    pub fn decide(&self, stamp: &FileStamp, max_bytes: u64) -> ChecksumDecision {
        if stamp.len > max_bytes {
            return ChecksumDecision::Oversize(format!(
                "Skipped (> {})",
                crate::tab_footer::format_bytes(max_bytes)
            ));
        }
        if let Some((cached_stamp, digest)) = &self.cached
            && cached_stamp == stamp
        {
            return ChecksumDecision::UseCached(digest.clone());
        }
        if self.in_flight.as_ref() == Some(stamp) {
            return ChecksumDecision::InFlight;
        }
        ChecksumDecision::Compute
    }

    pub fn mark_in_flight(&mut self, stamp: FileStamp) {
        self.in_flight = Some(stamp);
    }

    pub fn store(&mut self, stamp: FileStamp, digest: String) {
        if self.in_flight.as_ref() == Some(&stamp) {
            self.in_flight = None;
        }
        self.cached = Some((stamp, digest));
    }

    pub fn clear_in_flight(&mut self, stamp: &FileStamp) {
        if self.in_flight.as_ref() == Some(stamp) {
            self.in_flight = None;
        }
    }
}

/// Stream `path` in 1 MiB chunks and return its lowercase hex SHA-256 digest,
/// returning `None` if the file cannot be read or exceeds `max_bytes`.
pub fn sha256_file(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return None;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize_hex())
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Streaming SHA-256 hasher backed by `ring::digest::SHA256`.
pub struct Sha256 {
    inner: ring::digest::Context,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            inner: ring::digest::Context::new(&ring::digest::SHA256),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    pub fn finalize_hex(self) -> String {
        let digest = self.inner.finish();
        let mut out = String::with_capacity(64);
        for &byte in digest.as_ref() {
            out.push(HEX_LOWER[(byte >> 4) as usize] as char);
            out.push(HEX_LOWER[(byte & 0x0f) as usize] as char);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn sha256_bytes(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        h.finalize_hex()
    }

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn cache_decision_skips_unchanged_recomputes_on_change_and_refuses_oversize() {
        let mut cache = ChecksumCache::default();
        let stamp1 = FileStamp {
            path: PathBuf::from("/tmp/a.bin"),
            modified: Some(UNIX_EPOCH + Duration::from_secs(10)),
            len: 1024,
        };
        assert_eq!(
            cache.decide(&stamp1, CHECKSUM_MAX_BYTES),
            ChecksumDecision::Compute
        );
        cache.mark_in_flight(stamp1.clone());
        assert_eq!(
            cache.decide(&stamp1, CHECKSUM_MAX_BYTES),
            ChecksumDecision::InFlight
        );
        cache.store(stamp1.clone(), "deadbeef".into());
        assert_eq!(
            cache.decide(&stamp1, CHECKSUM_MAX_BYTES),
            ChecksumDecision::UseCached("deadbeef".into())
        );

        // Changed mtime forces recompute.
        let stamp2 = FileStamp {
            modified: Some(UNIX_EPOCH + Duration::from_secs(20)),
            ..stamp1.clone()
        };
        assert_eq!(
            cache.decide(&stamp2, CHECKSUM_MAX_BYTES),
            ChecksumDecision::Compute
        );

        // Oversize refuses without touching disk or hashing.
        let huge = FileStamp {
            path: PathBuf::from("/tmp/huge.iso"),
            modified: Some(UNIX_EPOCH),
            len: CHECKSUM_MAX_BYTES + 1,
        };
        match cache.decide(&huge, CHECKSUM_MAX_BYTES) {
            ChecksumDecision::Oversize(label) => assert!(label.contains("Skipped")),
            other => panic!("expected Oversize, got {other:?}"),
        }
    }

    #[test]
    fn sha256_file_hashes_small_file_and_respects_cap() {
        let path = std::env::temp_dir().join(format!("omni-sha256-{}.bin", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_file(&path, 1024).as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(sha256_file(&path, 2), None);
        std::fs::remove_file(&path).ok();
    }
}
