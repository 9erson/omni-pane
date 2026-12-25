use crate::observability;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LightTheme {
    #[default]
    GithubLight,
    CatppuccinLatte,
    AtomOneLight,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DarkTheme {
    #[default]
    TokyoNight,
    CatppuccinMocha,
    OneDarkPro,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub wrap: bool,
    pub line_numbers: bool,
    pub font_size: u8,
    pub appearance: Appearance,
    pub light_theme: LightTheme,
    pub dark_theme: DarkTheme,
    pub log_level: observability::LogLevel,
    pub log_to_file: bool,
    pub log_to_stderr: bool,
    /// Shared dot-prefixed (hidden) file visibility (#354): one saved
    /// preference for the Explorer sidebar and every directory tab across
    /// all windows. Defaults off; legacy files omitting the key parse as off.
    pub show_hidden_files: bool,
    /// The toolbar under the tab strip in every window (#717). Defaults on.
    pub show_toolbar: bool,
    pub model3d: ModelDefaults,
    /// The default annotation author (#442), applied to newly created PDF
    /// highlights and sticky notes. Empty means unattributed.
    pub pdf_author: String,
    /// Opt-in local Contacts AutoFill (#446): when on, filling a PDF form
    /// text field may offer suggestions read from the local Contacts
    /// store — still gated by a per-session consent dialog and macOS's
    /// own Contacts permission. Strictly local; never networked, never
    /// logged. Defaults off.
    pub pdf_contacts_autofill: bool,
    /// The colour behind images and PDF pages (#462).
    pub canvas_background: crate::presentation::CanvasBackground,
    /// What 100% zoom means (#462).
    pub actual_size: crate::presentation::ScaleDefinition,
    pub shortcuts: BTreeMap<String, String>,
}

/// Applied on open. Restored tabs have their own saved MediaState.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ModelDefaults {
    pub camera: crate::model3d::CameraPreset,
    pub renderer: crate::model3d::Renderer,
    /// Read from settings written before `renderer` existed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wireframe: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub software: bool,
    pub double_sided: bool,
}

impl ModelDefaults {
    pub fn renderer(self) -> crate::model3d::Renderer {
        use crate::model3d::Renderer;
        match self.renderer {
            Renderer::Automatic if self.wireframe => Renderer::Wireframe,
            Renderer::Automatic if self.software => Renderer::Software,
            renderer => renderer,
        }
    }

    pub fn set_renderer(&mut self, renderer: crate::model3d::Renderer) {
        self.renderer = renderer;
        self.wireframe = false;
        self.software = false;
    }

    pub fn initial_state(self) -> crate::MediaState {
        crate::MediaState::Model3d {
            camera: self.camera,
            renderer: self.renderer(),
            double_sided: self.double_sided,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            wrap: false,
            line_numbers: true,
            font_size: 13,
            appearance: Appearance::default(),
            light_theme: LightTheme::default(),
            dark_theme: DarkTheme::default(),
            log_level: observability::LogLevel::default(),
            log_to_file: true,
            log_to_stderr: false,
            show_hidden_files: false,
            show_toolbar: true,
            model3d: ModelDefaults::default(),
            pdf_author: String::new(),
            pdf_contacts_autofill: false,
            canvas_background: Default::default(),
            actual_size: Default::default(),
            shortcuts: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub const MIN_FONT_SIZE: u8 = 9;
    pub const MAX_FONT_SIZE: u8 = 36;

    /// The editor font size `steps` points away, clamped to the parse bounds.
    pub fn zoomed_font_size(&self, steps: i8) -> u8 {
        self.font_size
            .saturating_add_signed(steps)
            .clamp(Self::MIN_FONT_SIZE, Self::MAX_FONT_SIZE)
    }

    pub fn parse(input: &str) -> Result<Self> {
        let value: Self = toml::from_str(input)?;
        ensure!(
            (Self::MIN_FONT_SIZE..=Self::MAX_FONT_SIZE).contains(&value.font_size),
            "Font size must be between 9 and 36"
        );
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_steps_stay_inside_the_parse_bounds() {
        let mut settings = Settings::default();
        assert_eq!(settings.zoomed_font_size(1), 14);
        settings.font_size = 36;
        assert_eq!(settings.zoomed_font_size(1), 36);
        settings.font_size = 9;
        assert_eq!(settings.zoomed_font_size(-1), 9);
    }

    #[test]
    fn legacy_settings_omitting_show_hidden_files_parse_as_off() {
        let settings = Settings::parse("wrap = false\nline_numbers = true\nfont_size = 13\n")
            .expect("legacy file parses");
        assert!(!settings.show_hidden_files);
    }

    #[test]
    fn empty_settings_default_to_hidden_files_off() {
        assert!(!Settings::parse("").expect("empty parses").show_hidden_files);
    }

    #[test]
    fn legacy_settings_default_to_an_empty_pdf_author() {
        let settings = Settings::parse("font_size = 13\n").expect("legacy file parses");
        assert_eq!(settings.pdf_author, "");
        let mut settings = Settings::default();
        settings.pdf_author = "Gerson Nazareth".into();
        let written = toml::to_string_pretty(&settings).expect("serialize");
        let parsed = Settings::parse(&written).expect("re-parse");
        assert_eq!(parsed.pdf_author, "Gerson Nazareth");
    }

    #[test]
    fn viewer_preferences_default_for_old_files_and_round_trip() {
        use crate::presentation::{CanvasBackground, ScaleDefinition};
        let old = Settings::parse("font_size = 13\n").expect("legacy file parses");
        assert_eq!(old.canvas_background, CanvasBackground::System);
        assert_eq!(old.actual_size, ScaleDefinition::Pixel);
        let written = "canvas_background = \"dark-gray\"\nactual_size = \"print\"\n";
        let chosen = Settings::parse(written).expect("new keys parse");
        assert_eq!(chosen.canvas_background, CanvasBackground::DarkGray);
        assert_eq!(chosen.actual_size, ScaleDefinition::Print);
        let again = Settings::parse(&toml::to_string_pretty(&chosen).unwrap()).unwrap();
        assert_eq!(again, chosen);
    }

    #[test]
    fn explicit_show_hidden_files_values_round_trip() {
        for expected in [true, false] {
            let mut settings = Settings::default();
            settings.show_hidden_files = expected;
            let written = toml::to_string_pretty(&settings).expect("serialize");
            let parsed = Settings::parse(&written).expect("re-parse");
            assert_eq!(parsed.show_hidden_files, expected);
            assert!(
                written.contains(&format!("show_hidden_files = {expected}")),
                "explicit value must persist verbatim"
            );
        }
    }

    #[test]
    fn non_boolean_show_hidden_files_fails_parsing() {
        assert!(Settings::parse("show_hidden_files = \"yes\"\n").is_err());
        assert!(Settings::parse("show_hidden_files = 1\n").is_err());
    }
}

#[test]
fn model3d_defaults_apply_only_to_fresh_state() {
    let settings =
        Settings::parse("[model3d]\ncamera='top'\nwireframe=true\ndouble_sided=true").unwrap();
    assert_eq!(
        settings.model3d.initial_state(),
        crate::MediaState::Model3d {
            camera: crate::model3d::CameraPreset::Top,
            renderer: crate::model3d::Renderer::Wireframe,
            double_sided: true,
        }
    );
    assert_eq!(
        Settings::parse(&toml::to_string(&settings).unwrap()).unwrap(),
        settings
    );

    // An explicit renderer wins over the older switches and round-trips.
    let mut settings = Settings::parse("[model3d]\nrenderer='storm'\nwireframe=true").unwrap();
    assert_eq!(settings.model3d.renderer(), crate::model3d::Renderer::Storm);
    settings
        .model3d
        .set_renderer(crate::model3d::Renderer::Automatic);
    let text = toml::to_string(&settings).unwrap();
    assert!(!text.contains("wireframe"));
    assert_eq!(
        Settings::parse(&text).unwrap().model3d.renderer(),
        crate::model3d::Renderer::Automatic
    );
}
