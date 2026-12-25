//! Windowed GPUI tests for local conversion presets (#626).

use crate::text_input::SetText as _;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Context, Entity, TestAppContext, VisualTestContext, Window};
use gpui_component::Root;
use omni_core::Store;
use omni_core::convert::{FormatId, OptionField, OptionKind, OptionValue, VisibilityCondition};
use omni_core::presets::PresetLibrary;
use omni_core::tools::ToolCapabilities;

use crate::commands::{Command, Overlay};
use crate::engines::LocalEngines;
use crate::presets_ui::{PresetWatch, preset_key};
use crate::{Database, Preferences, Workspace};

pub(crate) struct Harness {
    window: gpui::WindowHandle<Root>,
    pub(crate) workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

fn png() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(12, 8, image::Rgb([40, 120, 220]));
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// Opens `files`, the last one active, with `presets.toml` holding `presets`.
pub(crate) fn harness(cx: &mut TestAppContext, files: &[&str], presets: Option<&str>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    crate::set_test_settings_file(root.join("support/settings.toml"));
    if let Some(presets) = presets {
        std::fs::create_dir_all(root.join("support")).unwrap();
        std::fs::write(root.join("support/presets.toml"), presets).unwrap();
    }
    let paths: Vec<PathBuf> = files
        .iter()
        .map(|name| {
            let path = root.join(name);
            let bytes = if name.ends_with(".png") {
                png()
            } else {
                b"# Title\n".to_vec()
            };
            std::fs::write(&path, bytes).unwrap();
            path
        })
        .collect();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(ToolCapabilities::default()));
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

impl Harness {
    pub(crate) fn window(&self) -> gpui::WindowHandle<Root> {
        self.window
    }

    pub(crate) fn with<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        let result = self
            .window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |ws, cx| f(ws, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    /// The preset rows of the active tab's Convert menu.
    fn toolbar_presets(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.with(cx, |ws, w, cx| {
            let toolbar = ws.tab_toolbar(ws.state.current(), w, cx);
            let convert = toolbar.as_ref().and_then(|t| t.group("convert"));
            convert
                .into_iter()
                .flat_map(|group| group.tools())
                .filter_map(|tool| tool.label.strip_prefix("Run Preset: ").map(str::to_owned))
                .collect()
        })
    }

    fn preset_rows(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.with(cx, |ws, w, cx| {
            ws.palette_matches(w, cx)
                .into_iter()
                .filter_map(|(label, _)| label.strip_prefix("Run Preset: ").map(str::to_owned))
                .collect()
        })
    }

    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    pub(crate) fn library(&self) -> PresetLibrary {
        PresetLibrary::load(&self.file("support/presets.toml"))
    }

    pub(crate) fn toasts(&self, cx: &mut TestAppContext) -> String {
        self.with(cx, |ws, _, _| {
            ws.toasts.toasts().iter().map(|t| t.text.clone()).collect()
        })
    }

    pub(crate) fn drawn(&self, cx: &mut TestAppContext, selector: &'static str) -> bool {
        let mut visual = VisualTestContext::from_window(self.window.into(), cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds(selector).is_some()
    }
}

fn run_named(h: &Harness, cx: &mut TestAppContext, id: &str) {
    let command = Command::RunPreset(preset_key(id));
    h.with(cx, |ws, w, cx| ws.run(command, w, cx));
}

#[gpui::test]
fn save_from_the_sheet_then_reload_and_project_by_format(cx: &mut TestAppContext) {
    let h = harness(cx, &["notes.md", "photo.png"], None);
    h.with(cx, |ws, w, cx| {
        ws.run(Command::Convert, w, cx);
        ws.convert_select_target(FormatId::Jpeg, w, cx);
        ws.convert_set_value("quality", OptionValue::Int(61), cx);
        ws.convert_start_save(w, cx);
        let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
            panic!("no sheet");
        };
        let name = sheet.save_name.clone().unwrap();
        name.update(cx, |input, cx| input.set_text("Mine", w, cx));
        ws.convert_save_preset(cx);
    });
    assert!(h.drawn(cx, "convert-presets"));
    let saved = h.library();
    let mine = saved.get("mine").expect("written to presets.toml");
    assert_eq!(mine.target.as_deref(), Some("jpg"));
    assert_eq!(mine.options["quality"].as_integer(), Some(61));

    // Reload it into a fresh sheet.
    h.with(cx, |ws, w, cx| {
        ws.convert_sheet_cancel(w, cx);
        ws.run(Command::Convert, w, cx);
        ws.convert_load_preset("mine", w, cx);
        let Some(Overlay::Convert(sheet)) = ws.overlay() else {
            panic!("no sheet");
        };
        assert_eq!(sheet.selected_target, Some(FormatId::Jpeg));
        assert_eq!(sheet.values["quality"], OptionValue::Int(61));
        ws.convert_sheet_cancel(w, cx);
    });

    let rows = h.preset_rows(cx);
    assert!(rows.contains(&"Mine".to_owned()), "{rows:?}");
    assert!(rows.contains(&"Web JPEG (1600 px)".to_owned()));
    assert!(!rows.contains(&"Markdown to HTML".to_owned()));
    assert!(!rows.contains(&"MP3 192 kbps".to_owned()));
    h.with(cx, |ws, _, cx| {
        if !ws.state.inspector() {
            ws.state.toggle_inspector();
        }
        cx.notify();
    });
    // Image presets now live in the docked toolbar's Convert menu (#721).
    assert!(!h.drawn(cx, "inspector-transform-Run Preset: Mine"));
    assert!(!h.drawn(cx, "inspector-transform-Run Preset: Markdown to HTML"));
    let convert_labels: Vec<String> = h.with(cx, |ws, w, cx| {
        ws.tab_toolbar(ws.state.current(), w, cx)
            .and_then(|t| t.group("convert").cloned())
            .map(|g| g.tools().map(|t| t.label.clone()).collect())
            .unwrap_or_default()
    });
    assert!(
        convert_labels.iter().any(|l| l.contains("Mine")),
        "{convert_labels:?}"
    );
    assert!(
        !convert_labels
            .iter()
            .any(|l| l.contains("Markdown to HTML"))
    );
}

#[gpui::test]
fn rows_follow_the_active_tab(cx: &mut TestAppContext) {
    let h = harness(cx, &["photo.png", "notes.md"], None);
    assert_eq!(h.preset_rows(cx), ["Markdown to HTML"]);
    h.with(cx, |ws, w, cx| ws.run(Command::Settings, w, cx));
    assert!(h.drawn(cx, "settings-presets"));
}

#[gpui::test]
fn running_a_preset_converts_without_overwriting(cx: &mut TestAppContext) {
    let h = harness(cx, &["photo.png"], None);
    std::fs::write(h.file("photo-web.jpg"), b"existing").unwrap();
    run_named(&h, cx, "builtin-web-jpeg");
    assert!(h.with(cx, |ws, _, _| !ws.has_overlay()));
    assert_eq!(std::fs::read(h.file("photo-web.jpg")).unwrap(), b"existing");
    assert!(image::open(h.file("photo-web-1.jpg")).is_ok());
}

#[gpui::test]
fn running_a_preset_covers_a_multi_selection_and_skips_the_rest(cx: &mut TestAppContext) {
    let h = harness(cx, &["a.png", "b.png", "notes.md"], None);
    let paths = vec![h.file("a.png"), h.file("b.png"), h.file("notes.md")];
    h.with(cx, |ws, _, _| ws.inspected_multi = Some(paths));
    assert!(h.preset_rows(cx).contains(&"Web JPEG (1600 px)".to_owned()));
    run_named(&h, cx, "builtin-web-jpeg");
    assert!(h.file("a-web.jpg").is_file() && h.file("b-web.jpg").is_file());
    assert!(!h.file("notes-web.jpg").exists());
}

#[gpui::test]
fn an_invalid_preset_opens_the_sheet_instead_of_running(cx: &mut TestAppContext) {
    let toml = "[[preset]]\nid='bad'\nname='Bad'\ntarget='jpg'\n[preset.options]\nquality=400\n";
    let h = harness(cx, &["photo.png"], Some(toml));
    run_named(&h, cx, "bad");
    h.with(cx, |ws, _, _| {
        let Some(Overlay::Convert(sheet)) = ws.overlay() else {
            panic!("sheet should stay open");
        };
        assert!(sheet.error_for("quality").is_some());
    });
    assert!(!h.file("photo.jpg").exists());
}

#[gpui::test]
fn a_password_field_is_masked_prompted_and_never_saved(cx: &mut TestAppContext) {
    let h = harness(cx, &["photo.png"], None);
    h.with(cx, |ws, w, cx| {
        ws.run(Command::Convert, w, cx);
        let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
            panic!("no sheet");
        };
        sheet.schema.fields.push(OptionField {
            key: "open_password",
            label: "Password",
            description: "",
            kind: OptionKind::Secret,
            visible_when: VisibilityCondition::Always,
            required: true,
        });
        assert!(sheet.needs_secret());
        ws.convert_set_value("open_password", OptionValue::Secret("hunter2".into()), cx);
        ws.convert_start_save(w, cx);
        let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
            panic!("no sheet");
        };
        let name = sheet.save_name.clone().unwrap();
        name.update(cx, |input, cx| input.set_text("Locked", w, cx));
        ws.convert_save_preset(cx);
    });
    let written = std::fs::read_to_string(h.file("support/presets.toml")).unwrap();
    assert!(written.contains("Locked") && !written.contains("hunter2"));
    assert!(!written.contains("password ="), "{written}");
}

#[gpui::test]
fn a_corrupt_file_toasts_keeps_builtins_and_is_left_alone(cx: &mut TestAppContext) {
    let broken = "[[preset]\nname = ";
    let h = harness(cx, &["photo.png"], Some(broken));
    assert!(h.toasts(cx).contains("presets.toml was ignored"));
    assert!(h.preset_rows(cx).contains(&"Lossless WebP".to_owned()));
    h.with(cx, |ws, _, cx| ws.preset_duplicate("builtin-web-jpeg", cx));
    assert_eq!(
        std::fs::read_to_string(h.file("support/presets.toml")).unwrap(),
        broken
    );
}

#[gpui::test]
fn hand_edits_hot_reload_after_two_polls(cx: &mut TestAppContext) {
    let h = harness(cx, &["photo.png"], None);
    let mut watch = PresetWatch::new();
    assert!(!h.preset_rows(cx).contains(&"Hand".to_owned()));
    std::fs::create_dir_all(h.file("support")).unwrap();
    std::fs::write(
        h.file("support/presets.toml"),
        "[[preset]]\nid='hand'\nname='Hand'\ntarget='webp'\n",
    )
    .unwrap();
    cx.update(|cx| watch.poll(cx));
    assert!(!h.preset_rows(cx).contains(&"Hand".to_owned()), "debounce");
    cx.update(|cx| watch.poll(cx));
    assert!(h.preset_rows(cx).contains(&"Hand".to_owned()));

    std::fs::write(h.file("support/presets.toml"), "oops = [").unwrap();
    cx.update(|cx| watch.poll(cx));
    cx.update(|cx| watch.poll(cx));
    cx.run_until_parked();
    assert!(!h.preset_rows(cx).contains(&"Hand".to_owned()));
    assert!(h.toasts(cx).contains("presets.toml was ignored"));
}

#[gpui::test]
fn the_convert_menu_follows_preset_changes(cx: &mut TestAppContext) {
    let toml = "[[preset]]\nid='hand'\nname='Hand'\ntarget='html'\nsources=['md']\n";
    let h = harness(cx, &["notes.md"], Some(toml));
    assert_eq!(h.toolbar_presets(cx), h.preset_rows(cx));
    let hand = |h: &Harness, cx: &mut TestAppContext| {
        let rows = h.toolbar_presets(cx);
        rows.iter().filter(|name| name.starts_with("Hand")).count()
    };
    assert_eq!(hand(&h, cx), 1);
    h.with(cx, |ws, _, cx| ws.preset_duplicate("hand", cx));
    assert_eq!(hand(&h, cx), 2);
    h.with(cx, |ws, _, cx| {
        ws.preset_delete("hand", false, cx);
        ws.preset_delete("hand", false, cx);
    });
    assert_eq!(hand(&h, cx), 1);
    assert_eq!(h.toolbar_presets(cx), h.preset_rows(cx));
}

#[gpui::test]
fn settings_manages_presets_and_opens_the_file(cx: &mut TestAppContext) {
    let toml = "[[preset]]\nid='hand'\nname='Hand'\ntarget='webp'\n";
    let h = harness(cx, &["photo.png"], Some(toml));
    h.with(cx, |ws, w, cx| {
        ws.run(Command::Settings, w, cx);
        ws.preset_start_rename("hand".into(), w, cx);
        ws.preset_commit_rename(cx);
        ws.preset_duplicate("hand", cx);
        ws.preset_delete("hand", false, cx);
    });
    assert!(h.library().get("hand").is_some(), "first click only arms");
    h.with(cx, |ws, _, cx| ws.preset_delete("hand", false, cx));
    let library = h.library();
    assert!(library.get("hand").is_none());
    assert!(library.presets.iter().any(|p| p.name == "Hand copy"));
    h.with(cx, |ws, w, cx| {
        ws.open_presets_file(w, cx);
        assert!(!ws.has_overlay());
        let path = ws.path(ws.state.current()).cloned().unwrap();
        assert!(path.ends_with("presets.toml"), "{path:?}");
    });
}
