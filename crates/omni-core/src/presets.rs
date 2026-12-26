//! Named local conversion presets (#626): the versioned `presets.toml` model,
//! read-only built-ins, and the atomic, never-destructive edits on it.
//!
//! Secrets cannot reach the file: [`OptionKind::Secret`] values have no TOML
//! form, and secret-looking keys are dropped on both read and write.

use crate::convert::batch::BatchSource;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize, Serializer};

use crate::convert::{
    FormatId, OperationKind, OptionKind, OptionSchema, OptionValue, OptionValues, SourceInfo,
    registry_routes,
};
use crate::pipeline::{PipelineRecipe, builtin_recipes, target_key, target_named};

/// The problem a batch source carries when the preset does not apply to it.
pub const NOT_ACCEPTED: &str = "Not accepted by this preset";

/// The schema version this build writes. Newer files are left untouched.
pub const VERSION: u32 = 1;

const HEADER: &str = "# Omni Pane conversion presets. Passwords are never stored here.\n\
# Saving from the app rewrites this file, so comments are not preserved.\n";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PresetOperation {
    #[default]
    Convert,
    Optimize,
}

impl PresetOperation {
    pub fn kind(self) -> OperationKind {
        match self {
            Self::Convert => OperationKind::Convert,
            Self::Optimize => OperationKind::Optimize,
        }
    }
}

/// One saved operation with its options.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConvertPreset {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub operation: PresetOperation,
    /// Target extension (`"jpg"`), or its name where the extension belongs to
    /// another format (`"alac"`). Absent for Optimize: every file keeps its
    /// own format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Accepted source extensions. Empty means whatever the operation accepts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// Appended to the output file stem, e.g. `"-web"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(serialize_with = "without_secrets")]
    pub options: BTreeMap<String, toml::Value>,
    /// Ships with the app; read-only.
    #[serde(skip)]
    pub builtin: bool,
}

fn is_secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["password", "passphrase", "secret", "token", "credential"]
        .iter()
        .any(|word| key.contains(word))
        || key == "pin"
        || key.ends_with("_pin")
}

pub(crate) fn without_secrets<S: Serializer>(
    options: &BTreeMap<String, toml::Value>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(options.iter().filter(|(key, _)| !is_secret_key(key)))
}

pub(crate) fn to_toml(value: &OptionValue) -> Option<toml::Value> {
    use toml::Value as V;
    let table = |entries: Vec<(&str, V)>| {
        V::Table(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    };
    Some(match value {
        OptionValue::Int(v) => V::Integer(*v),
        OptionValue::Float(v) => V::Float(*v),
        OptionValue::Bool(v) => V::Boolean(*v),
        OptionValue::Choice(v)
        | OptionValue::Text(v)
        | OptionValue::ColorHex(v)
        | OptionValue::PageRange(v) => V::String(v.clone()),
        OptionValue::Dimensions {
            width,
            height,
            lock_aspect,
        } => table(vec![
            ("width", V::Integer((*width).into())),
            ("height", V::Integer((*height).into())),
            ("lock_aspect", V::Boolean(*lock_aspect)),
        ]),
        OptionValue::TimeRange { start_ms, end_ms } => table(vec![
            ("start_ms", V::Integer(i64::try_from(*start_ms).ok()?)),
            ("end_ms", V::Integer(i64::try_from(*end_ms).ok()?)),
        ]),
        OptionValue::Secret(_) => return None,
    })
}

pub(crate) fn from_toml(kind: OptionKind, value: &toml::Value) -> Option<OptionValue> {
    let text = || value.as_str().map(str::to_owned);
    let number = |key: &str| value.get(key).and_then(toml::Value::as_integer);
    Some(match kind {
        OptionKind::IntRange { .. } => OptionValue::Int(value.as_integer()?),
        OptionKind::FloatRange { .. } => OptionValue::Float(
            value
                .as_float()
                .or_else(|| value.as_integer().map(|v| v as f64))?,
        ),
        OptionKind::Bool { .. } => OptionValue::Bool(value.as_bool()?),
        OptionKind::EnumChoice { .. } => OptionValue::Choice(text()?),
        OptionKind::Text { .. } => OptionValue::Text(text()?),
        OptionKind::ColorHex { .. } => OptionValue::ColorHex(text()?),
        OptionKind::PageRange { .. } => OptionValue::PageRange(text()?),
        OptionKind::TimeRange { .. } => OptionValue::TimeRange {
            start_ms: u64::try_from(number("start_ms")?).ok()?,
            end_ms: u64::try_from(number("end_ms")?).ok()?,
        },
        OptionKind::Dimensions { .. } => OptionValue::Dimensions {
            width: u32::try_from(number("width")?).ok()?,
            height: u32::try_from(number("height")?).ok()?,
            lock_aspect: value
                .get("lock_aspect")
                .and_then(toml::Value::as_bool)
                .unwrap_or(false),
        },
        OptionKind::Secret => return None,
    })
}

/// A name usable in `Run Preset: <name>` and in `presets.toml`.
fn checked_name(name: &str) -> Result<String> {
    let name = name.trim();
    ensure!(!name.is_empty(), "Enter a preset name");
    ensure!(
        name.chars().count() <= 80 && !name.chars().any(char::is_control),
        "Preset names are one line of at most 80 characters"
    );
    Ok(name.to_owned())
}

fn check_suffix(suffix: &str) -> Result<()> {
    ensure!(
        suffix.len() <= 40
            && !suffix
                .chars()
                .any(|c| c == '/' || c == '\\' || c == ':' || c.is_control()),
        "An output suffix is at most 40 characters and cannot contain path separators"
    );
    Ok(())
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl ConvertPreset {
    /// Snapshot the visible options of a configured form. Secret fields are
    /// left out.
    pub fn capture(
        name: &str,
        operation: PresetOperation,
        target: Option<FormatId>,
        schema: &OptionSchema,
        source: &SourceInfo,
        values: &OptionValues,
    ) -> Result<Self> {
        let options = schema
            .visible_fields(source, values)
            .into_iter()
            .filter(|field| field.kind != OptionKind::Secret && !is_secret_key(field.key))
            .filter_map(|field| {
                let value = to_toml(values.get(field.key)?)?;
                Some((field.key.to_owned(), value))
            })
            .collect();
        Ok(Self {
            name: checked_name(name)?,
            operation,
            target: target.map(target_key),
            options,
            ..Self::default()
        })
    }

    pub fn target_format(&self) -> Option<FormatId> {
        target_named(self.target.as_deref()?)
    }

    /// The saved options typed by `schema`, plus a problem for each one the
    /// form cannot take. Keys the schema lacks are reported in `unknown`.
    pub fn values_for(&self, schema: &OptionSchema) -> PresetValues {
        let mut result = PresetValues::default();
        for (key, value) in &self.options {
            let Some(field) = schema.fields.iter().find(|field| field.key == key) else {
                result.unknown.push(key.clone());
                continue;
            };
            match from_toml(field.kind, value) {
                Some(value) => {
                    result.values.insert(key.clone(), value);
                }
                None => result
                    .problems
                    .push(format!("{} has the wrong type", field.label)),
            }
        }
        result
    }

    /// Set aside every usable source this preset does not apply to.
    pub fn mark_unaccepted(&self, sources: &mut [BatchSource]) {
        for source in sources {
            if source.problem.is_none() && source.info.as_ref().is_some_and(|i| !self.accepts(i)) {
                source.problem = Some(NOT_ACCEPTED.into());
            }
        }
    }

    /// Whether the preset applies to `source`, from its format alone.
    pub fn accepts(&self, source: &SourceInfo) -> bool {
        if !self.sources.is_empty()
            && !self.sources.iter().any(|ext| {
                FormatId::from_extension(ext).is_some_and(|format| {
                    format == source.format || source.is_json_text && format == FormatId::Json
                })
            })
        {
            return false;
        }
        let target = match (&self.target, self.operation) {
            (Some(_), _) => self.target_format(),
            (None, PresetOperation::Optimize) => Some(source.format),
            (None, PresetOperation::Convert) => None,
        };
        let Some(target) = target else {
            return false;
        };
        let rewrites_itself = matches!(source.format, FormatId::Plist)
            || source.format.category() == crate::convert::FormatCategory::Video;
        if self.operation == PresetOperation::Convert && target == source.format && !rewrites_itself
        {
            return false;
        }
        registry_routes().iter().any(|route| {
            route.operation == self.operation.kind()
                && route.target == target
                && route.provider.is_batchable()
                && route.supports_source(source)
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PresetValues {
    pub values: OptionValues,
    pub problems: Vec<String>,
    pub unknown: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PresetFile {
    version: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    hidden_builtins: Vec<String>,
    #[serde(rename = "preset", skip_serializing_if = "Vec::is_empty")]
    presets: Vec<ConvertPreset>,
    #[serde(rename = "pipeline", skip_serializing_if = "Vec::is_empty")]
    pipelines: Vec<PipelineRecipe>,
}

impl PresetFile {
    fn parse(content: &str) -> Result<Self> {
        // The version is read first so a newer layout reports itself as such.
        let table: toml::Table = toml::from_str(content)?;
        if let Some(version) = table.get("version").and_then(toml::Value::as_integer) {
            ensure!(
                version <= i64::from(VERSION),
                "presets.toml version {version} is newer than this app supports"
            );
        }
        let mut file: Self = toml::from_str(content)?;
        // A file written without a version is version 1.
        file.version = VERSION;
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for preset in &mut file.presets {
            preset.name = checked_name(&preset.name)?;
            ensure!(!preset.id.is_empty(), "Preset “{}” has no id", preset.name);
            ensure!(
                ids.insert(preset.id.clone()),
                "Duplicate preset id “{}”",
                preset.id
            );
            ensure!(
                names.insert(preset.name.to_lowercase()),
                "Duplicate preset name “{}”",
                preset.name
            );
            if let Some(suffix) = &preset.suffix {
                check_suffix(suffix)?;
            }
            match &preset.target {
                Some(target) => ensure!(
                    target_named(target).is_some(),
                    "Preset “{}” has an unknown target “{target}”",
                    preset.name
                ),
                None => ensure!(
                    preset.operation == PresetOperation::Optimize,
                    "Preset “{}” needs a target",
                    preset.name
                ),
            }
            preset.options.retain(|key, _| !is_secret_key(key));
        }
        let mut names = BTreeSet::new();
        for recipe in &mut file.pipelines {
            recipe.name = checked_name(&recipe.name)?;
            ensure!(!recipe.id.is_empty(), "Recipe “{}” has no id", recipe.name);
            ensure!(
                ids.insert(recipe.id.clone()),
                "Duplicate id “{}”",
                recipe.id
            );
            ensure!(
                names.insert(recipe.name.to_lowercase()),
                "Duplicate recipe name “{}”",
                recipe.name
            );
            if let Some(suffix) = &recipe.naming.suffix {
                check_suffix(suffix)?;
            }
        }
        Ok(file)
    }

    /// `Ok(default)` when the file does not exist yet.
    fn read(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(content) => Self::parse(&content),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                version: VERSION,
                ..Self::default()
            }),
            Err(error) => Err(error).context("Cannot read presets.toml"),
        }
    }

    /// Temp file beside the destination, then rename.
    fn write(&self, path: &Path) -> Result<()> {
        // Write through a symlinked file rather than replacing the link.
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let parent = path.parent().context("presets.toml has no folder")?;
        std::fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(HEADER.as_bytes())?;
        temp.write_all(toml::to_string_pretty(self)?.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;
        Ok(())
    }

    /// The preset `id` names, user or built-in.
    fn find(&self, id: &str) -> Result<ConvertPreset> {
        self.presets
            .iter()
            .cloned()
            .chain(builtins())
            .find(|preset| preset.id == id)
            .ok_or_else(|| anyhow!("That preset no longer exists"))
    }

    fn name_taken(&self, name: &str, except: &str) -> bool {
        self.presets
            .iter()
            .cloned()
            .chain(builtins())
            .any(|preset| preset.id != except && same_name(&preset.name, name))
    }

    fn recipe_name_taken(&self, name: &str, except: &str) -> bool {
        self.pipelines
            .iter()
            .cloned()
            .chain(builtin_recipes())
            .any(|recipe| recipe.id != except && same_name(&recipe.name, name))
    }

    fn fresh_id(&self, name: &str) -> String {
        let slug: String = name
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let slug = if slug.is_empty() {
            "preset".into()
        } else {
            slug
        };
        let taken = |id: &str| {
            self.presets.iter().any(|p| p.id == id) || self.pipelines.iter().any(|r| r.id == id)
        };
        if !taken(&slug) && !slug.starts_with("builtin-") {
            return slug;
        }
        (2..)
            .map(|n| format!("user-{slug}-{n}"))
            .find(|id| !taken(id))
            .unwrap_or(slug)
    }
}

/// The presets in effect: the user's file over the built-ins.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PresetLibrary {
    /// Visible presets, user ones first.
    pub presets: Vec<ConvertPreset>,
    /// Visible pipeline recipes, user ones first.
    pub recipes: Vec<PipelineRecipe>,
    pub hidden_builtins: Vec<String>,
    /// Why the user's file was ignored.
    pub error: Option<String>,
}

impl PresetLibrary {
    pub fn load(path: &Path) -> Self {
        Self::from_read(PresetFile::read(path))
    }

    fn from_read(read: Result<PresetFile>) -> Self {
        let (file, error) = match read {
            Ok(file) => (file, None),
            // TOML errors carry a multi-line excerpt; a toast takes one line.
            Err(error) => (
                PresetFile::default(),
                Some(
                    format!("{error:#}")
                        .lines()
                        .filter(|line| !line.contains('|') && !line.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join(": "),
                ),
            ),
        };
        let mut presets = file.presets.clone();
        presets.extend(builtins().into_iter().filter(|builtin| {
            !file.hidden_builtins.contains(&builtin.id)
                && !file
                    .presets
                    .iter()
                    .any(|user| same_name(&user.name, &builtin.name))
        }));
        let mut recipes = file.pipelines.clone();
        recipes.extend(builtin_recipes().into_iter().filter(|builtin| {
            !file.hidden_builtins.contains(&builtin.id)
                && !file
                    .pipelines
                    .iter()
                    .any(|user| same_name(&user.name, &builtin.name))
        }));
        Self {
            presets,
            recipes,
            hidden_builtins: file.hidden_builtins,
            error,
        }
    }

    pub fn get(&self, id: &str) -> Option<&ConvertPreset> {
        self.presets.iter().find(|preset| preset.id == id)
    }
}

/// Re-read, change, write. A file that does not parse is never rewritten.
fn edit<T>(path: &Path, change: impl FnOnce(&mut PresetFile) -> Result<T>) -> Result<T> {
    let mut file = PresetFile::read(path)
        .context("presets.toml was left untouched; fix it before changing presets")?;
    let result = change(&mut file)?;
    file.write(path)?;
    Ok(result)
}

/// Add a new preset, returning its id. An existing name is refused.
pub fn add(path: &Path, mut preset: ConvertPreset) -> Result<String> {
    edit(path, |file| {
        preset.name = checked_name(&preset.name)?;
        if file.name_taken(&preset.name, "") {
            bail!("A preset named “{}” already exists", preset.name);
        }
        preset.id = file.fresh_id(&preset.name);
        let id = preset.id.clone();
        file.presets.push(preset);
        Ok(id)
    })
}

pub fn rename(path: &Path, id: &str, name: &str) -> Result<()> {
    edit(path, |file| {
        let name = checked_name(name)?;
        if file.pipelines.iter().any(|recipe| recipe.id == id) {
            if file.recipe_name_taken(&name, id) {
                bail!("A recipe named “{name}” already exists");
            }
            if let Some(recipe) = file.pipelines.iter_mut().find(|recipe| recipe.id == id) {
                recipe.name = name;
            }
            return Ok(());
        }
        if file.name_taken(&name, id) {
            bail!("A preset named “{name}” already exists");
        }
        let preset = file
            .presets
            .iter_mut()
            .find(|preset| preset.id == id)
            .context("Only your own presets can be renamed")?;
        preset.name = name;
        Ok(())
    })
}

/// Trim and validate `recipe` before it is stored; its name may only match
/// the recipe with the id `except`.
fn check_recipe(file: &PresetFile, recipe: &mut PipelineRecipe, except: &str) -> Result<()> {
    recipe.name = checked_name(&recipe.name)?;
    ensure!(!recipe.steps.is_empty(), "Add at least one step");
    if file.recipe_name_taken(&recipe.name, except) {
        bail!("A recipe named “{}” already exists", recipe.name);
    }
    Ok(())
}

/// Save a new pipeline recipe, returning its id. An existing name is refused.
pub fn add_recipe(path: &Path, mut recipe: PipelineRecipe) -> Result<String> {
    edit(path, |file| {
        check_recipe(file, &mut recipe, "")?;
        recipe.id = file.fresh_id(&recipe.name);
        recipe.builtin = false;
        let id = recipe.id.clone();
        file.pipelines.push(recipe);
        Ok(id)
    })
}

/// Replace the user recipe with `recipe`'s id, or add it as a new one.
pub fn save_recipe(path: &Path, mut recipe: PipelineRecipe) -> Result<String> {
    let exists = PresetFile::read(path)?
        .pipelines
        .iter()
        .any(|saved| saved.id == recipe.id);
    if !exists {
        return add_recipe(path, recipe);
    }
    edit(path, |file| {
        let id = recipe.id.clone();
        check_recipe(file, &mut recipe, &id)?;
        recipe.builtin = false;
        if let Some(saved) = file.pipelines.iter_mut().find(|saved| saved.id == id) {
            *saved = recipe;
        }
        Ok(id)
    })
}

/// Copy a user or built-in preset into an editable one, returning its id.
pub fn duplicate(path: &Path, id: &str) -> Result<String> {
    edit(path, |file| {
        if let Some(mut copy) = file
            .pipelines
            .iter()
            .cloned()
            .chain(builtin_recipes())
            .find(|recipe| recipe.id == id)
        {
            let base = format!("{} copy", copy.name);
            copy.name = std::iter::once(base.clone())
                .chain((2..).map(|n| format!("{base} {n}")))
                .find(|name| !file.recipe_name_taken(name, ""))
                .unwrap_or(base);
            copy.builtin = false;
            copy.id = file.fresh_id(&copy.name);
            let id = copy.id.clone();
            file.pipelines.push(copy);
            return Ok(id);
        }
        let mut copy = file.find(id)?;
        let base = format!("{} copy", copy.name);
        copy.name = std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base} {n}")))
            .find(|name| !file.name_taken(name, ""))
            .unwrap_or(base);
        copy.builtin = false;
        copy.id = file.fresh_id(&copy.name);
        let id = copy.id.clone();
        file.presets.push(copy);
        Ok(id)
    })
}

/// Delete a user preset, or hide a built-in.
pub fn delete(path: &Path, id: &str) -> Result<()> {
    edit(path, |file| {
        let before = file.presets.len() + file.pipelines.len();
        file.presets.retain(|preset| preset.id != id);
        file.pipelines.retain(|recipe| recipe.id != id);
        if file.presets.len() + file.pipelines.len() == before {
            ensure!(
                builtins().iter().any(|preset| preset.id == id)
                    || builtin_recipes().iter().any(|recipe| recipe.id == id),
                "That preset no longer exists"
            );
            if !file.hidden_builtins.iter().any(|hidden| hidden == id) {
                file.hidden_builtins.push(id.to_owned());
            }
        }
        Ok(())
    })
}

pub fn restore_builtins(path: &Path) -> Result<()> {
    edit(path, |file| {
        file.hidden_builtins.clear();
        Ok(())
    })
}

/// Create `presets.toml` with its header if it does not exist, so it can be
/// opened for hand editing. An existing file is never touched.
pub fn ensure_file(path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok() {
        return Ok(());
    }
    PresetFile {
        version: VERSION,
        ..PresetFile::default()
    }
    .write(path)
}

/// The read-only starter presets.
pub fn builtins() -> Vec<ConvertPreset> {
    let preset = |id: &str,
                  name: &str,
                  description: &str,
                  operation,
                  target: Option<&str>,
                  sources: &[&str],
                  suffix: Option<&str>,
                  options: &str| ConvertPreset {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        operation,
        target: target.map(str::to_owned),
        sources: sources.iter().map(|s| (*s).to_owned()).collect(),
        suffix: suffix.map(str::to_owned),
        options: toml::from_str(options).unwrap_or_default(),
        builtin: true,
    };
    use PresetOperation::{Convert, Optimize};
    vec![
        preset(
            "builtin-web-jpeg",
            "Web JPEG (1600 px)",
            "JPEG at quality 80, at most 1600 px on a side",
            Convert,
            Some("jpg"),
            &["png", "tiff", "bmp", "webp", "heic", "heif", "avif"],
            Some("-web"),
            "quality = 80\nfit = \"max\"\n\
             fit_size = { width = 1600, height = 1600, lock_aspect = false }",
        ),
        preset(
            "builtin-lossless-webp",
            "Lossless WebP",
            "A lossless WebP copy",
            Convert,
            Some("webp"),
            &["png", "jpg", "tiff", "bmp"],
            None,
            "",
        ),
        preset(
            "builtin-optimize-image",
            "Smaller Image (quality 75)",
            "Re-encode in the same format",
            Optimize,
            None,
            &["png", "jpg", "webp"],
            None,
            "",
        ),
        preset(
            "builtin-mp3-192",
            "MP3 192 kbps",
            "An MP3 copy",
            Convert,
            Some("mp3"),
            &["wav", "flac", "aiff", "caf", "m4a"],
            None,
            "bitrate = \"192\"",
        ),
        preset(
            "builtin-markdown-html",
            "Markdown to HTML",
            "A sandboxed HTML page",
            Convert,
            Some("html"),
            &["md"],
            None,
            "",
        ),
    ]
}

#[cfg(test)]
mod tests;
