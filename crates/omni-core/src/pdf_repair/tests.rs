use super::*;
use memchr::memmem;

/// A three page file with inherited page attributes, one text stream each.
fn sample() -> Vec<u8> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 5 0 R 7 0 R] /Count 3 /MediaBox [0 0 200 200] \
         /Resources << /Font << /F 9 0 R >> >> >>"
            .to_owned(),
    ];
    for page in 0..3 {
        let content = 4 + page * 2;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /Contents {content} 0 R >>"
        ));
        let text = format!("BT /F 12 Tf 10 100 Td (Page number {}) Tj ET", page + 1);
        objects.push(format!(
            "<< /Length {} >>\nstream\n{text}\nendstream",
            text.len()
        ));
    }
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn replace(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    let at = memmem::find(bytes, from.as_bytes()).unwrap();
    [&bytes[..at], to.as_bytes(), &bytes[at + from.len()..]].concat()
}

fn text(bytes: &[u8], page: u32) -> String {
    Document::load_mem(bytes)
        .unwrap()
        .extract_text(&[page])
        .unwrap()
}

fn assert_whole(damaged: &[u8]) {
    let done = repair(damaged).unwrap();
    assert_eq!((done.pages, done.expected, done.lost), (3, 3, false));
    for page in 1..=3 {
        assert!(text(&done.bytes, page).contains(&format!("Page number {page}")));
    }
}

#[test]
fn recovers_common_damage_completely() {
    let good = sample();
    assert_whole(&good);
    // Junk before the header shifts every offset.
    assert_whole(&[b"HTTP/1.1 200 OK\r\n\r\n".as_slice(), &good].concat());
    // A broken table, and none at all.
    assert_whole(&replace(&good, "xref\n0 ", "xrXX\n0 "));
    let cut = memmem::find(&good, b"xref\n").unwrap();
    assert_whole(&good[..cut]);
    // Missing %%EOF, and trailing garbage after it.
    assert_whole(&replace(&good, "%%EOF\n", ""));
    assert_whole(&[good.as_slice(), &[0xAB; 300]].concat());
    // Offsets shifted by bytes inserted mid-file, and a wrong stream length.
    assert_whole(&replace(&good, "2 0 obj", "\n\n\n% junk\n2 0 obj"));
    assert_whole(&replace(&good, "/Length 43", "/Length 9999"));
}

#[test]
fn partial_recovery_counts_what_is_missing() {
    let good = sample();
    // The second page object is destroyed; its siblings survive.
    let damaged = replace(&good, "5 0 obj", "5 0 xxx");
    let done = repair(&damaged).unwrap();
    assert_eq!((done.pages, done.expected), (2, 3));
    assert!(text(&done.bytes, 2).contains("Page number 3"));
    assert_eq!(
        summary(done.pages, done.expected, done.lost),
        "Recovered 2 of 3 pages · some content may have been omitted"
    );

    // A file cut off inside the last page's content keeps the pages before it.
    let cut = memmem::find(&good, b"Page number 3").unwrap();
    let done = repair(&good[..cut]).unwrap();
    assert_eq!((done.pages, done.expected, done.lost), (3, 3, true));

    // Without a catalog or page tree the loose pages are gathered up.
    let damaged = replace(&replace(&good, "1 0 obj", "1 0 xxx"), "2 0 obj", "2 0 xxx");
    assert_eq!(repair(&damaged).unwrap().pages, 3);
    assert_eq!(page_evidence(&good), 3);
}

#[test]
fn garbage_and_encrypted_files_are_refused() {
    for junk in [&b""[..], b"not a pdf at all", b"%PDF-1.7\n%%EOF\n"] {
        assert_eq!(repair(junk), Err(RepairError::Unrecoverable));
    }
    let locked =
        crate::pdf_permissions::PermissionPlan::new("open".into(), "owner".into(), [true; 5])
            .unwrap()
            .apply(&sample(), None)
            .unwrap();
    assert_eq!(repair(&locked), Err(RepairError::Encrypted));
    // Still refused when its table is damaged.
    let damaged = replace(&locked, "%%EOF", "");
    assert_eq!(repair(&damaged), Err(RepairError::Encrypted));
    // And when it is cut off before anything names the security dictionary.
    let trailer = locked.windows(7).rposition(|w| w == b"trailer").unwrap();
    assert_eq!(repair(&locked[..trailer]), Err(RepairError::Encrypted));
}
