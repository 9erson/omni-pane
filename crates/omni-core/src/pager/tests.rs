use super::*;
use std::{fs, io::Write};
use tempfile::tempdir;

fn preview(path: &Path, req: Request) -> Result<Preview> {
    read(path, &req, Arc::default())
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
    assert!(read(&path, &req, Arc::new(AtomicBool::new(true))).is_err());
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
