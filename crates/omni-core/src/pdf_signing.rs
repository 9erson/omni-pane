//! Cryptographic PDF signatures (#598): an incremental `/Sig` update with a
//! detached CMS signature, and offline verification of what a file carries.
//! Nothing here touches the network or the Keychain: a [`Signer`] supplies
//! the private-key operation and a [`Transport`] the optional timestamp
//! exchange. No type holding key material is `Debug` or serializable.

mod cms;
mod document;
mod revision;

use p12_keystore::KeyStore;
use ring::{rand::SystemRandom, signature};
use std::time::SystemTime;

#[cfg(test)]
pub use cms::{timestamp_reply, tsa_token};
#[cfg(test)]
pub use document::{SignOptions, VisibleSignature, sign, signed_parts, verify};
#[cfg(not(test))]
pub use document::{SignOptions, VisibleSignature, sign, verify};

/// The private key algorithms this can sign with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAlgorithm {
    RsaSha256,
    EcdsaP256Sha256,
    EcdsaP384Sha384,
}

/// A signing identity: its certificates and the private-key operation.
pub trait Signer {
    /// DER certificates, the signing certificate first.
    fn certificates(&self) -> &[Vec<u8>];
    fn algorithm(&self) -> KeyAlgorithm;
    /// Hash `message` as the algorithm says and sign it.
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String>;
}

/// Sends a DER timestamp request to the authority the user chose and
/// returns its DER reply.
pub type Transport<'a> = dyn Fn(&[u8]) -> Result<Vec<u8>, String> + 'a;

/// The signing algorithm a certificate's public key calls for.
pub fn key_algorithm(certificate: &[u8]) -> Result<KeyAlgorithm, String> {
    cms::key_algorithm(certificate)
}

/// The certificate's common name, or its whole subject.
pub fn common_name(certificate: &[u8]) -> Option<String> {
    cms::common_name(certificate)
}

/// A signing identity from a PKCS#12 (`.p12`/`.pfx`) file.
pub struct Pkcs12Signer {
    key: Vec<u8>,
    certificates: Vec<Vec<u8>>,
    algorithm: KeyAlgorithm,
}

const BAD_KEY: &str =
    "This certificate's private key can't be used (RSA 2048 bits or more, or ECDSA P-256 or P-384)";

impl Pkcs12Signer {
    pub fn open(data: &[u8], passphrase: &str) -> Result<Self, String> {
        // The parser's own errors can quote file contents; keep them out.
        let store = KeyStore::from_pkcs12(data, passphrase)
            .map_err(|_| "Cannot open the certificate file · check the passphrase".to_owned())?;
        let (_, entry) = store
            .private_key_chain()
            .ok_or("The file holds no private key with a certificate")?;
        let certificates: Vec<Vec<u8>> =
            entry.chain().iter().map(|c| c.as_der().to_vec()).collect();
        let leaf = certificates
            .first()
            .ok_or("The file holds no certificate")?;
        let algorithm = cms::key_algorithm(leaf)?;
        let signer = Self {
            key: entry.key().to_vec(),
            certificates,
            algorithm,
        };
        signer.sign(b"")?;
        Ok(signer)
    }
}

impl Signer for Pkcs12Signer {
    fn certificates(&self) -> &[Vec<u8>] {
        &self.certificates
    }

    fn algorithm(&self) -> KeyAlgorithm {
        self.algorithm
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        let random = SystemRandom::new();
        let fail = |_| BAD_KEY.to_owned();
        let ecdsa = |alg| {
            signature::EcdsaKeyPair::from_pkcs8(alg, &self.key, &random)
                .map_err(|_| BAD_KEY.to_owned())?
                .sign(&random, message)
                .map(|s| s.as_ref().to_vec())
                .map_err(|_| BAD_KEY.to_owned())
        };
        match self.algorithm {
            KeyAlgorithm::RsaSha256 => {
                let pair =
                    signature::RsaKeyPair::from_pkcs8(&self.key).map_err(|_| BAD_KEY.to_owned())?;
                let mut out = vec![0; pair.public().modulus_len()];
                pair.sign(&signature::RSA_PKCS1_SHA256, &random, message, &mut out)
                    .map_err(fail)?;
                Ok(out)
            }
            KeyAlgorithm::EcdsaP256Sha256 => ecdsa(&signature::ECDSA_P256_SHA256_ASN1_SIGNING),
            KeyAlgorithm::EcdsaP384Sha384 => ecdsa(&signature::ECDSA_P384_SHA384_ASN1_SIGNING),
        }
    }
}

/// Whether the signed bytes are still what was signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Integrity {
    /// The signature covers the whole file and checks out.
    Intact,
    /// Checks out, and later valid signatures cover what was added since.
    SignedAgainSince,
    /// Checks out for its revision; content changed before a later signing.
    ChangedThenSigned,
    /// Checks out for its revision, but the file was added to afterwards.
    ChangedSince,
    /// The signed bytes or the signature were altered.
    Tampered,
    /// The signature can't be checked at all.
    Unreadable(String),
}

impl Integrity {
    pub fn label(&self) -> String {
        match self {
            Self::Intact => "Valid · document unchanged since signing".into(),
            Self::SignedAgainSince => "Valid for its revision · changed by a later signing".into(),
            Self::ChangedThenSigned => {
                "Valid for its revision · content changed afterwards, then signed again".into()
            }
            Self::ChangedSince => "Modified · content was added after signing".into(),
            Self::Tampered => "Invalid · the document was altered".into(),
            Self::Unreadable(reason) => format!("Cannot verify · {reason}"),
        }
    }
}

/// One signature, as the Inspector shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureReport {
    pub signer: String,
    pub signed_at: String,
    pub integrity: Integrity,
    /// Validity dates and issuer, judged offline.
    pub certificate: String,
    pub timestamp: Option<String>,
    pub reason: String,
    pub location: String,
}

/// The Inspector rows for a file's signatures; empty when it has none.
pub fn signature_rows(input: &[u8], now: SystemTime) -> Vec<(String, String)> {
    let reports = verify(input, now);
    let count = reports.len();
    let mut rows = Vec::new();
    for (index, report) in reports.into_iter().enumerate() {
        if count > 1 {
            rows.push(("Signature".into(), format!("{} of {count}", index + 1)));
        }
        rows.push(("Signed by".into(), report.signer));
        rows.push(("Signed at".into(), report.signed_at));
        rows.push(("Integrity".into(), report.integrity.label()));
        rows.push(("Certificate".into(), report.certificate));
        for (label, value) in [
            ("Timestamp", report.timestamp.unwrap_or_default()),
            ("Reason", report.reason),
            ("Location", report.location),
        ] {
            if !value.is_empty() {
                rows.push((label.into(), value));
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests;
