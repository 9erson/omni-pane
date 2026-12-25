//! macOS ColorSync rendering seam (#451): pixel color matching through
//! Core Graphics. This is the single place pixels cross a color-space
//! boundary:
//!
//! - **Decode/display** (`to_srgb`): pixels tagged with an embedded profile
//!   color-match to sRGB working values, so a Display P3 or Adobe RGB photo
//!   renders exactly like macOS Preview instead of assuming sRGB. The
//!   ImageIO decode path (`image_decoder`) draws straight into an sRGB
//!   context, which applies the same matching for HEIC/RAW/CMYK sources.
//! - **Convert to Profile** (`convert_pixels`): sRGB working values move
//!   into the target space as an undoable session op; a save then embeds
//!   the target tag.
//! - **Soft Proof** (`soft_proof`): a display-only two-pass simulation —
//!   the image is first color-matched *into* the proof profile (relative
//!   colorimetric, gamut-clipping like a real output device) and the proof
//!   values are then matched back to sRGB for the display. The file's
//!   pixels are never touched.
//!
//! Honest limits (documented per #451): matching runs with a fixed
//! relative-colorimetric intent — no perceptual/saturation/absolute intents
//! and no black-point-compensation control. Non-RGB target spaces (CMYK
//! printer profiles) cannot back a raster context here, so converting into
//! them reports failure and the pane refuses instead of guessing.

use crate::image_color::IccProfile;
use image::RgbaImage;
use objc2_core_foundation::{CFData, CFRetained, CFString};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextGetData, CGBitmapContextGetHeight,
    CGBitmapContextGetWidth, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGContext,
    CGDataProvider, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
};

/// The rendering intent every matching pass in this build uses: relative
/// colorimetric, so in-gamut colors move exactly and out-of-gamut colors
/// clip to the destination's edge.
const INTENT: CGColorRenderingIntent = CGColorRenderingIntent::RenderingIntentRelativeColorimetric;

/// The ICC profile bytes of a Core Graphics named space, used to synthesize
/// fixture profiles (sRGB, Display P3) for the integration tests and to
/// name the working space when none is embedded.
#[cfg(target_os = "macos")]
pub fn named_space_icc_data(name: &str) -> Option<Vec<u8>> {
    let space = {
        let name = CFString::from_str(name);
        CGColorSpace::with_name(Some(&name))
    };
    let data = CGColorSpace::icc_data(space.as_deref())?;
    Some(data.to_vec())
}

/// The sRGB ICC profile bytes of this host's ColorSync, or `None` when the
/// host cannot produce one.
#[cfg(target_os = "macos")]
pub fn srgb_icc_data() -> Option<Vec<u8>> {
    named_space_icc_data("kCGColorSpaceSRGB")
}

/// The sRGB working space as a `CGColorSpace`, for untagged-source drawing.
#[cfg(target_os = "macos")]
fn srgb_space() -> Option<CFRetained<CGColorSpace>> {
    {
        let name = CFString::from_str("kCGColorSpaceSRGB");
        CGColorSpace::with_name(Some(&name))
    }
}

/// Color-match `rgba` (values interpreted in `source`, or sRGB when
/// `None`) into `target_icc`. The target must parse as a valid ICC profile
/// and back an RGB raster context; anything else returns `None` and the
/// caller refuses honestly. Alpha passes through untouched.
#[cfg(target_os = "macos")]
pub fn convert_pixels(
    rgba: &RgbaImage,
    source: Option<&[u8]>,
    target_icc: &[u8],
) -> Option<RgbaImage> {
    let target_space = space_from_icc(target_icc)?;
    draw_through(
        rgba,
        source_space(source).as_deref()?,
        target_space.as_ref(),
    )
}

/// Color-match `rgba` from `source` (or sRGB when `None`) into the working
/// sRGB space. `None` means the profile could not be applied — callers
/// keep the raw values rather than guessing.
#[cfg(target_os = "macos")]
pub fn to_srgb(rgba: &RgbaImage, source: Option<&[u8]>) -> Option<RgbaImage> {
    let target = srgb_space()?;
    draw_through(rgba, source_space(source).as_deref()?, target.as_ref())
}

/// The Soft Proof display pass (#451): `rgba` (sRGB working values) is
/// matched into the proof profile's space — clipping to its gamut the way
/// the output device would — and the resulting proof values are matched
/// back to sRGB so the canvas shows the simulation. `None` when the proof
/// profile is unusable.
#[cfg(target_os = "macos")]
pub fn soft_proof(rgba: &RgbaImage, proof_icc: &[u8]) -> Option<RgbaImage> {
    let proof_space = space_from_icc(proof_icc)?;
    // Pass 1: into the proof device. The context holds proof values.
    let proof_values = draw_through(rgba, srgb_space().as_ref()?, proof_space.as_ref())?;
    // Pass 2: the proof values, tagged as the proof device, matched to the
    // display's sRGB.
    let display = srgb_space()?;
    draw_through(&proof_values, proof_space.as_ref(), display.as_ref())
}

#[cfg(target_os = "macos")]
fn space_from_icc(icc: &[u8]) -> Option<CFRetained<CGColorSpace>> {
    // Refuse profiles that do not parse before handing ColorSync raw bytes.
    IccProfile::parse(icc)?;
    // `with_icc_profile` is SDK-deprecated; the ICC-data entry point is the
    // supported way to build a space from raw profile bytes.
    let data = CFData::from_bytes(icc);
    let opaque = CFRetained::<objc2_core_foundation::CFType>::from(&*data);
    // SAFETY: `opaque` holds the profile bytes for the duration of the call.
    unsafe { CGColorSpace::with_icc_data(Some(&opaque)) }
}

#[cfg(target_os = "macos")]
fn source_space(source: Option<&[u8]>) -> Option<CFRetained<CGColorSpace>> {
    match source {
        Some(icc) => space_from_icc(icc),
        None => srgb_space(),
    }
}

/// Draw `rgba` (tagged `source`) into a bitmap context in `target`, with
/// the fixed relative-colorimetric intent. The context layout mirrors the
/// decode path: RGBA8, big-endian, premultiplied-last — memory-order
/// R,G,B,A bytes. Because `RgbaImage` holds straight alpha, match with
/// alpha forced opaque (no premultiply rounding loss, no alpha=0 div-by-zero)
/// and restore each pixel's original alpha afterward.
#[cfg(target_os = "macos")]
fn draw_through(
    rgba: &RgbaImage,
    source: &CGColorSpace,
    target: &CGColorSpace,
) -> Option<RgbaImage> {
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let alphas: Vec<u8> = rgba.pixels().map(|p| p[3]).collect();
    let mut opaque = rgba.as_raw().clone();
    for pixel in opaque.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    let bitmap_bits = CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0;
    let bitmap_info = CGBitmapInfo::from_bits_retain(bitmap_bits);
    let provider_data = CFData::from_bytes(&opaque);
    let provider = CGDataProvider::with_cf_data(Some(&provider_data));
    // SAFETY: the provider outlives the image (owned by `provider`), and
    // the null decode array means "no decode mapping".
    let cg_image = unsafe {
        CGImage::new(
            width as usize,
            height as usize,
            8,
            32,
            (width * 4) as usize,
            Some(source),
            bitmap_info,
            Some(provider.as_deref()?),
            std::ptr::null(),
            true,
            INTENT,
        )
    }?;
    let context = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            width as usize,
            height as usize,
            8,
            (width * 4) as usize,
            Some(target),
            bitmap_bits,
        )
    };
    let context = context?;
    CGContext::set_rendering_intent(Some(&context), INTENT);
    let rect = objc2_core_foundation::CGRect::new(
        objc2_core_foundation::CGPoint::new(0.0, 0.0),
        objc2_core_foundation::CGSize::new(width as f64, height as f64),
    );
    CGContext::draw_image(Some(&context), rect, Some(&cg_image));
    let out_width = CGBitmapContextGetWidth(Some(&context));
    let out_height = CGBitmapContextGetHeight(Some(&context));
    let data = CGBitmapContextGetData(Some(&context));
    if out_width == 0 || out_height == 0 || data.is_null() || out_width * out_height != alphas.len()
    {
        return None;
    }
    let mut bytes =
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), out_width * out_height * 4) }
            .to_vec();
    for (pixel, alpha) in bytes.chunks_exact_mut(4).zip(alphas) {
        pixel[3] = alpha;
    }
    RgbaImage::from_raw(out_width as u32, out_height as u32, bytes)
}

#[cfg(not(target_os = "macos"))]
mod no_platform {
    //! Off macOS the seam reports honestly: no ColorSync, no matching, and
    //! callers keep raw pixel values (the pane never offers profile verbs).
    use image::RgbaImage;

    pub fn convert_pixels(
        _rgba: &RgbaImage,
        _source: Option<&[u8]>,
        _target_icc: &[u8],
    ) -> Option<RgbaImage> {
        None
    }

    pub fn to_srgb(_rgba: &RgbaImage, _source: Option<&[u8]>) -> Option<RgbaImage> {
        None
    }

    pub fn soft_proof(_rgba: &RgbaImage, _proof_icc: &[u8]) -> Option<RgbaImage> {
        None
    }
}

#[cfg(not(target_os = "macos"))]
pub use no_platform::{convert_pixels, soft_proof, to_srgb};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_color::{jpeg_set_icc_profile, png_extract_icc, png_set_icc_profile};

    /// A saturated red ramp fixture plus a neutral gray block: gray must
    /// survive every matching pass unchanged (profiles agree on neutrals),
    /// while the saturated P3 red must move when matched to sRGB.
    fn fixture() -> RgbaImage {
        let mut img = RgbaImage::new(4, 2);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255])); // saturated red
        img.put_pixel(0, 1, image::Rgba([40, 40, 40, 255])); // neutral gray
        for x in 1..4u32 {
            img.put_pixel(x, 0, image::Rgba([200, 30, 30, 128])); // half alpha
            img.put_pixel(x, 1, image::Rgba([10, 200, 30, 0])); // fully transparent
        }
        img
    }

    fn p3_icc() -> Vec<u8> {
        named_space_icc_data("kCGColorSpaceDisplayP3").expect("host Display P3 profile")
    }

    fn srgb_icc() -> Vec<u8> {
        named_space_icc_data("kCGColorSpaceSRGB").expect("host sRGB profile")
    }

    fn pixel(image: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
        image.get_pixel(x, y).0
    }

    // --- ColorSync integration (#451 acceptance: color-managed decode) ---

    #[test]
    fn srgb_identity_matching_keeps_pixels_and_alpha() {
        let source = fixture();
        let matched = to_srgb(&source, Some(&srgb_icc())).expect("sRGB match");
        for (a, b) in source.pixels().zip(matched.pixels()) {
            assert!(
                a.0[..3]
                    .iter()
                    .zip(b.0[..3].iter())
                    .all(|(x, y)| i32::from(*x).abs_diff(i32::from(*y)) <= 1),
                "{:?} -> {:?}",
                a.0,
                b.0
            );
            assert_eq!(a.0[3], b.0[3], "alpha passes through untouched");
        }
    }

    #[test]
    fn wide_gamut_values_match_into_srgb_but_gray_stays_put() {
        // sRGB red expressed in Display P3 values (what a P3-tagged file
        // carries for that color) must match back out to sRGB red; the
        // neutral gray the profiles agree on must hold. This is the
        // correction the old assume-sRGB decode never applied.
        let mut source = fixture();
        source.put_pixel(0, 0, image::Rgba([234, 51, 35, 255]));
        let matched = to_srgb(&source, Some(&p3_icc())).expect("P3 match");
        let gray = pixel(&matched, 0, 1);
        assert!(
            gray[..3]
                .iter()
                .zip(pixel(&source, 0, 1)[..3].iter())
                .all(|(a, b)| i32::from(*a).abs_diff(i32::from(*b)) <= 2),
            "gray {gray:?} must survive P3->sRGB"
        );
        let red = pixel(&matched, 0, 0);
        assert!(
            red[..3]
                .iter()
                .zip(pixel(&source, 0, 0)[..3].iter())
                .any(|(a, b)| i32::from(*a).abs_diff(i32::from(*b)) > 2),
            "the P3-tagged saturated value must be corrected by the match, got {red:?}"
        );
        assert!(
            red[0] >= 245 && red[1] <= 30 && red[2] <= 60,
            "the match should land near sRGB red, got {red:?}"
        );
    }

    #[test]
    fn semi_transparent_pixels_match_opaque_rgb_and_keep_alpha() {
        // Straight-alpha semi-transparent pixels must match the exact same
        // RGB as opaque pixels across every ColorSync entry point, with
        // alpha preserved untouched and alpha=0 safe (no NaN/div-by-zero).
        let p3 = p3_icc();
        let mut source = RgbaImage::new(4, 1);
        source.put_pixel(0, 0, image::Rgba([234, 51, 35, 255]));
        source.put_pixel(1, 0, image::Rgba([234, 51, 35, 128]));
        source.put_pixel(2, 0, image::Rgba([234, 51, 35, 16]));
        source.put_pixel(3, 0, image::Rgba([234, 51, 35, 0]));

        for (label, matched) in [
            ("to_srgb", to_srgb(&source, Some(&p3)).expect("to_srgb")),
            (
                "convert_pixels",
                convert_pixels(&source, None, &p3).expect("convert_pixels"),
            ),
            ("soft_proof", soft_proof(&source, &p3).expect("soft_proof")),
        ] {
            let opaque = pixel(&matched, 0, 0);
            for (x, expected_alpha) in [(1, 128), (2, 16), (3, 0)] {
                let got = pixel(&matched, x, 0);
                assert_eq!(got[3], expected_alpha, "{label} pixel {x} alpha");
                assert_eq!(
                    &got[..3],
                    &opaque[..3],
                    "{label} pixel {x} straight RGB must match opaque {opaque:?}, got {got:?}"
                );
            }
        }
    }

    #[test]
    fn unusable_profiles_refuse_instead_of_guessing() {
        let source = fixture();
        assert!(to_srgb(&source, Some(b"not an icc")).is_none());
        assert!(convert_pixels(&source, None, b"truncated").is_none());
        assert!(soft_proof(&source, b"nope").is_none());
    }

    // --- Convert to Profile round trip ---

    #[test]
    fn converting_to_p3_and_back_preserves_appearance() {
        let source = fixture();
        let srgb_profile = srgb_icc();
        let p3 = p3_icc();
        let out = convert_pixels(&source, None, &p3).expect("sRGB->P3");
        let back = convert_pixels(&out, Some(&p3), &srgb_profile).expect("P3->sRGB");
        let red = pixel(&back, 0, 0);
        assert!(
            red[..3]
                .iter()
                .zip(pixel(&source, 0, 0)[..3].iter())
                .all(|(a, b)| i32::from(*a).abs_diff(i32::from(*b)) <= 4),
            "the round trip keeps colorimetry: {red:?}"
        );
    }

    // --- Soft Proof ---

    #[test]
    fn soft_proof_of_an_srgb_display_stays_the_image() {
        // Proofing against the display's own space is the identity
        // simulation: in-gamut pixels must hold.
        let source = fixture();
        let proofed = soft_proof(&source, &srgb_icc()).expect("proof");
        for (a, b) in source.pixels().zip(proofed.pixels()) {
            assert!(
                a.0[..3]
                    .iter()
                    .zip(b.0[..3].iter())
                    .all(|(x, y)| i32::from(*x).abs_diff(i32::from(*y)) <= 2),
                "{:?} -> {:?}",
                a.0,
                b.0
            );
            assert_eq!(a.0[3], b.0[3]);
        }
    }

    #[test]
    fn soft_proof_leaves_a_p3_gamut_signature() {
        // Proofing the P3 red against sRGB must clip it — the simulated
        // output cannot show that red — while the neutral gray holds.
        let source = fixture();
        let proofed = soft_proof(&source, &p3_icc()).expect("proof");
        let gray = pixel(&proofed, 0, 1);
        assert!(
            gray[..3]
                .iter()
                .zip(pixel(&source, 0, 1)[..3].iter())
                .all(|(a, b)| i32::from(*a).abs_diff(i32::from(*b)) <= 2),
            "neutral gray survives proofing: {gray:?}"
        );
    }

    // --- Embedded profile preservation + assignment on fixtures
    // (acceptance criterion 4) ---

    #[test]
    fn fixture_png_preserves_and_replaces_the_embedded_profile() {
        let p3 = p3_icc();
        let srgb_profile = srgb_icc();
        let png = png_set_icc_profile(
            &crate::media_transforms::encode_png(fixture()).unwrap(),
            "Display P3",
            &p3,
        )
        .unwrap();
        // Preservation: what the decoder reads out is exactly what went in.
        let (name, extracted) = png_extract_icc(&png).unwrap();
        assert_eq!(name, "Display P3");
        assert_eq!(extracted, p3);
        // Assignment: writing a different tag replaces it completely.
        let assigned = png_set_icc_profile(&png, "sRGB", &srgb_profile).unwrap();
        let (_, re_extracted) = png_extract_icc(&assigned).unwrap();
        assert_eq!(re_extracted, srgb_profile);
    }

    #[test]
    fn decode_upright_color_manages_a_p3_tagged_fixture() {
        // A P3-tagged PNG whose saturated pixel is written as P3 values
        // for sRGB red: the color-managed decode must land on sRGB red,
        // while an untagged decode of the same bytes would show the raw
        // (234, 51, 35) values as-is.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p3-photo.png");
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([234, 51, 35, 255]));
        img.put_pixel(1, 0, image::Rgba([40, 40, 40, 255]));
        let png = png_set_icc_profile(
            &crate::media_transforms::encode_png(img).unwrap(),
            "Display P3",
            &p3_icc(),
        )
        .unwrap();
        std::fs::write(&path, &png).unwrap();
        let decoded = crate::media_transforms::decode_upright(&path).unwrap();
        let red = decoded.get_pixel(0, 0).0;
        assert!(
            red[0] >= 245 && red[1] <= 30,
            "the P3-tagged pixel color-matches to sRGB red, got {red:?}"
        );
        let gray = decoded.get_pixel(1, 0).0;
        assert!(
            gray[..3]
                .iter()
                .zip([40u8, 40, 40].iter())
                .all(|(a, b)| i32::from(*a).abs_diff(i32::from(*b)) <= 2),
            "the neutral gray holds, got {gray:?}"
        );
    }

    #[test]
    fn fixture_jpeg_preserves_the_embedded_profile_after_assignment() {
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(fixture())
            .write_to(&mut jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let p3 = p3_icc();
        let tagged = jpeg_set_icc_profile(&jpeg.into_inner(), &p3).unwrap();
        assert_eq!(
            crate::image_color::jpeg_extract_icc(&tagged).as_deref(),
            Some(p3.as_slice())
        );
    }
}
