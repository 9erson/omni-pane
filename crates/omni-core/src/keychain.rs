//! The macOS Keychain bridge (#444): a 32-byte master key held as a
//! generic-password item, created on first use and read through the
//! Security framework's C API directly — no extra crate, and the secret
//! stays inside the Keychain's protection (available after first unlock,
//! this device only, never synced).
//!
//! This is the production [`crate::signature_store::SignatureKeyProvider`]
//! behind the seam; tests use the synthetic provider instead, so CI never
//! touches the Keychain. The key itself is never logged and never leaves
//! this module except through the trait method.

use crate::signature_store::SignatureKeyProvider;
use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType, kCFBooleanTrue};
use std::ffi::c_void;
use std::ptr::NonNull;

/// The Keychain service and account identifying our master key.
const SERVICE: &str = "Omni Pane signatures";
const ACCOUNT: &str = "master-key";
const KEY_LEN: usize = 32;

// Security.framework surface, declared directly. The `kSec*` constants are
// exported CFStringRef globals.
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: CFStringRef;
    static kSecClassGenericPassword: CFStringRef;
    static kSecAttrService: CFStringRef;
    static kSecAttrAccount: CFStringRef;
    static kSecValueData: CFStringRef;
    static kSecReturnData: CFStringRef;
    static kSecAttrAccessible: CFStringRef;
    static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFStringRef;

    fn SecItemAdd(attributes: *const c_void, result: *mut *const c_void) -> i32;
    fn SecItemCopyMatching(query: *const c_void, result: *mut *const c_void) -> i32;
    fn SecItemDelete(query: *const c_void) -> i32;
}

type CFStringRef = *const CFString;

/// `errSecItemNotFound` — the only non-error "it's not there yet" result.
const ERR_ITEM_NOT_FOUND: i32 = -25300;

/// The Keychain-backed master-key provider.
pub struct KeychainSignatureKeyProvider;

impl SignatureKeyProvider for KeychainSignatureKeyProvider {
    fn master_key(&self) -> Result<[u8; KEY_LEN], String> {
        read_or_create_key()
    }
}

fn cf_ref(raw: CFStringRef) -> &'static CFType {
    unsafe { raw.as_ref() }
        .expect("Security framework constants are valid CFStrings")
        .as_ref()
}

/// Assemble one Security-framework query/attribute dictionary.
fn sec_dict(entries: &[(CFStringRef, &CFType)]) -> CFRetained<CFDictionary<CFType, CFType>> {
    let keys: Vec<&CFType> = entries.iter().map(|(k, _)| cf_ref(*k)).collect();
    let values: Vec<&CFType> = entries.iter().map(|(_, v)| *v).collect();
    CFDictionary::from_slices(&keys, &values)
}

fn query_ptr(dict: &CFDictionary<CFType, CFType>) -> *const c_void {
    dict as *const _ as *const c_void
}

/// Read the stored key, or create (and store) a fresh random one on first
/// use. Two simultaneous first-uses can both add; the loser of the add
/// re-reads, so both sides converge on the one stored key.
fn read_or_create_key() -> Result<[u8; KEY_LEN], String> {
    if let Some(key) = read_key()? {
        return Ok(key);
    }
    let mut key = [0u8; KEY_LEN];
    getrandom::fill(&mut key).map_err(|_| "Cannot generate the signature key".to_owned())?;
    match add_key(&key) {
        Ok(()) => Ok(key),
        Err(status) => match read_key()? {
            // Our add lost a race with another first-use: the stored item
            // is the key everyone converges on.
            Some(existing) => Ok(existing),
            None => Err(format!(
                "Cannot store the signature key (OS error {status})"
            )),
        },
    }
}

fn read_key() -> Result<Option<[u8; KEY_LEN]>, String> {
    let service = CFString::from_str(SERVICE);
    let account = CFString::from_str(ACCOUNT);
    let query = sec_dict(&[
        (
            unsafe { kSecClass },
            cf_ref(unsafe { kSecClassGenericPassword }),
        ),
        (unsafe { kSecAttrService }, service.as_ref()),
        (unsafe { kSecAttrAccount }, account.as_ref()),
        (
            unsafe { kSecReturnData },
            unsafe { kCFBooleanTrue }.expect("kCFBooleanTrue").as_ref(),
        ),
    ]);
    let mut result: *const c_void = std::ptr::null();
    let status = unsafe { SecItemCopyMatching(query_ptr(&query), &mut result) };
    if status == ERR_ITEM_NOT_FOUND {
        return Ok(None);
    }
    if status != 0 {
        return Err(format!("Keychain read failed (OS error {status})"));
    }
    let data = unsafe { CFRetained::from_raw(NonNull::new_unchecked(result as *mut CFData)) };
    let bytes = data.to_vec();
    if bytes.len() != KEY_LEN {
        return Err("The stored signature key has the wrong length".to_owned());
    }
    let mut key = [0u8; KEY_LEN];
    key.copy_from_slice(&bytes);
    Ok(Some(key))
}

fn add_key(key: &[u8; KEY_LEN]) -> Result<(), i32> {
    let service = CFString::from_str(SERVICE);
    let account = CFString::from_str(ACCOUNT);
    let data = CFData::from_bytes(key);
    let query = sec_dict(&[
        (
            unsafe { kSecClass },
            cf_ref(unsafe { kSecClassGenericPassword }),
        ),
        (unsafe { kSecAttrService }, service.as_ref()),
        (unsafe { kSecAttrAccount }, account.as_ref()),
        (unsafe { kSecValueData }, data.as_ref()),
        (
            unsafe { kSecAttrAccessible },
            cf_ref(unsafe { kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly }),
        ),
    ]);
    let status = unsafe { SecItemAdd(query_ptr(&query), std::ptr::null_mut()) };
    if status == 0 { Ok(()) } else { Err(status) }
}

/// Remove the master key (the "forget my saved signatures" path). The
/// encrypted container alone is useless without it. `Ok(false)` when no
/// key existed.
pub fn delete_master_key() -> Result<bool, String> {
    let service = CFString::from_str(SERVICE);
    let account = CFString::from_str(ACCOUNT);
    let query = sec_dict(&[
        (
            unsafe { kSecClass },
            cf_ref(unsafe { kSecClassGenericPassword }),
        ),
        (unsafe { kSecAttrService }, service.as_ref()),
        (unsafe { kSecAttrAccount }, account.as_ref()),
    ]);
    let status = unsafe { SecItemDelete(query_ptr(&query)) };
    if status == 0 {
        Ok(true)
    } else if status == ERR_ITEM_NOT_FOUND {
        Ok(false)
    } else {
        Err(format!("Keychain delete failed (OS error {status})"))
    }
}
