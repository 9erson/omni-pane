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
    pub shortcuts: BTreeMap<String, String>,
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
            shortcuts: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn parse(input: &str) -> Result<Self> {
        let value: Self = toml::from_str(input)?;
        ensure!(
            (9..=36).contains(&value.font_size),
            "Font size must be between 9 and 36"
        );
        Ok(value)
    }
}
