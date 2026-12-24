//! Lazy, stamp-keyed, bounded SHA-256 checksum engine for the Inspector (#516).
//!
//! Pure FIPS 180-4 SHA-256 implementation with zero extra crate dependencies.
//! Stamp comparison is pure and unit-testable without hashing large files.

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

/// Stream `path` in 64 KiB chunks and return its lowercase hex SHA-256 digest,
/// returning `None` if the file cannot be read or exceeds `max_bytes`.
pub fn sha256_file(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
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

/// Minimal FIPS 180-4 SHA-256 streaming hasher.
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                let block = self.block;
                self.compress(&block);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            let block = self.block;
            self.compress(&block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.block;
        self.compress(&block);

        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(delta);
        }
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
