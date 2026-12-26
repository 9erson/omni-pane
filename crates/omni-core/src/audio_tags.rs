//! Lossless descriptive tags and cover art (#632): `lofty` rewrites only the
//! metadata blocks of a private copy, so audio samples are never re-encoded.
//!
//! Each format's own tag is edited through `split_tag`/`merge_tag`, which
//! carries frames and atoms without a generic equivalent through unchanged.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

use lofty::{
    config::{ParseOptions, WriteOptions},
    file::{AudioFile, FileType},
    flac::FlacFile,
    id3::v2::{Id3v2Tag, Id3v2Version},
    iff::{aiff::AiffFile, wav::WavFile},
    mp4::{AtomIdent, Mp4File},
    mpeg::MpegFile,
    ogg::{OggPictureStorage, OpusFile, VorbisFile},
    picture::{MimeType, Picture, PictureInformation, PictureType},
    probe::Probe,
    tag::{ItemKey, MergeTag, SplitTag, Tag},
};

use crate::jobs::JobStage;

#[cfg(test)]
mod tests;

/// Largest cover image that may be embedded.
pub const MAX_COVER_BYTES: usize = 10 * 1024 * 1024;

/// Extensions the editor is offered for. The content decides how a file is read.
pub const EXTENSIONS: &[&str] = &[
    "mp3", "flac", "m4a", "m4b", "m4r", "mp4", "ogg", "oga", "opus", "aiff", "aif", "wav",
];

/// Whether `Edit Audio Metadata…` is offered for this name.
pub fn is_taggable(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Title,
    Artist,
    Album,
    AlbumArtist,
    /// `n` or `n/total`.
    Track,
    /// `n` or `n/total`.
    Disc,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    Year,
    Genre,
    Composer,
    Comment,
    Copyright,
}

impl Field {
    pub const ALL: [Field; 11] = [
        Field::Title,
        Field::Artist,
        Field::Album,
        Field::AlbumArtist,
        Field::Track,
        Field::Disc,
        Field::Year,
        Field::Genre,
        Field::Composer,
        Field::Comment,
        Field::Copyright,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Field::Title => "Title",
            Field::Artist => "Artist",
            Field::Album => "Album",
            Field::AlbumArtist => "Album Artist",
            Field::Track => "Track Number",
            Field::Disc => "Disc Number",
            Field::Year => "Year",
            Field::Genre => "Genre",
            Field::Composer => "Composer",
            Field::Comment => "Comment",
            Field::Copyright => "Copyright",
        }
    }

    /// The text key, or for numbers the key of the number itself.
    fn key(self) -> ItemKey {
        match self {
            Field::Title => ItemKey::TrackTitle,
            Field::Artist => ItemKey::TrackArtist,
            Field::Album => ItemKey::AlbumTitle,
            Field::AlbumArtist => ItemKey::AlbumArtist,
            Field::Track => ItemKey::TrackNumber,
            Field::Disc => ItemKey::DiscNumber,
            Field::Year => ItemKey::RecordingDate,
            Field::Genre => ItemKey::Genre,
            Field::Composer => ItemKey::Composer,
            Field::Comment => ItemKey::Comment,
            Field::Copyright => ItemKey::CopyrightMessage,
        }
    }

    fn total_key(self) -> Option<ItemKey> {
        match self {
            Field::Track => Some(ItemKey::TrackTotal),
            Field::Disc => Some(ItemKey::DiscTotal),
            _ => None,
        }
    }

    fn validate(self, value: &str) -> Result<(), String> {
        let number = |part: &str| {
            !part.is_empty() && part.len() <= 4 && part.bytes().all(|b| b.is_ascii_digit())
        };
        match self {
            Field::Track | Field::Disc
                if !value.split('/').all(number) || value.split('/').count() > 2 =>
            {
                Err(format!("{} must be a number or number/total", self.label()))
            }
            Field::Year
                if !(value.len() >= 4
                    && value.len() <= 10
                    && value.split('-').next().is_some_and(|y| y.len() == 4)
                    && value.split('-').all(number)) =>
            {
                Err("Year must be YYYY or YYYY-MM-DD".into())
            }
            _ => Ok(()),
        }
    }
}

/// Embedded artwork bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Cover(Vec<u8>);

impl std::fmt::Debug for Cover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cover({} bytes)", self.0.len())
    }
}

impl Cover {
    /// A PNG or JPEG image within [`MAX_COVER_BYTES`].
    pub fn new(data: Vec<u8>) -> Result<Self, String> {
        if data.len() > MAX_COVER_BYTES {
            return Err(format!(
                "Cover art is limited to {} MiB",
                MAX_COVER_BYTES >> 20
            ));
        }
        let cover = Self(data);
        // Vorbis pictures carry their dimensions; `lofty` drops one it cannot
        // measure, so refuse it here.
        let measurable = match cover.mime() {
            Some("image/png") => PictureInformation::from_png(&cover.0).is_ok(),
            Some(_) => PictureInformation::from_jpeg(&cover.0).is_ok(),
            None => false,
        };
        if !measurable {
            return Err("Cover art must be a PNG or JPEG image".into());
        }
        Ok(cover)
    }

    /// Read a chosen image file, never past the size cap.
    pub fn read(path: &Path) -> Result<Self, String> {
        use std::io::Read;
        let fail = |e: std::io::Error| format!("Unable to read the image: {e}");
        if !fs::metadata(path).map_err(fail)?.is_file() {
            return Err("Choose an image file".into());
        }
        let mut data = Vec::new();
        File::open(path)
            .map_err(fail)?
            .take(MAX_COVER_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map_err(fail)?;
        Self::new(data)
    }

    pub fn data(&self) -> &[u8] {
        &self.0
    }

    /// `None` for artwork already in a file that is neither PNG nor JPEG.
    pub fn mime(&self) -> Option<&'static str> {
        if self.0.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some("image/png")
        } else if self.0.starts_with(&[0xff, 0xd8, 0xff]) {
            Some("image/jpeg")
        } else {
            None
        }
    }
}

/// What one file currently holds. Absent fields are not in the map.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioTags {
    pub fields: BTreeMap<Field, String>,
    pub cover: Option<Cover>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TagEdit<T> {
    #[default]
    KeepExisting,
    Set(T),
    Clear,
}

/// One change applied to any number of files. A field that is not listed is
/// left exactly as each file has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TagPatch {
    pub fields: BTreeMap<Field, TagEdit<String>>,
    pub cover: TagEdit<Cover>,
}

impl TagPatch {
    pub fn set(&mut self, field: Field, value: impl Into<String>) {
        self.fields.insert(field, TagEdit::Set(value.into()));
    }

    pub fn clear(&mut self, field: Field) {
        self.fields.insert(field, TagEdit::Clear);
    }

    pub fn is_empty(&self) -> bool {
        self.cover == TagEdit::KeepExisting
            && self.fields.values().all(|e| *e == TagEdit::KeepExisting)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (field, edit) in &self.fields {
            if let TagEdit::Set(value) = edit {
                field.validate(value)?;
            }
        }
        Ok(())
    }
}

/// Edits one native tag through its generic view.
fn patched<T>(native: T, patch: &TagPatch) -> T
where
    T: SplitTag,
    T::Remainder: MergeTag<Merged = T>,
{
    let (remainder, mut tag) = native.split_tag();
    patch_tag(&mut tag, patch);
    remainder.merge_tag(tag)
}

fn patch_tag(tag: &mut Tag, patch: &TagPatch) {
    for (&field, edit) in &patch.fields {
        let value = match edit {
            TagEdit::KeepExisting => continue,
            TagEdit::Set(value) => Some(value),
            TagEdit::Clear => None,
        };
        tag.remove_key(field.key());
        if let Some(total) = field.total_key() {
            tag.remove_key(total);
        }
        if field == Field::Year {
            tag.remove_key(ItemKey::Year);
        }
        let Some(value) = value else { continue };
        match (field.total_key(), value.split_once('/')) {
            (Some(total_key), Some((number, total))) => {
                tag.insert_text(field.key(), number.to_owned());
                tag.insert_text(total_key, total.to_owned());
            }
            _ => {
                // ID3v1 only has the plain year.
                if !tag.insert_text(field.key(), value.clone()) && field == Field::Year {
                    tag.insert_text(ItemKey::Year, value.chars().take(4).collect());
                }
            }
        }
    }
    if patch.cover != TagEdit::KeepExisting {
        for index in replaced_covers(tag.pictures()).into_iter().rev() {
            tag.remove_picture(index);
        }
    }
    if let TagEdit::Set(cover) = &patch.cover {
        tag.push_picture(picture(cover));
    }
}

fn picture(cover: &Cover) -> Picture {
    let mime = match cover.mime() {
        Some("image/png") => MimeType::Png,
        _ => MimeType::Jpeg,
    };
    Picture::unchecked(cover.data().to_vec())
        .pic_type(PictureType::CoverFront)
        .mime_type(mime)
        .build()
}

fn is_cover(picture: &Picture) -> bool {
    // MP4 has no picture types, so its artwork reads back as `Other`.
    matches!(
        picture.pic_type(),
        PictureType::CoverFront | PictureType::Other
    )
}

/// The pictures a new cover replaces: the front and untyped ones, or else the
/// one that was shown as the cover. Back covers and the like stay.
fn replaced_covers(pictures: &[Picture]) -> Vec<usize> {
    let covers: Vec<usize> = (0..pictures.len())
        .filter(|&i| is_cover(&pictures[i]))
        .collect();
    if covers.is_empty() && !pictures.is_empty() {
        vec![0]
    } else {
        covers
    }
}

fn shown_cover<'a>(pictures: impl Iterator<Item = &'a Picture>) -> Option<Cover> {
    let pictures: Vec<_> = pictures.collect();
    pictures
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures.first())
        .map(|p| Cover(p.data().to_vec()))
}

/// Fill what `tags` still lacks from one of the file's tags.
fn collect<T: SplitTag + Clone>(tags: &mut AudioTags, native: Option<&T>) {
    let Some(native) = native else { return };
    let tag = native.clone().split_tag().1;
    let joined = |key: ItemKey| {
        let values: Vec<&str> = tag.get_strings(key).filter(|v| !v.is_empty()).collect();
        (!values.is_empty()).then(|| values.join("; "))
    };
    for field in Field::ALL {
        let mut value = joined(field.key());
        if field == Field::Year {
            value = value.or_else(|| joined(ItemKey::Year));
        }
        if let (Some(number), Some(total)) = (&value, field.total_key().and_then(joined)) {
            value = Some(format!("{number}/{total}"));
        }
        if let Some(value) = value {
            tags.fields.entry(field).or_insert(value);
        }
    }
    if tags.cover.is_none() {
        tags.cover = shown_cover(tag.pictures().iter());
    }
}

enum Container {
    Mp3(MpegFile),
    Flac(FlacFile),
    Mp4(Mp4File),
    Vorbis(VorbisFile),
    Opus(OpusFile),
    Aiff(AiffFile),
    Wav(WavFile),
}

impl Container {
    fn open(path: &Path) -> Result<Self, String> {
        let fail = |e: &dyn std::fmt::Display| format!("Unable to read tags: {e}");
        let kind = Probe::open(path)
            .map_err(|e| fail(&e))?
            .guess_file_type()
            .map_err(|e| fail(&e))?
            .file_type();
        let mut file = File::open(path).map_err(|e| fail(&e))?;
        let options = ParseOptions::new();
        macro_rules! read {
            ($variant:ident, $type:ty) => {
                Self::$variant(<$type>::read_from(&mut file, options).map_err(|e| fail(&e))?)
            };
        }
        Ok(match kind {
            Some(FileType::Mpeg) => read!(Mp3, MpegFile),
            Some(FileType::Flac) => read!(Flac, FlacFile),
            Some(FileType::Mp4) => read!(Mp4, Mp4File),
            Some(FileType::Vorbis) => read!(Vorbis, VorbisFile),
            Some(FileType::Opus) => read!(Opus, OpusFile),
            Some(FileType::Aiff) => read!(Aiff, AiffFile),
            Some(FileType::Wav) => read!(Wav, WavFile),
            _ => return Err("This file's format has no tag support".into()),
        })
    }

    fn tags(&self) -> AudioTags {
        let mut tags = AudioTags::default();
        match self {
            Self::Mp3(f) => {
                collect(&mut tags, f.id3v2());
                collect(&mut tags, f.ape());
                collect(&mut tags, f.id3v1());
            }
            Self::Flac(f) => {
                tags.cover = shown_cover(f.pictures().iter().map(|(p, _)| p));
                collect(&mut tags, f.vorbis_comments());
                collect(&mut tags, f.id3v2());
            }
            Self::Mp4(f) => collect(&mut tags, f.ilst()),
            Self::Vorbis(f) => collect(&mut tags, Some(f.vorbis_comments())),
            Self::Opus(f) => collect(&mut tags, Some(f.vorbis_comments())),
            Self::Aiff(f) => {
                collect(&mut tags, f.id3v2());
                collect(&mut tags, f.text_chunks());
            }
            Self::Wav(f) => {
                collect(&mut tags, f.id3v2());
                collect(&mut tags, f.riff_info());
            }
        }
        tags
    }

    /// Patch every tag the file carries, so no stale copy of a value survives.
    fn apply(&mut self, patch: &TagPatch) -> WriteOptions {
        let mut options = WriteOptions::default();
        macro_rules! existing {
            ($file:ident, $take:ident, $put:ident) => {
                if let Some(tag) = $file.$take() {
                    $file.$put(patched(tag, patch));
                }
            };
        }
        macro_rules! id3v2 {
            ($file:ident) => {{
                let tag = $file.remove_id3v2().unwrap_or_else(Id3v2Tag::default);
                options.use_id3v23(tag.original_version() == Id3v2Version::V3);
                $file.set_id3v2(patched(tag, patch));
            }};
        }
        match self {
            Self::Mp3(f) => {
                id3v2!(f);
                existing!(f, remove_ape, set_ape);
                existing!(f, remove_id3v1, set_id3v1);
            }
            Self::Flac(f) => {
                if patch.cover != TagEdit::KeepExisting {
                    let all: Vec<Picture> = f.pictures().iter().map(|(p, _)| p.clone()).collect();
                    for index in replaced_covers(&all) {
                        f.remove_picture_type(all[index].pic_type());
                    }
                }
                let comments = f.remove_vorbis_comments().unwrap_or_default();
                f.set_vorbis_comments(patched(comments, patch));
                existing!(f, remove_id3v2, set_id3v2);
            }
            Self::Mp4(f) => {
                let ilst = f.remove_ilst().unwrap_or_default();
                f.set_ilst(patched(ilst, patch));
            }
            Self::Vorbis(f) => {
                let comments = std::mem::take(f.vorbis_comments_mut());
                *f.vorbis_comments_mut() = patched(comments, patch);
            }
            Self::Opus(f) => {
                let comments = std::mem::take(f.vorbis_comments_mut());
                *f.vorbis_comments_mut() = patched(comments, patch);
            }
            Self::Aiff(f) => {
                id3v2!(f);
                existing!(f, remove_text_chunks, set_text_chunks);
            }
            Self::Wav(f) => {
                id3v2!(f);
                // Many players read only the INFO list.
                let info = f.remove_riff_info().unwrap_or_default();
                f.set_riff_info(patched(info, patch));
            }
        }
        options
    }

    /// Drop the values that describe the encoded stream, not the recording: its
    /// length, and iTunes' count of the samples to skip at either end.
    fn forget_encoding(&mut self) {
        const GAPLESS: &str = "iTunSMPB";
        fn without<T>(native: T) -> T
        where
            T: SplitTag,
            T::Remainder: MergeTag<Merged = T>,
        {
            let (remainder, mut tag) = native.split_tag();
            tag.retain(|item| item.key() != ItemKey::Length && item.description() != GAPLESS);
            remainder.merge_tag(tag)
        }
        match self {
            Self::Mp3(f) => {
                if let Some(tag) = f.remove_id3v2() {
                    f.set_id3v2(without(tag));
                }
            }
            Self::Aiff(f) => {
                if let Some(tag) = f.remove_id3v2() {
                    f.set_id3v2(without(tag));
                }
            }
            Self::Mp4(f) => {
                if let Some(ilst) = f.ilst_mut() {
                    ilst.retain(|atom| {
                        !matches!(atom.ident(), AtomIdent::Freeform { name, .. } if name == GAPLESS)
                    });
                }
            }
            _ => {}
        }
    }

    fn save(&self, file: &mut File, options: WriteOptions) -> Result<(), String> {
        match self {
            Self::Mp3(f) => f.save_to(file, options),
            Self::Flac(f) => f.save_to(file, options),
            Self::Mp4(f) => f.save_to(file, options),
            Self::Vorbis(f) => f.save_to(file, options),
            Self::Opus(f) => f.save_to(file, options),
            Self::Aiff(f) => f.save_to(file, options),
            Self::Wav(f) => f.save_to(file, options),
        }
        .map_err(|e| format!("Unable to write tags: {e}"))
    }
}

pub fn read(path: &Path) -> Result<AudioTags, String> {
    Ok(Container::open(path)?.tags())
}

/// Write `patch` into a private copy of `source` inside `stage` and check it
/// reads back. `source` is only read; the caller publishes the returned path.
pub fn stage_tagged(source: &Path, patch: &TagPatch, stage: &JobStage) -> Result<PathBuf, String> {
    patch.validate()?;
    let name = source.file_name().ok_or("Missing file name")?;
    let staged = stage.file(&name.to_string_lossy());
    // `copy` keeps permissions and, on macOS, extended attributes.
    fs::copy(source, &staged).map_err(|e| format!("Unable to stage the file: {e}"))?;
    let mut container = Container::open(&staged)?;
    let options = container.apply(patch);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&staged)
        .map_err(|e| format!("Unable to write tags: {e}"))?;
    container.save(&mut file, options)?;
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    let written = read(&staged)?;
    for (field, edit) in &patch.fields {
        let held = match edit {
            TagEdit::KeepExisting => true,
            TagEdit::Set(value) => written.fields.get(field) == Some(value),
            TagEdit::Clear => !written.fields.contains_key(field),
        };
        if !held {
            return Err(format!(
                "This format could not store {}; nothing was written",
                field.label()
            ));
        }
    }
    if let TagEdit::Set(cover) = &patch.cover
        && written.cover.as_ref() != Some(cover)
    {
        return Err("This format could not store the cover art; nothing was written".into());
    }
    Ok(staged)
}

/// Put the tags and cover art of `source` on `encoded`, new audio in the same
/// format, and check they read back. Notes about the old encoding stay out.
pub fn carry_tags(source: &Path, encoded: &Path) -> Result<(), String> {
    let mut container = Container::open(source)?;
    let options = container.apply(&TagPatch::default());
    container.forget_encoding();
    let expected = container.tags();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(encoded)
        .map_err(|e| format!("Unable to write tags: {e}"))?;
    container.save(&mut file, options)?;
    drop(file);
    if read(encoded)? != expected {
        return Err("Unable to keep the file's tags".into());
    }
    Ok(())
}

/// Where `Save Copy` asks to publish; the publisher numbers past anything there.
pub fn copy_path(source: &Path) -> PathBuf {
    let mut name = source.file_stem().unwrap_or_default().to_os_string();
    name.push("-copy");
    if let Some(ext) = source.extension() {
        name.push(".");
        name.push(ext);
    }
    source.with_file_name(name)
}
