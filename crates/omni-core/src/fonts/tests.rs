use super::fixtures::minimal_ttf;
use super::*;
use crate::convert::{FormatId, OptionValue, OptionValues};

/// Table data by tag; `head`'s whole-file checksum may legitimately differ.
fn tables(bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    sfnt_tables(&to_sfnt(bytes).unwrap())
        .unwrap()
        .into_iter()
        .map(|(tag, _, data)| {
            let mut data = data.to_vec();
            if &tag == b"head" {
                data[8..12].fill(0);
            }
            (tag, data)
        })
        .collect()
}

#[test]
fn inspects_names_metrics_and_characters() {
    let info = inspect(&minimal_ttf("Omni Test"), 0).unwrap();
    assert_eq!(info.family, "Omni Test");
    assert_eq!(info.style, "Regular");
    assert_eq!(info.version, "Version 1.0");
    assert_eq!(info.license, "OFL");
    assert_eq!(info.copyright, "Copyright Omni");
    assert_eq!((info.glyphs, info.units_per_em), (3, 1000));
    assert_eq!((info.ascender, info.descender), (800, -200));
    assert_eq!(info.characters, [' ', 'A']);
}

#[test]
fn web_fonts_round_trip_to_the_same_tables() {
    let ttf = minimal_ttf("Omni Test");
    let original = inspect(&ttf, 0).unwrap();
    for target in [FormatId::Woff, FormatId::Woff2] {
        let web = convert(&ttf, target).unwrap();
        let back = convert(&web, FormatId::Ttf).unwrap();
        assert_eq!(tables(&back), tables(&ttf), "{target:?}");
        let info = inspect(&web, 0).unwrap();
        assert_eq!(info.glyphs, original.glyphs);
        assert_eq!(info.ascender, original.ascender);
        assert_eq!(info.characters, original.characters);
    }
    let woff2 = convert(&convert(&ttf, FormatId::Woff).unwrap(), FormatId::Woff2).unwrap();
    assert_eq!(tables(&woff2), tables(&ttf));
}

#[test]
fn outline_kinds_are_never_mislabelled_and_bad_input_is_refused() {
    let ttf = minimal_ttf("Omni Test");
    assert!(
        convert(&ttf, FormatId::Otf)
            .unwrap_err()
            .contains("TrueType")
    );
    let mut cff = ttf.clone();
    cff[..4].copy_from_slice(b"OTTO");
    assert!(
        convert(&cff, FormatId::Ttf)
            .unwrap_err()
            .contains("save it as OTF")
    );
    assert!(convert(b"not a font", FormatId::Woff).is_err());
    let mut truncated = convert(&ttf, FormatId::Woff2).unwrap();
    truncated.truncate(60);
    assert!(to_sfnt(&truncated).is_err());
    let mut bomb = convert(&ttf, FormatId::Woff).unwrap();
    bomb[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(to_sfnt(&bomb).unwrap_err().contains("64 MB"));
}

#[test]
fn woff1_tables_that_add_up_past_the_cap_are_refused() {
    let mut woff = convert(&minimal_ttf("Omni Test"), FormatId::Woff).unwrap();
    // The header total stays small; two table entries claim 40 MB each.
    for entry in [44, 64] {
        woff[entry + 12..entry + 16].copy_from_slice(&(40u32 << 20).to_be_bytes());
    }
    assert!(to_sfnt(&woff).unwrap_err().contains("64 MB"));
}

#[test]
fn eot_wraps_the_truetype_bytes() {
    let ttf = minimal_ttf("Omni");
    let eot = encode_eot(&ttf).unwrap();
    let le = |at: usize| u32::from_le_bytes(eot[at..at + 4].try_into().unwrap());
    assert_eq!(le(0) as usize, eot.len());
    assert_eq!(le(4) as usize, ttf.len());
    assert_eq!(le(8), 0x0002_0001);
    assert_eq!(&eot[34..36], &[0x4C, 0x50]);
    assert!(eot.ends_with(&ttf));
}

#[test]
fn unicode_ranges_parse_and_reject() {
    assert_eq!(
        parse_unicode_ranges("U+0020-007E, u+20AC").unwrap(),
        [(0x20, 0x7E), (0x20AC, 0x20AC)]
    );
    for bad in ["", "0020", "U+7E-20", "U+110000", "U+-1", "U+20,"] {
        assert!(parse_unicode_ranges(bad).is_err(), "{bad}");
    }
    let mut values = OptionValues::new();
    assert_eq!(subset_unicodes(&values).unwrap(), None);
    values.insert("subset".into(), OptionValue::Choice("basic".into()));
    assert_eq!(subset_unicodes(&values).unwrap().unwrap(), "U+0020-007E");
}

#[test]
fn specimens_draw_the_font_itself() {
    let ttf = minimal_ttf("Omni");
    let inked = |image: image::RgbaImage| image.pixels().filter(|p| p[0] < 128).count();
    assert!(inked(render_waterfall(&ttf, 0, "A", 600).unwrap()) > 100);
    assert!(inked(render_charset(&ttf, 0, &[' ', 'A'], 0, 600).unwrap()) > 100);
    assert_eq!(charset_pages(&[]), 1);
}

#[test]
fn engine_routes_gate_on_fontforge_and_pyftsubset() {
    use crate::convert::{
        OperationKind, SourceInfo, available_targets_for_source, validate_options_for,
    };
    use crate::tools::{Tool, ToolCapabilities, ToolId};
    let source = SourceInfo::from_path_hint(std::path::Path::new("/tmp/a.ttf")).unwrap();
    let targets = |operation, caps: &ToolCapabilities| {
        available_targets_for_source(&source, operation, caps)
            .into_iter()
            .map(|t| (t.target, t.is_available()))
            .collect::<Vec<_>>()
    };
    let none = ToolCapabilities::default();
    let convert = targets(OperationKind::Convert, &none);
    assert!(convert.contains(&(FormatId::Woff, true)));
    assert!(convert.contains(&(FormatId::Woff2, true)));
    assert!(convert.contains(&(FormatId::Eot, false)));
    assert!(convert.contains(&(FormatId::Otf, false)));
    let subsets = targets(OperationKind::Optimize, &none);
    assert!(!subsets.is_empty() && subsets.iter().all(|(_, available)| !available));

    let both = ToolCapabilities::with([
        (ToolId::FontForge, Tool::default()),
        (ToolId::PyFtSubset, Tool::default()),
    ]);
    assert!(targets(OperationKind::Convert, &both).iter().all(|t| t.1));
    let option = available_targets_for_source(&source, OperationKind::Optimize, &both)
        .into_iter()
        .find(|t| t.target == FormatId::Woff2)
        .unwrap();
    let mut values = OptionValues::new();
    values.insert("subset".into(), OptionValue::Choice("custom".into()));
    values.insert("unicodes".into(), OptionValue::Text("A-Z".into()));
    assert!(validate_options_for(&option.schema, &source, &values).is_err());
    values.insert("unicodes".into(), OptionValue::Text("U+0041".into()));
    assert!(validate_options_for(&option.schema, &source, &values).is_ok());
}

#[test]
fn converting_a_file_leaves_the_source_and_pyftsubset_really_subsets() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.ttf");
    let ttf = minimal_ttf("Omni");
    std::fs::write(&source, &ttf).unwrap();
    let tools = crate::tools::registry();
    let staged = dir.path().join("out.woff");
    let values = OptionValues::new();
    convert_file(tools, &source, &staged, FormatId::Woff, &values, &|| false).unwrap();
    assert_eq!(
        container(&read(&staged).unwrap()),
        Some(FontContainer::Woff)
    );
    assert_eq!(std::fs::read(&source).unwrap(), ttf);

    if tools.command(crate::tools::ToolId::PyFtSubset).is_err() {
        eprintln!("skipped: pyftsubset is not installed");
        return;
    }
    let mut values = OptionValues::new();
    values.insert("subset".into(), OptionValue::Choice("custom".into()));
    values.insert("unicodes".into(), OptionValue::Text("U+0041".into()));
    let staged = dir.path().join("subset.woff2");
    convert_file(tools, &source, &staged, FormatId::Woff2, &values, &|| false).unwrap();
    assert_eq!(
        inspect(&read(&staged).unwrap(), 0).unwrap().characters,
        ['A']
    );
    assert_eq!(std::fs::read(&source).unwrap(), ttf);
}
