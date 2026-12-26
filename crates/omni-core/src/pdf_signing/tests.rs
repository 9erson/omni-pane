//! Signing and verification with certificates generated for each run. No
//! Keychain, no network, no real timestamp authority.

use super::*;
use der::asn1::{Any, BitString, ObjectIdentifier as Oid, SetOfVec, UtcTime};
use der::{Decode, Encode};
use lopdf::{Document, Object, Stream, dictionary};
use p12_keystore::{Certificate, KeyStoreEntry, PrivateKeyChain};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use std::{process::Command, time::Duration};
use x509_cert::{
    attr::AttributeTypeAndValue,
    name::{RdnSequence, RelativeDistinguishedName},
    serial_number::SerialNumber,
    spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned},
    time::{Time, Validity},
};

const PASS: &str = "throwaway-π";

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

const NOW: u64 = 1_800_000_000;

/// A self-signed P-256 identity packed as PKCS#12.
fn p12(name: &str, until: u64) -> Vec<u8> {
    let random = SystemRandom::new();
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, key.as_ref(), &random).unwrap();
    let mut value = SetOfVec::new();
    value
        .insert(AttributeTypeAndValue {
            oid: Oid::new_unwrap("2.5.4.3"),
            value: Any::new(der::Tag::Utf8String, name.as_bytes()).unwrap(),
        })
        .unwrap();
    let subject = RdnSequence(vec![RelativeDistinguishedName(value)]);
    let ecdsa = AlgorithmIdentifierOwned {
        oid: Oid::new_unwrap("1.2.840.10045.4.3.2"),
        parameters: None,
    };
    let time = |s| Time::UtcTime(UtcTime::from_system_time(at(s)).unwrap());
    let tbs = x509_cert::TbsCertificate {
        version: x509_cert::Version::V3,
        serial_number: SerialNumber::new(&[1, 2, 3]).unwrap(),
        signature: ecdsa.clone(),
        issuer: subject.clone(),
        validity: Validity {
            not_before: time(1_600_000_000),
            not_after: time(until),
        },
        subject,
        subject_public_key_info: SubjectPublicKeyInfoOwned {
            algorithm: AlgorithmIdentifierOwned {
                oid: Oid::new_unwrap("1.2.840.10045.2.1"),
                parameters: Some(
                    Any::from_der(&Oid::new_unwrap("1.2.840.10045.3.1.7").to_der().unwrap())
                        .unwrap(),
                ),
            },
            subject_public_key: BitString::from_bytes(pair.public_key().as_ref()).unwrap(),
        },
        issuer_unique_id: None,
        subject_unique_id: None,
        extensions: None,
    };
    let signature = pair.sign(&random, &tbs.to_der().unwrap()).unwrap();
    let certificate = x509_cert::Certificate {
        tbs_certificate: tbs,
        signature_algorithm: ecdsa,
        signature: BitString::from_bytes(signature.as_ref()).unwrap(),
    }
    .to_der()
    .unwrap();
    let mut store = KeyStore::new();
    store.add_entry(
        name,
        KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(
            key.as_ref(),
            [7u8; 4],
            [Certificate::from_der(&certificate).unwrap()],
        )),
    );
    store.writer(PASS).write().unwrap()
}

fn identity(name: &str) -> Pkcs12Signer {
    Pkcs12Signer::open(&p12(name, 2_000_000_000), PASS).unwrap()
}

fn fixture(rotate: i64) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let content = doc.add_object(Stream::new(
        Default::default(),
        b"0 0 0 rg 10 10 20 20 re f".to_vec(),
    ));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => content, "Rotate" => rotate,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 200.into()],
    });
    doc.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn options() -> SignOptions {
    SignOptions {
        reason: "I approve (v2)".into(),
        location: "Zürich".into(),
        visible: None,
        time: at(NOW),
    }
}

fn states(bytes: &[u8]) -> Vec<Integrity> {
    verify(bytes, at(NOW))
        .into_iter()
        .map(|r| r.integrity)
        .collect()
}

/// `openssl cms` checks each signature on its own, where it is installed.
fn openssl_agrees(bytes: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    for (cms, content) in signed_parts(bytes) {
        std::fs::write(dir.path().join("sig"), cms).unwrap();
        std::fs::write(dir.path().join("data"), content).unwrap();
        // /usr/bin/openssl ships on macOS; a missing binary is a broken
        // host, not a legitimate skip.
        let output = Command::new("openssl")
            .current_dir(dir.path())
            .args(["cms", "-verify", "-binary", "-inform", "DER", "-in", "sig"])
            .args(["-content", "data", "-noverify", "-out", "out"])
            .output()
            .expect("/usr/bin/openssl must exist on macOS");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn signs_verifies_and_reports_the_signer() {
    let original = fixture(0);
    assert!(verify(&original, at(NOW)).is_empty());
    let signed = sign(&original, &identity("Ada Tester"), &options(), None).unwrap();
    assert!(signed.starts_with(&original), "an incremental update");
    let report = verify(&signed, at(NOW)).remove(0);
    assert_eq!(report.signer, "Ada Tester");
    assert_eq!(report.integrity, Integrity::Intact);
    assert_eq!(report.signed_at, "2027-01-15 08:00:00 UTC (signer's clock)");
    assert!(report.certificate.starts_with("In date until 2033-05-18"));
    assert!(report.certificate.contains("self-signed"));
    assert!(report.certificate.contains("not checked (offline)"));
    assert_eq!(
        (report.reason.as_str(), report.location.as_str()),
        ("I approve (v2)", "Zürich")
    );
    assert!(report.timestamp.is_none());
    let later = verify(&signed, at(2_100_000_000)).remove(0);
    assert!(later.certificate.starts_with("Expired 2033-05-18"));
    assert!(
        signature_rows(&signed, at(NOW))
            .iter()
            .any(|(k, v)| k == "Signed by" && v == "Ada Tester")
    );
    openssl_agrees(&signed);
}

#[test]
fn any_altered_byte_outside_contents_is_reported() {
    let signed = sign(&fixture(0), &identity("Ada"), &options(), None).unwrap();
    let open = signed.windows(10).position(|w| w == b"/Contents<").unwrap() + 9;
    let close = open + signed[open..].iter().position(|&b| b == b'>').unwrap();
    let outside: Vec<usize> = (0..signed.len())
        .filter(|i| !(open..=close).contains(i))
        .collect();
    // Every byte next to the gap and a spread across the rest.
    for &i in outside
        .iter()
        .step_by(7)
        .chain([open - 1, close + 1, signed.len() - 1].iter())
    {
        let mut altered = signed.clone();
        altered[i] ^= 1;
        if altered[i].is_ascii_whitespace() && signed[i].is_ascii_whitespace() {
            continue;
        }
        let states = states(&altered);
        assert!(
            !states.is_empty() && !states.contains(&Integrity::Intact),
            "byte {i} ({:?}): {states:?}",
            signed[i] as char
        );
    }
    let mut appended = signed.clone();
    appended.extend_from_slice(b"\n1 0 obj\n<<>>\nendobj\n");
    assert_eq!(states(&appended), [Integrity::ChangedSince]);
}

#[test]
fn a_second_signature_keeps_the_first_valid() {
    let once = sign(&fixture(0), &identity("First"), &options(), None).unwrap();
    let visible = SignOptions {
        visible: Some(VisibleSignature {
            page: 0,
            rect: (0.5, 0.7, 0.45, 0.25),
        }),
        ..options()
    };
    let twice = sign(&once, &identity("Second"), &visible, None).unwrap();
    assert!(twice.starts_with(&once));
    let reports = verify(&twice, at(NOW));
    let names: Vec<_> = reports.iter().map(|r| r.signer.as_str()).collect();
    assert_eq!(names, ["First", "Second"]);
    assert_eq!(
        states(&twice),
        [Integrity::SignedAgainSince, Integrity::Intact]
    );
    openssl_agrees(&twice);
    let thrice = sign(&twice, &identity("Third"), &options(), None).unwrap();
    assert_eq!(states(&thrice).len(), 3);
    assert_eq!(states(&thrice)[2], Integrity::Intact);
    let doc = Document::load_mem(&thrice).unwrap();
    let form = doc
        .dereference(doc.catalog().unwrap().get(b"AcroForm").unwrap())
        .unwrap()
        .1;
    let form = form.as_dict().unwrap();
    assert_eq!(form.get(b"SigFlags").and_then(Object::as_i64).unwrap(), 3);
    assert_eq!(
        form.get(b"Fields")
            .and_then(Object::as_array)
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn a_visible_box_lands_on_the_chosen_page_and_turns_with_it() {
    let visible = SignOptions {
        visible: Some(VisibleSignature {
            page: 0,
            rect: (0.0, 0.0, 0.5, 0.25),
        }),
        ..options()
    };
    for (rotate, expected) in [(0, [0., 150., 150., 200.]), (90, [0., 0., 75., 100.])] {
        let signed = sign(&fixture(rotate), &identity("Ada"), &visible, None).unwrap();
        let doc = Document::load_mem(&signed).unwrap();
        let widget = doc
            .objects
            .values()
            .filter_map(|o| o.as_dict().ok())
            .find(|d| d.get(b"FT").is_ok())
            .unwrap();
        let rect: Vec<f32> = widget
            .get(b"Rect")
            .and_then(Object::as_array)
            .unwrap()
            .iter()
            .map(|v| v.as_float().unwrap())
            .collect();
        assert_eq!(rect, expected, "rotate {rotate}");
        assert!(widget.get(b"AP").is_ok());
    }
    let missing = SignOptions {
        visible: Some(VisibleSignature {
            page: 4,
            rect: (0., 0., 0.5, 0.5),
        }),
        ..options()
    };
    assert!(sign(&fixture(0), &identity("Ada"), &missing, None).is_err());
}

#[test]
fn a_timestamp_is_requested_only_when_asked_and_must_match() {
    let authority = identity("Test TSA");
    let asked = std::cell::Cell::new(0);
    let tsa = |request: &[u8]| {
        asked.set(asked.get() + 1);
        let token = tsa_token(&authority, request, "20270115080005Z")?;
        Ok(timestamp_reply(&token))
    };
    let signed = sign(&fixture(0), &identity("Ada"), &options(), Some(&tsa)).unwrap();
    assert_eq!(asked.get(), 1);
    let report = verify(&signed, at(NOW)).remove(0);
    assert_eq!(report.integrity, Integrity::Intact);
    assert!(
        report
            .timestamp
            .unwrap()
            .starts_with("2027-01-15 08:00:05 UTC")
    );
    openssl_agrees(&signed);

    // A reply made for another request is refused.
    let stale = std::cell::RefCell::new(Vec::new());
    let replay = |request: &[u8]| {
        let mut stale = stale.borrow_mut();
        if stale.is_empty() {
            *stale = timestamp_reply(&tsa_token(&authority, request, "20270115080005Z")?);
        }
        Ok(stale.clone())
    };
    let first = identity("Ada");
    sign(&fixture(0), &first, &options(), Some(&replay)).unwrap();
    assert!(sign(&fixture(0), &first, &options(), Some(&replay)).is_err());
    let denied = |_: &[u8]| Ok(vec![0x30, 0x05, 0x30, 0x03, 0x02, 0x01, 0x02]);
    assert!(sign(&fixture(0), &first, &options(), Some(&denied)).is_err());
    let offline = |_: &[u8]| Err("no network".to_owned());
    assert!(sign(&fixture(0), &first, &options(), Some(&offline)).is_err());
}

#[test]
fn wrong_passphrase_junk_and_protected_files_are_refused() {
    let file = p12("Ada", 2_000_000_000);
    let error = Pkcs12Signer::open(&file, "guess-me").err().unwrap();
    assert!(!error.contains("guess-me"));
    assert!(Pkcs12Signer::open(b"junk", PASS).is_err());
    let plan = crate::pdf_permissions::PermissionPlan::new("".into(), "o".into(), [false; 5]);
    let locked = plan.unwrap().apply(&fixture(0), None).unwrap();
    assert!(sign(&locked, &identity("Ada"), &options(), None).is_err());
    assert!(sign(b"not a pdf", &identity("Ada"), &options(), None).is_err());
    assert_eq!(
        verify(b"%PDF /ByteRange junk", at(NOW))[0].signer,
        "Unknown"
    );
}

/// RSA identities as LibreSSL or OpenSSL pack them, where installed.
#[test]
fn an_openssl_made_rsa_identity_signs() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new("/usr/bin/openssl")
            .current_dir(dir.path())
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    // /usr/bin/openssl ships on macOS.
    assert!(
        run(&[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            "key",
            "-out",
            "cert",
            "-days",
            "3650",
            "-subj",
            "/CN=Rsa Tester",
        ]),
        "openssl keygen must succeed on macOS"
    );
    assert!(run(&[
        "pkcs12",
        "-export",
        "-inkey",
        "key",
        "-in",
        "cert",
        "-out",
        "id.p12",
        "-passout",
        "pass:secret",
    ]));
    let file = std::fs::read(dir.path().join("id.p12")).unwrap();
    let signer = Pkcs12Signer::open(&file, "secret").unwrap();
    assert_eq!(signer.algorithm(), KeyAlgorithm::RsaSha256);
    let signed = sign(&fixture(0), &signer, &options(), None).unwrap();
    let report = verify(&signed, SystemTime::now()).remove(0);
    assert_eq!(report.signer, "Rsa Tester");
    assert_eq!(report.integrity, Integrity::Intact);
    openssl_agrees(&signed);
}

/// Keychain identities are judged by certificate alone, so the RSA length
/// floor has to hold there and not only where `ring` loads a key file.
#[test]
fn an_rsa_certificate_under_2048_bits_is_not_offered_for_signing() {
    let dir = tempfile::tempdir().unwrap();
    for (bits, usable) in [("1024", false), ("2047", false), ("2048", true)] {
        let made = Command::new("/usr/bin/openssl")
            .current_dir(dir.path())
            .args([
                "req", "-x509", "-nodes", "-keyout", "key", "-outform", "DER",
            ])
            .args(["-out", "cert", "-days", "30", "-subj", "/CN=Short Key"])
            .args(["-newkey", &format!("rsa:{bits}")])
            .output()
            .expect("/usr/bin/openssl must exist on macOS");
        assert!(made.status.success(), "openssl req rsa:{bits} must succeed");
        let der = std::fs::read(dir.path().join("cert")).unwrap();
        assert_eq!(key_algorithm(&der).is_ok(), usable, "{bits}");
    }
}

#[test]
fn a_page_altered_before_a_later_signature_is_not_called_signing() {
    let once = sign(&fixture(0), &identity("First"), &options(), None).unwrap();
    let previous = Document::load_mem(&once).unwrap();
    let page = previous.get_pages()[&1];
    let content = previous.get_page_contents(page)[0];
    let mut update = lopdf::IncrementalDocument::create_from(once.clone(), previous);
    update.new_document.objects.insert(
        content,
        Stream::new(Default::default(), b"0 0 0 rg 0 0 300 200 re f".to_vec()).into(),
    );
    let mut altered = Vec::new();
    update.save_to(&mut altered).unwrap();
    let again = sign(&altered, &identity("Second"), &options(), None).unwrap();
    assert_eq!(
        states(&again),
        [Integrity::ChangedThenSigned, Integrity::Intact]
    );
}
