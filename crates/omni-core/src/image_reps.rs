//! GPUI-free embedded-image-representation model (#434): the pure vocabulary
//! for multi-image icon containers (ICNS/ICO pixel sizes and bit depths) and
//! HEIC/AVIF auxiliary ImageIO data (depth maps, disparity, semantic mattes,
//! HDR gain maps). Enumeration runs platform-side (a pure container parser for
//! ICNS/ICO below, the ImageIO seam for auxiliary data); selection, labeling,
//! quietness and merge rules live here so the viewer stays a thin shell.

/// Bounded representation count so a hostile container header can never
/// inflate the rail.
pub const MAX_IMAGE_REPRESENTATIONS: usize = 64;

/// The auxiliary ImageIO data types Omni Pane names (#434). The list mirrors
/// the `kCGImageAuxiliaryDataType*` constants ImageIO exports; anything else
/// in a container stays invisible rather than guessing at a label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageAuxKind {
    Depth,
    Disparity,
    PortraitEffectsMatte,
    SemanticSegmentationSkinMatte,
    SemanticSegmentationHairMatte,
    SemanticSegmentationTeethMatte,
    SemanticSegmentationGlassesMatte,
    SemanticSegmentationSkyMatte,
    HDRGainMap,
    ISOGainMap,
}

impl ImageAuxKind {
    /// The ImageIO auxiliary-data-type string for this kind.
    pub fn imageio_type(&self) -> &'static str {
        match self {
            Self::Depth => "kCGImageAuxiliaryDataTypeDepth",
            Self::Disparity => "kCGImageAuxiliaryDataTypeDisparity",
            Self::PortraitEffectsMatte => "kCGImageAuxiliaryDataTypePortraitEffectsMatte",
            Self::SemanticSegmentationSkinMatte => {
                "kCGImageAuxiliaryDataTypeSemanticSegmentationSkinMatte"
            }
            Self::SemanticSegmentationHairMatte => {
                "kCGImageAuxiliaryDataTypeSemanticSegmentationHairMatte"
            }
            Self::SemanticSegmentationTeethMatte => {
                "kCGImageAuxiliaryDataTypeSemanticSegmentationTeethMatte"
            }
            Self::SemanticSegmentationGlassesMatte => {
                "kCGImageAuxiliaryDataTypeSemanticSegmentationGlassesMatte"
            }
            Self::SemanticSegmentationSkyMatte => {
                "kCGImageAuxiliaryDataTypeSemanticSegmentationSkyMatte"
            }
            Self::HDRGainMap => "kCGImageAuxiliaryDataTypeHDRGainMap",
            Self::ISOGainMap => "kCGImageAuxiliaryDataTypeISOGainMap",
        }
    }

    /// Short human label for the rail and Inspector.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Depth => "Depth Map",
            Self::Disparity => "Disparity",
            Self::PortraitEffectsMatte => "Portrait Matte",
            Self::SemanticSegmentationSkinMatte => "Skin Matte",
            Self::SemanticSegmentationHairMatte => "Hair Matte",
            Self::SemanticSegmentationTeethMatte => "Teeth Matte",
            Self::SemanticSegmentationGlassesMatte => "Glasses Matte",
            Self::SemanticSegmentationSkyMatte => "Sky Matte",
            Self::HDRGainMap => "HDR Gain Map",
            Self::ISOGainMap => "ISO Gain Map",
        }
    }

    /// Every kind, in the rail's display order (Primary is implied first).
    pub const ALL: &'static [ImageAuxKind] = &[
        ImageAuxKind::Depth,
        ImageAuxKind::Disparity,
        ImageAuxKind::PortraitEffectsMatte,
        ImageAuxKind::SemanticSegmentationSkinMatte,
        ImageAuxKind::SemanticSegmentationHairMatte,
        ImageAuxKind::SemanticSegmentationTeethMatte,
        ImageAuxKind::SemanticSegmentationGlassesMatte,
        ImageAuxKind::SemanticSegmentationSkyMatte,
        ImageAuxKind::HDRGainMap,
        ImageAuxKind::ISOGainMap,
    ];
}

/// Where a representation's pixels come from: the photo's primary frame, a
/// numbered frame inside a multi-image container (ICNS/ICO), or a named
/// auxiliary data member of a photo (HEIC/AVIF).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageRepSlot {
    Primary,
    Frame(usize),
    TiffPage {
        index: usize,
        compression: Option<u32>,
        /// The document's true total page count — kept even when enumeration
        /// stops at [`MAX_IMAGE_REPRESENTATIONS`] so readers never mistake
        /// the cap for the whole document (#422 review).
        total_pages: Option<u32>,
    },
    Auxiliary(ImageAuxKind),
    /// A page of a `.cbz`/`.cbr` comic (#635). Its size is known once decoded.
    ComicPage(usize),
}

/// TIFF Compression tag (259). Preserve unfamiliar vendor codes.
pub fn tiff_compression(code: Option<u32>) -> String {
    match code {
        Some(1) => "Uncompressed",
        Some(2) => "CCITT RLE",
        Some(3) => "CCITT Group 3",
        Some(4) => "CCITT Group 4",
        Some(5) => "LZW",
        Some(6 | 7) => "JPEG",
        Some(8 | 32946) => "Deflate",
        Some(32773) => "PackBits",
        Some(34712) => "JPEG 2000",
        Some(other) => return format!("Compression {other}"),
        None => "Unknown compression",
    }
    .into()
}

/// Unit of a container-declared [`ImageRepresentation::bit_depth`]: the
/// ImageIO seam reports bits per channel, the pure ICO header parser reports
/// bits per pixel — distinct units the rail must not compare (#422 review).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitDepthUnit {
    /// Bits per channel (ImageIO seam: `Depth` property). Default.
    #[default]
    PerChannel,
    /// Bits per pixel (pure ICO `ICONDIRENTRY` bit count).
    PerPixel,
}

/// One selectable embedded representation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRepresentation {
    pub slot: ImageRepSlot,
    pub width: u32,
    pub height: u32,
    /// Container-declared bit depth, when known (ICNS/ICO element depth).
    pub bit_depth: Option<u32>,
    /// Which unit [`Self::bit_depth`] counts.
    pub bit_depth_unit: BitDepthUnit,
}

/// The rail's depth suffix for a representation: `32 bpp` for bits per
/// pixel, `8-bit/ch` for bits per channel — never a bare unitless number
/// the rail could read as the other unit.
fn depth_suffix(depth: u32, unit: BitDepthUnit) -> String {
    match unit {
        BitDepthUnit::PerPixel => format!("{depth} bpp"),
        BitDepthUnit::PerChannel => format!("{depth}-bit/ch"),
    }
}

impl ImageRepresentation {
    fn undeclared(slot: ImageRepSlot, width: u32, height: u32) -> Self {
        Self {
            slot,
            width,
            height,
            bit_depth: None,
            bit_depth_unit: BitDepthUnit::default(),
        }
    }

    /// The photo's primary frame representation.
    pub fn primary(width: u32, height: u32) -> Self {
        Self::undeclared(ImageRepSlot::Primary, width, height)
    }

    /// A frame representation with no declared bit depth.
    pub fn frame(index: usize, width: u32, height: u32) -> Self {
        Self::undeclared(ImageRepSlot::Frame(index), width, height)
    }

    /// An auxiliary representation with no declared bit depth.
    pub fn auxiliary(kind: ImageAuxKind, width: u32, height: u32) -> Self {
        Self::undeclared(ImageRepSlot::Auxiliary(kind), width, height)
    }

    /// Rail label: `Primary`, `512 × 512 · 32-bit` for icon sizes, or the
    /// aux label plus dimensions.
    pub fn label(&self) -> String {
        match self.slot {
            ImageRepSlot::TiffPage {
                index, compression, ..
            } => {
                format!("Page {} · {}", index + 1, tiff_compression(compression))
            }
            ImageRepSlot::Primary => "Primary".to_owned(),
            ImageRepSlot::ComicPage(index) => format!("Page {}", index + 1),
            ImageRepSlot::Frame(_) => match self.bit_depth {
                Some(depth) if depth > 0 => format!(
                    "{} × {} · {}",
                    self.width,
                    self.height,
                    depth_suffix(depth, self.bit_depth_unit)
                ),
                _ => format!("{} × {}", self.width, self.height),
            },
            ImageRepSlot::Auxiliary(kind) => {
                format!("{} ({} × {})", kind.label(), self.width, self.height)
            }
        }
    }
}

/// True when the representation rail should render: more than one entry.
/// Single-representation icons and standard photos stay quiet.
pub fn needs_representation_switcher(reps: &[ImageRepresentation]) -> bool {
    reps.len() > 1
}

/// Clamp a requested representation selection onto the list: out-of-range
/// requests clamp onto the last entry, an empty list always resolves to 0.
pub fn resolve_representation(reps: &[ImageRepresentation], wanted: usize) -> usize {
    step_page(wanted, 0, reps.len())
}

/// Pages stop at the document boundaries. A zero delta restores a saved
/// index against the current page count.
pub fn step_page(current: usize, delta: isize, count: usize) -> usize {
    current
        .saturating_add_signed(delta)
        .min(count.saturating_sub(1))
}

/// The photo representation list (#434): primary frame first, then each
/// auxiliary member present in the container. Returns an empty list (quiet,
/// no switcher) for a photo without auxiliary data.
pub fn photo_representations(
    primary: Option<(u32, u32)>,
    aux: Vec<ImageRepresentation>,
) -> Vec<ImageRepresentation> {
    if primary.is_none() || aux.is_empty() {
        return Vec::new();
    }
    let mut reps = vec![ImageRepresentation::primary(
        primary.unwrap().0,
        primary.unwrap().1,
    )];
    reps.extend(aux);
    reps.truncate(MAX_IMAGE_REPRESENTATIONS);
    reps
}

/// The icon-container representation list: the parsed frames only when the
/// container genuinely holds more than one image, so single-representation
/// icons stay quiet.
pub fn icon_representations(frames: Vec<ImageRepresentation>) -> Vec<ImageRepresentation> {
    if frames.len() <= 1 {
        return Vec::new();
    }
    let mut reps = frames;
    reps.truncate(MAX_IMAGE_REPRESENTATIONS);
    reps
}

/// The Apple ICNS element-size table for the modern PNG-based types plus the
/// common legacy entries. Unknown or non-image elements (icon tables, `TOC`)
/// are skipped rather than guessed.
fn icns_element_size(type_code: &[u8; 4]) -> Option<(u32, u32)> {
    let size: u32 = match type_code {
        b"icp4" => 16,
        b"icp5" => 32,
        b"icp6" => 64,
        b"ic07" => 128,
        b"ic08" => 256,
        b"ic09" => 512,
        b"ic10" => 1024,
        b"ic11" => 32,
        b"ic12" => 64,
        b"ic13" => 256,
        b"ic14" => 512,
        b"ic15" => 1024,
        b"ic04" => 16,
        b"ic05" => 32,
        b"is32" | b"il32" => 32,
        b"is64" | b"il64" => 64,
        _ => return None,
    };
    Some((size, size))
}

/// Parse an ICNS container's image elements from the header, in file order.
/// Returns an empty list for anything that is not a well-formed ICNS.
pub fn parse_icns_representations(bytes: &[u8]) -> Vec<ImageRepresentation> {
    let mut reps = Vec::new();
    if bytes.len() < 8 || &bytes[0..4] != b"icns" {
        return reps;
    }
    let total = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let total = total.min(bytes.len());
    // Walk the element list: 4-byte type + 4-byte length each.
    let mut offset = 8usize;
    while offset + 8 <= total && reps.len() < MAX_IMAGE_REPRESENTATIONS {
        let mut code = [0u8; 4];
        code.copy_from_slice(&bytes[offset..offset + 4]);
        let length = u32::from_be_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        if length < 8 || offset + length > total {
            break;
        }
        if let Some((w, h)) = icns_element_size(&code) {
            reps.push(ImageRepresentation::frame(reps.len(), w, h));
        }
        offset += length;
    }
    reps
}

/// Parse an ICO directory from the header, in entry order. The 0 byte in an
/// entry's width or height field means 256 per the format spec. Returns an
/// empty list for anything that is not a well-formed ICO.
pub fn parse_ico_representations(bytes: &[u8]) -> Vec<ImageRepresentation> {
    let mut reps = Vec::new();
    if bytes.len() < 6 || bytes[0..2] != [0, 0] || bytes[2..4] != [1, 0] {
        return reps;
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if count == 0 {
        return reps;
    }
    // Hostile oversized directories still get a rail: truncate at the cap
    // (matching the ICNS parser) instead of refusing the whole container.
    let count = count.min(MAX_IMAGE_REPRESENTATIONS);
    for entry in 0..count {
        let base = 6 + entry * 16;
        if base + 16 > bytes.len() {
            break;
        }
        let dir = &bytes[base..base + 16];
        let w = if dir[0] == 0 { 256 } else { u32::from(dir[0]) };
        let h = if dir[1] == 0 { 256 } else { u32::from(dir[1]) };
        // ICONDIRENTRY: width, height, palette count, reserved, planes
        // (4..6), bit count (6..8). PNG-compressed entries declare a zero
        // bit count; the depth then lives in the embedded PNG, not the
        // directory. Note: this header bit count is bits per *pixel*,
        // whereas ImageIO's per-frame `Depth` (the seam path shared with
        // ICNS) is bits per *channel* — the suffix is only comparable
        // within one source.
        let bit_count = u16::from_le_bytes([dir[6], dir[7]]) as u32;
        reps.push(ImageRepresentation {
            slot: ImageRepSlot::Frame(entry),
            width: w,
            height: h,
            bit_depth: (bit_count > 0).then_some(bit_count),
            bit_depth_unit: BitDepthUnit::PerPixel,
        });
    }
    reps
}

/// Convert a raw auxiliary pixel buffer (depth/disparity/matte/gain map) into
/// a displayable grayscale image. The buffer layout follows the declared
/// pixel-buffer format when it is one of the known single-channel constant
/// values (`8` = OneComponent8, `'hdep'`/`'hdis'` = Float16,
/// `'disp'`/`'fdep'` = Float32); otherwise the byte length decides. Float buffers are normalized
/// by their maximum so disparity and depth render with visible contrast;
/// byte buffers map 0..255 directly. Returns `None` for lengths that do not
/// match `width × height` at any supported width.
pub fn auxiliary_grayscale(
    data: &[u8],
    width: u32,
    height: u32,
    pixel_format: Option<u32>,
) -> Option<image::DynamicImage> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let samples = w.checked_mul(h)?;
    const DEPTH_FLOAT16: u32 = 1_751_410_032; // 'hdep' — Apple's default
    const DISPARITY_FLOAT16: u32 = 1_751_414_131; // 'hdis'
    const DISPARITY_FLOAT32: u32 = 1_684_632_432; // 'disp'
    const DEPTH_FLOAT32: u32 = 1_717_855_600; // 'fdep'

    if samples == 0 {
        return None;
    }
    let is_float16 = matches!(pixel_format, Some(DEPTH_FLOAT16) | Some(DISPARITY_FLOAT16));
    let is_float32 = matches!(pixel_format, Some(DISPARITY_FLOAT32) | Some(DEPTH_FLOAT32));
    let mut gray = image::GrayImage::new(width, height);
    if is_float16 || (!is_float32 && data.len() == samples * 2) {
        // IEEE half floats (depth/disparity are the usual carriers), decoded
        // by bit manipulation so no unstable `f16` type is involved.
        let mut floats = Vec::with_capacity(samples);
        for chunk in data.chunks_exact(2).take(samples) {
            floats.push(half_to_f32(u16::from_le_bytes([chunk[0], chunk[1]])));
        }
        if floats.len() != samples {
            return None;
        }
        normalize_floats(&mut gray, &floats, w);
    } else if is_float32 || data.len() == samples * 4 {
        let mut floats = Vec::with_capacity(samples);
        for chunk in data.chunks_exact(4).take(samples) {
            floats.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        if floats.len() != samples {
            return None;
        }
        normalize_floats(&mut gray, &floats, w);
    } else if data.len() >= samples {
        for (index, byte) in data.iter().take(samples).enumerate() {
            gray.put_pixel((index % w) as u32, (index / w) as u32, image::Luma([*byte]));
        }
    } else {
        return None;
    }
    Some(image::DynamicImage::ImageLuma8(gray))
}

/// Map float samples into the grayscale image, normalized by the maximum so
/// disparity and depth render with visible contrast.
fn normalize_floats(gray: &mut image::GrayImage, floats: &[f32], w: usize) {
    let max = floats.iter().copied().fold(0.0f32, f32::max);
    if !max.is_finite() || max <= 0.0 {
        return;
    }
    for (index, value) in floats.iter().enumerate() {
        let normalized = (value / max).clamp(0.0, 1.0);
        gray.put_pixel(
            (index % w) as u32,
            (index / w) as u32,
            image::Luma([(normalized * 255.0).round() as u8]),
        );
    }
}

/// Decode an IEEE 754 half-precision float (bit manipulation; `f16` is
/// unstable in this toolchain).
fn half_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0f32 } else { 1.0 };
    let exponent = ((bits >> 10) & 0x1F) as i32;
    let fraction = bits & 0x3FF;
    if exponent == 0 {
        // Subnormal: fraction × 2^-24.
        return sign * f32::from(fraction) * 2.0f32.powi(-24);
    }
    if exponent == 31 {
        return if fraction == 0 {
            sign * f32::INFINITY
        } else {
            f32::NAN
        };
    }
    sign * (1.0 + f32::from(fraction) / 1024.0) * 2.0f32.powi(exponent - 15)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView;

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::DynamicImage::new_rgba8(width, height)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn icns_with(elements: &[(&[u8; 4], u32, u32)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (code, w, h) in elements {
            let payload = png_bytes(*w, *h);
            body.extend_from_slice(*code);
            body.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            body.extend_from_slice(&payload);
        }
        let mut b = b"icns".to_vec();
        b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        b.extend_from_slice(&body);
        b
    }

    #[test]
    fn icns_parser_lists_every_image_element_in_file_order() {
        let bytes = icns_with(&[
            (b"ic07", 128, 128),
            (b"ic08", 256, 256),
            (b"ic09", 512, 512),
        ]);
        let reps = parse_icns_representations(&bytes);
        assert_eq!(reps.len(), 3);
        assert_eq!(reps[0], ImageRepresentation::frame(0, 128, 128));
        assert_eq!(reps[1], ImageRepresentation::frame(1, 256, 256));
        assert_eq!(reps[2], ImageRepresentation::frame(2, 512, 512));
        assert!(needs_representation_switcher(&reps));
        assert_eq!(reps[1].label(), "256 × 256");
    }

    #[test]
    fn icns_parser_skips_unknown_elements_and_survives_truncation() {
        // A `TOC ` table element between two icon elements is skipped.
        let mut body = Vec::new();
        let payload = png_bytes(32, 32);
        body.extend_from_slice(b"TOC ");
        body.extend_from_slice(&((8 + 16) as u32).to_be_bytes());
        body.extend_from_slice(&[0u8; 16]);
        body.extend_from_slice(b"icp5");
        body.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        body.extend_from_slice(&payload);
        body.extend_from_slice(b"icp6");
        // Truncated length: the walker must stop, not panic.
        let mut b = b"icns".to_vec();
        b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        b.extend_from_slice(&body);
        b.extend_from_slice(&12u32.to_be_bytes());
        let reps = parse_icns_representations(&b);
        assert_eq!(reps.len(), 1, "only the valid element is listed: {reps:?}");
        assert_eq!(reps[0], ImageRepresentation::frame(0, 32, 32));
    }

    #[test]
    fn icns_parser_rejects_non_icns_bytes() {
        assert!(parse_icns_representations(b"").is_empty());
        assert!(parse_icns_representations(b"not-an-icon").is_empty());
        assert!(parse_icns_representations(&[0u8; 8]).is_empty());
    }

    fn ico_with(entries: &[(u8, u8, u16)]) -> Vec<u8> {
        let mut b = vec![0u8, 0, 1, 0];
        b.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (w, h, bits) in entries {
            b.push(*w);
            b.push(*h);
            b.push(0); // color count
            b.push(0); // reserved
            b.extend_from_slice(&1u16.to_le_bytes()); // planes
            b.extend_from_slice(&bits.to_le_bytes());
            b.extend_from_slice(&16u32.to_le_bytes()); // bytes in resource
            b.extend_from_slice(&22u32.to_le_bytes()); // offset
        }
        b.extend(std::iter::repeat(0u8).take(16 * entries.len().max(1)));
        b
    }

    #[test]
    fn ico_parser_lists_every_entry_with_declared_depth() {
        let bytes = ico_with(&[(16, 16, 32), (32, 32, 8), (0, 0, 0)]);
        let reps = parse_ico_representations(&bytes);
        assert_eq!(reps.len(), 3);
        assert_eq!(
            reps[0],
            ImageRepresentation {
                slot: ImageRepSlot::Frame(0),
                width: 16,
                height: 16,
                bit_depth: Some(32),
                bit_depth_unit: BitDepthUnit::PerPixel,
            }
        );
        assert_eq!(
            reps[1],
            ImageRepresentation {
                slot: ImageRepSlot::Frame(1),
                width: 32,
                height: 32,
                bit_depth: Some(8),
                bit_depth_unit: BitDepthUnit::PerPixel,
            }
        );
        // A zero width byte means 256; a PNG entry's depth comes from its
        // payload, so the directory reports none.
        assert_eq!(
            reps[2],
            ImageRepresentation {
                slot: ImageRepSlot::Frame(2),
                width: 256,
                height: 256,
                bit_depth: None,
                bit_depth_unit: BitDepthUnit::PerPixel,
            }
        );
        // Bits per pixel are labeled distinctly from the ImageIO seam's
        // bits-per-channel depth so the rail never compares unlike units
        // (#422 review).
        assert_eq!(reps[0].label(), "16 × 16 · 32 bpp");
        assert_eq!(reps[2].label(), "256 × 256");
    }

    /// The same depth value labels differently per unit: `bpp` for the pure
    /// ICO parser, `-bit/ch` for the ImageIO seam's per-channel depth.
    #[test]
    fn rail_labels_keep_bit_depth_units_distinct() {
        let bpp = ImageRepresentation {
            slot: ImageRepSlot::Frame(0),
            width: 16,
            height: 16,
            bit_depth: Some(32),
            bit_depth_unit: BitDepthUnit::PerPixel,
        };
        assert_eq!(bpp.label(), "16 × 16 · 32 bpp");
        let per_channel = ImageRepresentation {
            slot: ImageRepSlot::Frame(1),
            width: 16,
            height: 16,
            bit_depth: Some(8),
            bit_depth_unit: BitDepthUnit::PerChannel,
        };
        assert_eq!(per_channel.label(), "16 × 16 · 8-bit/ch");
        // The seam constructors default to per-channel.
        assert_eq!(
            ImageRepresentation::frame(2, 8, 8).bit_depth_unit,
            BitDepthUnit::PerChannel
        );
    }

    #[test]
    fn ico_parser_rejects_invalid_and_oversized_directories() {
        assert!(parse_ico_representations(b"").is_empty());
        // Not an icon type field (cursor = type 2).
        let cursor = vec![0u8, 0, 2, 0, 1, 0];
        assert!(parse_ico_representations(&cursor).is_empty());
        let zero = vec![0u8, 0, 1, 0, 0, 0];
        assert!(parse_ico_representations(&zero).is_empty());
        // A count past the cap is clamped; with no entries following the
        // header the result is empty.
        let mut huge = vec![0u8, 0, 1, 0];
        huge.extend_from_slice(&(u16::MAX).to_le_bytes());
        assert!(parse_ico_representations(&huge).is_empty());
        // Truncated directory yields the entries that fit (entry 0 spans
        // bytes 6..22; entry 1 would need bytes 22..38).
        let short = ico_with(&[(16, 16, 32), (32, 32, 32)]);
        assert_eq!(parse_ico_representations(&short[..22]).len(), 1);
        assert_eq!(parse_ico_representations(&short[..20]).len(), 0);
    }

    #[test]
    fn quiet_rule_hides_single_representation_containers() {
        // One icon size: quiet.
        let one = vec![ImageRepresentation::frame(0, 128, 128)];
        assert!(!needs_representation_switcher(&one));
        assert!(icon_representations(one).is_empty());
        // Photo without auxiliary data: quiet.
        assert!(photo_representations(Some((4032, 3024)), Vec::new()).is_empty());
        // Photo without a decodable primary: quiet even with aux present.
        let aux = vec![ImageRepresentation::auxiliary(
            ImageAuxKind::Depth,
            640,
            480,
        )];
        assert!(photo_representations(None, aux.clone()).is_empty());
        // Photo with auxiliary data: Primary first, then each member.
        let reps = photo_representations(Some((4032, 3024)), aux.clone());
        assert_eq!(reps.len(), 2);
        assert_eq!(reps[0].slot, ImageRepSlot::Primary);
        assert_eq!(reps[0].label(), "Primary");
        assert_eq!(reps[1].label(), "Depth Map (640 × 480)");
        assert!(needs_representation_switcher(&reps));
    }

    #[test]
    fn selection_resolves_and_clamps_onto_the_list() {
        let reps = vec![
            ImageRepresentation::frame(0, 128, 128),
            ImageRepresentation::frame(1, 256, 256),
            ImageRepresentation::frame(2, 512, 512),
        ];
        assert_eq!(resolve_representation(&reps, 0), 0);
        assert_eq!(resolve_representation(&reps, 2), 2);
        assert_eq!(resolve_representation(&reps, 99), 2, "clamped to the last");
        assert_eq!(resolve_representation(&[], 7), 0, "empty list stays at 0");
    }

    #[test]
    fn representation_cap_bounds_hostile_containers() {
        let mut body = Vec::new();
        for _ in 0..200 {
            let payload = png_bytes(16, 16);
            body.extend_from_slice(b"icp4");
            body.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            body.extend_from_slice(&payload);
        }
        let mut b = b"icns".to_vec();
        b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        b.extend_from_slice(&body);
        assert_eq!(
            parse_icns_representations(&b).len(),
            MAX_IMAGE_REPRESENTATIONS
        );
    }

    #[test]
    fn auxiliary_grayscale_renders_every_declared_layout() {
        // OneComponent8 matte: byte-per-sample, direct mapping.
        let bytes: Vec<u8> = (0..8u8).collect();
        let img = auxiliary_grayscale(&bytes, 4, 2, Some(8)).expect("u8 layout");
        assert_eq!(img.dimensions(), (4, 2));
        assert_eq!(img.get_pixel(0, 0).0[0], 0);
        assert_eq!(img.get_pixel(3, 1).0[0], 7);

        // Disparity float32: normalized by the max for visible contrast.
        let mut f32s = Vec::new();
        for value in [0.0f32, 1.0, 2.5, 0.5, 0.25, 2.5, 1.0, 0.0] {
            f32s.extend_from_slice(&value.to_le_bytes());
        }
        let img = auxiliary_grayscale(&f32s, 4, 2, Some(1_684_632_432)).expect("f32 layout");
        assert_eq!(img.get_pixel(2, 0).0[0], 255, "max sample maps to white");
        assert_eq!(img.get_pixel(0, 0).0[0], 0, "zero sample maps to black");

        // Depth float16 via the length rule (no known format constant):
        // hand-encoded half floats 0.0, 4.0, 2.0, 4.0, 1.0, 2.0, 4.0, 0.5.
        let f16s: Vec<u8> = [
            0x0000u16, 0x4400, 0x4000, 0x4400, 0x3C00, 0x4000, 0x4400, 0x3800,
        ]
        .iter()
        .flat_map(|bits| bits.to_le_bytes())
        .collect();
        let img = auxiliary_grayscale(&f16s, 4, 2, None).expect("f16 layout");
        assert_eq!(img.get_pixel(1, 0).0[0], 255);

        // The real-world iPhone depth case (#434 review): 'hdep' declares
        // Float16, so the same 2-byte payload must route to the f16 branch —
        // reading it as f32 halves the sample count and must not.
        let img = auxiliary_grayscale(&f16s, 4, 2, Some(1_751_410_032)).expect("'hdep' is f16");
        assert_eq!(img.get_pixel(1, 0).0[0], 255);
        // Sibling 'hdis' disparity is Float16 too.
        let img = auxiliary_grayscale(&f16s, 4, 2, Some(1_751_414_131)).expect("'hdis' is f16");
        assert_eq!(img.get_pixel(1, 0).0[0], 255);

        // Undeclared byte lengths and zero dimensions refuse cleanly; an
        // unknown format constant still decodes via the length rule.
        assert!(auxiliary_grayscale(&[0u8; 3], 4, 2, None).is_none());
        assert!(auxiliary_grayscale(&[], 0, 2, None).is_none());
        assert!(auxiliary_grayscale(&f32s, 4, 2, Some(999)).is_some());
    }

    #[test]
    fn aux_kind_labels_and_types_cover_every_member() {
        // The ImageIO constants must match Apple's CGImageAuxiliaryDataType
        // names exactly — a swapped or truncated suffix would silently read
        // the wrong auxiliary data.
        for (kind, imageio_type) in [
            (ImageAuxKind::Depth, "kCGImageAuxiliaryDataTypeDepth"),
            (
                ImageAuxKind::Disparity,
                "kCGImageAuxiliaryDataTypeDisparity",
            ),
            (
                ImageAuxKind::PortraitEffectsMatte,
                "kCGImageAuxiliaryDataTypePortraitEffectsMatte",
            ),
            (
                ImageAuxKind::SemanticSegmentationSkinMatte,
                "kCGImageAuxiliaryDataTypeSemanticSegmentationSkinMatte",
            ),
            (
                ImageAuxKind::SemanticSegmentationHairMatte,
                "kCGImageAuxiliaryDataTypeSemanticSegmentationHairMatte",
            ),
            (
                ImageAuxKind::SemanticSegmentationTeethMatte,
                "kCGImageAuxiliaryDataTypeSemanticSegmentationTeethMatte",
            ),
            (
                ImageAuxKind::SemanticSegmentationGlassesMatte,
                "kCGImageAuxiliaryDataTypeSemanticSegmentationGlassesMatte",
            ),
            (
                ImageAuxKind::SemanticSegmentationSkyMatte,
                "kCGImageAuxiliaryDataTypeSemanticSegmentationSkyMatte",
            ),
            (
                ImageAuxKind::HDRGainMap,
                "kCGImageAuxiliaryDataTypeHDRGainMap",
            ),
            (
                ImageAuxKind::ISOGainMap,
                "kCGImageAuxiliaryDataTypeISOGainMap",
            ),
        ] {
            assert_eq!(kind.imageio_type(), imageio_type);
            assert!(!kind.label().is_empty());
            let rep = ImageRepresentation::auxiliary(kind, 640, 480);
            assert!(rep.label().contains(kind.label()));
            assert_eq!(rep.slot, ImageRepSlot::Auxiliary(kind));
        }
        assert_eq!(ImageAuxKind::ALL.len(), 10, "every member is pinned");
    }
}

#[test]
fn tiff_navigation_clamps_at_both_ends_and_after_reload() {
    assert_eq!(step_page(0, -1, 2), 0);
    assert_eq!(step_page(0, 1, 2), 1);
    assert_eq!(step_page(1, 1, 2), 1);
    assert_eq!(step_page(usize::MAX, 0, 2), 1);
    assert_eq!(step_page(4, 0, 0), 0);
}
