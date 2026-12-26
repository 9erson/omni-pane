//! The locally encrypted signature store (#444): saved signatures live in
//! one Application-Support container file that is always encrypted at rest
//! — no plain-text signature bytes ever touch disk.
//!
//! Envelope: AES-256-CBC with a fresh random IV, then HMAC-SHA256 over
//! `IV || ciphertext` (encrypt-then-MAC). The encryption and
//! authentication subkeys are HKDF-SHA256-derived from a single 32-byte
//! master key the [`SignatureKeyProvider`] seam supplies; production reads
//! that key from the macOS Keychain (`crate::keychain`), tests supply a
//! synthetic one. A wrong or absent key, a truncated file, or a flipped
//! byte all fail honestly through [`SignatureStoreError`] — decrypting
//! garbage is never attempted silently.
//!
//! GPUI-free and pdfium-free; the pane only ever sees decrypted signatures
//! in memory.

use crate::pdf_signature::SavedSignature;
use aes::Aes256;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use cbc::{Decryptor, Encryptor};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where the master key comes from. The seam that keeps the Keychain
/// bridge (and its prompts) out of every unit test: tests install a
/// provider returning a fixed synthetic key, production installs the
/// Keychain-backed one.
pub trait SignatureKeyProvider: Send + Sync {
    /// The 32-byte master key. Implementations must never log it.
    fn master_key(&self) -> Result<[u8; 32], String>;
}

/// A fixed synthetic master key — the test stub for [`SignatureStore`].
pub struct SyntheticKeyProvider(pub [u8; 32]);

impl SignatureKeyProvider for SyntheticKeyProvider {
    fn master_key(&self) -> Result<[u8; 32], String> {
        Ok(self.0)
    }
}

/// The on-disk envelope's version byte. Bump only with a migration.
pub const ENVELOPE_VERSION: u8 = 1;
/// The magic the container file starts with, before the version byte.
pub const ENVELOPE_MAGIC: &[u8; 7] = b"OMNISIG";
/// Length prefixes in the envelope layout:
/// magic (7) + version (1) + iv (16) + ciphertext + mac (32).
pub const IV_LEN: usize = 16;
pub const MAC_LEN: usize = 32;

/// Why a store operation failed. Carries no key material, ever.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignatureStoreError {
    /// The key provider refused (Keychain unavailable, user denied, …).
    KeyUnavailable(String),
    /// Randomness failed; nothing was written.
    Entropy,
    /// Disk I/O: creating the directory, the atomic rename, …
    Io(String),
    /// The file is not an envelope at all (wrong magic/version), was
    /// truncated, or the MAC does not match: treat every variant as
    /// possible tampering or corruption, never as decryptable garbage.
    Corrupt,
    /// The decrypted payload is not the JSON document we wrote.
    Malformed,
}

impl fmt::Display for SignatureStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyUnavailable(reason) => {
                write!(f, "The signature key is unavailable: {reason}")
            }
            Self::Entropy => write!(f, "Cannot generate encryption randomness"),
            Self::Io(reason) => write!(f, "Cannot access the signature store: {reason}"),
            Self::Corrupt => write!(
                f,
                "The signature store is unreadable — it may be corrupt or tampered with"
            ),
            Self::Malformed => write!(f, "The signature store content is malformed"),
        }
    }
}

/// HKDF-SHA256 over the master key: one pull yields the AES key and the
/// HMAC key, domain-separated from any other use of the same secret.
fn split_keys(master: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let hk = Hkdf::<Sha256>::new(Some(b"omni-pane signatures v1"), master);
    let mut okm = [0u8; 64];
    // 64 output bytes from a SHA-256 HKDF never hits its length cap.
    hk.expand(b"enc|mac", &mut okm).expect("HKDF output length");
    let mut enc = [0u8; 32];
    let mut mac = [0u8; 32];
    enc.copy_from_slice(&okm[..32]);
    mac.copy_from_slice(&okm[32..]);
    (enc, mac)
}

/// Encrypt-then-MAC the plaintext into a full envelope:
/// `magic || version || iv || ciphertext || hmac`.
pub fn seal(plaintext: &[u8], master: &[u8; 32]) -> Result<Vec<u8>, SignatureStoreError> {
    let (enc_key, mac_key) = split_keys(master);
    let mut iv = [0u8; IV_LEN];
    getrandom::fill(&mut iv).map_err(|_| SignatureStoreError::Entropy)?;
    let cipher = Encryptor::<Aes256>::new_from_slices(&enc_key, &iv)
        .expect("HKDF yields exactly 32 key bytes");
    let ciphertext = cipher.encrypt_padded_vec_mut::<Pkcs7>(plaintext);
    let mut out =
        Vec::with_capacity(ENVELOPE_MAGIC.len() + 1 + IV_LEN + ciphertext.len() + MAC_LEN);
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.push(ENVELOPE_VERSION);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ciphertext);
    let mac = tag(&mac_key, &out);
    out.extend_from_slice(&mac);
    Ok(out)
}

/// Verify the HMAC and decrypt an envelope. Any length, magic, version or
/// MAC problem is [`SignatureStoreError::Corrupt`] — the ciphertext is
/// never fed to the cipher on a failed MAC.
pub fn open(envelope: &[u8], master: &[u8; 32]) -> Result<Vec<u8>, SignatureStoreError> {
    let header = ENVELOPE_MAGIC.len() + 1 + IV_LEN;
    if envelope.len() < header + MAC_LEN
        || &envelope[..ENVELOPE_MAGIC.len()] != ENVELOPE_MAGIC
        || envelope[ENVELOPE_MAGIC.len()] != ENVELOPE_VERSION
    {
        return Err(SignatureStoreError::Corrupt);
    }
    let body_end = envelope.len() - MAC_LEN;
    let (body, mac) = envelope.split_at(body_end);
    let (enc_key, mac_key) = split_keys(master);
    if !verify_tag(&mac_key, body, mac) {
        return Err(SignatureStoreError::Corrupt);
    }
    let iv = &body[ENVELOPE_MAGIC.len() + 1..ENVELOPE_MAGIC.len() + 1 + IV_LEN];
    let cipher = Decryptor::<Aes256>::new_from_slices(&enc_key, iv).expect("HKDF key length");
    cipher
        .decrypt_padded_vec_mut::<Pkcs7>(&body[header..])
        .map_err(|_| SignatureStoreError::Corrupt)
}

fn tag(mac_key: &[u8; 32], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(mac_key).expect("HMAC key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn verify_tag(mac_key: &[u8; 32], data: &[u8], expected: &[u8]) -> bool {
    if expected.len() != MAC_LEN {
        return false;
    }
    let actual = tag(mac_key, data);
    // Constant-time compare; the lengths are fixed so the branch is not
    // leaking anything meaningful, but the XOR walk is free.
    actual
        .iter()
        .zip(expected.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// The encrypted signature library over one directory. All reads decrypt;
/// all writes re-seal the whole container atomically (temp file, fsync,
/// rename) so a crash mid-save leaves the previous envelope intact.
pub struct SignatureStore {
    file: PathBuf,
    key_provider: Arc<dyn SignatureKeyProvider>,
}

const CONTAINER_FILE: &str = "signatures.omnisig";

impl SignatureStore {
    /// A store over `dir`, which is created (mode 0700) on first write.
    pub fn new(dir: &Path, key_provider: Arc<dyn SignatureKeyProvider>) -> Self {
        Self {
            file: dir.join(CONTAINER_FILE),
            key_provider,
        }
    }

    /// The container file path, for tests and honest diagnostics.
    pub fn container_path(&self) -> &Path {
        &self.file
    }

    fn key(&self) -> Result<[u8; 32], SignatureStoreError> {
        self.key_provider
            .master_key()
            .map_err(SignatureStoreError::KeyUnavailable)
    }

    /// Load every saved signature. A missing container is an empty
    /// library, not an error; anything unreadable surfaces honestly.
    pub fn load(&self) -> Result<Vec<SavedSignature>, SignatureStoreError> {
        let bytes = match fs::read(&self.file) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(SignatureStoreError::Io(err.to_string())),
        };
        let key = self.key()?;
        let plaintext = open(&bytes, &key)?;
        serde_json::from_slice(&plaintext).map_err(|_| SignatureStoreError::Malformed)
    }

    /// Replace the whole library with `signatures` (deletion is saving the
    /// list without the deleted entry). The write is atomic and the file
    /// never contains plaintext, not even transiently.
    pub fn save(&self, signatures: &[SavedSignature]) -> Result<(), SignatureStoreError> {
        let key = self.key()?;
        let plaintext =
            serde_json::to_vec(signatures).map_err(|_| SignatureStoreError::Malformed)?;
        let envelope = seal(&plaintext, &key)?;
        write_atomic(&self.file, &envelope)
    }

    /// Delete the container outright (the "remove everything" path). A
    /// missing file is already deleted.
    pub fn destroy(&self) -> Result<(), SignatureStoreError> {
        match fs::remove_file(&self.file) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(SignatureStoreError::Io(err.to_string())),
        }
    }
}

/// Write `bytes` so that either the old file or the whole new file is on
/// disk, never a torn one: unique temp sibling, fsync, rename. The temp
/// file carries 0600 — it holds the same ciphertext, but the store stays
/// user-only end to end.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), SignatureStoreError> {
    let dir = path
        .parent()
        .ok_or_else(|| SignatureStoreError::Io("The store path has no parent".into()))?;
    fs::create_dir_all(dir).map_err(|e| SignatureStoreError::Io(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| SignatureStoreError::Io(e.to_string()))?;
    }
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = dir.join(format!(
        ".{CONTAINER_FILE}-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let result = (|| -> Result<(), SignatureStoreError> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .map_err(|e| SignatureStoreError::Io(e.to_string()))?;
        file.write_all(bytes)
            .map_err(|e| SignatureStoreError::Io(e.to_string()))?;
        file.sync_all()
            .map_err(|e| SignatureStoreError::Io(e.to_string()))?;
        fs::rename(&temp, path).map_err(|e| SignatureStoreError::Io(e.to_string()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_signature::{SignatureContent, SignatureFont};

    fn store(dir: &Path) -> SignatureStore {
        SignatureStore::new(dir, Arc::new(SyntheticKeyProvider([0x2a; 32])))
    }

    fn ink_signature(name: &str) -> SavedSignature {
        SavedSignature::new(
            name.to_owned(),
            SignatureContent::Ink {
                strokes: vec![vec![(0.1, 0.5), (0.4, 0.2), (0.8, 0.6)]],
                aspect: 2.0,
            },
        )
    }

    fn typed_signature(name: &str) -> SavedSignature {
        SavedSignature::new(
            name.to_owned(),
            SignatureContent::Typed {
                text: "Gerson".to_owned(),
                font: SignatureFont::TimesItalic,
            },
        )
    }

    #[test]
    fn envelope_round_trips_and_hides_the_plaintext() {
        let plaintext = b"signature strokes nobody may read from disk";
        let key = [7u8; 32];
        let envelope = seal(plaintext, &key).unwrap();
        assert_ne!(&envelope[..], &plaintext[..]);
        assert!(
            plaintext
                .windows(4)
                .all(|w| !envelope.windows(4).any(|e| e == w)),
            "no plaintext byte-run appears verbatim in the envelope"
        );
        assert_eq!(open(&envelope, &key).unwrap(), plaintext);
        // A different key must not decrypt to anything usable.
        assert_eq!(
            open(&envelope, &[8u8; 32]),
            Err(SignatureStoreError::Corrupt)
        );
    }

    #[test]
    fn every_flipped_byte_and_truncation_is_rejected() {
        let key = [9u8; 32];
        let envelope = seal(b"payload", &key).unwrap();
        for i in 0..envelope.len() {
            let mut tampered = envelope.clone();
            tampered[i] ^= 0x01;
            assert_eq!(
                open(&tampered, &key),
                Err(SignatureStoreError::Corrupt),
                "flipping byte {i} must fail honestly"
            );
        }
        for cut in [0, 1, 8, 20, envelope.len() - 1] {
            assert_eq!(
                open(&envelope[..cut], &key),
                Err(SignatureStoreError::Corrupt),
                "truncation to {cut} bytes must fail honestly"
            );
        }
    }

    #[test]
    fn store_round_trips_list_and_deletes() {
        let dir = std::env::temp_dir().join(format!("omni-sig-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = store(&dir);
        // A missing container is an empty library.
        assert_eq!(s.load().unwrap(), Vec::new());

        let saved = vec![ink_signature("Initials"), typed_signature("Full name")];
        s.save(&saved).unwrap();
        let loaded = s.load().unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].name, "Initials");
        assert_eq!(loaded[0].content, saved[0].content);
        assert_eq!(loaded[1].content, saved[1].content);
        assert!(!loaded[0].id.is_empty());

        // "Deletion" persists: save the list without entry 0.
        let remaining = vec![loaded[1].clone()];
        s.save(&remaining).unwrap();
        assert_eq!(s.load().unwrap().len(), 1);
        assert_eq!(s.load().unwrap()[0].name, "Full name");

        // destroy() removes the container outright.
        s.destroy().unwrap();
        assert_eq!(s.load().unwrap(), Vec::new());
        assert!(s.destroy().is_ok(), "destroying twice stays honest");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_container_on_disk_is_never_plaintext() {
        let dir = std::env::temp_dir().join(format!("omni-sig-plain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = store(&dir);
        s.save(&[ink_signature("Secret ink")]).unwrap();
        let bytes = std::fs::read(s.container_path()).unwrap();
        let raw = String::from_utf8_lossy(&bytes).into_owned();
        for forbidden in ["Secret ink", "strokes", "SignatureContent", "Initials"] {
            assert!(
                !raw.contains(forbidden),
                "the container leaks plaintext: {forbidden}"
            );
        }
        assert_eq!(&bytes[..ENVELOPE_MAGIC.len()], &ENVELOPE_MAGIC[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_foreign_key_cannot_open_the_store() {
        let dir = std::env::temp_dir().join(format!("omni-sig-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        store(&dir).save(&[typed_signature("T")]).unwrap();
        let stranger = SignatureStore::new(&dir, Arc::new(SyntheticKeyProvider([1u8; 32])));
        assert_eq!(stranger.load(), Err(SignatureStoreError::Corrupt));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_failures_surface_without_writing() {
        let dir = std::env::temp_dir().join(format!("omni-sig-nok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        struct Denied;
        impl SignatureKeyProvider for Denied {
            fn master_key(&self) -> Result<[u8; 32], String> {
                Err("user denied access".into())
            }
        }
        let s = SignatureStore::new(&dir, Arc::new(Denied));
        assert_eq!(
            s.save(&[ink_signature("x")]),
            Err(SignatureStoreError::KeyUnavailable(
                "user denied access".into()
            ))
        );
        assert!(!dir.join(CONTAINER_FILE).exists(), "nothing was written");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
