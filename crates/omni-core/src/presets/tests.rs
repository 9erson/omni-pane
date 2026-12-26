use super::*;
use crate::convert::{OptionField, VisibilityCondition, available_targets_for_source};
use crate::tools::ToolCapabilities;

fn jpeg_preset(name: &str) -> ConvertPreset {
    ConvertPreset {
        name: name.into(),
        target: Some("jpg".into()),
        options: toml::from_str(
            "quality = 70\nfit_size = { width = 800, height = 600, lock_aspect = true }",
        )
        .unwrap(),
        ..Default::default()
    }
}

fn temp() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Omni Pane/presets.toml");
    (dir, path)
}

fn user(library: &PresetLibrary) -> Vec<&str> {
    library
        .presets
        .iter()
        .filter(|p| !p.builtin)
        .map(|p| p.name.as_str())
        .collect()
}

#[test]
fn missing_file_offers_only_builtins() {
    let (_dir, path) = temp();
    let library = PresetLibrary::load(&path);
    assert_eq!(library.presets, builtins());
    assert_eq!(library.error, None);
    assert!(!path.exists(), "loading writes nothing");
}

#[test]
fn saved_preset_round_trips_through_toml() {
    let (_dir, path) = temp();
    let id = add(&path, jpeg_preset("Web Shots")).unwrap();
    let library = PresetLibrary::load(&path);
    let saved = library.get(&id).unwrap();
    assert_eq!(saved.name, "Web Shots");
    assert_eq!(saved.options, jpeg_preset("x").options);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("version = 1")
    );
    let entries = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
    assert_eq!(entries, 1, "no temp file is left behind");
}

#[test]
fn typed_values_come_back_from_the_schema() {
    let source = SourceInfo::new(FormatId::Png);
    let option = available_targets_for_source(
        &source,
        OperationKind::Convert,
        &ToolCapabilities::default(),
    )
    .into_iter()
    .find(|o| o.target == FormatId::Jpeg)
    .unwrap();
    let mut values = option.schema.defaults(&source);
    values.insert("quality".into(), OptionValue::Int(61));
    values.insert("fit".into(), OptionValue::Choice("max".into()));
    let preset = ConvertPreset::capture(
        " Shots ",
        PresetOperation::Convert,
        Some(FormatId::Jpeg),
        &option.schema,
        &source,
        &values,
    )
    .unwrap();
    assert_eq!(preset.name, "Shots");
    assert!(!preset.options.contains_key("pad_color"), "hidden field");
    let loaded = preset.values_for(&option.schema);
    assert!(loaded.problems.is_empty() && loaded.unknown.is_empty());
    for (key, value) in &loaded.values {
        assert_eq!(&values[key], value, "{key}");
    }
}

#[test]
fn wrong_types_and_unknown_keys_are_reported() {
    let option = builtins().remove(0);
    let schema = registry_routes()
        .iter()
        .find(|r| r.id == "image.builtin.jpeg")
        .unwrap()
        .schema
        .clone();
    let mut preset = option;
    preset.options = toml::from_str("quality = \"high\"\nqualty = 3").unwrap();
    let loaded = preset.values_for(&schema);
    assert_eq!(loaded.problems, ["Quality has the wrong type"]);
    assert_eq!(loaded.unknown, ["qualty"]);
}

#[test]
fn secrets_never_reach_the_file() {
    let (_dir, path) = temp();
    let secret = |key| OptionField {
        key,
        label: "Password",
        description: "",
        kind: OptionKind::Secret,
        visible_when: VisibilityCondition::Always,
        required: true,
    };
    let schema = OptionSchema::new(vec![secret("open_word"), secret("password")]);
    let values: OptionValues = [
        (
            "open_word".to_owned(),
            OptionValue::Secret("hunter2".into()),
        ),
        ("password".to_owned(), OptionValue::Text("hunter3".into())),
    ]
    .into();
    let mut preset = ConvertPreset::capture(
        "Locked",
        PresetOperation::Convert,
        Some(FormatId::Jpeg),
        &schema,
        &SourceInfo::new(FormatId::Png),
        &values,
    )
    .unwrap();
    assert!(preset.options.is_empty());
    preset
        .options
        .insert("owner_password".into(), "hunter4".into());
    add(&path, preset).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains("hunter"), "{written}");
    assert!(!format!("{values:?}").contains("hunter2"));
    // A hand-added password is ignored on load.
    std::fs::write(
        &path,
        "[[preset]]\nid='a'\nname='A'\ntarget='jpg'\n[preset.options]\npassword='x'\n",
    )
    .unwrap();
    assert!(PresetLibrary::load(&path).presets[0].options.is_empty());
}

#[test]
fn corrupt_files_degrade_to_builtins_and_are_never_rewritten() {
    let (_dir, path) = temp();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    for broken in [
        "[[preset]\nname = ",
        "version = 99\n",
        "[[preset]]\nid='a'\nname='A'\ntarget='jpg'\nqualty=1\n",
        "[[preset]]\nid='a'\nname='A'\ntarget='nope'\n",
        "[[preset]]\nid='a'\nname='A'\ntarget='jpg'\n[[preset]]\nid='b'\nname='a'\ntarget='jpg'\n",
    ] {
        std::fs::write(&path, broken).unwrap();
        let library = PresetLibrary::load(&path);
        assert_eq!(library.presets, builtins(), "{broken}");
        let error = library.error.expect("an error to show");
        assert!(!error.contains('\n'), "{error}");
        assert!(add(&path, jpeg_preset("New")).is_err());
        assert!(delete(&path, "builtin-mp3-192").is_err());
        assert!(duplicate(&path, "builtin-mp3-192").is_err());
        assert!(restore_builtins(&path).is_err());
        ensure_file(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
    }
}

#[test]
fn rename_duplicate_delete_and_hide() {
    let (_dir, path) = temp();
    let first = add(&path, jpeg_preset("One")).unwrap();
    assert!(add(&path, jpeg_preset("one")).is_err(), "name taken");
    assert!(add(&path, jpeg_preset("Lossless WebP")).is_err());
    assert!(add(&path, jpeg_preset("  ")).is_err());
    rename(&path, &first, "Two").unwrap();
    assert!(rename(&path, "builtin-mp3-192", "Mine").is_err());
    let copy = duplicate(&path, &first).unwrap();
    let from_builtin = duplicate(&path, "builtin-mp3-192").unwrap();
    assert_ne!(copy, first);
    assert_eq!(
        user(&PresetLibrary::load(&path)),
        ["Two", "Two copy", "MP3 192 kbps copy"]
    );
    delete(&path, &first).unwrap();
    delete(&path, &from_builtin).unwrap();
    delete(&path, "builtin-mp3-192").unwrap();
    let library = PresetLibrary::load(&path);
    assert_eq!(user(&library), ["Two copy"]);
    assert!(library.get("builtin-mp3-192").is_none());
    restore_builtins(&path).unwrap();
    assert!(PresetLibrary::load(&path).get("builtin-mp3-192").is_some());
}

#[test]
fn builtins_fit_their_routes() {
    for preset in builtins() {
        for extension in &preset.sources {
            let source = SourceInfo::new(FormatId::from_extension(extension).unwrap());
            if !preset.accepts(&source) {
                // ImageIO-only sources have no route off macOS.
                assert!(!cfg!(target_os = "macos"), "{} {extension}", preset.id);
                continue;
            }
            let target = preset.target_format().unwrap_or(source.format);
            let route = crate::convert::resolve_route(
                &source,
                preset.operation.kind(),
                target,
                None,
                &ToolCapabilities::default(),
            )
            .unwrap()
            .route;
            let loaded = preset.values_for(&route.schema);
            assert!(loaded.problems.is_empty(), "{}", preset.id);
            assert!(loaded.unknown.is_empty(), "{}", preset.id);
            let mut values = route.schema.defaults(&source);
            values.extend(loaded.values);
            crate::convert::validate_options_for(&route.schema, &source, &values).unwrap();
        }
    }
}

#[test]
fn applicability_follows_the_source_format() {
    let web = builtins().remove(0);
    assert!(web.accepts(&SourceInfo::new(FormatId::Png)));
    assert!(!web.accepts(&SourceInfo::new(FormatId::Jpeg)));
    assert!(!web.accepts(&SourceInfo::new(FormatId::Wav)));
    let any = ConvertPreset {
        target: Some("jpg".into()),
        ..Default::default()
    };
    assert!(any.accepts(&SourceInfo::new(FormatId::WebP)));
    assert!(!any.accepts(&SourceInfo::new(FormatId::Jpeg)), "to itself");
    assert!(!any.accepts(&SourceInfo::new(FormatId::Markdown)));
}

#[test]
fn a_saved_alac_preset_reloads_as_alac() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("presets.toml");
    let source = SourceInfo::new(FormatId::Wav);
    for format in FormatId::ALL {
        let preset = ConvertPreset::capture(
            "Lossless M4A",
            PresetOperation::Convert,
            Some(*format),
            &OptionSchema::new(Vec::new()),
            &source,
            &OptionValues::new(),
        )
        .unwrap();
        assert_eq!(preset.target_format(), Some(*format), "{format:?}");
    }
    std::fs::write(
        &path,
        "[[preset]]\nid = \"old\"\nname = \"Old\"\ntarget = \"m4a\"\n\
         [[preset]]\nid = \"new\"\nname = \"New\"\ntarget = \"alac\"\n",
    )
    .unwrap();
    let library = PresetLibrary::load(&path);
    assert_eq!(library.error, None);
    assert_eq!(
        library.get("old").unwrap().target_format(),
        Some(FormatId::M4a)
    );
    assert_eq!(
        library.get("new").unwrap().target_format(),
        Some(FormatId::Alac)
    );
}
