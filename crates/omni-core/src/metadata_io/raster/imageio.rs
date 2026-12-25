//! `CGImageDestinationCopyImageSource` with an edited copy of the source's
//! whole tag set. Its merge mode is not used: on PNG, TIFF and HEIC it keeps
//! old author and copyright values.

use std::collections::BTreeMap;
use std::path::Path;

use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType, CFURL,
};
use objc2_core_graphics::{CGDataProvider, CGImage};
use objc2_image_io::{
    CGImageDestination, CGImageMetadata, CGImageMetadataTag, CGImageSource, CGMutableImageMetadata,
    kCGImageDestinationMergeMetadata, kCGImageDestinationMetadata,
};

use super::{ImageMetadataWriter, ImageWrite, check_fields, date_taken, png_xmp};
use crate::metadata_io::edit::{EditField, FieldEdit};

pub(super) struct ImageIo;

const DATE_PATHS: [&str; 3] = [
    "exif:DateTimeOriginal",
    "photoshop:DateCreated",
    "photoshop:DateTimeOriginal",
];
/// Tags that describe the pixels, not their author or capture.
const TECHNICAL: [&str; 12] = [
    "tiff:Orientation",
    "tiff:ResolutionUnit",
    "tiff:XResolution",
    "tiff:YResolution",
    "tiff:PhotometricInterpretation",
    "tiff:Compression",
    "tiff:TileWidth",
    "tiff:TileLength",
    "exif:PixelXDimension",
    "exif:PixelYDimension",
    "exif:ColorSpace",
    "dc:format",
];

fn path_of(field: EditField) -> Option<&'static str> {
    match field {
        EditField::Title => Some("dc:title"),
        EditField::Description => Some("dc:description"),
        EditField::Author => Some("dc:creator"),
        EditField::Copyright => Some("dc:rights"),
        EditField::Keywords => Some("dc:subject"),
        EditField::DateTaken => Some(DATE_PATHS[0]),
        _ => None,
    }
}

/// The values a text is stored as: authors and keywords are lists.
fn items(field: EditField, text: &str) -> Option<Vec<&str>> {
    let split = match field {
        EditField::Author => ';',
        EditField::Keywords => ',',
        _ => return None,
    };
    Some(
        text.split(split)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect(),
    )
}

fn source(path: &Path) -> Result<CFRetained<CGImageSource>, String> {
    CFURL::from_file_path(path)
        .and_then(|url| unsafe { CGImageSource::with_url(&url, None) })
        .filter(|source| unsafe { source.count() } > 0)
        .ok_or_else(|| "ImageIO can't read this image".into())
}

fn text_at(metadata: &CGImageMetadata, path: &str) -> Option<String> {
    let value = unsafe { metadata.string_value_with_path(None, &CFString::from_str(path)) }?;
    Some(value.to_string()).filter(|v| !v.is_empty())
}

fn value_of(metadata: &CGImageMetadata, field: EditField) -> Option<String> {
    let path = path_of(field)?;
    match field {
        EditField::Author | EditField::Keywords => {
            let values: Vec<String> = (0..)
                .map_while(|i| text_at(metadata, &format!("{path}[{i}]")))
                .collect();
            let separator = match field {
                EditField::Author => "; ",
                _ => ", ",
            };
            Some(values.join(separator)).filter(|v| !v.is_empty())
        }
        EditField::DateTaken => DATE_PATHS
            .iter()
            .find_map(|path| text_at(metadata, path))
            .map(|date| date.replacen('T', " ", 1)),
        _ => text_at(metadata, path),
    }
}

/// Every top-level tag as `prefix:name`.
fn tag_paths(metadata: &CGImageMetadata) -> Vec<String> {
    let Some(tags) = (unsafe { metadata.tags() }) else {
        return Vec::new();
    };
    let tags = unsafe { CFRetained::cast_unchecked::<CFArray<CGImageMetadataTag>>(tags) };
    tags.iter()
        .filter_map(|tag| {
            let prefix = unsafe { tag.prefix() }?;
            let name = unsafe { tag.name() }?;
            Some(format!("{prefix}:{name}"))
        })
        .collect()
}

fn remove(metadata: &CGMutableImageMetadata, path: &str) {
    unsafe { metadata.remove_tag_with_path(None, &CFString::from_str(path)) };
}

fn set(metadata: &CGMutableImageMetadata, path: &str, value: &CFType) -> Result<(), String> {
    if unsafe { metadata.set_value_with_path(None, &CFString::from_str(path), value) } {
        Ok(())
    } else {
        Err(format!("ImageIO can't write {path}"))
    }
}

fn edited(
    source: &CGImageSource,
    write: &ImageWrite,
) -> Result<CFRetained<CGMutableImageMetadata>, String> {
    let metadata = unsafe { source.metadata_at_index(0, None) }
        .and_then(|held| unsafe { CGMutableImageMetadata::new_copy(&held) })
        .unwrap_or_else(|| unsafe { CGMutableImageMetadata::new() });
    apply(metadata, write)
}

fn apply(
    metadata: CFRetained<CGMutableImageMetadata>,
    write: &ImageWrite,
) -> Result<CFRetained<CGMutableImageMetadata>, String> {
    for path in tag_paths(&metadata) {
        if (write.drop_all && path != "tiff:Orientation")
            || (write.drop_gps && path.starts_with("exif:GPS"))
        {
            remove(&metadata, &path);
        }
    }
    if let Some(orientation) = write.orientation {
        set(
            &metadata,
            "tiff:Orientation",
            &CFString::from_str(&orientation.to_string()),
        )?;
    }
    for (field, edit) in &write.fields {
        let path = path_of(*field).ok_or("Unsupported field")?;
        match field {
            EditField::DateTaken => DATE_PATHS.iter().for_each(|p| remove(&metadata, p)),
            _ => remove(&metadata, path),
        }
        let FieldEdit::Set(text) = edit else {
            continue;
        };
        if *field == EditField::DateTaken {
            let date = CFString::from_str(&date_taken(text)?);
            set(&metadata, DATE_PATHS[0], &date)?;
            set(&metadata, DATE_PATHS[1], &date)?;
        } else if let Some(values) = items(*field, text) {
            let values: Vec<_> = values.iter().map(|v| CFString::from_str(v)).collect();
            let array = CFArray::from_retained_objects(&values);
            set(&metadata, path, &array)?;
        } else {
            set(&metadata, path, &CFString::from_str(text))?;
        }
    }
    Ok(metadata)
}

fn pixels(source: &CGImageSource, index: usize) -> Result<Vec<u8>, String> {
    let image = unsafe { source.image_at_index(index, None) };
    image
        .and_then(|image| CGImage::data_provider(Some(&image)))
        .and_then(|provider| CGDataProvider::data(Some(&provider)))
        .map(|data| data.to_vec())
        .ok_or_else(|| "The image can't be decoded".into())
}

fn values(metadata: Option<&CGImageMetadata>) -> BTreeMap<EditField, String> {
    use EditField::*;
    [Title, Description, Author, Copyright, Keywords, DateTaken]
        .into_iter()
        .filter_map(|field| Some((field, value_of(metadata?, field)?)))
        .collect()
}

/// A PNG's XMP packet, which ImageIO's image source reads only in part.
fn png_packet(path: &Path) -> Option<CFRetained<CGImageMetadata>> {
    let bytes = std::fs::read(path).ok()?;
    let data = CFData::from_bytes(png_xmp(&bytes)?);
    unsafe { CGImageMetadata::from_xmp_data(&data) }
}

fn verify(before: &CGImageSource, output: &Path, write: &ImageWrite) -> Result<(), String> {
    const KEPT: &str = "ImageIO did not apply the change to this file; nothing was saved";
    let after = source(output)?;
    let count = unsafe { before.count() };
    if unsafe { after.count() } != count {
        return Err("The rewrite lost an image; nothing was saved".into());
    }
    for index in 0..count {
        if pixels(before, index)? != pixels(&after, index)? {
            return Err("The rewrite changed pixels; nothing was saved".into());
        }
    }
    let metadata = unsafe { after.metadata_at_index(0, None) };
    check_fields(&values(metadata.as_deref()), write)?;
    let paths = metadata.as_deref().map(tag_paths).unwrap_or_default();
    if write.drop_gps && paths.iter().any(|p| p.starts_with("exif:GPS")) {
        return Err(KEPT.into());
    }
    if write.drop_all {
        let asked = |path: &str| {
            write.fields.keys().any(|field| {
                path_of(*field) == Some(path)
                    || (*field == EditField::DateTaken && DATE_PATHS.contains(&path))
            })
        };
        if paths
            .iter()
            .any(|p| !p.starts_with("iio:") && !TECHNICAL.contains(&p.as_str()) && !asked(p))
            || vendor_blocks(&after)
        {
            return Err(
                "Some personal metadata in this file can't be removed losslessly; nothing was saved"
                    .into(),
            );
        }
    }
    Ok(())
}

/// GPS or camera maker dictionaries, which have no tag form.
fn vendor_blocks(source: &CGImageSource) -> bool {
    let Some(properties) = (unsafe { source.properties_at_index(0, None) }) else {
        return false;
    };
    let properties = unsafe { properties.cast_unchecked::<CFString, CFType>() };
    let (keys, _) = properties.to_vecs();
    keys.iter().any(|key| {
        let key = key.to_string();
        key == "{GPS}" || key.starts_with("{Maker")
    })
}

impl ImageMetadataWriter for ImageIo {
    fn read(&self, path: &Path) -> Result<BTreeMap<EditField, String>, String> {
        let source = source(path)?;
        let metadata = unsafe { source.metadata_at_index(0, None) };
        let mut out = values(metadata.as_deref());
        // The packet wins over what ImageIO derives from older chunks.
        out.extend(values(png_packet(path).as_deref()));
        Ok(out)
    }

    fn xmp_packet(&self, from: &Path, write: &ImageWrite) -> Result<Vec<u8>, String> {
        let metadata = match png_packet(from) {
            Some(packet) => {
                let held =
                    unsafe { CGMutableImageMetadata::new_copy(&packet) }.ok_or("Unreadable XMP")?;
                apply(held, write)?
            }
            None => edited(&*source(from)?, write)?,
        };
        unsafe { metadata.xmp_data(None) }
            .map(|data| data.to_vec())
            .ok_or_else(|| "Unable to write XMP".into())
    }

    fn write(&self, from: &Path, output: &Path, write: &ImageWrite) -> Result<(), String> {
        let before = source(from)?;
        let metadata = edited(&before, write)?;
        let format = unsafe { before.r#type() }.ok_or("Unknown image type")?;
        let name = format.to_string();
        // ImageIO ignores a set this close to empty on HEIC; the MIME type
        // gives it something to replace the old tags with.
        if name == "public.heic" || name == "public.heif" {
            set(&metadata, "dc:format", &CFString::from_str("image/heic"))?;
        }
        let url = CFURL::from_file_path(output).ok_or("Invalid path")?;
        let destination =
            unsafe { CGImageDestination::with_url(&url, &format, before.count(), None) }
                .ok_or("ImageIO can't write this format")?;
        let replace = CFBoolean::new(false);
        let options = CFDictionary::<CFString, CFType>::from_slices(
            &[unsafe { kCGImageDestinationMetadata }, unsafe {
                kCGImageDestinationMergeMetadata
            }],
            &[&metadata, replace],
        );
        let copied = unsafe {
            destination.copy_image_source(&before, Some(options.as_opaque()), std::ptr::null_mut())
        };
        if !copied {
            return Err("ImageIO can't rewrite this file without re-encoding it".into());
        }
        verify(&before, output, write)
    }
}
