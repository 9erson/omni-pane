//! Image export (#453): which formats this Mac can write, what controls each
//! one takes, and how a chosen destination is published. Everything here is
//! pure or plain file I/O; [`encode`] drives ImageIO and [`pdf`] writes the
//! image-only PDF.

pub mod encode;
pub mod pdf;
pub mod source;

use image::{Rgba, RgbaImage, imageops};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Export targets, in the order the dialog lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub enum ExportFormat {
    Png,
    Jpeg,
    WebP,
    Tiff,
    Heic,
    Avif,
    Jpeg2000,
    OpenExr,
    Psd,
    Bmp,
    Gif,
    Icns,
    Ico,
    Tga,
    Pbm,
    Ktx,
    Ktx2,
    Astc,
    Dds,
    Pvr,
    Pdf,
}

/// What a target does with transparency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alpha {
    /// No alpha channel: the matte always applies.
    Unsupported,
    /// The alpha channel can be kept or flattened.
    Optional,
    /// The container always carries an alpha channel; flattening fills it
    /// opaque.
    Always,
    /// Each pixel is either opaque or fully transparent.
    Binary,
}

impl ExportFormat {
    pub const ALL: [Self; 21] = [
        Self::Png,
        Self::Jpeg,
        Self::WebP,
        Self::Tiff,
        Self::Heic,
        Self::Avif,
        Self::Jpeg2000,
        Self::OpenExr,
        Self::Psd,
        Self::Bmp,
        Self::Gif,
        Self::Icns,
        Self::Ico,
        Self::Tga,
        Self::Pbm,
        Self::Ktx,
        Self::Ktx2,
        Self::Astc,
        Self::Dds,
        Self::Pvr,
        Self::Pdf,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::WebP => "WebP",
            Self::Tiff => "TIFF",
            Self::Heic => "HEIC",
            Self::Avif => "AVIF",
            Self::Jpeg2000 => "JPEG 2000",
            Self::OpenExr => "OpenEXR",
            Self::Psd => "PSD",
            Self::Bmp => "BMP",
            Self::Gif => "GIF",
            Self::Icns => "ICNS",
            Self::Ico => "ICO",
            Self::Tga => "TGA",
            Self::Pbm => "PBM",
            Self::Ktx => "KTX",
            Self::Ktx2 => "KTX2",
            Self::Astc => "ASTC",
            Self::Dds => "DDS",
            Self::Pvr => "PVR",
            Self::Pdf => "PDF",
        }
    }

    /// Accepted file extensions; the first names suggested files.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Png => &["png", "apng"],
            Self::Jpeg => &["jpg", "jpeg"],
            Self::WebP => &["webp"],
            Self::Tiff => &["tiff", "tif"],
            Self::Heic => &["heic"],
            Self::Avif => &["avif"],
            Self::Jpeg2000 => &["jp2"],
            Self::OpenExr => &["exr"],
            Self::Psd => &["psd"],
            Self::Bmp => &["bmp"],
            Self::Gif => &["gif"],
            Self::Icns => &["icns"],
            Self::Ico => &["ico"],
            Self::Tga => &["tga"],
            Self::Pbm => &["pbm"],
            Self::Ktx => &["ktx"],
            Self::Ktx2 => &["ktx2"],
            Self::Astc => &["astc"],
            Self::Dds => &["dds"],
            Self::Pvr => &["pvr"],
            Self::Pdf => &["pdf"],
        }
    }

    /// The ImageIO type identifier; `None` for the repo's own encoders.
    pub fn imageio_type(self) -> Option<&'static str> {
        Some(match self {
            Self::Png => "public.png",
            Self::Jpeg => "public.jpeg",
            Self::Tiff => "public.tiff",
            Self::Heic => "public.heic",
            Self::Avif => "public.avif",
            Self::Jpeg2000 => "public.jpeg-2000",
            Self::OpenExr => "com.ilm.openexr-image",
            Self::Psd => "com.adobe.photoshop-image",
            Self::Bmp => "com.microsoft.bmp",
            Self::Gif => "com.compuserve.gif",
            Self::Icns => "com.apple.icns",
            Self::Ico => "com.microsoft.ico",
            Self::Tga => "com.truevision.tga-image",
            Self::Pbm => "public.pbm",
            Self::Ktx => "org.khronos.ktx",
            Self::Ktx2 => "org.khronos.ktx2",
            Self::Astc => "org.khronos.astc",
            Self::Dds => "com.microsoft.dds",
            Self::Pvr => "public.pvr",
            Self::WebP | Self::Pdf => return None,
        })
    }

    pub fn alpha(self) -> Alpha {
        match self {
            Self::Jpeg | Self::Pbm => Alpha::Unsupported,
            Self::OpenExr | Self::Ktx | Self::Ktx2 | Self::Astc | Self::Pvr => Alpha::Always,
            Self::Gif => Alpha::Binary,
            _ => Alpha::Optional,
        }
    }

    /// Whether the encoder honors a lossy quality. The repo's WebP encoder
    /// is lossless only.
    pub fn has_quality(self) -> bool {
        matches!(self, Self::Jpeg | Self::Jpeg2000 | Self::Heic | Self::Avif)
    }

    /// Bits per channel the target can be written with, default first.
    pub fn depths(self) -> &'static [u8] {
        match self {
            Self::Png | Self::Tiff | Self::Psd | Self::Pbm => &[8, 16],
            Self::Heic | Self::Avif => &[8, 10],
            Self::OpenExr => &[16, 32],
            Self::Ktx | Self::Ktx2 => &[16],
            _ => &[8],
        }
    }

    /// Square sizes the icon containers accept.
    pub fn icon_sizes(self) -> Option<&'static [u32]> {
        match self {
            Self::Icns => Some(&[16, 32, 48, 128, 256, 512]),
            Self::Ico => Some(&[16, 24, 32, 48, 64, 128, 256]),
            _ => None,
        }
    }

    /// Whether the written file can carry an ICC profile. Other targets get
    /// pixels converted to sRGB instead.
    pub fn embeds_profile(self) -> bool {
        matches!(
            self,
            Self::Png | Self::Jpeg | Self::Tiff | Self::Heic | Self::Avif | Self::Psd | Self::Pdf
        )
    }

    /// Whether every frame of `source` can go into one file of this format,
    /// keeping order and, for animated targets, timing.
    pub fn holds_all(self, source: SourceFrames) -> bool {
        match source {
            SourceFrames::Single => false,
            SourceFrames::Pages(_) => matches!(self, Self::Tiff | Self::Pdf),
            SourceFrames::Animation(_) => {
                matches!(self, Self::Png | Self::Gif | Self::Tiff | Self::Pdf)
            }
        }
    }

    pub fn is_animated_target(self) -> bool {
        matches!(self, Self::Png | Self::Gif)
    }
}

/// The offered targets for a host whose ImageIO writes `writable`.
pub fn available_formats(writable: &[String]) -> Vec<ExportFormat> {
    ExportFormat::ALL
        .into_iter()
        .filter(|format| match format.imageio_type() {
            Some(uti) => writable.iter().any(|w| w == uti),
            None => true,
        })
        .collect()
}

/// What the source holds beyond one still.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceFrames {
    Single,
    Pages(usize),
    Animation(usize),
}

/// The dialog's choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ExportSettings {
    pub format: ExportFormat,
    pub quality: u8,
    pub keep_alpha: bool,
    pub matte: [u8; 3],
    pub depth: u8,
    pub all_frames: bool,
}

pub const DEFAULT_QUALITY: u8 = 85;

impl ExportSettings {
    pub fn for_format(format: ExportFormat) -> Self {
        Self {
            format,
            quality: DEFAULT_QUALITY,
            keep_alpha: true,
            matte: [255, 255, 255],
            depth: format.depths()[0],
            all_frames: false,
        }
    }

    /// The same choices for another target, keeping what still applies.
    pub fn with_format(self, format: ExportFormat) -> Self {
        Self { format, ..self }
    }

    /// Clamp to what the target and the source allow.
    pub fn normalized(mut self, source: SourceFrames) -> Self {
        self.quality = self.quality.clamp(1, 100);
        match self.format.alpha() {
            Alpha::Unsupported => self.keep_alpha = false,
            Alpha::Optional | Alpha::Always | Alpha::Binary => {}
        }
        if !self.format.depths().contains(&self.depth) {
            self.depth = self.format.depths()[0];
        }
        self.all_frames &= self.format.holds_all(source);
        self
    }

    /// Whether the output shows the matte where the source was clear.
    pub fn flattens(&self) -> bool {
        self.format.alpha() == Alpha::Unsupported || !self.keep_alpha
    }

    /// Whether the matte colors any pixel of the output.
    pub fn uses_matte(&self) -> bool {
        self.flattens() || self.format.alpha() == Alpha::Binary
    }
}

fn blend(pixel: Rgba<u8>, matte: [u8; 3]) -> Rgba<u8> {
    let alpha = u32::from(pixel[3]);
    let mix = |c: usize| {
        ((u32::from(pixel[c]) * alpha + u32::from(matte[c]) * (255 - alpha) + 127) / 255) as u8
    };
    Rgba([mix(0), mix(1), mix(2), 255])
}

/// Composite onto an opaque matte.
pub fn flatten(mut pixels: RgbaImage, matte: [u8; 3]) -> RgbaImage {
    for pixel in pixels.pixels_mut() {
        *pixel = blend(*pixel, matte);
    }
    pixels
}

/// One-bit transparency: mostly-clear pixels stay clear, the rest composite
/// onto the matte.
pub fn binary_alpha(mut pixels: RgbaImage, matte: [u8; 3]) -> RgbaImage {
    for pixel in pixels.pixels_mut() {
        *pixel = if pixel[3] < 128 {
            Rgba([0, 0, 0, 0])
        } else {
            blend(*pixel, matte)
        };
    }
    pixels
}

/// The largest accepted square not above the image's longest edge, or the
/// smallest accepted one for tiny images.
pub fn icon_side(sizes: &[u32], width: u32, height: u32) -> u32 {
    let longest = width.max(height);
    sizes
        .iter()
        .copied()
        .rfind(|&side| side <= longest)
        .unwrap_or(sizes[0])
}

/// Scale to fit a `side` square, centered over transparency.
pub fn fit_icon(pixels: RgbaImage, side: u32) -> RgbaImage {
    let (width, height) = pixels.dimensions();
    let scale = f64::from(side) / f64::from(width.max(height).max(1));
    let fit = |v: u32| ((f64::from(v) * scale).round() as u32).clamp(1, side);
    let (w, h) = (fit(width), fit(height));
    let scaled = if (w, h) == (width, height) {
        pixels
    } else {
        crate::media_transforms::resize_rgba(pixels, w, h)
    };
    let mut canvas = RgbaImage::new(side, side);
    imageops::replace(
        &mut canvas,
        &scaled,
        i64::from((side - w) / 2),
        i64::from((side - h) / 2),
    );
    canvas
}

/// What the chosen target will do to the image that its controls do not
/// say. `profile` names the session's ColorSync profile, if one is set.
pub fn notes(
    settings: ExportSettings,
    source: SourceFrames,
    profile: Option<&str>,
    dimensions: Option<(u32, u32)>,
) -> Vec<String> {
    let format = settings.format;
    let name = format.label();
    let profile = profile.unwrap_or("sRGB");
    let mut notes = vec![if format.embeds_profile() {
        format!("Colour profile: {profile}, embedded")
    } else {
        format!("Colours are written as sRGB values; {name} carries no chosen profile")
    }];
    match format {
        ExportFormat::WebP => notes.push("Lossless WebP".into()),
        ExportFormat::Gif => notes.push("GIF holds at most 256 colours".into()),
        ExportFormat::OpenExr => notes.push("Stored as linear light".into()),
        _ => {}
    }
    match format.alpha() {
        Alpha::Always => notes.push(format!("{name} always carries an alpha channel")),
        Alpha::Binary if settings.keep_alpha => {
            notes.push("Transparency is on or off; soft edges blend onto the matte".into())
        }
        _ => {}
    }
    if settings.depth > 8 {
        notes.push("Editing is 8-bit, so a deeper file adds no detail".into());
    }
    if let (Some(sizes), Some((width, height))) = (format.icon_sizes(), dimensions) {
        let side = icon_side(sizes, width, height);
        notes.push(format!("Scaled and padded to {side} × {side}"));
    }
    match source {
        SourceFrames::Single => {}
        SourceFrames::Pages(_) if !format.holds_all(source) => {
            notes.push(format!("{name} exports the current page only"))
        }
        SourceFrames::Animation(_) if !format.holds_all(source) => {
            notes.push(format!("{name} exports the current frame only"))
        }
        SourceFrames::Animation(_) if settings.all_frames && !format.is_animated_target() => {
            notes.push("Frame delays and looping are not kept".into())
        }
        _ => {}
    }
    notes
}

/// The never-overwriting `-export` sibling the save panel suggests.
pub fn default_destination(source: &Path, format: ExportFormat) -> PathBuf {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    crate::media_transforms::avoid_collision(
        source.parent().unwrap_or(Path::new("")),
        format!("{stem}-export.{}", format.extensions()[0]),
        source,
    )
}

/// The target a file name names, when it names one: the save panel may
/// override the sheet's choice the way the plain save flow always did.
pub fn format_for_extension(destination: &Path) -> Option<ExportFormat> {
    let extension = destination
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    // PDF is excluded: it has its own command and a page model.
    ExportFormat::ALL
        .into_iter()
        .filter(|format| !matches!(format, ExportFormat::Pdf))
        .find(|format| format.extensions().contains(&extension.as_str()))
}

/// The chosen name must say what the file holds.
pub fn require_extension(destination: &Path, format: ExportFormat) -> Result<(), String> {
    let extension = destination
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if format.extensions().contains(&extension.as_str()) {
        Ok(())
    } else {
        Err(format!(
            "A {} export needs a name ending in .{}",
            format.label(),
            format.extensions()[0]
        ))
    }
}

/// Put `bytes` at `destination` in one step: staged beside it, then renamed
/// only if nothing occupies the name. An existing file, a symlink (dangling
/// or not) or a differently cased twin of the source all refuse.
pub fn publish(bytes: &[u8], destination: &Path) -> Result<(), String> {
    let occupied = || {
        format!(
            "Refusing to overwrite an existing output: {}",
            destination.display()
        )
    };
    if destination.symlink_metadata().is_ok() {
        return Err(occupied());
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".omni-export-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The umask applies, so the export gets ordinary file permissions.
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut staged = builder.tempfile_in(parent).map_err(|e| e.to_string())?;
    staged
        .write_all(bytes)
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    staged.persist_noclobber(destination).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            occupied()
        } else {
            e.error.to_string()
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn formats_offered_are_the_writable_types_plus_the_repo_encoders() {
        let offered = available_formats(&types(&["public.png", "public.jpeg", "com.apple.atx"]));
        assert_eq!(
            offered,
            [
                ExportFormat::Png,
                ExportFormat::Jpeg,
                ExportFormat::WebP,
                ExportFormat::Pdf
            ]
        );
    }

    #[test]
    fn controls_adapt_to_the_target() {
        use ExportFormat::*;
        for format in [Jpeg, Jpeg2000, Heic, Avif] {
            assert!(format.has_quality(), "{format:?}");
        }
        for format in [Png, Tiff, WebP, Bmp, Gif, Pdf] {
            assert!(!format.has_quality(), "{format:?}");
        }
        assert_eq!(Jpeg.alpha(), Alpha::Unsupported);
        assert_eq!(Pbm.alpha(), Alpha::Unsupported);
        assert_eq!(Png.alpha(), Alpha::Optional);
        assert_eq!(OpenExr.alpha(), Alpha::Always);
        assert_eq!(Gif.alpha(), Alpha::Binary);
        assert_eq!(Png.depths(), [8, 16]);
        assert_eq!(Heic.depths(), [8, 10]);
        assert_eq!(OpenExr.depths(), [16, 32]);
        assert_eq!(Jpeg.depths(), [8]);
    }

    #[test]
    fn settings_are_clamped_to_what_the_target_and_source_allow() {
        let wild = ExportSettings {
            format: ExportFormat::Jpeg,
            quality: 0,
            keep_alpha: true,
            matte: [1, 2, 3],
            depth: 16,
            all_frames: true,
        };
        let plan = wild.normalized(SourceFrames::Single);
        assert_eq!(plan.quality, 1);
        assert!(!plan.keep_alpha);
        assert_eq!(plan.depth, 8);
        assert!(!plan.all_frames);
        assert!(plan.flattens());

        let gif = ExportSettings::for_format(ExportFormat::Gif);
        let all = |s: ExportSettings| ExportSettings {
            all_frames: true,
            ..s
        };
        assert!(all(gif).normalized(SourceFrames::Animation(3)).all_frames);
        assert!(!all(gif).normalized(SourceFrames::Pages(3)).all_frames);
        let tiff = ExportSettings::for_format(ExportFormat::Tiff);
        assert!(all(tiff).normalized(SourceFrames::Pages(3)).all_frames);
        assert!(all(tiff).normalized(SourceFrames::Animation(3)).all_frames);
        let exr =
            ExportSettings::for_format(ExportFormat::OpenExr).normalized(SourceFrames::Single);
        assert_eq!((exr.depth, exr.keep_alpha), (16, true));
    }

    #[test]
    fn matte_flattens_and_binary_alpha_thresholds() {
        let pixels = image::RgbaImage::from_fn(3, 1, |x, _| {
            image::Rgba([200, 0, 0, [0u8, 128, 100][x as usize]])
        });
        let flat = flatten(pixels.clone(), [0, 0, 255]);
        assert_eq!(flat.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(flat.get_pixel(1, 0).0, [100, 0, 127, 255]);
        let binary = binary_alpha(pixels, [0, 0, 255]);
        assert_eq!(binary.get_pixel(1, 0).0, [100, 0, 127, 255]);
        assert_eq!(binary.get_pixel(2, 0).0[3], 0);
    }

    #[test]
    fn icon_targets_pick_a_square_the_container_accepts() {
        let sizes = ExportFormat::Ico.icon_sizes().unwrap();
        assert_eq!(icon_side(sizes, 1000, 400), 256);
        assert_eq!(icon_side(sizes, 100, 60), 64);
        assert_eq!(icon_side(sizes, 4, 4), 16);
        let fitted = fit_icon(
            image::RgbaImage::from_pixel(8, 4, image::Rgba([9, 9, 9, 255])),
            16,
        );
        assert_eq!(fitted.dimensions(), (16, 16));
        assert_eq!(fitted.get_pixel(8, 0).0[3], 0, "padding is transparent");
        assert_eq!(fitted.get_pixel(8, 8).0, [9, 9, 9, 255]);
    }

    #[test]
    fn publishing_never_replaces_anything_including_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Photo.png");
        std::fs::write(&source, "original").unwrap();
        let link = dir.path().join("alias.png");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&source, &link).unwrap();
        let dangling = dir.path().join("dangling.png");
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &dangling).unwrap();

        for taken in [&source, &link, &dangling, &dir.path().join("PHOTO.PNG")] {
            // A differently cased name only collides on a case-insensitive
            // volume, which is where it must be refused.
            if taken.symlink_metadata().is_err() {
                continue;
            }
            assert!(publish(b"new", taken).is_err(), "{}", taken.display());
        }
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "original");

        let fresh = dir.path().join("out.png");
        publish(b"new", &fresh).unwrap();
        assert_eq!(std::fs::read(&fresh).unwrap(), b"new");
        let leftovers = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with('.')
            })
            .count();
        assert_eq!(leftovers, 0, "no staging files remain");
    }

    #[test]
    fn the_save_panels_extension_picks_the_format() {
        assert_eq!(
            format_for_extension(Path::new("copy.JPG")),
            Some(ExportFormat::Jpeg)
        );
        assert_eq!(
            format_for_extension(Path::new("copy.webp")),
            Some(ExportFormat::WebP)
        );
        assert_eq!(format_for_extension(Path::new("copy.pdf")), None);
        assert_eq!(format_for_extension(Path::new("copy.txt")), None);
    }

    #[test]
    fn notes_say_what_the_controls_cannot() {
        let notes = |format, source| {
            super::notes(
                ExportSettings {
                    all_frames: true,
                    ..ExportSettings::for_format(format)
                }
                .normalized(source),
                source,
                Some("Display P3"),
                Some((600, 300)),
            )
            .join("\n")
        };
        let ico = notes(ExportFormat::Ico, SourceFrames::Animation(4));
        assert!(ico.contains("sRGB"), "{ico}");
        assert!(ico.contains("256 × 256"), "{ico}");
        assert!(ico.contains("current frame only"), "{ico}");
        let tiff = notes(ExportFormat::Tiff, SourceFrames::Animation(4));
        assert!(tiff.contains("Display P3, embedded"), "{tiff}");
        assert!(tiff.contains("delays"), "{tiff}");
    }

    #[test]
    fn suggested_names_skip_occupied_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.png");
        std::fs::write(&source, "x").unwrap();
        std::fs::write(dir.path().join("a-export.jpg"), "x").unwrap();
        assert_eq!(
            default_destination(&source, ExportFormat::Jpeg),
            dir.path().join("a-export-1.jpg")
        );
        assert!(require_extension(Path::new("b.jpeg"), ExportFormat::Jpeg).is_ok());
        assert!(require_extension(Path::new("b.png"), ExportFormat::Jpeg).is_err());
    }
}

#[cfg(all(test, target_os = "macos"))]
#[path = "image_export/roundtrip_tests.rs"]
mod roundtrip_tests;
