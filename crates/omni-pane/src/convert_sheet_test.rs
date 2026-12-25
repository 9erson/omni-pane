//! Windowed GPUI tests for the central conversion registry integration and
//! schema-driven `ConvertSheet` overlay (#622).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::convert::{
    EngineTier, FormatId, ItemPlan, OperationKind, OptionValue, RouteProvider,
};
use omni_core::tools::{Encoders, Tool, ToolCapabilities, ToolId};

use crate::commands::{Command, Overlay};
use crate::engines::LocalEngines;
use crate::jobs::JobManager;
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

fn harness(cx: &mut TestAppContext, files: &[(&str, Vec<u8>)], caps: ToolCapabilities) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for (name, bytes) in files {
        let path = dir.path().canonicalize().unwrap().join(name);
        std::fs::write(&path, bytes).unwrap();
        paths.push(path);
    }
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(caps));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), paths, window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: slot.borrow().clone().unwrap(),
        dir,
    }
}

fn png_bytes() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(12, 8, image::Rgba([255, 0, 0, 0]));
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn jpeg_bytes() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(12, 8, image::Rgb([40, 120, 220]));
    let mut out = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut out),
        image::ImageFormat::Jpeg,
    )
    .unwrap();
    out
}

impl Harness {
    fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.run(command, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn offers(&self, cx: &mut TestAppContext, label: &str) -> bool {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .read(cx)
                    .palette_matches(window, cx)
                    .iter()
                    .any(|(l, _)| l == label)
            })
            .unwrap()
    }

    fn dir_entries(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

#[gpui::test]
fn convert_sheet_validates_live_and_dispatches_image_job_matching_preview(cx: &mut TestAppContext) {
    let orig = png_bytes();
    let h = harness(
        cx,
        &[("photo.png", orig.clone())],
        ToolCapabilities::default(),
    );
    // Pre-create an existing sibling to verify collision-free numbering preview.
    std::fs::write(h.dir.path().join("photo.jpg"), b"existing").unwrap();

    assert!(h.offers(cx, "Convert…"));
    assert!(h.offers(cx, "Optimize / Compress…"));

    h.run(cx, Command::Convert);
    h.window
        .update(cx, |_, window, cx| {
            workspace_select_target(&h.workspace, FormatId::Jpeg, window, cx);
            let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
                panic!("ConvertSheet did not open");
            };
            assert_eq!(sheet.operation, OperationKind::Convert);
            assert_eq!(sheet.preview_name(), Some("photo-1.jpg"));
        })
        .unwrap();

    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
                    panic!("expected ConvertSheet");
                };
                let quality_input = sheet.field_inputs.get("quality").unwrap().primary.clone();
                quality_input.update(cx, |input, cx| input.set_value("150", window, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();

    // Pressing run while invalid must keep the sheet open and submit zero jobs.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("expected ConvertSheet");
                };
                assert!(!sheet.can_run());
                assert!(sheet.error_for("quality").is_some());
                ws.convert_sheet_run(window, cx);
                assert!(matches!(ws.overlay(), Some(Overlay::Convert(_))));
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.update(|cx| JobManager::global(cx).read(cx).has_active()));

    // Enter valid quality and matte color, then run.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
                    panic!("expected ConvertSheet");
                };
                let quality_input = sheet.field_inputs.get("quality").unwrap().primary.clone();
                quality_input.update(cx, |input, cx| input.set_value("80", window, cx));
                let matte_input = sheet.field_inputs.get("matte").unwrap().primary.clone();
                matte_input.update(cx, |input, cx| input.set_value("#00FF00", window, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();

    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear());
    assert!(visual.debug_bounds("convert-output-preview").is_some());
    assert!(visual.debug_bounds("convert-fidelity-notes").is_some());
    assert!(visual.debug_bounds("convert-engine-badge").is_some());

    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .update(cx, |ws, cx| ws.convert_sheet_run(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    // Original preserved byte-identically, existing sibling untouched, preview written.
    assert_eq!(std::fs::read(h.dir.path().join("photo.png")).unwrap(), orig);
    assert_eq!(
        std::fs::read(h.dir.path().join("photo.jpg")).unwrap(),
        b"existing"
    );
    assert_eq!(h.dir_entries(), ["photo-1.jpg", "photo.jpg", "photo.png"]);
    assert!(
        h.workspace.read_with(cx, |ws, _| !ws.has_overlay()),
        "ConvertSheet closes after submitting job"
    );
}

#[gpui::test]
fn convert_sheet_converts_text_and_config_end_to_end_via_job_manager(cx: &mut TestAppContext) {
    let md_src = b"# Title\n\nHello **world**\n".to_vec();
    let h = harness(
        cx,
        &[("notes.md", md_src.clone())],
        ToolCapabilities::default(),
    );
    assert!(h.offers(cx, "Convert…"));
    h.run(cx, Command::Convert);

    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.convert_select_target(FormatId::Html, window, cx);
                ws.convert_set_value("line_endings", OptionValue::Choice("crlf".into()), cx);
                ws.convert_sheet_run(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        std::fs::read(h.dir.path().join("notes.md")).unwrap(),
        md_src
    );
    let html = std::fs::read_to_string(h.dir.path().join("notes.html")).unwrap();
    assert!(html.contains("<h1>Title</h1>"));
    assert!(html.contains("\r\n"));
}

#[gpui::test]
fn optimize_command_opens_sheet_for_jpeg_and_escape_dismisses_cleanly(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[("pic.jpg", jpeg_bytes())],
        ToolCapabilities::default(),
    );
    assert!(h.offers(cx, "Optimize / Compress…"));
    h.run(cx, Command::Optimize);

    h.window
        .update(cx, |_, window, cx| {
            let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
                panic!("expected Optimize ConvertSheet");
            };
            assert_eq!(sheet.operation, OperationKind::Optimize);
            assert_eq!(sheet.preview_name(), Some("pic-compressed.jpg"));
            // Fuzzy filter keeps JPEG visible.
            let filter = sheet.filter.clone();
            filter.update(cx, |input, cx| input.set_value("jp", window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    cx.simulate_keystrokes(h.window.into(), "escape");
    cx.run_until_parked();
    assert!(h.workspace.read_with(cx, |ws, _| !ws.has_overlay()));
    assert_eq!(h.dir_entries(), ["pic.jpg"]);
}

#[gpui::test]
fn convert_sheet_supports_return_to_run_from_filter_input(cx: &mut TestAppContext) {
    let md_src = b"# Keyboard\n".to_vec();
    let h = harness(
        cx,
        &[("kb.md", md_src.clone())],
        ToolCapabilities::default(),
    );
    h.run(cx, Command::Convert);
    // Filter input starts focused; pressing Enter runs the selected target.
    cx.simulate_keystrokes(h.window.into(), "enter");
    cx.run_until_parked();
    assert!(h.workspace.read_with(cx, |ws, _| !ws.has_overlay()));
    assert_eq!(std::fs::read(h.dir.path().join("kb.md")).unwrap(), md_src);
    assert!(h.dir.path().join("kb.html").is_file());
}

#[gpui::test]
fn convert_sheet_reports_missing_audio_encoder_and_blocks_dispatch(cx: &mut TestAppContext) {
    let wav = omni_core::audio_edit::AudioBuffer::new(44100, 1, vec![0.0; 1024])
        .encode_wav_pcm16()
        .unwrap();
    let partial_ffmpeg = ToolCapabilities::with([(
        ToolId::Ffmpeg,
        Tool {
            path: PathBuf::from("/opt/homebrew/bin/ffmpeg"),
            version: Some("7.1".into()),
            audio_encoders: Encoders::from_names(["flac"]),
            ..Tool::default()
        },
    )]);
    let h = harness(cx, &[("tone.wav", wav)], partial_ffmpeg);
    h.run(cx, Command::Convert);

    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.convert_select_target(FormatId::Mp3, window, cx);
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("expected ConvertSheet");
                };
                assert!(!sheet.can_run());
                let opt = sheet.selected_option().unwrap();
                assert_eq!(
                    opt.availability.reason(),
                    Some("FFmpeg is missing required encoder 'libmp3lame'")
                );
                ws.convert_sheet_run(window, cx);
                assert!(ws.has_overlay());
            });
        })
        .unwrap();
}

#[gpui::test]
fn convert_sheet_hides_browser_and_video_surfaces_while_open(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[("pic.jpg", jpeg_bytes())],
        ToolCapabilities::default(),
    );
    // Pure visibility predicate used by `Workspace::ensure_visible` for both
    // native browser and AVKit video views.
    assert!(omni_core::browser_visibility::browser_visible(
        false, false, 0
    ));
    h.run(cx, Command::Convert);
    assert!(h.workspace.read_with(cx, |ws, _| ws.has_overlay()));
    assert!(!omni_core::browser_visibility::browser_visible(
        h.workspace.read_with(cx, |ws, _| ws.has_overlay()),
        false,
        0
    ));
    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .update(cx, |ws, cx| ws.convert_sheet_cancel(window, cx));
        })
        .unwrap();
    assert!(h.workspace.read_with(cx, |ws, _| !ws.has_overlay()));
    assert!(omni_core::browser_visibility::browser_visible(
        h.workspace.read_with(cx, |ws, _| ws.has_overlay()),
        false,
        0
    ));
}

#[gpui::test]
fn convert_sheet_keeps_parse_error_when_editing_sibling_and_guards_up_down(
    cx: &mut TestAppContext,
) {
    let h = harness(
        cx,
        &[("notes.md", b"# Hello\n".to_vec())],
        ToolCapabilities::default(),
    );
    h.run(cx, Command::Convert);

    // Inject a route schema containing TimeRange + Dimensions so sibling error
    // retention and up/down focus guarding are exercised directly.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
                    panic!("expected ConvertSheet");
                };
                sheet.schema = omni_core::convert::OptionSchema::new(vec![
                    omni_core::convert::OptionField {
                        key: "trim",
                        label: "Trim",
                        description: "",
                        kind: omni_core::convert::OptionKind::TimeRange {
                            default_start_ms: 0,
                            default_end_ms: 1000,
                        },
                        visible_when: omni_core::convert::VisibilityCondition::Always,
                        required: false,
                    },
                    omni_core::convert::OptionField {
                        key: "size",
                        label: "Size",
                        description: "",
                        kind: omni_core::convert::OptionKind::Dimensions {
                            min: 1,
                            max: 4000,
                            default_width: 100,
                            default_height: 100,
                            default_lock_aspect: false,
                        },
                        visible_when: omni_core::convert::VisibilityCondition::Always,
                        required: false,
                    },
                ]);
                sheet.values = sheet.schema.defaults(&sheet.source.info);
                let inputs = {
                    let schema = sheet.schema.clone();
                    let values = sheet.values.clone();
                    crate::convert_sheet::build_field_inputs_for_test(&schema, &values, window, cx)
                };
                let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
                    panic!("expected ConvertSheet");
                };
                sheet.field_inputs = inputs;
                // Focus a numeric field input: up/down target stepping must be blocked.
                let start_input = sheet.field_inputs.get("trim").unwrap().primary.clone();
                start_input.update(cx, |input, cx| input.focus(window, cx));
                assert!(!ws.convert_target_stepping_allowed(window, cx));
            });
        })
        .unwrap();

    // Invalid start_ms, then valid end_ms -> error must persist.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("expected ConvertSheet");
                };
                let start = sheet.field_inputs.get("trim").unwrap().primary.clone();
                let end = sheet
                    .field_inputs
                    .get("trim")
                    .unwrap()
                    .secondary
                    .clone()
                    .unwrap();
                start.update(cx, |input, cx| input.set_value("abc", window, cx));
                end.update(cx, |input, cx| input.set_value("500", window, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();
    h.window
        .update(cx, |_, _window, cx| {
            let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
                panic!("expected ConvertSheet");
            };
            assert!(sheet.error_for("trim").is_some());
            assert!(!sheet.can_run());
        })
        .unwrap();

    // Fixing start_ms clears the error.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("expected ConvertSheet");
                };
                let start = sheet.field_inputs.get("trim").unwrap().primary.clone();
                start.update(cx, |input, cx| input.set_value("100", window, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();
    h.window
        .update(cx, |_, _window, cx| {
            let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
                panic!("expected ConvertSheet");
            };
            assert!(sheet.error_for("trim").is_none());
        })
        .unwrap();

    // Invalid width, then valid height -> error must persist until width is fixed.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("expected ConvertSheet");
                };
                let w = sheet.field_inputs.get("size").unwrap().primary.clone();
                let ht = sheet
                    .field_inputs
                    .get("size")
                    .unwrap()
                    .secondary
                    .clone()
                    .unwrap();
                w.update(cx, |input, cx| input.set_value("bad", window, cx));
                ht.update(cx, |input, cx| input.set_value("200", window, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();
    h.window
        .update(cx, |_, _window, cx| {
            let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
                panic!("expected ConvertSheet");
            };
            assert!(sheet.error_for("size").is_some());
        })
        .unwrap();

    // Pressing down while a numeric input is focused must NOT change selected_target.
    let before = h
        .window
        .update(cx, |_, _window, cx| {
            let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
                panic!("expected ConvertSheet");
            };
            sheet.selected_target
        })
        .unwrap();
    cx.simulate_keystrokes(h.window.into(), "down");
    cx.run_until_parked();
    let after = h
        .window
        .update(cx, |_, _window, cx| {
            let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
                panic!("expected ConvertSheet");
            };
            sheet.selected_target
        })
        .unwrap();
    assert_eq!(before, after);
}

#[gpui::test]
fn convert_sheet_background_scan_populates_local_engines(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("a.md");
    std::fs::write(&path, b"# Scan\n").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        // Intentionally do NOT seed LocalEngines so has_scanned starts false.
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![path], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().unwrap();

    assert!(!cx.update(|cx| crate::engines::has_scanned(cx)));
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::Convert, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert!(cx.update(|cx| crate::engines::has_scanned(cx)));
}

#[gpui::test]
fn convert_sheet_renders_multiple_enum_choice_fields_without_id_collision(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[("notes.md", b"# Choices\n".to_vec())],
        ToolCapabilities::default(),
    );
    h.run(cx, Command::Convert);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                // Markdown -> Plain Text exposes both line_endings and encoding EnumChoice fields.
                ws.convert_select_target(FormatId::PlainText, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear());
    assert!(visual.debug_bounds("convert-output-preview").is_some());
}

#[allow(dead_code)]
fn workspace_select_target(
    ws: &Entity<Workspace>,
    target: FormatId,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    ws.update(cx, |ws, cx| ws.convert_select_target(target, window, cx));
}

/// Runs the open sheet after selecting `target` and typing `inputs`.
fn run_sheet(h: &Harness, cx: &mut TestAppContext, target: FormatId, inputs: &[(&str, &str)]) {
    h.run(cx, Command::Convert);
    h.window
        .update(cx, |_, window, cx| {
            workspace_select_target(&h.workspace, target, window, cx);
            h.workspace.update(cx, |ws, cx| {
                let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
                    panic!("expected ConvertSheet");
                };
                for (key, text) in inputs {
                    let input = sheet.field_inputs.get(key).unwrap().primary.clone();
                    input.update(cx, |input, cx| {
                        input.set_value(text.to_string(), window, cx)
                    });
                }
            });
        })
        .unwrap();
    cx.run_until_parked();
    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .update(cx, |ws, cx| ws.convert_sheet_run(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn transparent_svg_converts_to_jpeg_on_the_chosen_matte(cx: &mut TestAppContext) {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"/>"#.to_vec();
    let h = harness(
        cx,
        &[("logo.svg", svg.clone())],
        ToolCapabilities::default(),
    );
    run_sheet(&h, cx, FormatId::Jpeg, &[("matte", "#00FF00")]);

    let out = image::open(h.dir.path().join("logo.jpg"))
        .unwrap()
        .into_rgb8();
    assert_eq!(out.dimensions(), (16, 8));
    let [r, g, b] = out.get_pixel(3, 3).0;
    assert!(r < 8 && g > 247 && b < 8, "{r} {g} {b}");
    assert_eq!(std::fs::read(h.dir.path().join("logo.svg")).unwrap(), svg);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn heic_target_offers_dpi_and_colour_space_and_writes_the_file(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[("photo.jpg", jpeg_bytes())],
        ToolCapabilities::default(),
    );
    run_sheet(&h, cx, FormatId::Heic, &[("quality", "60"), ("dpi", "300")]);

    let written = h.dir.path().join("photo.heic");
    assert_eq!(
        omni_core::media_transforms::source_dimensions(&written),
        Some((12, 8))
    );
}

const VECTOR_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
  <!-- editor comment -->
  <metadata/>
  <rect width="5" height="5" fill="red"/>
</svg>
"#;

impl Harness {
    /// Runs the open sheet and waits for its job.
    fn confirm(&self, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.convert_sheet_run(window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        assert!(!cx.update(|cx| JobManager::global(cx).read(cx).has_active()));
    }

    fn selected(&self, cx: &mut TestAppContext) -> (OperationKind, Option<FormatId>) {
        cx.update(|cx| match self.workspace.read(cx).overlay() {
            Some(Overlay::Convert(sheet)) => (sheet.operation, sheet.selected_target),
            _ => panic!("ConvertSheet did not open"),
        })
    }
}

#[gpui::test]
fn svg_tabs_export_vector_pdf_and_optimized_copies(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[("art.svg", VECTOR_SVG.into())],
        ToolCapabilities::default(),
    );
    assert!(h.offers(cx, "Export SVG as Vector PDF…"));
    assert!(h.offers(cx, "Optimize SVG Copy…"));
    assert!(!h.offers(cx, "Trace Image to SVG…"));

    h.run(cx, Command::ExportSvgPdf);
    assert_eq!(
        h.selected(cx),
        (OperationKind::Convert, Some(FormatId::Pdf))
    );
    h.confirm(cx);
    let pdf = std::fs::read(h.dir.path().join("art.pdf")).unwrap();
    assert!(pdf.starts_with(b"%PDF-"));

    h.run(cx, Command::OptimizeSvg);
    assert_eq!(
        h.selected(cx),
        (OperationKind::Optimize, Some(FormatId::Svg))
    );
    h.confirm(cx);
    let optimized = std::fs::read_to_string(h.dir.path().join("art-compressed.svg")).unwrap();
    assert!(optimized.len() < VECTOR_SVG.len());
    assert!(!optimized.contains("comment") && !optimized.contains("metadata"));
    assert_eq!(
        std::fs::read_to_string(h.dir.path().join("art.svg")).unwrap(),
        VECTOR_SVG
    );
}

#[gpui::test]
fn image_tabs_trace_to_svg(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[("logo.jpg", jpeg_bytes())],
        ToolCapabilities::default(),
    );
    assert!(h.offers(cx, "Trace Image to SVG…"));
    assert!(!h.offers(cx, "Optimize SVG Copy…"));
    h.run(cx, Command::TraceImage);
    assert_eq!(
        h.selected(cx),
        (OperationKind::Convert, Some(FormatId::Svg))
    );
    h.confirm(cx);
    let svg = std::fs::read_to_string(h.dir.path().join("logo.svg")).unwrap();
    assert!(svg.contains("<svg"));
}

#[gpui::test]
fn svg_exports_use_the_unsaved_split_draft(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[("art.svg", VECTOR_SVG.into())],
        ToolCapabilities::default(),
    );
    h.window
        .update(cx, |_, window, cx| {
            let ws = h.workspace.read(cx);
            let Some(crate::tab_view::TabView::Image(view)) = ws.views.get(&ws.state.current())
            else {
                panic!("expected an image tab");
            };
            let view = view.clone();
            view.update(cx, |view, cx| {
                view.apply_image_command(
                    crate::viewer_commands::ImageViewCommand::ToggleSvgSource,
                    window,
                    cx,
                );
                view.set_svg_draft_for_test(&VECTOR_SVG.replace("red", "blue"), window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    h.run(cx, Command::OptimizeSvg);
    h.confirm(cx);
    let optimized = std::fs::read_to_string(h.dir.path().join("art-compressed.svg")).unwrap();
    assert!(optimized.contains("blue"), "{optimized}");
    assert_eq!(
        std::fs::read_to_string(h.dir.path().join("art.svg")).unwrap(),
        VECTOR_SVG
    );
}

#[gpui::test]
fn image_tabs_watermark_a_new_copy_from_the_sheet(cx: &mut TestAppContext) {
    let logo = tempfile::tempdir().unwrap();
    let logo = logo.path().join("logo.png");
    std::fs::create_dir_all(logo.parent().unwrap()).unwrap();
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 255]))
        .save(&logo)
        .unwrap();
    let original = jpeg_bytes();
    let h = harness(
        cx,
        &[("photo.jpg", original.clone())],
        ToolCapabilities::default(),
    );
    assert!(h.offers(cx, "Watermark Image…"));
    assert!(!h.offers(cx, "Export All Frames as PNG…"));

    h.run(cx, Command::WatermarkImage);
    assert_eq!(
        h.selected(cx),
        (OperationKind::Watermark, Some(FormatId::Jpeg))
    );
    let can_run = |cx: &mut TestAppContext| {
        cx.update(|cx| match h.workspace.read(cx).overlay() {
            Some(Overlay::Convert(sheet)) => sheet.can_run(),
            _ => panic!("ConvertSheet did not open"),
        })
    };
    assert!(!can_run(cx), "empty text");
    cx.update(|cx| {
        h.workspace.update(cx, |ws, cx| {
            ws.convert_set_value("wm_type", OptionValue::Choice("image".into()), cx);
            ws.convert_set_value("wm_logo", OptionValue::Text(logo.display().to_string()), cx);
            ws.convert_set_value("wm_opacity", OptionValue::Int(100), cx);
            ws.convert_set_value("wm_position", OptionValue::Choice("tile".into()), cx);
            ws.convert_set_value("wm_spacing", OptionValue::Int(0), cx);
        })
    });
    assert!(can_run(cx));
    h.confirm(cx);
    assert_eq!(
        h.dir_entries(),
        ["photo-watermark.jpg", "photo.jpg"],
        "one new copy"
    );
    assert_eq!(
        std::fs::read(h.dir.path().join("photo.jpg")).unwrap(),
        original
    );
}

#[gpui::test]
fn animated_gif_tabs_export_every_frame_and_convert_to_animated_webp(cx: &mut TestAppContext) {
    use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
    let mut gif = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
        for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
            encoder
                .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                    4,
                    4,
                    image::Rgba(color),
                )))
                .unwrap();
        }
    }
    let h = harness(
        cx,
        &[("clip.gif", gif.clone())],
        ToolCapabilities::default(),
    );
    let verb = |cmd| Command::Viewer(ViewerCommand::Image(cmd));
    for label in [
        "Export Current Frame as PNG",
        "Export All Frames as PNG…",
        "Convert Animated GIF ↔ Animated WebP…",
    ] {
        assert!(h.offers(cx, label), "{label}");
    }

    h.run(cx, verb(ImageViewCommand::ExportAllFrames));
    assert!(h.dir.path().join("clip-frame-1.png").is_file());
    assert!(h.dir.path().join("clip-frame-2.png").is_file());

    h.run(cx, verb(ImageViewCommand::ConvertAnimation));
    assert_eq!(
        h.selected(cx),
        (OperationKind::Convert, Some(FormatId::WebP))
    );
    h.confirm(cx);
    let webp = h.dir.path().join("clip.webp");
    let animation = omni_core::animation::decode_animation(&webp).unwrap();
    assert_eq!(animation.frames.len(), 2);
    assert_eq!(std::fs::read(h.dir.path().join("clip.gif")).unwrap(), gif);
}

/// Two layers, `walls` and `notes`, each holding one line (#646).
fn dxf_bytes() -> Vec<u8> {
    let mut out = String::from("0\nSECTION\n2\nENTITIES\n");
    for (layer, y) in [("walls", 0), ("notes", 40)] {
        out.push_str(&format!(
            "0\nLINE\n8\n{layer}\n10\n0\n20\n{y}\n11\n100\n21\n{y}\n"
        ));
    }
    out.push_str("0\nENDSEC\n0\nEOF\n");
    out.into_bytes()
}

fn image_rows(h: &Harness, cx: &mut TestAppContext) -> Vec<(String, String)> {
    cx.update(|cx| {
        let ws = h.workspace.read(cx);
        match ws.views.get(&ws.state.current()) {
            Some(crate::tab_view::TabView::Image(view)) => view.read(cx).metadata(),
            _ => panic!("drawing must open in the image viewer"),
        }
    })
}

#[gpui::test]
fn dxf_opens_with_layers_and_exports_what_is_shown(cx: &mut TestAppContext) {
    use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
    let original = dxf_bytes();
    let h = harness(
        cx,
        &[("plan.dxf", original.clone())],
        ToolCapabilities::default(),
    );
    let layers = |rows: Vec<(String, String)>| {
        rows.into_iter()
            .find(|(k, _)| k == "Layers")
            .map(|(_, v)| v)
    };
    assert_eq!(layers(image_rows(&h, cx)).as_deref(), Some("2 of 2 shown"));
    for label in [
        "Export Drawing as SVG…",
        "Export Drawing as PDF…",
        "Export Drawing as PNG…",
    ] {
        assert!(h.offers(cx, label), "{label}");
    }
    assert!(!h.offers(cx, "Export SVG as Vector PDF…"));
    assert!(!h.offers(cx, "Export Mesh As…"));

    // `notes` sorts first.
    h.run(
        cx,
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::ToggleDrawingLayer(
            0,
        ))),
    );
    assert_eq!(layers(image_rows(&h, cx)).as_deref(), Some("1 of 2 shown"));

    // The viewer's own Export… draws the projection, not the file's bytes.
    let job = cx.update(|cx| match h.workspace.read(cx).views.values().next() {
        Some(crate::tab_view::TabView::Image(view)) => {
            view.read(cx)
                .export_job(omni_core::image_export::ExportSettings::for_format(
                    omni_core::image_export::ExportFormat::Png,
                ))
        }
        _ => None,
    });
    assert!(job.expect("export job")().is_ok());

    h.run(cx, Command::ExportDrawingSvg);
    h.confirm(cx);
    let svg = std::fs::read_to_string(h.dir.path().join("plan.svg")).unwrap();
    assert!(svg.contains("data-layer=\"walls\""));
    assert!(!svg.contains("data-layer=\"notes\""));
    h.run(cx, Command::ExportDrawingPdf);
    h.confirm(cx);
    assert!(
        std::fs::read(h.dir.path().join("plan.pdf"))
            .unwrap()
            .starts_with(b"%PDF-")
    );
    h.run(cx, Command::ExportDrawingPng);
    h.confirm(cx);
    let png = image::open(h.dir.path().join("plan.png")).unwrap();
    assert_eq!(png.width(), 2048);
    assert_eq!(
        std::fs::read(h.dir.path().join("plan.dxf")).unwrap(),
        original
    );
}

#[gpui::test]
fn mesh_tabs_export_through_the_sheet(cx: &mut TestAppContext) {
    let obj = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
    let h = harness(cx, &[("part.obj", obj.into())], ToolCapabilities::default());
    assert!(h.offers(cx, "Export Mesh As…"));
    assert!(!h.offers(cx, "Export Drawing as SVG…"));
    h.run(cx, Command::ExportMesh);
    h.window
        .update(cx, |_, window, cx| {
            workspace_select_target(&h.workspace, FormatId::Stl, window, cx)
        })
        .unwrap();
    h.confirm(cx);
    assert_eq!(
        std::fs::read(h.dir.path().join("part.stl")).unwrap().len(),
        84 + 50
    );
    assert_eq!(
        std::fs::read_to_string(h.dir.path().join("part.obj")).unwrap(),
        obj
    );
}

#[gpui::test]
fn dwg_files_say_which_tool_is_missing(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        &[("plan.dwg", b"AC1032 not a real drawing".to_vec())],
        ToolCapabilities::default(),
    );
    h.run(cx, Command::Convert);
    cx.update(|cx| {
        let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
            panic!("ConvertSheet did not open");
        };
        assert!(sheet.targets.iter().all(|t| !t.availability.is_available()));
        assert!(
            sheet.targets[0]
                .availability
                .reason()
                .unwrap()
                .contains("LibreDWG")
        );
    });
}

#[gpui::test]
fn convert_sheet_rewrites_a_csv_dialect_and_exports_ods_without_touching_the_source(
    cx: &mut TestAppContext,
) {
    let source = b"id;note\n007;\"a\nb\"\n".to_vec();
    let h = harness(
        cx,
        &[("data.csv", source.clone())],
        ToolCapabilities::default(),
    );
    let convert = |cx: &mut TestAppContext, target, delimiter: Option<&str>| {
        h.run(cx, Command::Convert);
        h.window
            .update(cx, |_, window, cx| {
                h.workspace.update(cx, |ws, cx| {
                    ws.convert_select_target(target, window, cx);
                    if let Some(delimiter) = delimiter {
                        let value = OptionValue::Choice(delimiter.into());
                        ws.convert_set_value("delimiter", value, cx);
                    }
                    ws.convert_sheet_run(window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
    };
    convert(cx, FormatId::Csv, Some("pipe"));
    convert(cx, FormatId::Ods, None);
    assert_eq!(
        std::fs::read(h.dir.path().join("data.csv")).unwrap(),
        source
    );
    assert_eq!(
        std::fs::read_to_string(h.dir.path().join("data-converted.csv")).unwrap(),
        "id|note\n007|\"a\nb\"\n"
    );
    assert!(
        h.dir_entries().contains(&"data.ods".to_owned()),
        "{:?}",
        h.dir_entries()
    );
}

fn docx_bytes() -> Vec<u8> {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    let w = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    for (name, body) in [
        (
            "[Content_Types].xml",
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#
                .to_owned(),
        ),
        (
            "word/document.xml",
            format!(
                r#"<w:document xmlns:w="{w}"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#
            ),
        ),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// Let the viewer load, run `Convert…` to `target`, and read the result.
fn convert_viewer_tab(
    cx: &mut TestAppContext,
    name: &str,
    bytes: Vec<u8>,
    target: FormatId,
    output: &str,
) -> String {
    let h = harness(cx, &[(name, bytes)], ToolCapabilities::default());
    assert!(h.offers(cx, "Convert…"), "{name}");
    h.run(cx, Command::Convert);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.convert_select_target(target, window, cx);
                ws.convert_sheet_run(window, cx);
                assert!(!ws.has_overlay());
            });
        })
        .unwrap();
    cx.run_until_parked();
    std::fs::read_to_string(h.dir.path().join(output))
        .unwrap_or_else(|e| panic!("{output}: {e}; {:?}", h.dir_entries()))
}

#[gpui::test]
fn convert_sheet_exports_a_spreadsheet_tab_from_its_file(cx: &mut TestAppContext) {
    let json = convert_viewer_tab(
        cx,
        "t.csv",
        b"id,name\n007,a\n".to_vec(),
        FormatId::Json,
        "t.json",
    );
    // The viewer's header toggle is off by default, so keys are column letters.
    let rows: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(rows[1], serde_json::json!({"A": "007", "B": "a"}));
}

#[gpui::test]
fn convert_sheet_exports_a_word_tab_from_its_file(cx: &mut TestAppContext) {
    let text = convert_viewer_tab(cx, "d.docx", docx_bytes(), FormatId::PlainText, "d.txt");
    assert_eq!(text.trim(), "Hello");
}

#[gpui::test]
fn the_sheet_offers_a_manual_engine_choice_when_two_can_run(cx: &mut TestAppContext) {
    let pandoc = EngineTier::OptionalCli(ToolId::Pandoc);
    let caps = ToolCapabilities::with([(ToolId::Pandoc, Tool::default())]);
    let h = harness(cx, &[("d.docx", docx_bytes())], caps);
    h.run(cx, Command::Convert);
    h.window
        .update(cx, |_, window, cx| {
            workspace_select_target(&h.workspace, FormatId::Html, window, cx);
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear());
    assert!(visual.debug_bounds("convert-engine-row").is_some());
    let engine = |cx: &mut TestAppContext| {
        h.workspace.read_with(cx, |ws, _| {
            let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                panic!("ConvertSheet did not open");
            };
            assert!(sheet.can_run());
            sheet.selected_option().unwrap().engine
        })
    };
    assert_eq!(engine(cx), EngineTier::BuiltIn, "the default leads");
    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .update(cx, |ws, cx| ws.convert_select_engine(pandoc, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(engine(cx), pandoc);
    // The pick stays with its target while the user looks at others.
    h.window
        .update(cx, |_, window, cx| {
            workspace_select_target(&h.workspace, FormatId::PlainText, window, cx);
        })
        .unwrap();
    h.workspace.read_with(cx, |ws, _| {
        let Some(Overlay::Convert(sheet)) = ws.overlay() else {
            panic!("ConvertSheet did not open");
        };
        assert!(sheet.engines.is_empty(), "one engine needs no picker");
    });
    h.window
        .update(cx, |_, window, cx| {
            workspace_select_target(&h.workspace, FormatId::Html, window, cx);
        })
        .unwrap();
    assert_eq!(engine(cx), pandoc);
    // A finishing engine scan relists the targets but keeps the pick.
    h.window
        .update(cx, |_, window, cx| {
            let caps = crate::engines::capabilities(cx);
            h.workspace
                .update(cx, |ws, cx| ws.apply_engine_scan(caps, window, cx));
        })
        .unwrap();
    assert_eq!(engine(cx), pandoc);
}

#[gpui::test]
fn a_batch_engine_pick_applies_to_every_file(cx: &mut TestAppContext) {
    let pandoc = EngineTier::OptionalCli(ToolId::Pandoc);
    let caps = ToolCapabilities::with([(ToolId::Pandoc, Tool::default())]);
    let h = harness(cx, &[], caps);
    let paths: Vec<PathBuf> = ["a.html", "b.html"]
        .into_iter()
        .map(|name| {
            let path = h.dir.path().canonicalize().unwrap().join(name);
            std::fs::write(&path, "<h1>Hi</h1>").unwrap();
            path
        })
        .collect();
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.open_batch_sheet(OperationKind::Convert, paths, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.convert_select_target(FormatId::Markdown, window, cx);
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("ConvertSheet did not open");
                };
                let offered: Vec<EngineTier> = sheet.engines.iter().map(|e| e.0).collect();
                assert_eq!(offered, [EngineTier::BuiltIn, pandoc]);
                ws.convert_select_engine(pandoc, window, cx);
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("ConvertSheet did not open");
                };
                let plan = &sheet.batch.as_ref().unwrap().plan;
                assert_eq!(plan.runnable(), 2);
                assert!(plan.items.iter().all(|item| matches!(
                    item.plan,
                    ItemPlan::Run {
                        provider: RouteProvider::Office {
                            engine: ToolId::Pandoc,
                            ..
                        },
                        ..
                    }
                )));
                let badge = |ws: &Workspace| {
                    let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                        panic!("ConvertSheet did not open");
                    };
                    sheet.selected_option().unwrap().engine
                };
                // A finishing engine scan keeps the pick.
                let caps = crate::engines::capabilities(cx);
                ws.apply_engine_scan(caps, window, cx);
                assert_eq!(badge(ws), pandoc);
                // Leaving the target drops the pick from the badge as well as
                // the plan.
                ws.convert_select_target(FormatId::PlainText, window, cx);
                ws.convert_select_target(FormatId::Markdown, window, cx);
                assert_eq!(badge(ws), EngineTier::BuiltIn);
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("ConvertSheet did not open");
                };
                let plan = &sheet.batch.as_ref().unwrap().plan;
                assert!(plan.items.iter().all(|item| !matches!(
                    item.plan,
                    ItemPlan::Run {
                        provider: RouteProvider::Office { .. },
                        ..
                    }
                )));
            });
        })
        .unwrap();
}
