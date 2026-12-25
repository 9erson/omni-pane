//! Windowed GPUI tests for chained pipelines (#637).

use crate::text_input::SetText as _;
use gpui::TestAppContext;
use omni_core::convert::FormatId;
use omni_core::pipeline::PipelineStep;

use crate::commands::{Command, Overlay};
use crate::convert_sheet::chain::NewStep;
use crate::presets_test::{Harness, harness};
use crate::presets_ui::preset_key;

fn rows(h: &Harness, cx: &mut TestAppContext) -> Vec<String> {
    h.with(cx, |ws, w, cx| {
        ws.palette_matches(w, cx)
            .into_iter()
            .filter_map(|(label, _)| label.strip_prefix("Run Pipeline: ").map(str::to_owned))
            .collect()
    })
}

fn show_inspector(h: &Harness, cx: &mut TestAppContext) {
    h.with(cx, |ws, _, cx| {
        if !ws.state.inspector() {
            ws.state.toggle_inspector();
        }
        cx.notify();
    });
}

#[gpui::test]
fn build_validate_save_and_run_a_two_step_chain(cx: &mut TestAppContext) {
    let h = harness(cx, &["photo.png"], None);
    h.with(cx, |ws, w, cx| {
        ws.run(Command::Convert, w, cx);
        ws.convert_select_target(FormatId::Jpeg, w, cx);
        ws.chain_start(w, cx);
    });
    cx.run_until_parked();
    h.with(cx, |ws, _, cx| {
        ws.chain_add(NewStep::Resize, cx);
        ws.chain_raise(1, cx);
        let Some(Overlay::Convert(sheet)) = ws.overlay() else {
            panic!("no sheet");
        };
        let chain = sheet.chain.as_ref().unwrap();
        assert!(matches!(chain.recipe.steps[0], PipelineStep::Resize { .. }));
        assert!(chain.plan.is_ok(), "{:?}", chain.plan);
    });
    assert!(h.drawn(cx, "convert-chain"));

    // An illegal order is reported and cannot run.
    h.with(cx, |ws, w, cx| {
        ws.chain_add(NewStep::MergePdf, cx);
        // Only PDF steps may follow a merge.
        ws.chain_add(NewStep::Resize, cx);
        ws.convert_sheet_run(w, cx);
        assert!(ws.has_overlay());
    });
    assert!(h.drawn(cx, "chain-error"));
    h.with(cx, |ws, w, cx| {
        ws.chain_remove(3, cx);
        ws.chain_remove(2, cx);
        ws.convert_start_save(w, cx);
        let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
            panic!("no sheet");
        };
        let name = sheet.save_name.clone().unwrap();
        name.update(cx, |input, cx| input.set_text("Shrink", w, cx));
        ws.convert_save_preset(cx);
    });
    let saved = h.library();
    let recipe = saved.recipes.iter().find(|r| r.name == "Shrink").unwrap();
    assert_eq!(recipe.steps.len(), 2);
    h.with(cx, |ws, w, cx| ws.convert_sheet_cancel(w, cx));

    assert!(rows(&h, cx).contains(&"Shrink".to_owned()));
    show_inspector(&h, cx);
    // Image pipelines now live in the docked toolbar's Convert menu (#721).
    assert!(!h.drawn(cx, "inspector-transform-Run Pipeline: Shrink"));
    let command = Command::RunPipeline(preset_key(&recipe.id));
    let on_toolbar = h.with(cx, |ws, w, cx| {
        ws.tab_toolbar(ws.state.current(), w, cx)
            .and_then(|t| t.group("convert").cloned())
            .is_some_and(|g| g.tools().any(|t| t.command == command))
    });
    assert!(on_toolbar, "Shrink pipeline missing from Convert menu");
    h.with(cx, |ws, w, cx| ws.run(command, w, cx));
    assert!(h.with(cx, |ws, _, _| !ws.has_overlay()));
    assert!(image::open(h.file("photo.jpg")).is_ok());
}

#[gpui::test]
fn recipes_appear_only_where_their_first_step_applies(cx: &mut TestAppContext) {
    let h = harness(cx, &["photo.png", "notes.md"], None);
    assert!(rows(&h, cx).is_empty());
    let paths = vec![h.file("photo.png"), h.file("notes.md")];
    h.with(cx, |ws, _, _| ws.inspected_multi = Some(paths));
    assert_eq!(rows(&h, cx), ["Web Photos ZIP", "Images to PDF"]);
}

#[gpui::test]
fn a_fan_in_recipe_runs_over_the_selection(cx: &mut TestAppContext) {
    let h = harness(cx, &["a.png", "b.png"], None);
    let paths = vec![h.file("a.png"), h.file("b.png")];
    h.with(cx, |ws, _, _| ws.inspected_multi = Some(paths));
    let command = Command::RunPipeline(preset_key("builtin-recipe-web-zip"));
    h.with(cx, |ws, w, cx| ws.run(command, w, cx));
    assert!(h.file("Web Photos ZIP.zip").is_file());
    assert!(!h.file("a.webp").exists() && !h.file("b.webp").exists());
}

#[gpui::test]
fn an_encrypted_recipe_prompts_before_running(cx: &mut TestAppContext) {
    let toml =
        "[[pipeline]]\nid='lock'\nname='Lock'\n[[pipeline.steps]]\nstep='zip'\nencrypt=true\n";
    let h = harness(cx, &["photo.png"], Some(toml));
    let command = Command::RunPipeline(preset_key("lock"));
    h.with(cx, |ws, w, cx| ws.run(command, w, cx));
    assert!(!h.file("Lock.zip").exists());
    h.with(cx, |ws, w, cx| {
        ws.convert_sheet_run(w, cx);
        let Some(Overlay::Convert(sheet)) = ws.overlay() else {
            panic!("the sheet waits for a password");
        };
        let password = sheet.chain.as_ref().unwrap().password.clone();
        password.update(cx, |input, cx| input.set_text("hunter2", w, cx));
        ws.convert_sheet_run(w, cx);
    });
    assert!(h.file("Lock.zip").is_file());
    let written = std::fs::read_to_string(h.file("support/presets.toml")).unwrap();
    assert!(!written.contains("hunter2"));
}

#[gpui::test]
fn settings_manages_recipes(cx: &mut TestAppContext) {
    let toml = "[[pipeline]]\nid='z'\nname='Zed'\n[[pipeline.steps]]\nstep='zip'\n";
    let h = harness(cx, &["photo.png"], Some(toml));
    h.with(cx, |ws, w, cx| {
        ws.run(Command::Settings, w, cx);
        ws.preset_start_rename("z".into(), w, cx);
        ws.preset_commit_rename(cx);
        ws.preset_duplicate("z", cx);
        ws.preset_delete("z", false, cx);
        ws.preset_delete("z", false, cx);
    });
    let names: Vec<_> = h.library().recipes.iter().map(|r| r.name.clone()).collect();
    assert!(names.contains(&"Zed copy".to_owned()), "{names:?}");
    assert!(!names.contains(&"Zed".to_owned()));
}
