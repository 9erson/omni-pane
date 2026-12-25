use super::*;
use std::path::PathBuf;

fn file(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn only_clean_srt_and_vtt_files_pass() {
    let dir = tempfile::tempdir().unwrap();
    let good = "1\n00:00:00,500 --> 00:00:01,500\nHello\n";
    assert!(load_subtitles(&file(dir.path(), "a.srt", good)).is_ok());
    let vtt = "WEBVTT\n\n00:00.500 --> 00:01.500\nHello\n";
    assert!(load_subtitles(&file(dir.path(), "a.vtt", vtt)).is_ok());
    for (name, text, reason) in [
        ("bad.srt", "not subtitles at all\n", "Malformed"),
        (
            "half.srt",
            "1\n00:00:00,500 --> 00:00:01,500\nHi\n\n2\nxx --> yy\nNo\n",
            "Malformed",
        ),
        ("noheader.vtt", "00:00.500 --> 00:01.500\nHi\n", "Malformed"),
        ("empty.srt", "", "no cues"),
        ("a.txt", good, ".srt or .vtt"),
    ] {
        let error = load_subtitles(&file(dir.path(), name, text)).unwrap_err();
        assert!(error.contains(reason), "{name}: {error}");
    }
    assert!(load_subtitles(&dir.path().join("missing.srt")).is_err());
}

#[test]
fn cues_are_stripped_clipped_and_shifted_to_the_trim() {
    let doc = crate::subtitles::parse(
        "srt",
        "1\n00:00:00,500 --> 00:00:01,500\n<i>One</i> <font color=red>&amp; two</font>\n\n\
         2\n00:00:02,000 --> 00:00:09,000\n{\\an8}Three < four\n\n\
         3\n00:00:20,000 --> 00:00:21,000\nLate\n",
    )
    .unwrap();
    assert_eq!(
        to_srt(&cues(&doc, 1000, Some(3000))),
        "1\n00:00:00,000 --> 00:00:00,500\nOne & two\n\n\
         2\n00:00:01,000 --> 00:00:02,000\nThree < four\n\n"
    );
    assert_eq!(cues(&doc, 0, None)[0].text, "One & two");
}

#[test]
fn overlapping_cues_share_a_span_and_gaps_are_blank() {
    let cue = |start_ms, end_ms, text: &str| Cue {
        start_ms,
        end_ms,
        text: text.into(),
    };
    let spans = timeline(&[cue(500, 2000, "a"), cue(1000, 1500, "b")]);
    let spans: Vec<_> = spans.iter().map(|(l, t)| (*l, t.as_str())).collect();
    assert_eq!(spans, [(500, ""), (500, "a"), (500, "a\nb"), (500, "a")]);
}
