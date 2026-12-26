use super::*;

/// 0.2 s tones generated with FFmpeg's `lavfi` sine source, without metadata.
const FIXTURES: [(&str, &[u8]); 7] = [
    ("tone.mp3", include_bytes!("fixtures/tone.mp3")),
    ("tone.flac", include_bytes!("fixtures/tone.flac")),
    ("tone.m4a", include_bytes!("fixtures/tone.m4a")),
    ("tone.ogg", include_bytes!("fixtures/tone.ogg")),
    ("tone.opus", include_bytes!("fixtures/tone.opus")),
    ("tone.aiff", include_bytes!("fixtures/tone.aiff")),
    ("tone.wav", include_bytes!("fixtures/tone.wav")),
];

fn png() -> Cover {
    Cover::new(include_bytes!("fixtures/cover.png").to_vec()).unwrap()
}

fn jpeg() -> Cover {
    Cover::new(include_bytes!("fixtures/cover.jpg").to_vec()).unwrap()
}

fn chunk<'a>(bytes: &'a [u8], id: &[u8], little: bool) -> &'a [u8] {
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let raw: [u8; 4] = bytes[at + 4..at + 8].try_into().unwrap();
        let size = if little {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        } as usize;
        if &bytes[at..at + 4] == id {
            return &bytes[at + 8..at + 8 + size];
        }
        at += 8 + size + size % 2;
    }
    panic!("chunk not found");
}

fn ogg_packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    let (mut at, mut packets, mut open) = (0, vec![], vec![]);
    while at + 27 <= bytes.len() {
        assert_eq!(&bytes[at..at + 4], b"OggS");
        let segments = bytes[at + 26] as usize;
        let table = &bytes[at + 27..at + 27 + segments];
        let mut data = at + 27 + segments;
        for &len in table {
            open.extend_from_slice(&bytes[data..data + len as usize]);
            data += len as usize;
            if len < 255 {
                packets.push(std::mem::take(&mut open));
            }
        }
        at = data;
    }
    packets
}

/// The compressed or PCM audio, independent of where tags sit around it.
fn payload(name: &str, bytes: &[u8]) -> Vec<u8> {
    match name.rsplit('.').next().unwrap() {
        "wav" => chunk(bytes, b"data", true).to_vec(),
        "aiff" => chunk(bytes, b"SSND", false).to_vec(),
        "flac" => {
            let mut at = 4;
            loop {
                let last = bytes[at] & 0x80 != 0;
                let len = u32::from_be_bytes([0, bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                at += 4 + len as usize;
                if last {
                    break bytes[at..].to_vec();
                }
            }
        }
        "mp3" => {
            let mut start = 0;
            if bytes.starts_with(b"ID3") {
                let size = bytes[6..10]
                    .iter()
                    .fold(0usize, |n, &b| (n << 7) | b as usize);
                start = 10 + size;
                while bytes[start] == 0 {
                    start += 1;
                }
            }
            bytes[start..].to_vec()
        }
        "m4a" => {
            let mut at = 0;
            loop {
                let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
                if &bytes[at + 4..at + 8] == b"mdat" {
                    break bytes[at + 8..at + size].to_vec();
                }
                at += size;
            }
        }
        ext => ogg_packets(bytes)
            .split_off(if ext == "opus" { 2 } else { 3 })
            .concat(),
    }
}

fn place(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

/// Stage `patch` over `path` and swap the result in.
fn apply(path: &Path, patch: &TagPatch) {
    let stage = JobStage::beside(path).unwrap();
    let staged = stage_tagged(path, patch, &stage).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    fs::rename(staged, path).unwrap();
}

fn full_patch(cover: Cover) -> TagPatch {
    let mut patch = TagPatch::default();
    for (field, value) in Field::ALL.into_iter().zip([
        "Título",
        "An Artist",
        "An Album",
        "Various",
        "3/12",
        "1/2",
        "2024",
        "Jazz",
        "A Composer",
        "A comment",
    ]) {
        patch.set(field, value);
    }
    patch.cover = TagEdit::Set(cover);
    patch
}

#[test]
fn every_format_round_trips_tags_and_cover_without_touching_audio() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in FIXTURES {
        let path = place(dir.path(), name, bytes);
        for cover in [png(), jpeg()] {
            let patch = full_patch(cover.clone());
            apply(&path, &patch);
            let tags = read(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
            for (field, edit) in &patch.fields {
                let TagEdit::Set(value) = edit else {
                    unreachable!()
                };
                assert_eq!(tags.fields.get(field), Some(value), "{name} {field:?}");
            }
            assert_eq!(tags.cover, Some(cover), "{name}");
        }
        assert!(
            payload(name, &fs::read(&path).unwrap()) == payload(name, bytes),
            "{name}: audio changed"
        );

        let mut clear = TagPatch::default();
        Field::ALL.into_iter().for_each(|f| clear.clear(f));
        clear.cover = TagEdit::Clear;
        apply(&path, &clear);
        assert_eq!(read(&path).unwrap(), AudioTags::default(), "{name}");
        assert!(
            payload(name, &fs::read(&path).unwrap()) == payload(name, bytes),
            "{name}: audio changed on clear"
        );
    }
}

#[test]
fn a_patch_keeps_the_fields_it_does_not_name() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in FIXTURES {
        let path = place(dir.path(), name, bytes);
        apply(&path, &full_patch(png()));
        let before = read(&path).unwrap();
        let mut patch = TagPatch::default();
        patch.set(Field::Album, "Shared Album");
        patch.fields.insert(Field::Title, TagEdit::KeepExisting);
        apply(&path, &patch);
        let mut expected = before;
        expected.fields.insert(Field::Album, "Shared Album".into());
        assert_eq!(read(&path).unwrap(), expected, "{name}");
    }
}

#[test]
fn a_stale_id3v1_tag_is_patched_with_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = FIXTURES[0].1.to_vec();
    let mut v1 = [0u8; 128];
    v1[..3].copy_from_slice(b"TAG");
    v1[3..6].copy_from_slice(b"Old");
    v1[127] = 255;
    bytes.extend_from_slice(&v1);
    let path = place(dir.path(), "old.mp3", &bytes);
    assert_eq!(read(&path).unwrap().fields[&Field::Title], "Old");
    let mut patch = TagPatch::default();
    patch.clear(Field::Title);
    apply(&path, &patch);
    assert!(!read(&path).unwrap().fields.contains_key(&Field::Title));
}

#[test]
fn unmapped_wav_chunks_and_custom_comments_survive() {
    let dir = tempfile::tempdir().unwrap();
    let mut wav = FIXTURES[6].1.to_vec();
    wav.extend_from_slice(b"cue \x04\0\0\0\0\0\0\0");
    let size = (wav.len() - 8) as u32;
    wav[4..8].copy_from_slice(&size.to_le_bytes());
    let path = place(dir.path(), "cue.wav", &wav);
    apply(&path, &full_patch(png()));
    assert_eq!(chunk(&fs::read(&path).unwrap(), b"cue ", true), [0; 4]);

    let path = place(dir.path(), "custom.flac", FIXTURES[1].1);
    let mut file = FlacFile::read_from(&mut File::open(&path).unwrap(), ParseOptions::new());
    let file = file.as_mut().unwrap();
    let mut comments = file.remove_vorbis_comments().unwrap_or_default();
    comments.insert("MYKEY".into(), "mine".into());
    file.set_vorbis_comments(comments);
    file.save_to_path(&path, WriteOptions::default()).unwrap();
    apply(&path, &full_patch(png()));
    assert!(
        fs::read(&path)
            .unwrap()
            .windows(10)
            .any(|w| w == b"MYKEY=mine")
    );
}

#[test]
fn staging_reads_the_source_only_and_refuses_bad_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = place(dir.path(), "tone.flac", FIXTURES[1].1);
    let stage = JobStage::beside(&path).unwrap();
    stage_tagged(&path, &full_patch(png()), &stage).unwrap();
    assert_eq!(fs::read(&path).unwrap(), FIXTURES[1].1);

    for (field, value) in [
        (Field::Track, "three"),
        (Field::Track, "1/2/3"),
        (Field::Year, "98"),
    ] {
        let mut patch = TagPatch::default();
        patch.set(field, value);
        assert!(patch.validate().is_err(), "{value}");
    }
    assert!(Cover::new(b"GIF89a".to_vec()).is_err());
    assert!(Cover::new(b"\x89PNG\r\n\x1a\ntruncated".to_vec()).is_err());
    assert!(Cover::new(vec![0xff; MAX_COVER_BYTES + 1]).is_err());
    let text = place(dir.path(), "not-audio.mp3", b"hello");
    assert!(read(&text).is_err());
    assert_eq!(
        copy_path(Path::new("/a/b.c.m4a")),
        Path::new("/a/b.c-copy.m4a")
    );
    assert!(is_taggable(Path::new("x.AIFF")));
    assert!(!is_taggable(Path::new("x.caf")));
}

#[test]
fn new_audio_takes_over_the_tags_and_cover_of_the_file_it_replaces() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in FIXTURES {
        let source = place(dir.path(), name, bytes);
        apply(&source, &full_patch(png()));
        let encoded = place(dir.path(), &format!("new-{name}"), bytes);
        carry_tags(&source, &encoded).unwrap_or_else(|e| panic!("{name}: {e}"));
        let kept = read(&encoded).unwrap();
        assert_eq!(kept, read(&source).unwrap(), "{name}");
        assert_eq!(kept.fields[&Field::Title], "Título", "{name}");
        assert_eq!(kept.cover, Some(png()), "{name}");
        assert_eq!(
            payload(name, &fs::read(&encoded).unwrap()),
            payload(name, bytes),
            "{name}: audio untouched"
        );
    }
}

#[test]
fn notes_about_the_old_encoding_are_not_carried() {
    use lofty::id3::v2::{CommentFrame, Frame, FrameId, TextInformationFrame};
    use lofty::{TextEncoding, tag::Accessor as _};
    let dir = tempfile::tempdir().unwrap();
    let (name, bytes) = FIXTURES[0];
    let source = place(dir.path(), name, bytes);
    let mut tag = Id3v2Tag::default();
    tag.set_title("Kept".into());
    tag.insert(Frame::Text(TextInformationFrame::new(
        FrameId::Valid("TLEN".into()),
        TextEncoding::UTF8,
        "200",
    )));
    tag.insert(Frame::Comment(CommentFrame::new(
        TextEncoding::UTF8,
        *b"eng",
        "iTunSMPB",
        " 00000000 00000210",
    )));
    let mut file =
        MpegFile::read_from(&mut File::open(&source).unwrap(), ParseOptions::new()).unwrap();
    file.set_id3v2(tag);
    file.save_to_path(&source, WriteOptions::default()).unwrap();
    let held = |path: &Path| {
        let bytes = fs::read(path).unwrap();
        [&b"TLEN"[..], b"iTunSMPB"].map(|note| memchr::memmem::find(&bytes, note).is_some())
    };
    assert_eq!(held(&source), [true, true]);
    let encoded = place(dir.path(), "new.mp3", bytes);
    carry_tags(&source, &encoded).unwrap();
    assert_eq!(held(&encoded), [false, false]);
    assert_eq!(read(&encoded).unwrap().fields[&Field::Title], "Kept");
}
