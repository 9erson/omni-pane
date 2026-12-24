//! GPUI-free decisions behind the image viewer: folder stepping today; view
//! state the shell and the viewer share lands here so it stays testable.

use crate::media_transforms::CropRect;
use std::path::{Path, PathBuf};

/// Which neighbor a folder step asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderStep {
    Next,
    Previous,
}

/// The image `step` away from `current` among `entries`, wrapping at both
/// ends. `entries` are the folder's visible files in listing order and must
/// include `current`; `is_image` filters the rest. `None` when the folder
/// holds no other image or `current` is not listed.
pub fn folder_neighbor(
    current: &Path,
    entries: &[PathBuf],
    step: FolderStep,
    is_image: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let at = entries.iter().position(|entry| entry == current)?;
    let len = entries.len();
    (1..len)
        .map(|offset| match step {
            FolderStep::Next => &entries[(at + offset) % len],
            FolderStep::Previous => &entries[(at + len - offset) % len],
        })
        .find(|entry| is_image(entry))
        .cloned()
}

/// The whole-pixel rectangle between two drag corners given in displayed
/// image pixels, clamped to the image. `None` when it covers no pixel.
pub fn drag_rect(a: (f64, f64), b: (f64, f64), shown: (u32, u32)) -> Option<CropRect> {
    let span = |a: f64, b: f64, limit: u32| {
        let clamp = |v: f64| v.round().clamp(0.0, f64::from(limit)) as u32;
        let (low, high) = (clamp(a.min(b)), clamp(a.max(b)));
        (high > low).then(|| (low, high - low))
    };
    let (x, width) = span(a.0, b.0, shown.0)?;
    let (y, height) = span(a.1, b.1, shown.1)?;
    Some(CropRect {
        x,
        y,
        width,
        height,
    })
}

/// Seconds between slides, in the order the interval command cycles them.
pub const SLIDESHOW_INTERVALS: [u64; 4] = [3, 5, 10, 1];

/// The interval preset after `seconds`.
pub fn next_slideshow_interval(seconds: u64) -> u64 {
    let at = SLIDESHOW_INTERVALS.iter().position(|&s| s == seconds);
    SLIDESHOW_INTERVALS[at.map_or(0, |at| (at + 1) % SLIDESHOW_INTERVALS.len())]
}

/// Transport of an animated image. Only a paused frame is persisted, so a
/// playing animation never churns the session record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transport {
    pub playing: bool,
    pub frame: usize,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            playing: true,
            frame: 0,
        }
    }
}

impl Transport {
    /// The transport a restored tab starts with: paused on the stored frame.
    pub fn restored(frame: Option<usize>) -> Self {
        frame.map_or_else(Self::default, |frame| Self {
            playing: false,
            frame,
        })
    }

    /// The frame to persist; a playing animation stores none.
    pub fn paused_frame(&self) -> Option<usize> {
        (!self.playing).then_some(self.frame)
    }

    /// Pause on `frame`, clamped to the animation.
    pub fn jump(&mut self, frame: usize, frame_count: usize) {
        self.playing = false;
        self.frame = frame.min(frame_count.saturating_sub(1));
    }

    /// Pause on the current frame and move `delta` frames, wrapping.
    pub fn step(&mut self, delta: isize, frame_count: usize) {
        self.playing = false;
        if frame_count > 0 {
            self.frame = (self.frame as isize + delta).rem_euclid(frame_count as isize) as usize;
        }
    }
}

/// How the viewer turns an image for display, on top of the EXIF bake: an
/// optional horizontal mirror followed by clockwise quarter turns. The file
/// is never touched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ViewOrientation {
    quarter_turns: u8,
    flipped: bool,
}

impl ViewOrientation {
    pub fn is_identity(self) -> bool {
        self.quarter_turns % 4 == 0 && !self.flipped
    }

    /// Whether displayed width and height are the source's swapped.
    pub fn swaps_axes(self) -> bool {
        self.quarter_turns % 2 == 1
    }

    pub fn rotated_cw(self) -> Self {
        self.turned(1)
    }

    pub fn rotated_ccw(self) -> Self {
        self.turned(3)
    }

    /// Mirror what is on screen left to right.
    pub fn flipped_horizontal(self) -> Self {
        // Mirroring after a turn equals mirroring first and turning back.
        Self {
            quarter_turns: (4 - self.quarter_turns % 4) % 4,
            flipped: !self.flipped,
        }
    }

    /// Mirror what is on screen top to bottom.
    pub fn flipped_vertical(self) -> Self {
        self.flipped_horizontal().turned(2)
    }

    fn turned(self, turns: u8) -> Self {
        Self {
            quarter_turns: (self.quarter_turns % 4 + turns) % 4,
            flipped: self.flipped,
        }
    }

    /// The displayed size of a `width` x `height` source.
    pub fn display_size(self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// The source-pixel rectangle shown by `shown`, a rectangle on the
    /// displayed image of a `source` sized original. `shown` must lie inside
    /// the displayed image.
    pub fn source_rect(self, shown: CropRect, source: (u32, u32)) -> CropRect {
        let (width, height) = source;
        let CropRect {
            x,
            y,
            width: w,
            height: h,
        } = shown;
        // Undo the quarter turns, then the mirror.
        let mut rect = match self.quarter_turns % 4 {
            1 => CropRect {
                x: y,
                y: height - x - w,
                width: h,
                height: w,
            },
            2 => CropRect {
                x: width - x - w,
                y: height - y - h,
                width: w,
                height: h,
            },
            3 => CropRect {
                x: width - y - h,
                y: x,
                width: h,
                height: w,
            },
            _ => shown,
        };
        if self.flipped {
            rect.x = width - rect.x - rect.width;
        }
        rect
    }

    /// The pixels as displayed.
    pub fn apply(self, image: image::RgbaImage) -> image::RgbaImage {
        use image::imageops;
        let image = if self.flipped {
            imageops::flip_horizontal(&image)
        } else {
            image
        };
        match self.quarter_turns % 4 {
            1 => imageops::rotate90(&image),
            2 => imageops::rotate180(&image),
            3 => imageops::rotate270(&image),
            _ => image,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn image(path: &Path) -> bool {
        path.extension().is_some_and(|e| e != "txt")
    }

    fn step(current: &str, names: &[&str], step: FolderStep) -> Option<PathBuf> {
        folder_neighbor(Path::new(current), &entries(names), step, image)
    }

    #[test]
    fn neighbors_follow_listing_order_and_wrap() {
        let all = ["a.png", "b.svg", "c.jpg"];
        assert_eq!(step("a.png", &all, FolderStep::Next), Some("b.svg".into()));
        assert_eq!(
            step("b.svg", &all, FolderStep::Previous),
            Some("a.png".into())
        );
        assert_eq!(step("c.jpg", &all, FolderStep::Next), Some("a.png".into()));
        assert_eq!(
            step("a.png", &all, FolderStep::Previous),
            Some("c.jpg".into())
        );
    }

    /// Six distinct pixels, so every orientation is distinguishable.
    fn sample() -> image::RgbaImage {
        image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([(y * 3 + x) as u8, 0, 0, 255]))
    }

    #[test]
    fn composed_orientations_match_composed_pixels() {
        use image::imageops;
        type Step = (
            fn(ViewOrientation) -> ViewOrientation,
            fn(&image::RgbaImage) -> image::RgbaImage,
        );
        let steps: [Step; 4] = [
            (ViewOrientation::rotated_cw, |i| imageops::rotate90(i)),
            (ViewOrientation::rotated_ccw, |i| imageops::rotate270(i)),
            (ViewOrientation::flipped_horizontal, |i| {
                imageops::flip_horizontal(i)
            }),
            (ViewOrientation::flipped_vertical, |i| {
                imageops::flip_vertical(i)
            }),
        ];
        for (a, pixels_a) in steps {
            for (b, pixels_b) in steps {
                for (c, pixels_c) in steps {
                    let view = c(b(a(ViewOrientation::default())));
                    let expected = pixels_c(&pixels_b(&pixels_a(&sample())));
                    assert_eq!(view.apply(sample()), expected, "{view:?}");
                    assert_eq!(view.display_size((3, 2)), expected.dimensions());
                }
            }
        }
    }

    #[test]
    fn double_flips_and_four_turns_are_identity() {
        let view = ViewOrientation::default();
        assert!(view.flipped_horizontal().flipped_horizontal().is_identity());
        assert!(view.flipped_vertical().flipped_vertical().is_identity());
        let turned = view.rotated_cw().rotated_cw().rotated_cw().rotated_cw();
        assert!(turned.is_identity());
    }

    #[test]
    fn view_turns_compose_over_the_exif_bake() {
        // EXIF 6 bakes a clockwise turn; one view turn back restores it.
        let baked =
            crate::media_transforms::oriented_rgba(image::DynamicImage::ImageRgba8(sample()), 6);
        let view = ViewOrientation::default().rotated_ccw();
        assert_eq!(view.apply(baked), sample());
    }

    #[test]
    fn drags_become_clamped_pixel_rectangles() {
        assert_eq!(
            drag_rect((30.4, 20.0), (-5.0, 2.6), (40, 30)),
            Some(CropRect {
                x: 0,
                y: 3,
                width: 30,
                height: 17
            })
        );
        assert_eq!(drag_rect((5.0, 5.0), (5.2, 9.0), (40, 30)), None);
        assert_eq!(drag_rect((50.0, 5.0), (60.0, 9.0), (40, 30)), None);
    }

    #[test]
    fn source_rect_matches_cropping_the_displayed_pixels() {
        use crate::media_transforms::crop_rgba;
        let source =
            image::RgbaImage::from_fn(5, 4, |x, y| image::Rgba([(y * 5 + x) as u8, 0, 0, 255]));
        let base = ViewOrientation::default();
        for view in [
            base,
            base.rotated_cw(),
            base.rotated_ccw(),
            base.rotated_cw().rotated_cw(),
            base.flipped_horizontal(),
            base.flipped_vertical(),
            base.rotated_cw().flipped_horizontal(),
            base.rotated_ccw().flipped_horizontal(),
        ] {
            let shown = CropRect {
                x: 1,
                y: 0,
                width: 3,
                height: 2,
            };
            let seen = crop_rgba(&view.apply(source.clone()), shown).unwrap();
            let rect = view.source_rect(shown, source.dimensions());
            let written = crop_rgba(&source, rect).unwrap();
            assert_eq!(view.apply(written), seen, "{view:?}");
        }
    }

    #[test]
    fn older_session_records_read_as_upright() {
        let resource: crate::Resource =
            serde_json::from_str(r#"{"Media":{"path":"/a.png","state":{"kind":"image"}}}"#)
                .unwrap();
        let crate::Resource::Media { state, .. } = resource else {
            panic!("media");
        };
        assert_eq!(
            state,
            crate::MediaState::Image {
                page: 0,
                zoom: Default::default(),
                view: Default::default(),
                frame: None,
            }
        );
    }

    #[test]
    fn slideshow_intervals_cycle_through_the_presets() {
        let mut seconds = SLIDESHOW_INTERVALS[0];
        for expected in [5, 10, 1, 3] {
            seconds = next_slideshow_interval(seconds);
            assert_eq!(seconds, expected);
        }
    }

    #[test]
    fn stepping_pauses_and_wraps() {
        let mut transport = Transport::default();
        assert!(transport.playing);
        transport.step(-1, 3);
        assert_eq!((transport.playing, transport.frame), (false, 2));
        transport.step(1, 3);
        assert_eq!(transport.frame, 0);
        transport.step(1, 0);
        assert_eq!(transport.frame, 0);
    }

    #[test]
    fn jumping_pauses_and_clamps() {
        let mut transport = Transport::default();
        transport.jump(9, 3);
        assert_eq!((transport.playing, transport.frame), (false, 2));
        transport.jump(1, 3);
        assert_eq!(transport.frame, 1);
        assert_eq!(transport.paused_frame(), Some(1));
        assert_eq!(Transport::restored(Some(4)).frame, 4);
        assert_eq!(Transport::restored(None), Transport::default());
    }

    #[test]
    fn non_images_are_skipped() {
        let all = ["a.png", "notes.txt", "c.jpg"];
        assert_eq!(step("a.png", &all, FolderStep::Next), Some("c.jpg".into()));
        assert_eq!(
            step("a.png", &all, FolderStep::Previous),
            Some("c.jpg".into())
        );
    }

    #[test]
    fn a_single_image_folder_has_no_neighbor() {
        let all = ["a.png", "notes.txt"];
        assert_eq!(step("a.png", &all, FolderStep::Next), None);
        assert_eq!(step("a.png", &all, FolderStep::Previous), None);
        assert_eq!(step("gone.png", &all, FolderStep::Next), None);
    }
}
