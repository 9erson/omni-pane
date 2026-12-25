//! Runtime-only PDF security settings. No Debug or serialization for credentials.
use lopdf::{
    Document, EncryptionState, EncryptionVersion, LoadOptions, Object, Permissions,
    encryption::crypt_filters::{Aes256CryptFilter, CryptFilter},
};
use std::{collections::BTreeMap, sync::Arc};

pub struct PermissionPlan {
    open: String,
    owner: String,
    permissions: Permissions,
}

const INVALID: &str = "Cannot safely read this PDF for permission changes";
const WRITE: &str = "Cannot write PDF security settings";
const AUTH: &str = "Enter the current owner password to change permissions";

impl PermissionPlan {
    /// The five switches are printing, copying, annotations, assembly and forms.
    pub fn new(open: String, owner: String, allowed: [bool; 5]) -> Result<Self, &'static str> {
        let [print, copy, annotate, assemble, fill] = allowed;
        // ISO 32000-2 AES-256 passwords are SASLprep-normalized UTF-8.
        let open = normalize_password(&open)?;
        let owner = normalize_password(&owner)?;
        if owner.is_empty() && allowed != [true; 5] {
            return Err("Set an owner password to restrict permissions");
        }
        if !owner.is_empty() && owner == open {
            return Err("Use different open and owner passwords");
        }
        if annotate && !fill {
            return Err("PDF annotations also allow form filling");
        }
        let mut permissions = Permissions::COPYABLE_FOR_ACCESSIBILITY;
        permissions.set(
            Permissions::PRINTABLE | Permissions::PRINTABLE_IN_HIGH_QUALITY,
            print,
        );
        permissions.set(Permissions::COPYABLE, copy);
        permissions.set(Permissions::ANNOTABLE, annotate);
        permissions.set(Permissions::ASSEMBLABLE, assemble);
        permissions.set(Permissions::FILLABLE, fill);
        permissions.set(Permissions::MODIFIABLE, allowed == [true; 5]);
        Ok(Self {
            open,
            owner,
            permissions,
        })
    }

    /// Remove all protection: no new passwords, everything allowed.
    pub fn unlock() -> Self {
        Self {
            open: String::new(),
            owner: String::new(),
            permissions: Permissions::all(),
        }
    }

    /// Whether applying this plan leaves the document protected.
    pub fn protects(&self) -> bool {
        !self.open.is_empty() || !self.owner.is_empty()
    }

    pub fn open_password(&self) -> Option<&str> {
        (!self.open.is_empty()).then_some(&self.open)
    }

    /// Supply Some only when the source reader reports a protected PDF.
    /// Refuse disagreement between parsers instead of silently stripping protection.
    pub fn apply(
        &self,
        input: &[u8],
        current_owner: Option<&str>,
    ) -> Result<Vec<u8>, &'static str> {
        let mut doc = Document::load_mem(input).map_err(|_| INVALID)?;
        if (doc.is_encrypted() || doc.was_encrypted()) != current_owner.is_some() {
            return Err(AUTH);
        }
        let current_owner = current_owner.unwrap_or_default();
        if doc.is_encrypted() {
            if current_owner.is_empty() {
                return Err(AUTH);
            }
            doc.authenticate_owner_password(current_owner)
                .map_err(|_| AUTH)?;
            doc = Document::load_mem_with_options(input, LoadOptions::with_password(current_owner))
                .map_err(|_| INVALID)?;
        } else if let Some(state) = doc.encryption_state.as_ref() {
            // An empty user password makes lopdf open the document automatically.
            // Authenticate the owner against its security dictionary even then.
            let mut auth = Document::new();
            auth.trailer = doc.trailer.clone();
            let id = auth.add_object(state.encode().map_err(|_| INVALID)?);
            auth.trailer.set("Encrypt", id);
            if current_owner.is_empty() {
                return Err(AUTH);
            }
            auth.authenticate_owner_password(current_owner)
                .map_err(|_| AUTH)?;
        }
        doc.encryption_state = None;
        if doc.is_encrypted() || doc.get_pages().is_empty() {
            return Err(INVALID);
        }
        if !self.owner.is_empty() || !self.open.is_empty() {
            let mut key = [0u8; 32];
            getrandom::fill(&mut key).map_err(|_| WRITE)?;
            if !doc.trailer.has(b"ID") {
                let mut id = [0u8; 16];
                getrandom::fill(&mut id).map_err(|_| WRITE)?;
                let id = Object::string_literal(id.to_vec());
                doc.trailer.set("ID", vec![id.clone(), id]);
            }
            doc.version = "2.0".into();
            let filter: Arc<dyn CryptFilter> = Arc::new(Aes256CryptFilter);
            let state = EncryptionState::try_from(EncryptionVersion::V5 {
                encrypt_metadata: true,
                crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
                file_encryption_key: &key,
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: if self.owner.is_empty() {
                    &self.open
                } else {
                    &self.owner
                },
                user_password: &self.open,
                permissions: self.permissions,
            })
            .map_err(|_| WRITE)?;
            doc.encrypt(&state).map_err(|_| WRITE)?;
        }
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).map_err(|_| WRITE)?;
        Ok(bytes)
    }
}

const PASSWORD_RULE: &str = "Use passwords of up to 127 bytes without control characters";

/// SASLprep (RFC 4013), the form PDF 2.0 hashes. Readers must open with the
/// same bytes, so the normalized form is what gets stored.
pub fn normalize_password(password: &str) -> Result<String, &'static str> {
    let normalized = stringprep::saslprep(password).map_err(|_| PASSWORD_RULE)?;
    if normalized.len() > 127 || normalized.chars().any(char::is_control) {
        return Err(PASSWORD_RULE);
    }
    Ok(normalized.into_owned())
}

/// The Inspector's encryption and permission rows. The security dictionary
/// is stored in the clear, so a locked document reports too.
pub fn security_rows(input: &[u8]) -> Vec<(String, String)> {
    let unknown = || vec![("Encryption".into(), "Unknown".into())];
    let Ok(doc) = Document::load_mem(input) else {
        return unknown();
    };
    let dictionary = match doc.encryption_state.as_ref() {
        // lopdf opened an empty-user-password document and dropped /Encrypt.
        Some(state) => state.encode().ok(),
        None => doc
            .trailer
            .get(b"Encrypt")
            .ok()
            .and_then(|entry| doc.dereference(entry).ok())
            .and_then(|(_, object)| object.as_dict().ok().cloned()),
    };
    match dictionary {
        Some(dictionary) => restriction_rows(&dictionary),
        None if doc.is_encrypted() || doc.was_encrypted() => unknown(),
        None => permission_rows("None".into(), None),
    }
}

/// Whether the file's security settings let it be printed (#459).
pub fn allows_printing(input: &[u8]) -> bool {
    !security_rows(input).contains(&("Printing".into(), "Locked".into()))
}

fn restriction_rows(dictionary: &lopdf::Dictionary) -> Vec<(String, String)> {
    let number = |key: &[u8]| dictionary.get(key).and_then(Object::as_i64).ok();
    let version = number(b"V").unwrap_or(0);
    let bits = number(b"Length").unwrap_or(40);
    let method = dictionary
        .get(b"CF")
        .and_then(Object::as_dict)
        .and_then(|filters| filters.get(b"StdCF"))
        .and_then(Object::as_dict)
        .and_then(|filter| filter.get(b"CFM"))
        .and_then(Object::as_name)
        .ok();
    let level = match (version, method) {
        (5, _) => "AES 256-bit".to_owned(),
        (4, Some(b"AESV2")) => "AES 128-bit".to_owned(),
        (4, _) => "RC4 128-bit".to_owned(),
        (1, _) => "RC4 40-bit".to_owned(),
        (2 | 3, _) => format!("RC4 {bits}-bit"),
        _ => "Unrecognized".to_owned(),
    };
    permission_rows(level, number(b"P").map(|p| p as u32))
}

/// `flags` is the security dictionary's `/P`; `None` allows everything.
fn permission_rows(level: String, flags: Option<u32>) -> Vec<(String, String)> {
    let allowed = |bit: u32| flags.is_none_or(|p| p & (1 << (bit - 1)) != 0);
    let state = |on: bool| if on { "Allowed" } else { "Locked" }.to_owned();
    vec![
        ("Encryption".into(), level),
        ("Printing".into(), state(allowed(3))),
        ("Copying".into(), state(allowed(5))),
        ("Changing".into(), state(allowed(4))),
        ("Annotating".into(), state(allowed(6))),
        // Annotation rights include form filling.
        ("Form filling".into(), state(allowed(9) || allowed(6))),
        ("Assembly".into(), state(allowed(11) || allowed(4))),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let mut pdf = String::from("%PDF-1.7\n");
        let mut offsets = String::new();
        for (i, obj) in [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources <<>> /Contents 4 0 R >>",
            "<< /Length 12 >>\nstream\n(secret) Tj\nendstream",
        ]
        .iter()
        .enumerate()
        {
            offsets.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.push_str(&format!("{} 0 obj\n{obj}\nendobj\n", i + 1));
        }
        let xref = pdf.len();
        pdf.push_str(&format!("xref\n0 5\n0000000000 65535 f \n{offsets}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"));
        pdf.into_bytes()
    }

    #[test]
    fn printing_follows_the_files_own_permissions() {
        assert!(allows_printing(&fixture()));
        for print in [true, false] {
            let allowed = [print, true, true, true, true];
            let plan = PermissionPlan::new("reader".into(), "admin".into(), allowed).unwrap();
            let locked = plan.apply(&fixture(), None).unwrap();
            assert_eq!(allows_printing(&locked), print);
        }
    }

    #[test]
    fn pdf_permissions_round_trip() {
        let plan = PermissionPlan::new(
            "reader".into(),
            "owner".into(),
            [true, false, false, true, false],
        )
        .unwrap();
        let bytes = plan.apply(&fixture(), None).unwrap();
        assert!(!bytes.windows(6).any(|w| w == b"secret"));
        let doc = lopdf::Document::load_mem(&bytes).unwrap();
        assert!(doc.authenticate_password("wrong").is_err());
        assert!(doc.authenticate_password("").is_err());
        assert!(doc.authenticate_owner_password("reader").is_err());
        doc.authenticate_owner_password("owner").unwrap();
        let flags = doc
            .get_encrypted()
            .unwrap()
            .get(b"P")
            .unwrap()
            .as_i64()
            .unwrap();
        assert_eq!(flags & 0xd34, 0xc04);
        let doc =
            Document::load_mem_with_options(&bytes, LoadOptions::with_password("reader")).unwrap();
        assert!(doc.get_page_content((3, 0)).starts_with(b"(secret)"));
    }

    #[test]
    fn utf8_passwords_round_trip_normalized() {
        // "é" typed decomposed, a no-break space and non-Latin script.
        let typed = "Cafe\u{301}\u{a0}пароль";
        let plan = PermissionPlan::new(typed.into(), "所有者".into(), [true; 5]).unwrap();
        assert_eq!(plan.open_password(), Some("Café пароль"));
        let bytes = plan.apply(&fixture(), None).unwrap();
        let doc = Document::load_mem(&bytes).unwrap();
        doc.authenticate_password(typed).unwrap();
        doc.authenticate_owner_password("所有者").unwrap();
        assert!(doc.authenticate_password("Cafe пароль").is_err());
        let plain = PermissionPlan::unlock()
            .apply(&bytes, Some("所有者"))
            .unwrap();
        let doc = Document::load_mem(&plain).unwrap();
        assert!(!doc.is_encrypted() && !doc.was_encrypted());
        assert!(doc.get_page_content((3, 0)).starts_with(b"(secret)"));
    }

    #[test]
    fn pdf_permissions_reject_ambiguous_or_ineffective_settings() {
        for (open, owner, allowed) in [
            ("reader", "", [false; 5]),
            ("same", "same", [false; 5]),
            ("a\0b", "admin", [true; 5]),
            ("", "owner", [true, true, true, true, false]),
        ] {
            assert!(PermissionPlan::new(open.into(), owner.into(), allowed).is_err());
        }
        assert!(PermissionPlan::new("x".repeat(128), String::new(), [true; 5]).is_err());
        assert!(PermissionPlan::new("é".repeat(64), String::new(), [true; 5]).is_err());
        assert!(PermissionPlan::new("é".repeat(63), String::new(), [true; 5]).is_ok());
    }

    #[test]
    fn pdf_permissions_owner_only_can_be_rekeyed_and_cleared() {
        let restrict = PermissionPlan::new(String::new(), "owner".into(), [false; 5]).unwrap();
        let bytes = restrict.apply(&fixture(), None).unwrap();
        let doc = Document::load_mem(&bytes).unwrap();
        assert_eq!(doc.get_pages().len(), 1);
        assert!(doc.was_encrypted());
        let change = PermissionPlan::new("new".into(), String::new(), [true; 5]).unwrap();
        assert!(change.apply(&bytes, None).is_err());
        assert!(change.apply(&bytes, Some("wrong")).is_err());
        assert!(change.apply(&fixture(), Some("owner")).is_err());
        let updated = change.apply(&bytes, Some("owner")).unwrap();
        let clear = PermissionPlan::new(String::new(), String::new(), [true; 5]).unwrap();
        assert!(clear.apply(&updated, Some("owner")).is_err());
        let plain = clear.apply(&updated, Some("new")).unwrap();
        let doc = Document::load_mem(&plain).unwrap();
        assert!(!doc.is_encrypted() && !doc.was_encrypted());
        assert_eq!(doc.get_pages().len(), 1);
    }
}
