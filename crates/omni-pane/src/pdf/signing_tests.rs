//! Sign PDF with Certificate over the real window, with a throwaway
//! identity made by the system `openssl`. The Keychain is never touched and
//! the only timestamp "authority" is a socket on this machine.

use super::super::form_window_tests::{Harness, build_form_test_pdf};
use super::*;
use crate::text_input::SetText as _;
use crate::viewer_commands::PdfCommand;
use gpui::TestAppContext;
use omni_core::pdf_signing::{Integrity, verify};

const PASS: &str = "pa55-throwaway";

fn identity(dir: &Path, common_name: &str) -> Option<PathBuf> {
    let run = |args: &[&str]| {
        std::process::Command::new("/usr/bin/openssl")
            .current_dir(dir)
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let subject = format!("/CN={common_name}");
    let password = format!("pass:{PASS}");
    (run(&[
        "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "key", "-out", "cert", "-days",
        "30", "-subj", &subject,
    ]) && run(&[
        "pkcs12", "-export", "-inkey", "key", "-in", "cert", "-out", "id.p12", "-passout",
        &password,
    ]))
    .then(|| dir.join("id.p12"))
}

fn fill(h: &mut Harness, file: &Path, texts: [&str; 3]) {
    let [passphrase, page, tsa] = texts.map(str::to_owned);
    let file = file.to_path_buf();
    h.update(|view, window, cx| {
        let panel = view.sign_panel.as_mut().expect("panel");
        panel.file = Some(file);
        for (field, text) in [
            (panel.passphrase.clone(), passphrase),
            (panel.page.clone(), page),
            (panel.tsa.clone(), tsa),
        ] {
            field.update(cx, |input, cx| input.set_text(text, window, cx));
        }
    });
}

fn open_panel(h: &mut Harness) {
    h.update(|view, window, cx| {
        view.apply_pdf_command(PdfCommand::SignWithCertificate, window, cx)
    });
    assert!(h.read(|view| view.sign_panel.is_some()));
}

fn inspector(h: &mut Harness, label: &str) -> Vec<String> {
    h.read(|view| {
        view.metadata()
            .into_iter()
            .filter(|(key, _)| key == label)
            .map(|(_, value)| value)
            .collect()
    })
}

#[gpui::test]
fn signing_saves_an_incremental_update_the_inspector_verifies(cx: &mut TestAppContext) {
    let keys = tempfile::tempdir().unwrap();
    let Some(file) = identity(keys.path(), "Pane Signer") else {
        return;
    };
    let original = build_form_test_pdf();
    let Some(mut h) = Harness::open(cx, "sign", &original) else {
        return;
    };
    open_panel(&mut h);
    fill(&mut h, &file, ["wrong", "", ""]);
    h.update(|view, window, cx| view.sign_pdf(false, window, cx));
    h.settle(|view| !view.is_saving());
    let error = h.read(|view| view.sign_panel.as_ref().unwrap().error.clone());
    assert!(error.unwrap().contains("passphrase"));
    assert_eq!(fs::read(&h.path).unwrap(), original);

    for (page, tsa) in [("9", ""), ("", "file:///etc/hosts")] {
        fill(&mut h, &file, [PASS, page, tsa]);
        h.update(|view, window, cx| view.sign_pdf(false, window, cx));
        assert!(h.read(|view| !view.is_saving()));
        assert_eq!(fs::read(&h.path).unwrap(), original);
    }

    fill(&mut h, &file, [PASS, "1", ""]);
    h.update(|view, window, cx| view.sign_pdf(false, window, cx));
    h.settle(|view| view.sign_panel.is_none());
    let once = fs::read(&h.path).unwrap();
    assert!(once.starts_with(&original));
    assert!(!once.windows(PASS.len()).any(|w| w == PASS.as_bytes()));
    h.settle(|view| view.probed && view.doc.is_some() && !view.security_rows().is_empty());
    h.settle(|view| view.metadata().iter().any(|(k, _)| k == "Signed by"));
    assert_eq!(inspector(&mut h, "Signed by"), ["Pane Signer"]);
    assert_eq!(inspector(&mut h, "Integrity"), [Integrity::Intact.label()]);

    // A second signer, into a copy, keeps the first signature.
    open_panel(&mut h);
    fill(&mut h, &file, [PASS, "", ""]);
    h.update(|view, window, cx| view.sign_pdf(true, window, cx));
    h.settle(|view| view.sign_panel.is_none());
    let twice = fs::read(h.path.with_file_name("form-signed.pdf")).unwrap();
    assert!(twice.starts_with(&once));
    let states: Vec<Integrity> = verify(&twice, SystemTime::now())
        .into_iter()
        .map(|r| r.integrity)
        .collect();
    assert_eq!(states, [Integrity::SignedAgainSince, Integrity::Intact]);
    assert_eq!(fs::read(&h.path).unwrap(), once);
}

#[gpui::test]
fn a_tampered_file_says_so_in_the_inspector(cx: &mut TestAppContext) {
    let keys = tempfile::tempdir().unwrap();
    let Some(file) = identity(keys.path(), "Tamper Test") else {
        return;
    };
    let signer = Pkcs12Signer::open(&fs::read(&file).unwrap(), PASS).unwrap();
    let options = SignOptions {
        reason: String::new(),
        location: String::new(),
        visible: None,
        time: SystemTime::now(),
    };
    let mut signed = sign(&build_form_test_pdf(), &signer, &options, None).unwrap();
    let at = signed.windows(8).position(|w| w == b"FullName").unwrap();
    signed[at] = b'G';
    let Some(mut h) = Harness::open(cx, "sign-tampered", &signed) else {
        return;
    };
    h.settle(|view| view.metadata().iter().any(|(k, _)| k == "Integrity"));
    assert_eq!(
        inspector(&mut h, "Integrity"),
        [Integrity::Tampered.label()]
    );
}

#[test]
fn the_timestamp_request_is_posted_to_the_given_address() {
    use std::io::{BufRead, BufReader};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/tsa", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let (mut head, mut length) = (String::new(), 0);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            let end = line == "\r\n";
            head.push_str(&line);
            if end {
                break;
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .unwrap();
        (head, body)
    });
    assert_eq!(post_timestamp(&url, b"\x30\x00query").unwrap(), b"ok");
    let (head, body) = server.join().unwrap();
    assert!(head.starts_with("POST /tsa "));
    assert!(head.contains("application/timestamp-query"));
    assert_eq!(body, b"\x30\x00query");
    // Nothing is listening any more.
    assert!(post_timestamp(&url, b"x").is_err());
}

/// Real Keychain identities, only inside the throwaway `HOME` that
/// `scripts/test-keychain-signing.sh` builds: its own search list holds one
/// temporary keychain, so the login keychain is never searched.
#[cfg(target_os = "macos")]
#[gpui::test]
#[ignore = "run through scripts/test-keychain-signing.sh"]
fn keychain_identities_sign_the_open_pdf(cx: &mut TestAppContext) {
    let sandbox = PathBuf::from(std::env::var_os("OMNI_KEYCHAIN_SANDBOX").expect("sandbox"));
    assert_eq!(
        std::env::var_os("HOME").map(PathBuf::from),
        Some(sandbox.join("home")),
        "refusing to search a real Keychain"
    );
    // A permission prompt becomes an error rather than a hang.
    let _quiet = security_framework::os::macos::keychain::SecKeychain::disable_user_interaction()
        .expect("disable Keychain prompts");

    let mut labels: Vec<String> = keychain::list()
        .unwrap()
        .into_iter()
        .map(|identity| identity.label)
        .filter(|label| label.starts_with("Omni KC "))
        .collect();
    labels.sort();
    // The 1024-bit identity is in the Keychain too, and is not offered.
    let expected = ["Omni KC P256", "Omni KC P384", "Omni KC RSA"];
    assert_eq!(labels, expected);

    let original = build_form_test_pdf();
    let mut h = Harness::open(cx, "sign-keychain", &original).expect("pdfium");
    let mut previous = original;
    for (n, label) in expected.iter().enumerate() {
        h.settle(|view| view.probed && view.doc.is_some() && !view.page_mutation);
        open_panel(&mut h);
        h.update(|view, _, cx| view.list_keychain_identities(cx));
        h.settle(|view| view.sign_panel.as_ref().unwrap().identities.is_some());
        h.update(|view, window, cx| {
            let panel = view.sign_panel.as_mut().unwrap();
            let identities = panel.identities.as_ref().unwrap();
            panel.chosen = identities.iter().position(|i| i.label == *label);
            assert!(panel.chosen.is_some());
            view.sign_pdf(false, window, cx);
        });
        h.settle(|view| !view.is_saving());
        let error = h.read(|view| view.sign_panel.as_ref().and_then(|p| p.error.clone()));
        assert_eq!(error, None, "{label}");
        let signed = fs::read(&h.path).unwrap();
        assert!(signed.starts_with(&previous), "{label}");
        fs::write(sandbox.join(format!("signed-{}.pdf", n + 1)), &signed).unwrap();
        let states: Vec<Integrity> = verify(&signed, SystemTime::now())
            .into_iter()
            .map(|r| r.integrity)
            .collect();
        let mut wanted = vec![Integrity::SignedAgainSince; n];
        wanted.push(Integrity::Intact);
        assert_eq!(states, wanted, "{label}");
        previous = signed;
    }

    let at = previous.windows(8).position(|w| w == b"FullName").unwrap();
    previous[at] = b'G';
    assert!(
        verify(&previous, SystemTime::now())
            .iter()
            .all(|r| r.integrity == Integrity::Tampered)
    );
}
