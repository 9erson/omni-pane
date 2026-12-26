//! The CMS (PKCS#7) detached signature, its verification and the RFC 3161
//! timestamp messages.

use super::{KeyAlgorithm, Signer, Transport};
use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::{CmsVersion, ContentInfo};
use cms::signed_data::{
    CertificateSet, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo, SignerInfos,
};
use der::asn1::{Any, ObjectIdentifier as Oid, OctetString, SetOfVec};
use der::{DateTime, Decode, Encode, Header, Reader, SliceReader, Tag, Tagged};
use ring::{digest, signature};
use std::time::SystemTime;
use x509_cert::{Certificate, attr::Attribute, spki::AlgorithmIdentifierOwned};

const DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.1");
const SIGNED_DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.2");
const CONTENT_TYPE: Oid = Oid::new_unwrap("1.2.840.113549.1.9.3");
const MESSAGE_DIGEST: Oid = Oid::new_unwrap("1.2.840.113549.1.9.4");
const SIGNING_TIME: Oid = Oid::new_unwrap("1.2.840.113549.1.9.5");
const SIGNING_CERTIFICATE_V2: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.47");
const TIMESTAMP_TOKEN: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.14");
const TST_INFO: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.1.4");
const SHA1: Oid = Oid::new_unwrap("1.3.14.3.2.26");
const SHA256: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.1");
const SHA384: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.2");
const SHA512: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.3");
const RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.1");
const RSA_PSS: Oid = Oid::new_unwrap("1.2.840.113549.1.1.10");
const RSA_SHA256: Oid = Oid::new_unwrap("1.2.840.113549.1.1.11");
const EC: Oid = Oid::new_unwrap("1.2.840.10045.2.1");
const P256: Oid = Oid::new_unwrap("1.2.840.10045.3.1.7");
const P384: Oid = Oid::new_unwrap("1.3.132.0.34");
const ECDSA_SHA256: Oid = Oid::new_unwrap("1.2.840.10045.4.3.2");
const ECDSA_SHA384: Oid = Oid::new_unwrap("1.2.840.10045.4.3.3");

const BUILD: &str = "Cannot build the signature";
const PARSE: &str = "the signature data is malformed";

fn certificate(der: &[u8]) -> Result<Certificate, String> {
    Certificate::from_der(der).map_err(|_| "Cannot read the certificate".to_owned())
}

/// The signing algorithm a certificate's public key calls for.
pub fn key_algorithm(der: &[u8]) -> Result<KeyAlgorithm, String> {
    let spki = certificate(der)?.tbs_certificate.subject_public_key_info;
    let curve = spki
        .algorithm
        .parameters
        .as_ref()
        .and_then(|p| p.decode_as::<Oid>().ok());
    match (spki.algorithm.oid, curve) {
        (RSA, _) if rsa_bits(spki.subject_public_key.raw_bytes()) >= 2048 => {
            Ok(KeyAlgorithm::RsaSha256)
        }
        (EC, Some(P256)) => Ok(KeyAlgorithm::EcdsaP256Sha256),
        (EC, Some(P384)) => Ok(KeyAlgorithm::EcdsaP384Sha384),
        _ => {
            Err("This certificate's key can't sign (RSA 2048 bits or more, P-256 or P-384)".into())
        }
    }
}

/// The modulus length of a DER `RSAPublicKey`, or 0 if unreadable. A
/// Keychain will sign with keys too short to be worth anything.
fn rsa_bits(key: &[u8]) -> usize {
    let Some(modulus) = values(key).ok().and_then(|v| v.into_iter().next()) else {
        return 0;
    };
    let bytes = modulus.value();
    let bytes = &bytes[bytes.iter().take_while(|&&b| b == 0).count()..];
    bytes
        .first()
        .map_or(0, |b| bytes.len() * 8 - b.leading_zeros() as usize)
}

/// The certificate's common name, or its whole subject.
pub fn common_name(der: &[u8]) -> Option<String> {
    name(&certificate(der).ok()?.tbs_certificate.subject)
}

fn name(subject: &x509_cert::name::Name) -> Option<String> {
    const CN: Oid = Oid::new_unwrap("2.5.4.3");
    subject
        .0
        .iter()
        .flat_map(|rdn| rdn.0.iter())
        .find(|pair| pair.oid == CN)
        .map(|pair| {
            let bytes = pair.value.value();
            // BMPString is UTF-16; the other string types are UTF-8 or ASCII.
            if pair.value.tag() == Tag::BmpString {
                let units: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|b| u16::from_be_bytes([b[0], b[1]]))
                    .collect();
                String::from_utf16_lossy(&units)
            } else {
                String::from_utf8_lossy(bytes).into_owned()
            }
        })
        .or_else(|| Some(subject.to_string()).filter(|s| !s.is_empty()))
}

/// Tag, definite length and content.
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let length = content.len().to_be_bytes();
    let length = &length[length.iter().take_while(|&&b| b == 0).count()..];
    if content.len() < 128 {
        out.push(content.len() as u8);
    } else {
        out.push(0x80 | length.len() as u8);
        out.extend_from_slice(length);
    }
    out.extend_from_slice(content);
    out
}

fn sequence(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn any(der: &[u8]) -> Result<Any, String> {
    Any::from_der(der).map_err(|_| BUILD.to_owned())
}

fn attribute(oid: Oid, value: Any) -> Result<Attribute, String> {
    let mut values = SetOfVec::new();
    values.insert(value).map_err(|_| BUILD.to_owned())?;
    Ok(Attribute { oid, values })
}

fn algorithm(oid: Oid, null: bool) -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned {
        oid,
        parameters: null.then(|| Any::from(der::AnyRef::NULL)),
    }
}

fn hasher(oid: Oid) -> Option<&'static digest::Algorithm> {
    match oid {
        SHA1 => Some(&digest::SHA1_FOR_LEGACY_USE_ONLY),
        SHA256 => Some(&digest::SHA256),
        SHA384 => Some(&digest::SHA384),
        SHA512 => Some(&digest::SHA512),
        _ => None,
    }
}

/// A detached signature over `content`, timestamped when `tsa` is given.
pub(super) fn sign(
    signer: &dyn Signer,
    content: &[u8],
    time: SystemTime,
    tsa: Option<&Transport<'_>>,
) -> Result<Vec<u8>, String> {
    let fail = |_| BUILD.to_owned();
    let leaf_der = signer.certificates().first().ok_or(BUILD)?;
    let leaf = certificate(leaf_der)?;
    let (digest_oid, signature_algorithm) = match signer.algorithm() {
        KeyAlgorithm::RsaSha256 => (SHA256, algorithm(RSA_SHA256, true)),
        KeyAlgorithm::EcdsaP256Sha256 => (SHA256, algorithm(ECDSA_SHA256, false)),
        KeyAlgorithm::EcdsaP384Sha384 => (SHA384, algorithm(ECDSA_SHA384, false)),
    };
    let digest_of = |data: &[u8]| digest::digest(hasher(digest_oid).unwrap(), data);
    let octets = |bytes: &[u8]| any(&tlv(0x04, bytes));
    let time = der::asn1::UtcTime::from_system_time(time).map_err(fail)?;
    // ESSCertIDv2 with the default SHA-256 hash.
    let cert_hash = digest::digest(&digest::SHA256, leaf_der);
    let ess = sequence(&[sequence(&[sequence(&[tlv(0x04, cert_hash.as_ref())])])]);
    let mut attrs = SetOfVec::new();
    for attr in [
        attribute(CONTENT_TYPE, any(&DATA.to_der().map_err(fail)?)?)?,
        attribute(MESSAGE_DIGEST, octets(digest_of(content).as_ref())?)?,
        attribute(SIGNING_TIME, any(&time.to_der().map_err(fail)?)?)?,
        attribute(SIGNING_CERTIFICATE_V2, any(&ess)?)?,
    ] {
        attrs.insert(attr).map_err(fail)?;
    }
    let signed = signer.sign(&attrs.to_der().map_err(fail)?)?;
    let unsigned_attrs = match tsa {
        Some(transport) => {
            let token = request_token(transport, &signed)?;
            let mut set = SetOfVec::new();
            set.insert(attribute(TIMESTAMP_TOKEN, any(&token)?)?)
                .map_err(fail)?;
            Some(set)
        }
        None => None,
    };
    let info = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: leaf.tbs_certificate.issuer.clone(),
            serial_number: leaf.tbs_certificate.serial_number.clone(),
        }),
        digest_alg: algorithm(digest_oid, false),
        signed_attrs: Some(attrs),
        signature_algorithm,
        signature: OctetString::new(signed).map_err(fail)?,
        unsigned_attrs,
    };
    encode(
        signer.certificates(),
        digest_oid,
        EncapsulatedContentInfo {
            econtent_type: DATA,
            econtent: None,
        },
        info,
        CmsVersion::V1,
    )
}

fn encode(
    certificates: &[Vec<u8>],
    digest_oid: Oid,
    encap_content_info: EncapsulatedContentInfo,
    info: SignerInfo,
    version: CmsVersion,
) -> Result<Vec<u8>, String> {
    let fail = |_| BUILD.to_owned();
    let mut set = SetOfVec::new();
    for der in certificates {
        set.insert(CertificateChoices::Certificate(certificate(der)?))
            .map_err(fail)?;
    }
    let mut digests = SetOfVec::new();
    digests.insert(algorithm(digest_oid, false)).map_err(fail)?;
    let mut infos = SetOfVec::new();
    infos.insert(info).map_err(fail)?;
    let data = SignedData {
        version,
        digest_algorithms: digests,
        encap_content_info,
        certificates: Some(CertificateSet(set)),
        crls: None,
        signer_infos: SignerInfos(infos),
    };
    ContentInfo {
        content_type: SIGNED_DATA,
        content: Any::encode_from(&data).map_err(fail)?,
    }
    .to_der()
    .map_err(fail)
}

/// What a signature says about itself, and whether it holds.
pub(super) struct Checked {
    pub certificate: Certificate,
    pub signing_time: Option<DateTime>,
    pub timestamp: Option<String>,
    /// The signature covers exactly this content.
    pub holds: bool,
}

/// The one DER value at the front of `bytes`, ignoring padding after it.
pub(super) fn first_value(bytes: &[u8]) -> Result<&[u8], String> {
    let mut reader = SliceReader::new(bytes).map_err(|_| PARSE.to_owned())?;
    let header = Header::decode(&mut reader).map_err(|_| PARSE.to_owned())?;
    let total = usize::try_from(reader.position())
        .ok()
        .zip(usize::try_from(header.length).ok())
        .and_then(|(head, body)| head.checked_add(body));
    total
        .and_then(|total| bytes.get(..total))
        .ok_or_else(|| PARSE.to_owned())
}

fn signed_data(cms: &[u8]) -> Result<SignedData, String> {
    let info = ContentInfo::from_der(first_value(cms)?).map_err(|_| PARSE.to_owned())?;
    if info.content_type != SIGNED_DATA {
        return Err(PARSE.into());
    }
    info.content.decode_as().map_err(|_| PARSE.to_owned())
}

fn value_of<'a>(attrs: &'a SetOfVec<Attribute>, oid: Oid) -> Option<&'a Any> {
    attrs
        .iter()
        .find(|a| a.oid == oid)
        .and_then(|a| a.values.iter().next())
}

fn key_holds(cert: &Certificate, info: &SignerInfo, message: &[u8]) -> Result<bool, String> {
    let spki = &cert.tbs_certificate.subject_public_key_info;
    let key = spki.subject_public_key.raw_bytes();
    let digest = info.digest_alg.oid;
    let pss = info.signature_algorithm.oid == RSA_PSS;
    let curve = spki
        .algorithm
        .parameters
        .as_ref()
        .and_then(|p| p.decode_as::<Oid>().ok());
    let algorithm: &dyn signature::VerificationAlgorithm = match (spki.algorithm.oid, curve) {
        (RSA | RSA_PSS, _) => match (digest, pss) {
            // 1024-bit keys still appear in older signed files.
            (SHA1, false) => &signature::RSA_PKCS1_1024_8192_SHA1_FOR_LEGACY_USE_ONLY,
            (SHA256, false) => &signature::RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY,
            (SHA384, false) => &signature::RSA_PKCS1_2048_8192_SHA384,
            (SHA512, false) => &signature::RSA_PKCS1_1024_8192_SHA512_FOR_LEGACY_USE_ONLY,
            (SHA256, true) => &signature::RSA_PSS_2048_8192_SHA256,
            (SHA384, true) => &signature::RSA_PSS_2048_8192_SHA384,
            (SHA512, true) => &signature::RSA_PSS_2048_8192_SHA512,
            _ => return Err("its algorithm isn't supported".into()),
        },
        (EC, Some(P256)) if digest == SHA256 => &signature::ECDSA_P256_SHA256_ASN1,
        (EC, Some(P256)) if digest == SHA384 => &signature::ECDSA_P256_SHA384_ASN1,
        (EC, Some(P384)) if digest == SHA256 => &signature::ECDSA_P384_SHA256_ASN1,
        (EC, Some(P384)) if digest == SHA384 => &signature::ECDSA_P384_SHA384_ASN1,
        _ => return Err("its algorithm isn't supported".into()),
    };
    Ok(signature::UnparsedPublicKey::new(algorithm, key)
        .verify(message, info.signature.as_bytes())
        .is_ok())
}

/// Check the first signer of `cms` against `content`.
fn check_signer(data: &SignedData, content: &[u8]) -> Result<(Checked, SignerInfo), String> {
    let info = data.signer_infos.0.iter().next().ok_or(PARSE)?;
    let certificate = data
        .certificates
        .iter()
        .flat_map(|set| set.0.iter())
        .find_map(|choice| match (choice, &info.sid) {
            (CertificateChoices::Certificate(c), SignerIdentifier::IssuerAndSerialNumber(id))
                if c.tbs_certificate.serial_number == id.serial_number
                    && c.tbs_certificate.issuer == id.issuer =>
            {
                Some(c.clone())
            }
            (CertificateChoices::Certificate(c), SignerIdentifier::SubjectKeyIdentifier(id)) => c
                .tbs_certificate
                .get::<x509_cert::ext::pkix::SubjectKeyIdentifier>()
                .ok()
                .flatten()
                .filter(|(_, ski)| ski == id)
                .map(|_| c.clone()),
            _ => None,
        })
        .ok_or("the signer's certificate is missing")?;
    let hash = hasher(info.digest_alg.oid).ok_or("its algorithm isn't supported")?;
    let mut signing_time = None;
    let holds = match &info.signed_attrs {
        Some(attrs) => {
            signing_time = value_of(attrs, SIGNING_TIME).and_then(|value| {
                value
                    .decode_as::<der::asn1::UtcTime>()
                    .map(|t| t.to_date_time())
                    .or_else(|_| {
                        value
                            .decode_as::<der::asn1::GeneralizedTime>()
                            .map(|t| t.to_date_time())
                    })
                    .ok()
            });
            let digest_matches = value_of(attrs, MESSAGE_DIGEST)
                .is_some_and(|value| value.value() == digest::digest(hash, content).as_ref());
            let message = attrs.to_der().map_err(|_| PARSE.to_owned())?;
            digest_matches && key_holds(&certificate, info, &message)?
        }
        None => key_holds(&certificate, info, content)?,
    };
    Ok((
        Checked {
            certificate,
            signing_time,
            timestamp: None,
            holds,
        },
        info.clone(),
    ))
}

/// Check a detached signature over `content`.
pub(super) fn check(cms: &[u8], content: &[u8]) -> Result<Checked, String> {
    let data = signed_data(cms)?;
    let (mut checked, info) = check_signer(&data, content)?;
    checked.timestamp = info
        .unsigned_attrs
        .as_ref()
        .and_then(|attrs| value_of(attrs, TIMESTAMP_TOKEN))
        .map(|token| {
            token
                .to_der()
                .ok()
                .and_then(|token| token_info(&token, info.signature.as_bytes()).ok())
                .map(|info| info.time)
                .map_or_else(
                    || "Invalid · the timestamp doesn't match this signature".into(),
                    |time| format!("{time} (authority's certificate not checked)"),
                )
        });
    Ok(checked)
}

struct TstInfo {
    imprint: Vec<u8>,
    time: String,
    nonce: Option<Vec<u8>>,
}

fn values(der: &[u8]) -> Result<Vec<Any>, String> {
    Vec::<Any>::from_der(der).map_err(|_| PARSE.to_owned())
}

/// The token's time and nonce, once its signature and imprint check out.
fn token_info(token: &[u8], signature: &[u8]) -> Result<TstInfo, String> {
    let data = signed_data(token)?;
    if data.encap_content_info.econtent_type != TST_INFO {
        return Err(PARSE.into());
    }
    let content = data.encap_content_info.econtent.as_ref().ok_or(PARSE)?;
    let content = content.value();
    if !check_signer(&data, content)?.0.holds {
        return Err("the timestamp's signature is invalid".into());
    }
    let fields = values(content)?;
    let imprint = fields
        .get(2)
        .and_then(|f| f.to_der().ok())
        .and_then(|der| values(&der).ok())
        .ok_or(PARSE)?;
    let hash = imprint
        .first()
        .and_then(|a| a.to_der().ok())
        .and_then(|der| AlgorithmIdentifierOwned::from_der(&der).ok())
        .and_then(|a| hasher(a.oid))
        .ok_or(PARSE)?;
    let stamped = imprint.get(1).ok_or(PARSE)?.value().to_vec();
    if stamped != digest::digest(hash, signature).as_ref() {
        return Err("the timestamp covers something else".into());
    }
    let time = fields.get(4).ok_or(PARSE)?;
    let time = String::from_utf8_lossy(time.value()).into_owned();
    // genTime is YYYYMMDDHHMMSS[.f]Z.
    let time = match time.get(..14) {
        Some(t) if t.bytes().all(|b| b.is_ascii_digit()) => format!(
            "{}-{}-{} {}:{}:{} UTC",
            &t[..4],
            &t[4..6],
            &t[6..8],
            &t[8..10],
            &t[10..12],
            &t[12..14]
        ),
        _ => return Err(PARSE.into()),
    };
    // After genTime come optional accuracy, ordering and the nonce.
    let nonce = fields[5..]
        .iter()
        .find(|f| f.tag() == Tag::Integer)
        .map(|f| f.value().to_vec());
    Ok(TstInfo {
        imprint: stamped,
        time,
        nonce,
    })
}

/// Ask the authority to timestamp `signature` and check what comes back.
fn request_token(transport: &Transport<'_>, signature: &[u8]) -> Result<Vec<u8>, String> {
    let hash = digest::digest(&digest::SHA256, signature);
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|_| BUILD.to_owned())?;
    // A positive integer with no leading zero.
    nonce[0] = nonce[0] & 0x7f | 0x40;
    let request = sequence(&[
        tlv(0x02, &[1]),
        sequence(&[
            sequence(&[
                SHA256.to_der().map_err(|_| BUILD.to_owned())?,
                tlv(0x05, &[]),
            ]),
            tlv(0x04, hash.as_ref()),
        ]),
        tlv(0x02, &nonce),
        tlv(0x01, &[0xff]),
    ]);
    let reply = transport(&request)?;
    let refused = || "The timestamp authority refused or sent an unreadable reply".to_owned();
    let parts = values(first_value(&reply).map_err(|_| refused())?).map_err(|_| refused())?;
    let status = parts
        .first()
        .and_then(|p| p.to_der().ok())
        .and_then(|der| values(&der).ok())
        .and_then(|status| status.first().map(|s| s.value().to_vec()))
        .ok_or_else(refused)?;
    // granted or grantedWithMods.
    if status != [0] && status != [1] {
        return Err(refused());
    }
    let token = parts
        .get(1)
        .and_then(|p| p.to_der().ok())
        .ok_or_else(refused)?;
    let info = token_info(&token, signature).map_err(|_| refused())?;
    if info.imprint != hash.as_ref() || info.nonce.as_deref() != Some(&nonce) {
        return Err("The timestamp reply doesn't match this request".into());
    }
    Ok(token)
}

/// A timestamp token over `request`'s imprint and nonce, signed by `signer`:
/// what an authority would answer. Used to test the exchange offline.
#[cfg(test)]
pub fn tsa_token(signer: &dyn Signer, request: &[u8], time: &str) -> Result<Vec<u8>, String> {
    let fail = |_| BUILD.to_owned();
    let fields = values(request)?;
    let imprint = fields.get(1).ok_or(BUILD)?.to_der().map_err(fail)?;
    let nonce = fields.get(2).ok_or(BUILD)?.to_der().map_err(fail)?;
    let content = sequence(&[
        tlv(0x02, &[1]),
        Oid::new_unwrap("1.2.3.4").to_der().map_err(fail)?,
        imprint,
        tlv(0x02, &[7]),
        tlv(0x18, time.as_bytes()),
        nonce,
    ]);
    let leaf = certificate(signer.certificates().first().ok_or(BUILD)?)?;
    let mut attrs = SetOfVec::new();
    for attr in [
        attribute(CONTENT_TYPE, any(&TST_INFO.to_der().map_err(fail)?)?)?,
        attribute(
            MESSAGE_DIGEST,
            any(&tlv(
                0x04,
                digest::digest(&digest::SHA256, &content).as_ref(),
            ))?,
        )?,
    ] {
        attrs.insert(attr).map_err(fail)?;
    }
    let signed = signer.sign(&attrs.to_der().map_err(fail)?)?;
    let info = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: leaf.tbs_certificate.issuer.clone(),
            serial_number: leaf.tbs_certificate.serial_number.clone(),
        }),
        digest_alg: algorithm(SHA256, false),
        signed_attrs: Some(attrs),
        signature_algorithm: algorithm(ECDSA_SHA256, false),
        signature: OctetString::new(signed).map_err(fail)?,
        unsigned_attrs: None,
    };
    encode(
        signer.certificates(),
        SHA256,
        EncapsulatedContentInfo {
            econtent_type: TST_INFO,
            econtent: Some(any(&tlv(0x04, &content))?),
        },
        info,
        CmsVersion::V3,
    )
}

/// Wrap a token in a granted `TimeStampResp`, for the same tests.
#[cfg(test)]
pub fn timestamp_reply(token: &[u8]) -> Vec<u8> {
    sequence(&[sequence(&[tlv(0x02, &[0])]), token.to_vec()])
}
