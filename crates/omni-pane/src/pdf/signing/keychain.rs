//! macOS Keychain signing identities. The private key never leaves the
//! Keychain: macOS performs the signature and may ask the user first. Only
//! reached from the sign panel's own button.

#[cfg(target_os = "macos")]
pub(super) use macos::{Identity, list};

#[cfg(target_os = "macos")]
mod macos {
    use omni_core::pdf_signing::{KeyAlgorithm, Signer, common_name, key_algorithm};
    use security_framework::identity::SecIdentity;
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit, Reference, SearchResult};
    use security_framework::key::{Algorithm, SecKey};

    /// `errSecItemNotFound`.
    const NOT_FOUND: i32 = -25300;
    const UNAVAILABLE: &str = "The Keychain identity can't be used";

    #[derive(Clone)]
    pub(crate) struct Identity {
        pub(crate) label: String,
        identity: SecIdentity,
    }

    fn certificate(identity: &SecIdentity) -> Option<Vec<u8>> {
        Some(identity.certificate().ok()?.to_der())
    }

    pub(crate) fn list() -> Result<Vec<Identity>, String> {
        let found = ItemSearchOptions::new()
            .class(ItemClass::identity())
            .load_refs(true)
            .limit(Limit::All)
            .search();
        let found = match found {
            Ok(found) => found,
            Err(error) if error.code() == NOT_FOUND => Vec::new(),
            Err(_) => return Err("Cannot read the Keychain".into()),
        };
        Ok(found
            .into_iter()
            .filter_map(|result| {
                let SearchResult::Ref(Reference::Identity(identity)) = result else {
                    return None;
                };
                let der = certificate(&identity)?;
                key_algorithm(&der).ok()?;
                Some(Identity {
                    label: common_name(&der).unwrap_or_else(|| "Unnamed identity".into()),
                    identity,
                })
            })
            .collect())
    }

    pub(crate) struct KeychainSigner {
        certificates: Vec<Vec<u8>>,
        key: SecKey,
        algorithm: KeyAlgorithm,
    }

    impl Identity {
        pub(crate) fn signer(&self) -> Result<KeychainSigner, String> {
            let der = certificate(&self.identity).ok_or(UNAVAILABLE)?;
            Ok(KeychainSigner {
                algorithm: key_algorithm(&der)?,
                certificates: vec![der],
                key: self
                    .identity
                    .private_key()
                    .map_err(|_| UNAVAILABLE.to_owned())?,
            })
        }
    }

    impl Signer for KeychainSigner {
        fn certificates(&self) -> &[Vec<u8>] {
            &self.certificates
        }

        fn algorithm(&self) -> KeyAlgorithm {
            self.algorithm
        }

        fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String> {
            let algorithm = match self.algorithm {
                KeyAlgorithm::RsaSha256 => Algorithm::RSASignatureMessagePKCS1v15SHA256,
                KeyAlgorithm::EcdsaP256Sha256 => Algorithm::ECDSASignatureMessageX962SHA256,
                KeyAlgorithm::EcdsaP384Sha384 => Algorithm::ECDSASignatureMessageX962SHA384,
            };
            self.key
                .create_signature(algorithm, message)
                .map_err(|_| "The Keychain refused to sign".into())
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) use other::{Identity, list};

#[cfg(not(target_os = "macos"))]
mod other {
    use omni_core::pdf_signing::{KeyAlgorithm, Signer};

    #[derive(Clone)]
    pub(crate) struct Identity {
        pub(crate) label: String,
    }

    pub(crate) fn list() -> Result<Vec<Identity>, String> {
        Err("Keychain identities need macOS".into())
    }

    pub(crate) struct Unavailable;

    impl Identity {
        pub(crate) fn signer(&self) -> Result<Unavailable, String> {
            Err("Keychain identities need macOS".into())
        }
    }

    impl Signer for Unavailable {
        fn certificates(&self) -> &[Vec<u8>] {
            &[]
        }

        fn algorithm(&self) -> KeyAlgorithm {
            KeyAlgorithm::RsaSha256
        }

        fn sign(&self, _: &[u8]) -> Result<Vec<u8>, String> {
            Err("Keychain identities need macOS".into())
        }
    }
}
