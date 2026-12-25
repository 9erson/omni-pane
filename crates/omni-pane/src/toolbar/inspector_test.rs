//! What the Inspector offered before its transformations moved to the toolbar
//! (#714), and where each of those commands went.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use gpui::TestAppContext;

use crate::command_offer_test::{Harness, folder, open, pdf_bytes};
use crate::commands::Command;
use crate::viewer_commands::{DocCommand, SheetCommand, ViewerCommand};

/// `type<TAB>command`, one per line, recorded before anything moved.
const BEFORE: &str = include_str!("testdata/inspector_before.txt");

/// The file types and the files that stand for each.
const TYPES: &[(&str, &[&str])] = &[
    ("text", &["a.txt", "a.rs"]),
    ("json", &["a.json"]),
    ("python", &["a.py"]),
    ("markdown", &["a.md"]),
    ("html", &["a.html"]),
    (
        "image",
        &["a.png", "a.jpg", "scan.tiff", "a.svg", "a.gif", "a.webp"],
    ),
    ("pdf", &["a.pdf"]),
    ("spreadsheet", &["a.csv"]),
    ("document", &["a.docx", "a.odt", "a.rtf"]),
    ("audio", &["a.wav", "a.flac"]),
    ("video", &["clip.mp4"]),
    ("score", &["hymn.musicxml", "hymn.mxl"]),
    ("3d", &["cube.obj"]),
    ("epub", &["book.epub"]),
    ("font", &["face.ttf"]),
    ("slides", &["deck.pptx"]),
];

fn files(kind: &str) -> PathBuf {
    let wav = omni_core::audio_edit::AudioBuffer::new(8000, 1, vec![0.25; 800])
        .encode_wav_pcm16()
        .unwrap();
    let dir = folder(
        &format!("inspector-{kind}"),
        &[
            ("a.txt", b"b\na\n"),
            ("a.rs", b"fn main() {}\n"),
            ("a.json", b"{\"a\": 1}"),
            ("a.py", b"print(1)\n"),
            ("a.md", b"# One\n\ntext\n"),
            ("a.html", b"<h1>One</h1>"),
            (
                "a.svg",
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"/>",
            ),
            (
                "scan.tiff",
                include_bytes!("../../../omni-core/tests/fixtures/pages.tiff"),
            ),
            ("a.pdf", &pdf_bytes()),
            ("a.csv", b"Name,Qty\nWidget,4\n"),
            ("a.wav", &wav),
            // The extension alone decides what is offered.
            ("a.flac", b"fLaC"),
            (
                "clip.mp4",
                include_bytes!("../../../omni-core/src/video_convert/testdata/clip.mp4"),
            ),
            ("hymn.musicxml", crate::score_test::SCORE.as_bytes()),
            ("hymn.mxl", &crate::score_test::packed()),
            ("cube.obj", b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3\n"),
            ("face.ttf", &omni_core::fonts::fixtures::minimal_ttf("Omni")),
            ("deck.pptx", &omni_core::slides::fixtures::pptx()),
        ],
    );
    let pixels = image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]));
    for name in ["a.png", "a.jpg", "a.gif", "a.webp"] {
        pixels.save(dir.join(name)).unwrap();
    }
    for name in ["a.docx", "a.odt", "a.rtf"] {
        crate::doc_edit_test::write_document(&dir.join(name), &["alpha"]);
    }
    crate::epub_dispatch_test::write_epub(&dir.join("book.epub"));
    dir
}

/// Let the loaders, some of them on real threads, finish.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..30 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The command as the fixture names it: one name for all presets and one for
/// all pipelines, which depend on the user's library.
fn name(command: &Command) -> String {
    match command {
        Command::RunPreset(_) => "RunPreset".into(),
        Command::RunPipeline(_) => "RunPipeline".into(),
        other => format!("{other:?}"),
    }
}

fn inspector(h: &Harness, cx: &mut TestAppContext) -> BTreeSet<String> {
    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .read(cx)
                .inspector_transform_rows(window, cx)
                .iter()
                .map(|(_, command)| name(command))
                .collect()
        })
        .unwrap()
}

/// The command that shows a type's editing surface, if it opens without it.
fn edit(kind: &str) -> Option<Command> {
    Some(match kind {
        "markdown" => Command::EditMarkdownSource,
        "html" => Command::EditHtmlSource,
        "document" => Command::Viewer(ViewerCommand::Doc(DocCommand::ToggleEdit)),
        "spreadsheet" => Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
        "score" => Command::EditScoreSource,
        _ => return None,
    })
}

/// Commands that have neither a toolbar place nor an Inspector row any more,
/// and why.
const EXCEPTIONS: &[(&str, &str, &str)] = &[];

fn recorded(kind: &str) -> BTreeSet<String> {
    BEFORE
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.split_once('\t').expect("type<TAB>command"))
        .filter(|(of, _)| *of == kind)
        .map(|(_, command)| command.to_owned())
        .collect()
}

/// The commands on the active tab's toolbar.
fn toolbar(h: &Harness, cx: &mut TestAppContext) -> BTreeSet<String> {
    let toolbar = h.toolbar(cx);
    let tools = toolbar.iter().flat_map(|toolbar| toolbar.tools());
    tools.map(|tool| name(&tool.command)).collect()
}

/// Every command recorded for `kind` is on the toolbar in one of its states,
/// or still in the Inspector, and never in both.
#[track_caller]
fn check(kind: &str, cx: &mut TestAppContext) {
    let (_, names) = TYPES.iter().find(|(of, _)| *of == kind).unwrap();
    let dir = files(kind);
    cx.executor().allow_parking();
    let mut found = BTreeSet::new();
    let mut state = |h: &Harness, cx: &mut TestAppContext| {
        settle(cx);
        h.assert_toolbar_agrees(cx);
        let (toolbar, inspector) = (toolbar(h, cx), inspector(h, cx));
        let both: Vec<_> = toolbar.intersection(&inspector).collect();
        assert!(both.is_empty(), "{kind}: in both places: {both:?}");
        found.extend(toolbar);
        found.extend(inspector);
    };
    for file in *names {
        let h = open(cx, vec![dir.join(file)]);
        state(&h, cx);
        if let Some(command) = edit(kind) {
            h.run(cx, command);
            state(&h, cx);
        }
    }
    let lost: Vec<_> = recorded(kind)
        .into_iter()
        .filter(|command| !found.contains(command))
        .filter(|command| {
            !EXCEPTIONS
                .iter()
                .any(|(of, excused, _)| *of == kind && excused == command)
        })
        .collect();
    assert!(lost.is_empty(), "{kind}: lost {lost:?}");
}

macro_rules! nothing_is_lost {
    ($($test:ident: $kind:literal,)*) => {$(
        #[gpui::test]
        fn $test(cx: &mut TestAppContext) {
            check($kind, cx);
        }
    )*};
}

nothing_is_lost! {
    text_keeps_every_command: "text",
    json_keeps_every_command: "json",
    python_keeps_every_command: "python",
    markdown_keeps_every_command: "markdown",
    html_keeps_every_command: "html",
    image_keeps_every_command: "image",
    pdf_keeps_every_command: "pdf",
    spreadsheet_keeps_every_command: "spreadsheet",
    document_keeps_every_command: "document",
    audio_keeps_every_command: "audio",
    video_keeps_every_command: "video",
    score_keeps_every_command: "score",
    model_keeps_every_command: "3d",
    epub_keeps_every_command: "epub",
    font_keeps_every_command: "font",
    slides_keep_every_command: "slides",
}

/// Holds the declarations to the registry: a placed command has a palette
/// row, is no export, and has one place per kind of tab.
#[test]
fn declarations_place_registered_commands_once() {
    use super::*;
    for (kind, decl) in [
        ("text", &text::TEXT),
        ("markdown", &text::MARKDOWN),
        ("html", &text::HTML),
        ("score", &score::DECL),
        ("score-packed", &score::PACKED),
        ("document", &doc::DECL),
        ("spreadsheet", &sheet::DECL),
        ("audio", &audio::DECL),
        ("image", &image::DECL),
        ("pdf", &pdf::DECL),
        ("video", &video::DECL),
        ("3d", &model3d::DECL),
        ("reader", &reader::DECL),
        ("directory", &directory::DECL),
    ] {
        let commands = decl.commands();
        let views = decl.views.iter().map(|view| view.command);
        for command in commands.iter().copied().chain(views) {
            assert!(
                crate::command_registry::palette_label(&command).is_some(),
                "{kind}: {command:?} is not registered"
            );
            // #728: Transpose, Extract Part, Explode and Implode stay in
            // File > Export but are explicitly allowed in the score toolbar.
            assert!(
                !crate::command_registry::is_export(&command)
                    || test_support::allowed_export(&command),
                "{kind}: {command:?} is an export"
            );
        }
        for (index, command) in commands.iter().enumerate() {
            assert!(
                !commands[..index].contains(command),
                "{kind}: {command:?} is placed twice"
            );
        }
    }
}
