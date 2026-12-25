use super::*;
use std::{fs, io::Write};
use tempfile::tempdir;

fn preview(path: &Path, req: Request) -> Result<Preview> {
    read(path, &req, None, Arc::default())
}

fn preview_unlocked(path: &Path, req: Request, password: &str) -> Result<Preview> {
    read(path, &req, Some(password), Arc::default())
}

#[test]
fn page_boundaries_preserve_valid_and_invalid_sequences() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("large.py");
    for ending in [
        "€tail".as_bytes(),
        b"\x80\x80\xff",
        b"z\0bad",
        "😺\0".as_bytes(),
    ] {
        let mut data = vec![b'a'; PAGE as usize - 1];
        data.extend(ending);
        fs::write(&path, &data)?;
        let a = preview(&path, Request::default())?;
        let b = preview(
            &path,
            Request {
                offset: PAGE,
                ..Request::default()
            },
        )?;
        assert_eq!([&a.raw.unwrap()[..], &b.raw.unwrap()[..]].concat(), data);
        if ending == b"z\0bad" {
            assert!(b.warning.unwrap().contains("65536"));
            assert!(b.text.contains("|.bad|"));
        }
    }
    fs::write(&path, b"\x80\xffA")?;
    let view = preview(&path, Request::default())?;
    assert!(view.warning.unwrap().contains("byte 0"));
    assert!(view.text.contains("80 FF 41"));
    assert!(
        preview(
            &path,
            Request {
                offset: PAGE,
                ..Request::default()
            }
        )
        .is_err()
    );
    fs::remove_file(&path)?;
    assert!(preview(&path, Request::default()).is_err());
    Ok(())
}

#[test]
fn reversible_decoding_and_split_surrogates() -> Result<()> {
    let dir = tempdir()?;
    let p = dir.path().join("test.zip");
    fs::write(&p, b"\x80\xff")?;
    let windows = preview(
        &p,
        Request {
            mode: Mode::Bytes(Encoding::Windows),
            ..Request::default()
        },
    )?;
    assert_eq!(windows.text, "€ÿ");
    assert_eq!(&*windows.outputs[0].data, b"\x80\xff");
    let utf8 = preview(
        &p,
        Request {
            mode: Mode::Bytes(Encoding::Utf8),
            ..Request::default()
        },
    )?;
    assert!(utf8.warning.unwrap().contains("2 decoding replacements"));
    let text = format!("\u{feff}{}🚀Z", "X".repeat(PAGE as usize / 2 - 2));
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    fs::write(&p, &bytes)?;
    let a = preview(&p, Request::default())?;
    let b = preview(
        &p,
        Request {
            offset: PAGE,
            ..Request::default()
        },
    )?;
    assert_eq!(a.text + &b.text, text);
    assert_eq!(b.offset, PAGE + 2);
    assert_eq!(fs::read(&p)?, bytes);
    Ok(())
}

#[test]
fn literal_search_line_filter_tail_and_exact_slice() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("data.log");
    let mut data = vec![b'a'; PAGE as usize - 2];
    data.extend_from_slice(b"needle\nkeep\r\nomit\n");
    fs::write(&path, &data)?;
    let req = Request {
        search: Some(Search::Find("needle".into())),
        ..Request::default()
    };
    assert_eq!(preview(&path, req.clone())?.offset, PAGE - 2);
    assert!(read(&path, &req, None, Arc::new(AtomicBool::new(true))).is_err());
    let req = Request {
        filter: "keep".into(),
        ..Request::jump("#2", Encoding::Auto)?
    };
    assert_eq!(preview(&path, req)?.text, "keep\r\n");
    let lines = preview(&path, Request::jump("#2-2", Encoding::Auto)?)?;
    assert_eq!(&*lines.raw.unwrap(), b"keep\r\n");
    assert!(preview(&path, Request::jump("#2-4", Encoding::Auto)?).is_err());
    let req = Request::jump("0xfffe+6", Encoding::Auto)?;
    let raw = preview(&path, req)?.raw.unwrap();
    assert_eq!(&*raw, b"needle");
    assert_eq!(base64(&raw), "bmVlZGxl");
    assert!(Request::jump("0+65537", Encoding::Auto).is_err());
    let tail = preview(
        &path,
        Request {
            tail: true,
            ..Request::default()
        },
    )?;
    assert_eq!(tail.offset, data.len() as u64 - PAGE);
    assert!(compare(&path, PAGE - 2, &raw)?.contains("match"));
    assert!(compare(&path, 0, &raw)?.contains("first at"));
    let out = dir.path().join("copy");
    export_new(&out, &raw)?;
    assert!(export_new(&out, b"other").is_err());
    assert_eq!(fs::read(out)?, b"needle");
    Ok(())
}

fn select_member(path: &std::path::Path, name: &str) -> Result<Preview> {
    preview(
        path,
        Request {
            mode: Mode::Archive(Some(name.into())),
            ..Request::default()
        },
    )
}

/// #402: `.odt` files route to the doc viewer, so the archive pager's raw
/// `content.xml` body extraction is retired for them; `.odp` keeps it.
#[test]
fn odt_pager_body_is_retired_but_odp_keeps_content_xml() -> Result<()> {
    use crate::odt::ODT_MIMETYPE;
    use zip::{ZipWriter, write::SimpleFileOptions};
    let dir = tempdir()?;
    let mut zip = ZipWriter::new(File::create(dir.path().join("doc.odt"))?);
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("mimetype", stored)?;
    zip.write_all(ODT_MIMETYPE.as_bytes())?;
    zip.start_file("content.xml", SimpleFileOptions::default())?;
    zip.write_all(
        br#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"><office:body><office:text><text:p xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">hello odt</text:p></office:text></office:body></office:document-content>"#,
    )?;
    zip.finish()?;
    let odt = select_member(&dir.path().join("doc.odt"), "content.xml")?;
    // Retired: content.xml pages as raw text with no body-extraction surface.
    assert!(odt.text.contains("hello odt"));
    assert!(!odt.outputs.iter().any(|o| o.label == "Export text"));
    assert!(
        !odt.warning
            .as_deref()
            .is_some_and(|w| w.contains("Text extraction"))
    );

    // The same package named .odp keeps the body extraction.
    fs::copy(dir.path().join("doc.odt"), dir.path().join("show.odp"))?;
    let odp = select_member(&dir.path().join("show.odp"), "content.xml")?;
    assert_eq!(odp.text, "hello odt\n");
    assert!(odp.outputs.iter().any(|o| o.label == "Export text"));
    Ok(())
}

#[test]
fn zip_manifest_preview_and_unsafe_entries() -> Result<()> {
    use zip::{ZipWriter, write::SimpleFileOptions};
    let dir = tempdir()?;
    let path = dir.path().join("archive.unknown");
    let mut zip = ZipWriter::new(File::create(&path)?);
    for name in ["folder/readme", "../escape", "/absolute", "C:\\bad"] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(b"preview")?;
    }
    zip.finish()?;
    let original = fs::read(&path)?;
    let view = preview(&path, Request::default())?;
    assert_eq!(
        view.choices.iter().filter(|(_, k)| !k.is_empty()).count(),
        1
    );
    let manifest: serde_json::Value = serde_json::from_slice(&view.outputs[0].data)?;
    assert_eq!(manifest[1]["unsafe_path"], true);
    let select = |s: &str| {
        preview(
            &path,
            Request {
                mode: Mode::Archive(Some(s.into())),
                ..Request::default()
            },
        )
    };
    assert_eq!(select("folder/readme")?.text, "preview");
    assert!(select("../escape").is_err());
    assert_eq!(fs::read(&path)?, original);
    fs::write(&path, b"PK\x03\x04malformed")?;
    assert!(preview(&path, Request::default()).is_err());
    assert!(
        preview(
            &path,
            Request {
                mode: Mode::Bytes(Encoding::Hex),
                ..Request::default()
            }
        )
        .is_ok()
    );
    Ok(())
}

#[test]
fn tar_tgz_gzip_and_expansion_limit() -> Result<()> {
    use flate2::{Compression, write::GzEncoder};
    let dir = tempdir()?;
    let p = dir.path().join("test.bin");
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_size(3);
    header.set_mode(0o644);
    tar.append_data(&mut header, "logs/test", &b"abc"[..])?;
    let bytes = tar.into_inner()?;
    let gzip = |data: &[u8]| -> Result<Vec<u8>> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(data)?;
        Ok(encoder.finish()?)
    };
    for data in [gzip(&bytes)?, bytes] {
        fs::write(&p, data)?;
        assert_eq!(preview(&p, Request::default())?.choices[0].1, "logs/test");
        let selected = preview(
            &p,
            Request {
                mode: Mode::Archive(Some("logs/test".into())),
                ..Request::default()
            },
        )?;
        assert_eq!(&*selected.outputs[0].data, b"abc");
    }
    fs::write(&p, gzip(b"hello")?)?;
    assert_eq!(preview(&p, Request::default())?.choices.len(), 1);
    fs::write(&p, gzip(&vec![0; (8 << 20) + 1])?)?;
    assert!(preview(&p, Request::default()).is_err());
    Ok(())
}

fn bzip2_bytes(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    encoder.write_all(data)?;
    Ok(encoder.finish()?)
}

fn xz_bytes(data: &[u8]) -> Result<Vec<u8>> {
    let options = lzma_rust2::XzOptions::with_preset(1);
    let mut writer = lzma_rust2::XzWriter::new(Vec::new(), options)?;
    writer.write_all(data)?;
    Ok(writer.finish()?)
}

fn zstd_bytes(data: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
}

fn raw_tar_bytes(members: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in members {
        let (bytes, kind) = match data {
            Some(bytes) => (*bytes, b'0'),
            None => (&[][..], b'5'),
        };
        let mut header = vec![0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size = format!("{:011o}\0", bytes.len());
        header[124..136].copy_from_slice(size.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[156] = kind;
        header[257..262].copy_from_slice(b"ustar");
        header[263..265].copy_from_slice(b"00");
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend(header);
        out.extend_from_slice(bytes);
        let pad = (512 - bytes.len() % 512) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out.extend(std::iter::repeat_n(0u8, 1024));
    out
}

#[test]
fn bzip2_xz_zstd_sniff_list_preview_unsafe_and_limits() -> Result<()> {
    let dir = tempdir()?;
    let tar = raw_tar_bytes(&[
        ("logs/test.txt", Some(b"abc")),
        ("../escape", Some(b"evil")),
        ("/abs.txt", Some(b"evil")),
        ("C:\\win.txt", Some(b"evil")),
        ("bad\x01name", Some(b"evil")),
        ("docs/", None),
    ]);
    let over_member = vec![b'z'; (8 << 20) + 1];
    let cases = [
        (
            "TBZ2",
            "Bzip2",
            "BZIP2",
            "Bzip2 payload",
            bzip2_bytes(&tar)?,
            bzip2_bytes(b"hello bz2")?,
            bzip2_bytes(&over_member)?,
        ),
        (
            "TXZ",
            "XZ",
            "LZMA2",
            "XZ payload",
            xz_bytes(&tar)?,
            xz_bytes(b"hello xz")?,
            xz_bytes(&over_member)?,
        ),
        (
            "TZST",
            "Zstd",
            "ZSTD",
            "Zstd payload",
            zstd_bytes(&tar),
            zstd_bytes(b"hello zst"),
            zstd_bytes(&over_member),
        ),
    ];
    // Use an unrelated extension so recognition proves magic-byte sniffing.
    let p = dir.path().join("archive.bin");
    for (tar_fmt, single_fmt, method, payload_name, tar_data, single_data, bomb_data) in cases {
        fs::write(&p, &tar_data)?;
        let view = preview(&p, Request::default())?;
        assert!(
            view.metadata
                .iter()
                .any(|(k, v)| k == "Container" && v == tar_fmt),
            "expected container {tar_fmt}, got {:?}",
            view.metadata
        );
        assert_eq!(view.choices[0].1, "logs/test.txt");
        let unsafe_count = view
            .choices
            .iter()
            .filter(|(label, key)| key.is_empty() && label.contains("Unsafe path"))
            .count();
        assert_eq!(unsafe_count, 4, "{tar_fmt}: {:?}", view.choices);
        let selected = preview(
            &p,
            Request {
                mode: Mode::Archive(Some("logs/test.txt".into())),
                ..Request::default()
            },
        )?;
        assert_eq!(selected.text, "abc");
        assert_eq!(&*selected.outputs[0].data, b"abc");
        assert!(
            preview(
                &p,
                Request {
                    mode: Mode::Archive(Some("../escape".into())),
                    ..Request::default()
                },
            )
            .is_err()
        );

        // Single-stream payload listing + preview.
        fs::write(&p, &single_data)?;
        let single = preview(&p, Request::default())?;
        assert!(
            single
                .metadata
                .iter()
                .any(|(k, v)| k == "Container" && v == single_fmt)
        );
        assert_eq!(single.choices.len(), 1);
        assert!(single.choices[0].0.contains(method));
        assert_eq!(single.choices[0].1, payload_name);
        let payload = preview(
            &p,
            Request {
                mode: Mode::Archive(Some(payload_name.into())),
                ..Request::default()
            },
        )?;
        assert!(payload.text.starts_with("hello "));

        // Single-stream member bomb guard (> 8 MiB).
        fs::write(&p, &bomb_data)?;
        assert!(
            preview(&p, Request::default()).is_err(),
            "{single_fmt} must enforce 8 MiB MEMBER cap"
        );
    }

    // Concatenated multi-stream / multi-frame archives decode all frames.
    let mut multi_bz2 = bzip2_bytes(b"first ")?;
    multi_bz2.extend(bzip2_bytes(b"second")?);
    let mut multi_xz = xz_bytes(b"first ")?;
    multi_xz.extend(xz_bytes(b"second")?);
    let mut multi_zst = zstd_bytes(b"first ");
    multi_zst.extend(zstd_bytes(b"second"));
    for (data, payload_name) in [
        (multi_bz2, "Bzip2 payload"),
        (multi_xz, "XZ payload"),
        (multi_zst, "Zstd payload"),
    ] {
        fs::write(&p, data)?;
        let picked = preview(
            &p,
            Request {
                mode: Mode::Archive(Some(payload_name.into())),
                ..Request::default()
            },
        )?;
        assert_eq!(picked.text, "first second");
    }

    // Plain text starting with "BZh" followed by a non-digit must not sniff as bzip2.
    assert!(!super::archive::is_bzip2(b"BZhhello"));
    assert!(super::archive::is_bzip2(b"BZh9"));
    assert!(super::archive::is_xz(b"\xFD7zXZ\x00"));
    assert!(super::archive::is_zstd(&[0x28, 0xb5, 0x2f, 0xfd]));

    // Entry-count bomb guard (> ENTRIES) on tar.zst.
    let mut many_tar = Vec::new();
    for i in 0..(super::archive::ENTRIES + 1) {
        let name = format!("f{i}.txt");
        let mut header = vec![0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(b"00000000000\0");
        header[136..148].copy_from_slice(b"00000000000\0");
        header[156] = b'0';
        header[257..262].copy_from_slice(b"ustar");
        header[263..265].copy_from_slice(b"00");
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        many_tar.extend(header);
    }
    many_tar.extend(std::iter::repeat_n(0u8, 1024));
    fs::write(&p, zstd_bytes(&many_tar))?;
    assert!(preview(&p, Request::default()).is_err());

    Ok(())
}

// Tiny committed fixtures generated once with sevenz-rust2's encoder; 7z
// cannot be synthesized without its codecs. basic: folder "docs", files
// "notes.txt" ("seven notes") and "docs/readme.md" ("# readme") stored with
// COPY, plus traversal entry "../escape" ("evil"). lzma: "log.txt" of 4096
// 'a' bytes compressed with LZMA2. encrypted: "vault.txt" ("hush hush")
// encrypted with AES256 under the password "secret".
const SEVENZ_BASIC: &[u8] = include_bytes!("testdata/basic.7z");
const SEVENZ_LZMA: &[u8] = include_bytes!("testdata/lzma.7z");
const SEVENZ_ENCRYPTED: &[u8] = include_bytes!("testdata/encrypted.7z");

#[test]
fn sevenz_listing_manifest_and_unsafe_entries() -> Result<()> {
    let dir = tempdir()?;
    let p = dir.path().join("bundle.7z");
    fs::write(&p, SEVENZ_BASIC)?;
    let original = fs::read(&p)?;
    assert_eq!(
        crate::viewer::file_route(&p),
        crate::viewer::FileRoute::Paged
    );
    let view = preview(&p, Request::default())?;
    assert_eq!(view.summary, "7Z · 4 of 4 entries · 23 B expanded");
    assert_eq!(view.choices.len(), 4);
    assert_eq!(view.choices[0].0, "docs · 0 B · Folder/link");
    assert_eq!(view.choices[0].1, "");
    assert_eq!(view.choices[1].0, "notes.txt · 11 B · COPY");
    assert_eq!(view.choices[1].1, "notes.txt");
    assert_eq!(view.choices[2].0, "docs/readme.md · 8 B · COPY");
    assert_eq!(view.choices[2].1, "docs/readme.md");
    assert_eq!(view.choices[3].0, "../escape · 4 B · Unsafe path");
    assert_eq!(view.choices[3].1, "");
    assert_eq!(
        view.metadata
            .iter()
            .find(|(k, _)| k == "Unsafe paths")
            .map(|(_, v)| v.as_str()),
        Some("1")
    );
    let manifest: serde_json::Value = serde_json::from_slice(&view.outputs[0].data)?;
    assert_eq!(manifest[3]["unsafe_path"], true);
    assert_eq!(manifest[3]["method"], "COPY");
    let select = |s: &str| {
        preview(
            &p,
            Request {
                mode: Mode::Archive(Some(s.into())),
                ..Request::default()
            },
        )
    };
    let picked = select("notes.txt")?;
    assert_eq!(picked.text, "seven notes");
    assert_eq!(&*picked.outputs[0].data, b"seven notes");
    assert!(picked.summary.contains("7Z · 1 selected · 11 bytes"));
    assert!(select("docs").is_err());
    assert!(select("../escape").is_err());
    assert_eq!(fs::read(&p)?, original);
    fs::write(&p, b"7z\xBC\xAF\x27\x1Cbroken")?;
    assert!(preview(&p, Request::default()).is_err());
    assert!(
        preview(
            &p,
            Request {
                mode: Mode::Bytes(Encoding::Hex),
                ..Request::default()
            }
        )
        .is_ok()
    );
    Ok(())
}

#[test]
fn sevenz_lzma_preview_encrypted_listing_and_routes() -> Result<()> {
    let dir = tempdir()?;
    let p = dir.path().join("log.7z");
    fs::write(&p, SEVENZ_LZMA)?;
    let view = preview(&p, Request::default())?;
    assert_eq!(view.choices[0].0, "log.txt · 4096 B · LZMA2");
    let picked = preview(
        &p,
        Request {
            mode: Mode::Archive(Some("log.txt".into())),
            ..Request::default()
        },
    )?;
    assert_eq!(picked.text, "a".repeat(4096));
    assert_eq!(&*picked.outputs[0].data, &[b'a'; 4096][..]);

    let e = dir.path().join("vault.7z");
    fs::write(&e, SEVENZ_ENCRYPTED)?;
    let view = preview(&e, Request::default())?;
    assert_eq!(view.choices.len(), 1);
    assert_eq!(view.choices[0].0, "vault.txt · 9 B · Encrypted");
    assert_eq!(view.choices[0].1, "");
    assert_eq!(
        view.metadata
            .iter()
            .find(|(k, _)| k == "Encrypted")
            .map(|(_, v)| v.as_str()),
        Some("1")
    );
    assert!(
        preview(
            &e,
            Request {
                mode: Mode::Archive(Some("vault.txt".into())),
                ..Request::default()
            },
        )
        .is_err()
    );
    Ok(())
}

// #416 archive password recovery and unlocking.

#[test]
fn password_verify_accepts_and_refuses_honestly() -> Result<()> {
    let dir = tempdir()?;
    let vault = dir.path().join("vault.7z");
    fs::write(&vault, SEVENZ_ENCRYPTED)?;
    assert_eq!(
        verify_archive_password(&vault, "secret", &AtomicBool::new(false))?,
        true
    );
    assert_eq!(
        verify_archive_password(&vault, "wrong", &AtomicBool::new(false))?,
        false
    );

    // A handcrafted ZipCrypto member verifies through its check byte and CRC.
    let zip = dir.path().join("vault.zip");
    super::archive::write_zipcrypto_zip(&zip, "hush", &[("vault.txt", b"inside".as_slice())]);
    assert_eq!(
        verify_archive_password(&zip, "hush", &AtomicBool::new(false))?,
        true
    );
    assert_eq!(
        verify_archive_password(&zip, "wrong", &AtomicBool::new(false))?,
        false
    );

    // An archive with no encrypted members accepts any password: nothing to
    // unlock — and it is not locked either.
    let plain = dir.path().join("basic.7z");
    fs::write(&plain, SEVENZ_BASIC)?;
    assert_eq!(
        verify_archive_password(&plain, "", &AtomicBool::new(false))?,
        true
    );
    assert!(!archive_locked(&plain));

    assert!(archive_locked(&vault));
    assert!(archive_locked(&zip));
    // A non-archive is simply not locked.
    let plain_text = dir.path().join("plain.txt");
    fs::write(&plain_text, b"nothing")?;
    assert!(!archive_locked(&plain_text));
    Ok(())
}

#[test]
fn password_verify_stops_when_cancelled() -> Result<()> {
    let dir = tempdir()?;
    let vault = dir.path().join("vault.7z");
    fs::write(&vault, SEVENZ_ENCRYPTED)?;
    let zip = dir.path().join("vault.zip");
    super::archive::write_zipcrypto_zip(&zip, "hush", &[("vault.txt", b"inside".as_slice())]);
    for (archive, password) in [(vault, "secret"), (zip, "hush")] {
        // A cancelled check is an error, never "wrong password".
        let error =
            verify_archive_password(&archive, password, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(error.to_string(), "Cancelled");
    }
    Ok(())
}

#[test]
fn session_password_unlocks_listing_selection_and_member_text() -> Result<()> {
    let dir = tempdir()?;
    let vault = dir.path().join("vault.7z");
    fs::write(&vault, SEVENZ_ENCRYPTED)?;
    // Without a password the encrypted member stays disabled.
    let locked = preview(&vault, Request::default())?;
    assert_eq!(locked.choices[0].0, "vault.txt · 9 B · Encrypted");
    assert_eq!(locked.choices[0].1, "");
    // With the verified password the same member joins the selectable
    // slice — and still says Encrypted, because it is.
    let view = preview_unlocked(&vault, Request::default(), "secret")?;
    assert_eq!(view.choices[0].0, "vault.txt · 9 B · Encrypted");
    assert_eq!(view.choices[0].1, "vault.txt");
    let member = preview_unlocked(
        &vault,
        Request {
            mode: Mode::Archive(Some("vault.txt".into())),
            ..Request::default()
        },
        "secret",
    )?;
    assert_eq!(member.text, "hush hush");
    assert_eq!(&*member.outputs[0].data, b"hush hush");
    // A wrong password cannot pick the encrypted member.
    assert!(
        preview_unlocked(
            &vault,
            Request {
                mode: Mode::Archive(Some("vault.txt".into())),
                ..Request::default()
            },
            "nope",
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn session_password_unlocks_zipcrypto_members_too() -> Result<()> {
    let dir = tempdir()?;
    let zip = dir.path().join("vault.zip");
    super::archive::write_zipcrypto_zip(&zip, "hush", &[("vault.txt", b"inside".as_slice())]);
    let locked = preview(&zip, Request::default())?;
    assert_eq!(locked.choices[0].0, "vault.txt · 6 B · Encrypted");
    assert_eq!(locked.choices[0].1, "");
    let view = preview_unlocked(&zip, Request::default(), "hush")?;
    assert_eq!(view.choices[0].1, "vault.txt");
    let member = preview_unlocked(
        &zip,
        Request {
            mode: Mode::Archive(Some("vault.txt".into())),
            ..Request::default()
        },
        "hush",
    )?;
    assert_eq!(member.text, "inside");
    assert_eq!(&*member.outputs[0].data, b"inside");
    Ok(())
}

#[test]
fn sqlite_wal_schema_filter_and_export_snapshot() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("wrong.txt");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        r#"
        PRAGMA journal_mode=WAL;
        CREATE TABLE "a""b"(k INTEGER PRIMARY KEY, text TEXT, data BLOB);
        CREATE INDEX idx ON "a""b"(text);
        CREATE VIEW ignored AS SELECT 1;
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<51)
            INSERT INTO "a""b" SELECT i,'row '||i,NULL FROM n;
        INSERT INTO "a""b" VALUES(52,'=formula',x'00ff');
    "#,
    )?;
    let original = fs::read(&path)?;
    let schema = preview(&path, Request::default())?;
    assert_eq!(schema.choices.len(), 1);
    assert!(schema.text.contains("CREATE INDEX"));
    assert!(schema.metadata.contains(&("Journal".into(), "wal".into())));
    let table = Request {
        mode: Mode::Sqlite(Some("a\"b".into())),
        ..Request::default()
    };
    assert_eq!(preview(&path, table.clone())?.next, Some(50));
    let req = Request {
        offset: 50,
        ..table.clone()
    };
    let second = preview(&path, req)?;
    assert_eq!(second.next, None);
    assert!(second.text.contains("row 51"));
    let filtered = preview(
        &path,
        Request {
            filter: "=formula".into(),
            ..table.clone()
        },
    )?;
    assert!(std::str::from_utf8(&filtered.outputs[0].data)?.contains("'=formula"));
    let row: serde_json::Value = serde_json::from_slice(&filtered.outputs[1].data)?;
    assert_eq!(row["k"], 52);
    assert_eq!(row["data"]["base64"], "AP8=");
    assert_eq!(fs::read(&path)?, original);
    db.execute_batch(r#"DROP TABLE "a""b";"#)?;
    assert!(preview(&path, table).is_err());
    Ok(())
}

#[test]
fn binary_property_list_exposes_xml_copy() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("preferences.plist");
    let xml = r#"<plist version="1.0"><dict><key>Enabled</key><true/></dict></plist>"#;
    fs::write(
        &path,
        crate::export::Export::BinaryPlist.convert("plist", xml)?,
    )?;
    let view = preview(&path, Request::default())?;
    assert!(view.text.contains("Enabled"));
    assert_eq!(view.outputs[0].data.as_ref(), view.text.as_bytes());
    Ok(())
}

#[test]
fn pset_printer_presets_inspect_as_xml_plist() -> Result<()> {
    let dir = tempdir()?;

    // XML plist PSET presets (#435) parse into a readable XML preview instead
    // of raw byte paging.
    let xml = dir.path().join("presets.pset");
    fs::write(
        &xml,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>Default Printer</key><string>Office</string><key>Presets</key><array><string>Last Used</string></array></dict></plist>"#,
    )?;
    let view = preview(&xml, Request::default())?;
    assert!(view.summary.contains("Printer presets"));
    assert!(view.text.contains("<key>Default Printer</key>"));
    assert!(view.text.contains("<string>Office</string>"));
    assert_eq!(
        view.metadata[0],
        ("Format".into(), "Apple XML property list".into())
    );
    assert_eq!(view.outputs[0].data.as_ref(), view.text.as_bytes());

    // Binary plist PSET gets the same structured XML treatment.
    let bin = dir.path().join("binary.pset");
    let value = plist::Value::Dictionary(
        [("Paper".to_owned(), plist::Value::String("A4".into()))]
            .into_iter()
            .collect(),
    );
    let mut file = File::create(&bin)?;
    value.to_writer_binary(&mut file)?;
    drop(file);
    let view = preview(&bin, Request::default())?;
    assert!(view.summary.contains("Printer presets"));
    assert!(view.text.contains("<key>Paper</key>"));

    // Malformed PSET content degrades to the bounded byte view, not an error.
    let bad = dir.path().join("damaged.pset");
    fs::write(&bad, b"\x00\x01not-a-plist")?;
    let view = preview(&bad, Request::default())?;
    assert!(matches!(view.mode, Mode::Bytes(_)));
    Ok(())
}

/// Minimal OFD (GB/T 33190) package: root OFD.xml → DocRoot → Document.xml
/// listing two pages whose Content.xml files hold extractable text.
fn write_ofd_fixture(path: &Path, broken_root: bool) -> Result<()> {
    use zip::{ZipWriter, write::SimpleFileOptions};
    let mut zip = ZipWriter::new(File::create(path)?);
    let opts = SimpleFileOptions::default();
    let mut add = |name: &str, data: &[u8]| -> Result<()> {
        zip.start_file(name, opts)?;
        zip.write_all(data)?;
        Ok(())
    };
    if broken_root {
        add("OFD.xml", b"<OFD><DocBody><DocRoot unbalanced=")?;
    } else {
        add(
            "OFD.xml",
            br#"<OFD xmlns="http://www.ofdspec.org/2016" DocType="OFD" Version="1.0">
<DocBody><DocRoot DocRoot="Doc_0/Document.xml"/></DocBody></OFD>"#,
        )?;
    }
    add(
        "Doc_0/Document.xml",
        br#"<Document xmlns="http://www.ofdspec.org/2016" DocType="OFD">
<CommonData><MaxPageNo>2</MaxPageNo><PageWidth>21000</PageWidth><PageHeight>29700</PageHeight></CommonData>
<Pages>
<Page ID="0" BaseLoc="Pages/Page_0/Content.xml"/>
<Page ID="1" BaseLoc="/Doc_0/Pages/Page_1/Content.xml"/>
</Pages></Document>"#,
    )?;
    add(
        "Doc_0/Pages/Page_0/Content.xml",
        br#"<Page xmlns="http://www.ofdspec.org/2016"><Content>
<PageBlock><TextObject ID="1" Boundary="0 0 100 100">
<TextCode Boundary="0 0 90 20">First page text</TextCode>
</TextObject></PageBlock></Content></Page>"#,
    )?;
    add(
        "Doc_0/Pages/Page_1/Content.xml",
        br#"<Page xmlns="http://www.ofdspec.org/2016"><Content>
<PageBlock><TextObject ID="1" Boundary="0 0 100 100">
<TextCode Boundary="0 0 90 20">Second page text</TextCode>
</TextObject></PageBlock></Content></Page>"#,
    )?;
    add("Doc_0/Res/res.dat", b"\x00\x01binary-resource")?;
    zip.finish()?;
    Ok(())
}

#[test]
fn ofd_fixed_layout_packages_inspect_pages_bounded() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("doc.ofd");
    write_ofd_fixture(&path, false)?;

    // Overview: structured document/page inspection, not a flat zip dump.
    let view = preview(&path, Request::default())?;
    assert!(view.summary.contains("OFD"), "{}", view.summary);
    assert!(view.summary.contains("2 pages"), "{}", view.summary);
    assert!(
        view.metadata.contains(&("Pages".into(), "2".into())),
        "{:?}",
        view.metadata
    );
    // Pages surface first, in document order, as readable choices.
    assert!(
        view.choices
            .iter()
            .any(|(label, name)| label.contains("page 1") && name.ends_with("Page_0/Content.xml")),
        "{:?}",
        view.choices
    );
    assert!(
        view.choices
            .iter()
            .any(|(label, name)| label.contains("page 2") && name.ends_with("Page_1/Content.xml")),
        "{:?}",
        view.choices
    );

    // Selecting a page extracts its bounded text (TextCode elements).
    let page = preview(
        &path,
        Request {
            mode: Mode::Archive(Some("Doc_0/Pages/Page_1/Content.xml".to_owned())),
            ..Request::default()
        },
    )?;
    assert!(page.text.contains("Second page text"), "{}", page.text);
    assert_eq!(
        page.metadata.iter().find(|(k, _)| k == "Page").unwrap().1,
        "2"
    );

    // Malformed OFD root degrades to the generic bounded archive listing: no
    // page metadata, just the raw entry list.
    let bad = dir.path().join("broken.ofd");
    write_ofd_fixture(&bad, true)?;
    let view = preview(&bad, Request::default())?;
    assert!(view.summary.contains("entries"), "{}", view.summary);
    assert!(
        !view.metadata.iter().any(|(k, _)| k == "Pages"),
        "{:?}",
        view.metadata
    );
    Ok(())
}

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn synthetic_mp4(brand: &[u8; 4], rotate_90: bool, trailing_moov: bool) -> Vec<u8> {
    // ftyp
    let mut ftyp_payload = Vec::new();
    ftyp_payload.extend_from_slice(brand);
    ftyp_payload.extend_from_slice(&0u32.to_be_bytes());
    ftyp_payload.extend_from_slice(b"isommp42");
    let ftyp = mp4_box(b"ftyp", &ftyp_payload);

    // mvhd v0: timescale 1000, duration 65000 ms (1:05)
    let mut mvhd_payload = vec![0u8; 20];
    mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd_payload[16..20].copy_from_slice(&65_000u32.to_be_bytes());
    let mvhd = mp4_box(b"mvhd", &mvhd_payload);

    // Video trak: tkhd (1920x1080 + optional 90 deg rotation) + mdia(mdhd/hdlr/minf/stbl/stsd/stts)
    let mut tkhd_payload = vec![0u8; 84];
    if rotate_90 {
        // a=0, b=1 (16.16)
        tkhd_payload[40..44].copy_from_slice(&0i32.to_be_bytes());
        tkhd_payload[44..48].copy_from_slice(&(1i32 << 16).to_be_bytes());
    } else {
        tkhd_payload[40..44].copy_from_slice(&(1i32 << 16).to_be_bytes());
    }
    tkhd_payload[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
    tkhd_payload[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
    let tkhd = mp4_box(b"tkhd", &tkhd_payload);

    // mdhd v0: timescale 30000, duration 1950000, lang "eng"
    let mut mdhd_payload = vec![0u8; 24];
    mdhd_payload[12..16].copy_from_slice(&30_000u32.to_be_bytes());
    mdhd_payload[16..20].copy_from_slice(&1_950_000u32.to_be_bytes());
    let eng_bits: u16 =
        (((b'e' - 0x60) as u16) << 10) | (((b'n' - 0x60) as u16) << 5) | ((b'g' - 0x60) as u16);
    mdhd_payload[20..22].copy_from_slice(&eng_bits.to_be_bytes());
    let mdhd = mp4_box(b"mdhd", &mdhd_payload);

    let mut hdlr_payload = vec![0u8; 16];
    hdlr_payload[8..12].copy_from_slice(b"vide");
    let hdlr = mp4_box(b"hdlr", &hdlr_payload);

    let mut stsd_entry = vec![0u8; 36];
    stsd_entry[0..4].copy_from_slice(&36u32.to_be_bytes());
    stsd_entry[4..8].copy_from_slice(b"avc1");
    stsd_entry[32..34].copy_from_slice(&1920u16.to_be_bytes());
    stsd_entry[34..36].copy_from_slice(&1080u16.to_be_bytes());
    let mut stsd_payload = vec![0u8; 8];
    stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&stsd_entry);
    let stsd = mp4_box(b"stsd", &stsd_payload);

    // stts: 1950 frames, delta 1000 => 30 fps
    let mut stts_payload = vec![0u8; 16];
    stts_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stts_payload[8..12].copy_from_slice(&1950u32.to_be_bytes());
    stts_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let stts = mp4_box(b"stts", &stts_payload);

    let stbl = mp4_box(b"stbl", &[stsd, stts].concat());
    let minf = mp4_box(b"minf", &stbl);
    let mdia = mp4_box(b"mdia", &[mdhd, hdlr, minf].concat());
    let video_trak = mp4_box(b"trak", &[tkhd, mdia].concat());

    // Audio trak: AAC stereo 48 kHz
    let mut ahdlr_payload = vec![0u8; 16];
    ahdlr_payload[8..12].copy_from_slice(b"soun");
    let ahdlr = mp4_box(b"hdlr", &ahdlr_payload);
    let mut astsd_entry = vec![0u8; 36];
    astsd_entry[0..4].copy_from_slice(&36u32.to_be_bytes());
    astsd_entry[4..8].copy_from_slice(b"mp4a");
    astsd_entry[24..26].copy_from_slice(&2u16.to_be_bytes());
    astsd_entry[32..34].copy_from_slice(&48_000u16.to_be_bytes());
    let mut astsd_payload = vec![0u8; 8];
    astsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    astsd_payload.extend_from_slice(&astsd_entry);
    let astbl = mp4_box(b"stbl", &mp4_box(b"stsd", &astsd_payload));
    let aminf = mp4_box(b"minf", &astbl);
    let amdia = mp4_box(b"mdia", &[ahdlr, aminf].concat());
    let audio_trak = mp4_box(b"trak", &amdia);

    let moov = mp4_box(b"moov", &[mvhd, video_trak, audio_trak].concat());
    let mdat = mp4_box(b"mdat", &[0u8; 256]);
    if trailing_moov {
        [ftyp, mdat, moov].concat()
    } else {
        [ftyp, moov, mdat].concat()
    }
}

fn ebml_elem(id: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    let len = data.len();
    assert!(len < 127);
    out.push(0x80 | (len as u8));
    out.extend_from_slice(data);
    out
}

fn synthetic_ebml_video(doc_type: &[u8], codec_id: &[u8]) -> Vec<u8> {
    let ebml = ebml_elem(
        &[0x1A, 0x45, 0xDF, 0xA3],
        &ebml_elem(&[0x42, 0x82], doc_type),
    );
    let scale = ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes());
    let dur = ebml_elem(&[0x44, 0x89], &12_500.0f32.to_be_bytes());
    let title = ebml_elem(&[0x7B, 0xA9], b"Sample Clip");
    let info = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &[scale, dur, title].concat());

    let ttype = ebml_elem(&[0x83], &[1]);
    let codec = ebml_elem(&[0x86], codec_id);
    let w = ebml_elem(&[0xB0], &1280u16.to_be_bytes());
    let h = ebml_elem(&[0xBA], &720u16.to_be_bytes());
    let vsettings = ebml_elem(&[0xE0], &[w, h].concat());
    let track = ebml_elem(&[0xAE], &[ttype, codec, vsettings].concat());
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &track);
    let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[info, tracks].concat());
    [ebml, segment].concat()
}

#[test]
fn video_containers_parse_metadata_read_only_without_clobbering() -> Result<()> {
    let dir = tempdir()?;

    // MP4 with trailing moov, 90° rotation, H.264 + AAC, eng language.
    let mp4_path = dir.path().join("phone.mp4");
    let mp4_bytes = synthetic_mp4(b"isom", true, true);
    fs::write(&mp4_path, &mp4_bytes)?;
    let view = preview(&mp4_path, Request::default())?;
    assert_eq!(view.mode, Mode::Video);
    assert!(view.summary.contains("MP4"));
    assert!(view.summary.contains("1920×1080"));
    assert!(view.summary.contains("1:05"));
    assert!(view.summary.contains("H.264 / AVC"));
    assert!(
        view.metadata
            .contains(&("Dimensions".into(), "1920 × 1080 px".into()))
    );
    assert!(view.metadata.contains(&("Rotation".into(), "90°".into())));
    assert!(
        view.metadata
            .contains(&("Frame rate".into(), "30 fps".into()))
    );
    assert!(view.metadata.contains(&("Languages".into(), "eng".into())));
    assert!(
        view.metadata
            .iter()
            .any(|(k, v)| k == "Audio codec" && v.contains("AAC") && v.contains("Stereo"))
    );
    let json: serde_json::Value = serde_json::from_slice(&view.outputs[0].data)?;
    assert_eq!(json["width"], 1920);
    assert_eq!(json["height"], 1080);
    assert_eq!(fs::read(&mp4_path)?, mp4_bytes);

    // QuickTime MOV container.
    let mov_path = dir.path().join("camera.mov");
    fs::write(&mov_path, synthetic_mp4(b"qt  ", false, false))?;
    let mov_view = preview(&mov_path, Request::default())?;
    assert_eq!(mov_view.mode, Mode::Video);
    assert!(mov_view.summary.starts_with("MOV"));

    // WebM & MKV EBML containers.
    let webm_path = dir.path().join("demo.webm");
    fs::write(&webm_path, synthetic_ebml_video(b"webm", b"V_VP9"))?;
    let webm_view = preview(&webm_path, Request::default())?;
    assert_eq!(webm_view.mode, Mode::Video);
    assert!(webm_view.summary.contains("WebM"));
    assert!(webm_view.summary.contains("1280×720"));
    assert!(webm_view.summary.contains("VP9"));
    assert!(
        webm_view
            .metadata
            .contains(&("Title".into(), "Sample Clip".into()))
    );

    let mkv_path = dir.path().join("episode.mkv");
    fs::write(&mkv_path, synthetic_ebml_video(b"matroska", b"V_AV1"))?;
    let mkv_view = preview(&mkv_path, Request::default())?;
    assert_eq!(mkv_view.mode, Mode::Video);
    assert!(mkv_view.summary.contains("MKV"));
    assert!(mkv_view.summary.contains("AV1"));

    // Corrupt MP4 yields a safe read-only warning card instead of panicking or modifying bytes.
    let broken_path = dir.path().join("broken.mp4");
    fs::write(&broken_path, b"corrupt-mp4-data")?;
    let broken_view = preview(&broken_path, Request::default())?;
    assert_eq!(broken_view.mode, Mode::Video);
    assert!(broken_view.warning.is_some());
    assert_eq!(fs::read(&broken_path)?, b"corrupt-mp4-data");

    // Inspector quick_metadata_rows works for video and returns None for non-video.
    assert!(video::quick_metadata_rows(&mp4_path).is_some());
    let txt_path = dir.path().join("plain.txt");
    fs::write(&txt_path, b"hello")?;
    assert!(video::quick_metadata_rows(&txt_path).is_none());

    // Cancellation stops inspection cleanly.
    assert!(
        read(
            &mp4_path,
            &Request::default(),
            None,
            Arc::new(AtomicBool::new(true))
        )
        .is_err()
    );
    Ok(())
}

/// One shared EPUB fixture (#383): a nav-backed two-chapter book with a
/// spine-only third chapter, a zip-slip entry, and ZIP order differing from
/// spine order. The reading-surface seam tests and the legacy pager test
/// both consume it.
fn write_epub_fixture(path: &std::path::Path) -> Result<()> {
    use zip::{ZipWriter, write::SimpleFileOptions};
    let mut zip = ZipWriter::new(File::create(path)?);
    let opts = SimpleFileOptions::default();

    zip.start_file("mimetype", opts)?;
    zip.write_all(b"application/epub+zip")?;

    zip.start_file("META-INF/container.xml", opts)?;
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )?;

    // Intentionally put ch2 before ch1 in ZIP order to verify spine reading order wins.
    zip.start_file("OEBPS/ch2.xhtml", opts)?;
    zip.write_all(b"<html xmlns='http://www.w3.org/1999/xhtml'><body><h1>Second</h1><p>Body two.</p></body></html>")?;

    zip.start_file("OEBPS/ch1.xhtml", opts)?;
    zip.write_all(b"<!DOCTYPE html><html xmlns='http://www.w3.org/1999/xhtml'><head><title>Ignored</title></head><body><h1>First</h1><p>Hello&nbsp;reader&mdash;welcome!</p><script>evil()</script></body></html>")?;

    zip.start_file("OEBPS/nav.xhtml", opts)?;
    zip.write_all(
        br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body>
  <nav epub:type="toc">
    <ol>
      <li><a href="ch1.xhtml">Getting Started</a></li>
      <li><a href="ch2.xhtml#top">Deep Dive</a></li>
      <li><a href="../../etc/passwd">Evil Escape</a></li>
    </ol>
  </nav>
</body>
</html>"#,
    )?;

    zip.start_file("OEBPS/content.opf", opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Pocket Rust</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="evil" href="../../escape.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="c1"/>
    <itemref idref="c2"/>
    <itemref idref="evil"/>
  </spine>
</package>"#,
    )?;

    // Also include a zip-slip archive entry to ensure it remains disabled.
    zip.start_file("../outside.xhtml", opts)?;
    zip.write_all(b"<p>nope</p>")?;
    zip.finish()?;
    Ok(())
}

#[test]
fn epub_extracts_metadata_spine_outline_chapters_and_blocks_zip_slip() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("handbook.epub");
    write_epub_fixture(&path)?;

    let original = fs::read(&path)?;
    let overview = preview(&path, Request::default())?;
    assert!(overview.summary.contains("EPUB"));
    assert!(overview.summary.contains("Pocket Rust"));
    assert!(overview.summary.contains("2 chapters"));
    assert!(
        overview
            .metadata
            .contains(&("Title".into(), "Pocket Rust".into()))
    );
    assert!(
        overview
            .metadata
            .contains(&("Author".into(), "Ada Lovelace".into()))
    );
    assert!(
        overview
            .metadata
            .contains(&("Language".into(), "en".into()))
    );
    assert!(overview.text.contains("Pocket Rust"));
    assert!(overview.text.contains("Getting Started"));
    assert!(overview.text.contains("Deep Dive"));
    assert!(
        overview
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("unsafe"))
    );
    // First two choices must follow spine reading order (ch1 then ch2), not ZIP order.
    assert_eq!(overview.choices[0].1, "OEBPS/ch1.xhtml");
    assert!(overview.choices[0].0.contains("Ch 1 · Getting Started"));
    assert_eq!(overview.choices[1].1, "OEBPS/ch2.xhtml");
    assert!(overview.choices[1].0.contains("Ch 2 · Deep Dive"));
    // Unsafe zip entry must remain unselectable.
    assert!(
        overview
            .choices
            .iter()
            .all(|(_, key)| key != "../outside.xhtml")
    );
    // Outline Markdown export is present.
    assert_eq!(overview.outputs[0].filename, "outline.md");
    assert!(std::str::from_utf8(&overview.outputs[0].data)?.contains("# Pocket Rust"));

    // Selecting chapter 1 extracts clean text + Markdown without scripts.
    let ch1 = preview(
        &path,
        Request {
            mode: Mode::Archive(Some("OEBPS/ch1.xhtml".into())),
            ..Request::default()
        },
    )?;
    assert!(ch1.summary.contains("Ch 1/2"));
    assert!(ch1.summary.contains("Getting Started"));
    assert!(ch1.text.contains("First"));
    assert!(ch1.text.contains("Hello reader\u{2014}welcome!"));
    assert!(!ch1.text.contains("evil()"));
    assert!(!ch1.text.contains("Ignored"));
    assert_eq!(ch1.outputs[0].filename, "chapter.txt");
    assert_eq!(ch1.outputs[1].filename, "chapter.md");
    assert!(std::str::from_utf8(&ch1.outputs[1].data)?.contains("# First"));

    // Attempting to select the zip-slip entry fails cleanly.
    assert!(
        preview(
            &path,
            Request {
                mode: Mode::Archive(Some("../outside.xhtml".into())),
                ..Request::default()
            }
        )
        .is_err()
    );
    assert_eq!(fs::read(&path)?, original);
    Ok(())
}

#[test]
fn epub_reading_surface_seam_resolves_chapters_and_content() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("handbook.epub");
    write_epub_fixture(&path)?;

    // The book seam classifies the archive and resolves the navigation-backed
    // chapter list, not raw spine order.
    let book = epub_book(&path, &Arc::default())?.expect("epub archive classifies as a book");
    let resolved = book.resolved_chapters();
    assert_eq!(
        resolved
            .iter()
            .map(|ch| ch.title.as_str())
            .collect::<Vec<_>>(),
        ["Getting Started", "Deep Dive"]
    );
    // The seam's navigation helpers clamp both ends over the same list.
    assert_eq!(previous_chapter(0, &resolved), 0);
    assert_eq!(next_chapter(1, &resolved), 1);

    // Chapter content extraction returns clean plain text for a real member.
    let content = epub_chapter_content(&path, "OEBPS/ch1.xhtml", &Arc::default())?;
    let ChapterContent::Available { plain, .. } = content else {
        panic!("a present chapter must extract");
    };
    assert!(plain.contains("Hello reader"));
    assert!(!plain.contains("evil()"));

    // A missing member degrades to Unavailable instead of erroring.
    assert_eq!(
        epub_chapter_content(&path, "OEBPS/missing.xhtml", &Arc::default())?,
        ChapterContent::Unavailable
    );
    assert_eq!(fs::read(&path)?, fs::read(&path)?);
    Ok(())
}

#[test]
fn epub_books_route_to_the_epub_viewer_and_other_zips_stay_paged() -> Result<()> {
    use crate::viewer::{FileRoute, ViewerKind, file_route};
    let dir = tempdir()?;
    let book = dir.path().join("book.epub");
    write_epub_fixture(&book)?;
    assert_eq!(file_route(&book), FileRoute::Viewer(ViewerKind::Epub));
    // The `mimetype` member classifies a book without the extension.
    let renamed = dir.path().join("book.zip");
    fs::copy(&book, &renamed)?;
    assert_eq!(file_route(&renamed), FileRoute::Viewer(ViewerKind::Epub));

    let plain = dir.path().join("plain.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&plain)?);
    zip.start_file("notes.txt", zip::write::SimpleFileOptions::default())?;
    zip.write_all(b"notes")?;
    zip.finish()?;
    assert_eq!(file_route(&plain), FileRoute::Paged);
    Ok(())
}

#[test]
fn epub_reading_surface_seam_rejects_non_epub_archives() -> Result<()> {
    use zip::{ZipWriter, write::SimpleFileOptions};
    let dir = tempdir()?;
    let path = dir.path().join("plain.zip");
    let mut zip = ZipWriter::new(File::create(&path)?);
    zip.start_file("notes.txt", SimpleFileOptions::default())?;
    zip.write_all(b"plain notes")?;
    zip.finish()?;

    assert!(matches!(epub_book(&path, &Arc::default())?, None));
    Ok(())
}

#[test]
fn epub_export_plan_requires_readable_text_in_the_requested_scope() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("handbook.epub");
    write_epub_fixture(&path)?;
    let order = [
        ("Missing".into(), "OEBPS/missing.xhtml".into()),
        ("Readable".into(), "OEBPS/ch1.xhtml".into()),
    ];
    assert!(validate_epub_export_plan(&path, &[], None).is_err());
    assert!(validate_epub_export_plan(&path, &order, Some(0)).is_err());
    validate_epub_export_plan(&path, &order, None)?;
    validate_epub_export_plan(&path, &order, Some(1))?;
    Ok(())
}

#[test]
fn epub_exports_whole_book_to_pdf_in_reading_order() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("handbook.epub");
    write_epub_fixture(&path)?;

    // The reading surface's plan drives the export: resolved chapters in
    // reading order as (title, member) pairs, an unreadable member among
    // them counted as skipped rather than failing the run.
    let book = epub_book(&path, &Arc::default())?.expect("epub classifies as a book");
    let order: Vec<(String, String)> = book
        .resolved_chapters()
        .iter()
        .map(|ch| (ch.title.clone(), book.chapters[ch.spine_index].path.clone()))
        .chain(std::iter::once((
            "Ghost".to_string(),
            "OEBPS/missing.xhtml".to_string(),
        )))
        .collect();

    let export = export_book_pdf(&path, &order, &Arc::default())?;
    assert_eq!(export.chapters_skipped, 1);
    assert!(export.page_count >= 1);
    assert!(export.bytes.starts_with(b"%PDF-1.4"));
    let text = String::from_utf8_lossy(&export.bytes);
    assert!(text.contains("Getting Started"));
    assert!(text.contains("Deep Dive"));
    Ok(())
}

#[test]
fn epub_export_refuses_books_with_zero_readable_chapters() -> Result<()> {
    use zip::{ZipWriter, write::SimpleFileOptions};
    let dir = tempdir()?;
    let path = dir.path().join("blank.epub");
    let mut zip = ZipWriter::new(File::create(&path)?);
    let opts = SimpleFileOptions::default();
    zip.start_file("mimetype", opts)?;
    zip.write_all(b"application/epub+zip")?;
    zip.start_file("META-INF/container.xml", opts)?;
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )?;
    zip.start_file("OEBPS/content.opf", opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Blank</dc:title>
    <dc:language>en</dc:language>
  </metadata>
  <manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest>
  <spine><itemref idref="c1"/></spine>
</package>"#,
    )?;
    zip.start_file("OEBPS/ch1.xhtml", opts)?;
    zip.write_all(b"<html xmlns='http://www.w3.org/1999/xhtml'><body></body></html>")?;
    zip.finish()?;

    let order = [("Only".to_string(), "OEBPS/ch1.xhtml".to_string())];
    assert!(validate_epub_export_plan(&path, &order, None).is_err());
    let err = export_book_pdf(&path, &order, &Arc::default()).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("readable chapters"));
    Ok(())
}

// Committed tiny binary fixtures (stored-method RAR4/RAR5 volumes crafted by
// scripts; see fixtures/ provenance in #411). They exercise the real UnRAR
// parser, which pure test code cannot synthesize.
const RAR_BASIC: &[u8] = include_bytes!("fixtures/basic.rar");
const RAR_BASIC5: &[u8] = include_bytes!("fixtures/basic5.rar");
const RAR_FOLDERS: &[u8] = include_bytes!("fixtures/folders.rar");
const RAR_SPLIT: &[u8] = include_bytes!("fixtures/split.rar");
const RAR_SPLIT5: &[u8] = include_bytes!("fixtures/split5.rar");

#[test]
fn rar_listing_member_preview_and_read_only_source() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("basic.rar");
    fs::write(&path, RAR_BASIC)?;
    let original = fs::read(&path)?;
    let view = preview(&path, Request::default())?;
    assert!(
        view.metadata
            .iter()
            .any(|(k, v)| k == "Container" && v == "RAR")
    );
    assert_eq!(view.choices[0].1, "docs/note.txt");
    assert_eq!(view.choices[1].1, "readme.md");
    let manifest: serde_json::Value = serde_json::from_slice(&view.outputs.last().unwrap().data)?;
    assert_eq!(manifest[0]["name"], "docs/note.txt");
    assert_eq!(manifest[0]["method"], "STORE");
    let member = preview(
        &path,
        Request {
            mode: Mode::Archive(Some("docs/note.txt".into())),
            ..Request::default()
        },
    )?;
    assert_eq!(member.text, "hello rar\n");
    assert_eq!(&*member.outputs[0].data, b"hello rar\n");
    // Browsing never modifies the source archive.
    assert_eq!(fs::read(&path)?, original);
    Ok(())
}

#[test]
fn rar5_listing_matches_rar4_surface() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("basic5.rar");
    fs::write(&path, RAR_BASIC5)?;
    let view = preview(&path, Request::default())?;
    assert!(
        view.metadata
            .iter()
            .any(|(k, v)| k == "Container" && v == "RAR")
    );
    assert_eq!(view.choices[0].1, "docs/note.txt");
    let member = preview(
        &path,
        Request {
            mode: Mode::Archive(Some("docs/note.txt".into())),
            ..Request::default()
        },
    )?;
    assert_eq!(member.text, "hello rar\n");
    Ok(())
}

#[test]
fn rar_marks_unsafe_paths_and_folders() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("folders.rar");
    fs::write(&path, RAR_FOLDERS)?;
    let view = preview(&path, Request::default())?;
    let find = |needle: &str| {
        view.choices
            .iter()
            .find(|(label, _)| label.contains(needle))
            .unwrap_or_else(|| panic!("entry {needle:?} missing in {:?}", view.choices))
    };
    let (folder_label, folder_key) = find("Folder/link");
    assert!(folder_label.contains("docs") && folder_key.is_empty());
    let (escape_label, escape_key) = find("Unsafe path");
    assert!(escape_label.contains("outside.txt") && escape_key.is_empty());
    let (deep_label, deep_key) = find("docs/deep.txt");
    assert!(!deep_key.is_empty() && deep_label.contains("STORE"));
    assert!(
        preview(
            &path,
            Request {
                mode: Mode::Archive(Some("docs/deep.txt".into())),
                ..Request::default()
            }
        )?
        .text
        .contains("nested")
    );
    Ok(())
}

#[test]
fn rar_split_volumes_are_refused() -> Result<()> {
    for bytes in [RAR_SPLIT, RAR_SPLIT5] {
        let dir = tempdir()?;
        let path = dir.path().join("split.rar");
        fs::write(&path, bytes)?;
        let Err(err) = preview(&path, Request::default()) else {
            panic!("split RAR must be refused");
        };
        assert!(
            err.to_string().contains("Split or multi-volume RAR"),
            "unexpected refusal message: {err}"
        );
    }
    Ok(())
}
/// The reading surface's plan for the handbook fixture, plus a trailing
/// unreadable member the way a damaged book presents one.
fn handbook_order(path: &std::path::Path) -> Vec<(String, String)> {
    let book = epub_book(path, &Arc::default()).unwrap().unwrap();
    let mut order: Vec<(String, String)> = book
        .resolved_chapters()
        .iter()
        .map(|ch| (ch.title.clone(), book.chapters[ch.spine_index].path.clone()))
        .collect();
    order.push(("Ghost".to_string(), "OEBPS/missing.xhtml".to_string()));
    order
}

fn handbook_path(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let path = dir.path().join("handbook.epub");
    write_epub_fixture(&path).unwrap();
    path
}

#[test]
fn epub_exports_whole_book_to_text_and_markdown_in_reading_order() -> Result<()> {
    let dir = tempdir()?;
    let path = handbook_path(&dir);
    let order = handbook_order(&path);

    let text = export_book_text(&path, &order, EpubTextFormat::Text, &Arc::default())?;
    assert_eq!(text.chapters_exported, 2);
    assert_eq!(text.chapters_skipped, 1);
    assert!(!text.truncated);
    let body = String::from_utf8(text.bytes)?;
    // Reading order, plain extraction verbatim per chapter: ch1 then ch2.
    let ch1 = "First\n\nHello reader—welcome!\n";
    let ch2 = "Second\n\nBody two.\n";
    assert!(body.contains(ch1));
    assert!(body.contains(ch2));
    assert!(body.find(ch1).unwrap() < body.find(ch2).unwrap());
    // Skipped chapter contributes nothing, not even a placeholder heading.
    assert!(!body.contains("Ghost"));

    let markdown = export_book_text(&path, &order, EpubTextFormat::Markdown, &Arc::default())?;
    assert_eq!(markdown.chapters_exported, 2);
    assert_eq!(markdown.chapters_skipped, 1);
    let body = String::from_utf8(markdown.bytes)?;
    assert!(body.contains("# First\n"));
    assert!(body.contains("# Second\n"));
    assert!(body.find("# First").unwrap() < body.find("# Second").unwrap());
    Ok(())
}

#[test]
fn epub_exports_single_chapter_text_and_markdown_from_the_plan() -> Result<()> {
    let dir = tempdir()?;
    let path = handbook_path(&dir);
    let order = handbook_order(&path);

    let text = export_chapter_text(&path, 1, &order, EpubTextFormat::Text, &Arc::default())?;
    assert_eq!(text.chapters_exported, 1);
    assert_eq!(text.chapters_skipped, 0);
    assert_eq!(String::from_utf8(text.bytes)?, "Second\n\nBody two.\n");

    let markdown =
        export_chapter_text(&path, 0, &order, EpubTextFormat::Markdown, &Arc::default())?;
    assert_eq!(
        String::from_utf8(markdown.bytes)?,
        "# First\n\nHello reader—welcome!\n"
    );
    Ok(())
}

#[test]
fn epub_chapter_export_refuses_out_of_range_and_unreadable_chapters() -> Result<()> {
    let dir = tempdir()?;
    let path = handbook_path(&dir);
    let order = handbook_order(&path);

    let err =
        export_chapter_text(&path, 3, &order, EpubTextFormat::Text, &Arc::default()).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("chapter"));

    // The trailing plan entry is the missing member: a chapter-scoped
    // export of it refuses instead of writing an empty file.
    let err =
        export_chapter_text(&path, 2, &order, EpubTextFormat::Text, &Arc::default()).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("readable"));
    Ok(())
}

#[test]
fn epub_text_exports_refuse_books_with_zero_readable_chapters() -> Result<()> {
    use zip::{ZipWriter, write::SimpleFileOptions};
    let dir = tempdir()?;
    let path = dir.path().join("blank.epub");
    let mut zip = ZipWriter::new(File::create(&path)?);
    let opts = SimpleFileOptions::default();
    zip.start_file("mimetype", opts)?;
    zip.write_all(b"application/epub+zip")?;
    zip.start_file("META-INF/container.xml", opts)?;
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )?;
    zip.start_file("OEBPS/content.opf", opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Blank</dc:title>
    <dc:language>en</dc:language>
  </metadata>
  <manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest>
  <spine><itemref idref="c1"/></spine>
</package>"#,
    )?;
    zip.start_file("OEBPS/ch1.xhtml", opts)?;
    zip.write_all(b"<html xmlns='http://www.w3.org/1999/xhtml'><body></body></html>")?;
    zip.finish()?;

    let order = [("Only".to_string(), "OEBPS/ch1.xhtml".to_string())];
    for format in [EpubTextFormat::Text, EpubTextFormat::Markdown] {
        let err = export_book_text(&path, &order, format, &Arc::default()).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("readable chapters"));
    }
    // An empty plan refuses the same way.
    let err = export_book_text(&path, &[], EpubTextFormat::Text, &Arc::default()).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("readable chapters"));
    Ok(())
}

#[test]
fn epub_text_export_summary_is_a_pure_seam() {
    let plain = text_export_summary(&EpubTextExport {
        bytes: Vec::new(),
        chapters_exported: 1,
        chapters_skipped: 0,
        truncated: false,
    });
    assert_eq!(plain, "Exported 1 chapter");
    let full = text_export_summary(&EpubTextExport {
        bytes: Vec::new(),
        chapters_exported: 3,
        chapters_skipped: 2,
        truncated: true,
    });
    assert_eq!(
        full,
        "Exported 3 chapters · 2 chapters skipped · stopped at the 32 MiB cap"
    );
}

#[test]
fn illustrator_without_pdf_data_opens_with_a_read_only_notice() -> Result<()> {
    let dir = tempdir()?;
    for (name, bytes) in [
        (
            "legacy.ai",
            &b"%!PS-Adobe-3.0\n%%Creator: Adobe Illustrator\n"[..],
        ),
        ("damaged.ai", &b"\x00\x01garbage"[..]),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, bytes)?;
        assert_eq!(
            crate::viewer::file_route(&path),
            crate::viewer::FileRoute::Paged
        );
        let view = preview(&path, Request::default())?;
        assert_eq!(view.warning.as_deref(), Some(AI_WITHOUT_PDF));
        assert_eq!(fs::read(&path)?, bytes);
    }
    Ok(())
}

#[test]
fn ofd_pages_outside_a_pages_folder_stay_readable() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("flat.ofd");
    let mut zip = zip::ZipWriter::new(File::create(&path)?);
    for (name, body) in [
        (
            "OFD.xml",
            "<OFD><DocRoot>Doc_0/Document.xml</DocRoot></OFD>",
        ),
        (
            "Doc_0/Document.xml",
            r#"<Document><Page BaseLoc="one.xml"/></Document>"#,
        ),
        (
            "Doc_0/one.xml",
            "<Page><TextCode>Flat page text</TextCode></Page>",
        ),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        std::io::Write::write_all(&mut zip, body.as_bytes())?;
    }
    zip.finish()?;
    let view = preview(&path, Request::default())?;
    assert!(view.choices[0].0.contains("page 1"), "{:?}", view.choices);
    let page = preview(
        &path,
        Request {
            mode: Mode::Archive(Some("Doc_0/one.xml".to_owned())),
            ..Request::default()
        },
    )?;
    assert!(page.text.contains("Flat page text"), "{}", page.text);
    Ok(())
}
