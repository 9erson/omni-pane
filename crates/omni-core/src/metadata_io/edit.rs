//! Metadata writing (#650): a patch of the fields to change, applied to a
//! staged private copy that is read back and checked before the caller
//! publishes it. Nothing here touches the source file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::exiftool;
use super::package::{self, PackageKind};
use super::raster::{self, ImageKind, ImageMetadataWriter};
use super::tags;
use super::video::{self, VideoKind};
use crate::jobs::JobStage;
use crate::tools::{ToolCapabilities, ToolId, ToolRegistry};

/// An editable descriptive field. Which ones a file offers depends on its
/// format: see [`EditTarget::fields`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EditField {
    Title,
    Subject,
    Author,
    Description,
    Keywords,
    Copyright,
    Publisher,
    LastModifiedBy,
    Language,
    DateTaken,
    /// The application that made the content (PDF only).
    Creator,
    /// The library that wrote the file (PDF only).
    Producer,
    Album,
    Year,
    Comment,
}

/// Fields not named in a patch keep their value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldEdit {
    Set(String),
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripScope {
    /// Position only; camera, copyright and colour data stay. Images only.
    GpsOnly,
    /// Every descriptive field, camera block and position. Orientation and
    /// colour profile stay so the file still displays the same.
    AllPersonal,
}

/// The strip runs first, so a field set alongside it survives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetadataPatch {
    pub fields: BTreeMap<EditField, FieldEdit>,
    pub strip: Option<StripScope>,
}

impl MetadataPatch {
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.strip.is_none()
    }

    /// `text` trimmed; blank text clears the field.
    pub fn set(&mut self, field: EditField, text: &str) {
        let text = text.trim();
        let edit = match text {
            "" => FieldEdit::Clear,
            _ => FieldEdit::Set(text.to_owned()),
        };
        self.fields.insert(field, edit);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditTarget {
    Image(ImageKind),
    Package(PackageKind),
    Pdf,
    /// Tags written by the built-in audio writer (#632).
    Audio,
    /// Container tags rewritten by an FFmpeg stream copy (#651).
    Video(VideoKind),
    /// A format only a local ExifTool can write (#651). `raw` is a camera
    /// original, whose metadata is never stripped wholesale.
    External {
        raw: bool,
    },
}

/// What performs a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    BuiltIn,
    Ffmpeg,
    ExifTool,
}

impl Engine {
    pub fn attribution(self) -> &'static str {
        match self {
            Self::BuiltIn => "Built-in writer",
            Self::Ffmpeg => "Local FFmpeg stream copy",
            Self::ExifTool => "Local ExifTool",
        }
    }
}

impl EditTarget {
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        if extension == "pdf" {
            return Some(Self::Pdf);
        }
        ImageKind::of(&extension)
            .map(Self::Image)
            .or_else(|| PackageKind::of(&extension).map(Self::Package))
            .or_else(|| VideoKind::of(&extension).map(Self::Video))
            .or_else(|| crate::audio_tags::is_taggable(path).then_some(Self::Audio))
            .or_else(|| exiftool::raw(&extension).map(|raw| Self::External { raw }))
    }

    /// The engine that writes this format on a Mac with `tools`, or why
    /// nothing here can.
    pub fn route(self, tools: &ToolCapabilities) -> Result<Engine, String> {
        match self {
            Self::Video(_) if tools.has(ToolId::Ffmpeg) && tools.has(ToolId::Ffprobe) => {
                Ok(Engine::Ffmpeg)
            }
            Self::Video(_) => Err("Editing video metadata needs FFmpeg and FFprobe".into()),
            Self::External { .. } if tools.has(ToolId::ExifTool) => Ok(Engine::ExifTool),
            Self::External { .. } => {
                Err("Editing this format's metadata needs ExifTool, which isn't installed".into())
            }
            _ => Ok(Engine::BuiltIn),
        }
    }

    pub fn fields(self) -> &'static [EditField] {
        match self {
            Self::Image(kind) => kind.fields(),
            Self::Package(kind) => kind.fields(),
            Self::Pdf => &crate::pdf_metadata::FIELDS,
            Self::Audio => &tags::FIELDS,
            Self::Video(_) => &video::FIELDS,
            Self::External { .. } => &exiftool::FIELDS,
        }
    }

    pub fn strips(self) -> &'static [StripScope] {
        match self {
            Self::Image(_) => &[StripScope::GpsOnly, StripScope::AllPersonal],
            Self::Package(_) | Self::Pdf | Self::Video(_) => &[StripScope::AllPersonal],
            // Audio tags hold private frames a tag edit cannot promise to find.
            Self::Audio => &[],
            Self::External { raw: true } => &[StripScope::GpsOnly],
            Self::External { raw: false } => &[StripScope::GpsOnly, StripScope::AllPersonal],
        }
    }

    /// What the field is called in this format.
    pub fn label(self, field: EditField) -> &'static str {
        match (self, field) {
            (_, EditField::Title) => "Title",
            (_, EditField::Subject) => "Subject",
            (Self::Image(_), EditField::Author) => "Author / Creator",
            (_, EditField::Author) => "Author",
            (Self::Package(PackageKind::Ooxml), EditField::Description) => "Comments",
            (_, EditField::Description) => "Description",
            (Self::Package(PackageKind::Epub), EditField::Keywords) => "Subjects",
            (_, EditField::Keywords) => "Keywords",
            (Self::Package(PackageKind::Epub), EditField::Copyright) => "Rights",
            (_, EditField::Copyright) => "Copyright",
            (_, EditField::Publisher) => "Publisher",
            (_, EditField::LastModifiedBy) => "Last modified by",
            (_, EditField::Language) => "Language",
            (_, EditField::DateTaken) => "Date taken",
            (_, EditField::Creator) => "Creator",
            (_, EditField::Producer) => "Producer",
            (_, EditField::Album) => "Album",
            (_, EditField::Year) => "Year",
            (_, EditField::Comment) => "Comment",
        }
    }

    /// What a write does to the content, shown beside the save actions.
    pub fn fidelity(self) -> &'static str {
        match self {
            Self::Image(_) => "Lossless · pixels are not re-encoded",
            Self::Package(_) => "Lossless · document content and media are untouched",
            Self::Pdf => "Page content is untouched · earlier revisions are dropped",
            Self::Audio => "Lossless · audio is not re-encoded",
            Self::Video(_) => "Lossless · video and audio streams are copied, not re-encoded",
            Self::External { .. } => "Lossless · only metadata is rewritten",
        }
    }

    /// Refuse a patch this format cannot store.
    pub fn validate(self, patch: &MetadataPatch) -> Result<(), String> {
        if let Some(scope) = patch.strip
            && !self.strips().contains(&scope)
        {
            return Err("This format holds no location data to strip".into());
        }
        for (field, edit) in &patch.fields {
            if !self.fields().contains(field) {
                return Err(format!(
                    "This format cannot store {}",
                    self.label(*field).to_lowercase()
                ));
            }
            match self {
                Self::Image(kind) => kind.validate(*field, edit)?,
                Self::Package(kind) => kind.validate(*field, edit)?,
                Self::Audio => tags::validate(*field, edit)?,
                Self::Video(_) => video::validate(*field, edit)?,
                Self::Pdf | Self::External { .. } => {}
            }
        }
        Ok(())
    }
}

/// The engines a read or write may use.
pub struct Engines<'a> {
    pub images: &'a dyn ImageMetadataWriter,
    pub tools: &'a ToolRegistry,
    pub cancelled: &'a dyn Fn() -> bool,
}

impl<'a> Engines<'a> {
    pub fn system(images: &'a dyn ImageMetadataWriter, cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            images,
            tools: crate::tools::registry(),
            cancelled,
        }
    }
}

/// The current values of the fields `path`'s format offers. Blocking.
pub fn read_editable(
    path: &Path,
    images: &dyn ImageMetadataWriter,
) -> Result<BTreeMap<EditField, String>, String> {
    read_editable_with(path, &Engines::system(images, &|| false))
}

pub fn read_editable_with(
    path: &Path,
    engines: &Engines,
) -> Result<BTreeMap<EditField, String>, String> {
    match EditTarget::of(path).ok_or(UNSUPPORTED)? {
        EditTarget::Image(kind) => {
            let mut values = engines.images.read(path)?;
            values.retain(|field, _| kind.fields().contains(field));
            Ok(values)
        }
        EditTarget::Package(kind) => package::read(path, kind),
        EditTarget::Pdf => crate::pdf_metadata::read(&crate::pdf_metadata::load_file(path)?),
        EditTarget::Audio => tags::read(path),
        EditTarget::Video(_) => video::read(path, engines),
        EditTarget::External { .. } => exiftool::read(path, engines),
    }
}

const UNSUPPORTED: &str = "Edit Metadata supports images, audio, video (MP4, MOV, M4V, MKV), DOCX, XLSX, PPTX, ODT, ODS, ODP, EPUB and PDF";

/// Write the patched copy of `source` inside `stage` and check it. The result
/// keeps the source's permissions and extended attributes. Blocking.
pub fn stage_edited(
    source: &Path,
    patch: &MetadataPatch,
    images: &dyn ImageMetadataWriter,
    stage: &JobStage,
) -> Result<PathBuf, String> {
    stage_edited_with(source, patch, &Engines::system(images, &|| false), stage)
}

pub fn stage_edited_with(
    source: &Path,
    patch: &MetadataPatch,
    engines: &Engines,
    stage: &JobStage,
) -> Result<PathBuf, String> {
    let target = EditTarget::of(source).ok_or(UNSUPPORTED)?;
    target.validate(patch)?;
    if target == EditTarget::Audio {
        return tags::stage(source, patch, stage);
    }
    let name = source.file_name().ok_or("Missing file name")?;
    let staged = stage.file(&name.to_string_lossy());
    if let EditTarget::Video(kind) = target {
        video::stage(source, &staged, kind, patch, engines, stage)?;
    } else {
        std::fs::copy(source, &staged).map_err(|e| format!("Unable to stage the file: {e}"))?;
        match target {
            EditTarget::Image(kind) => {
                raster::patch_image(source, &staged, kind, patch, engines.images, stage)?
            }
            EditTarget::Package(kind) => package::patch_package(source, &staged, kind, patch)?,
            EditTarget::Pdf => {
                let bytes = crate::pdf_metadata::load_file(source)?;
                let edited = crate::pdf_metadata::edit(&bytes, patch)?;
                std::fs::write(&staged, edited)
                    .map_err(|e| format!("Unable to write the file: {e}"))?;
            }
            EditTarget::External { .. } => exiftool::write(&staged, patch, engines)?,
            EditTarget::Audio | EditTarget::Video(_) => unreachable!("handled above"),
        }
    }
    std::fs::File::open(&staged)
        .and_then(|file| file.sync_all())
        .map_err(|e| format!("Unable to write the file: {e}"))?;
    Ok(staged)
}
