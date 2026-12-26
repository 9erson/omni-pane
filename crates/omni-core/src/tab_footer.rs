//! Pure, GPUI-free per-tab footer metrics and summary formatting.
//!
//! Each tab pane renders a subtle single-line footer derived from
//! [`TabFooterInfo`] without adding a global window status bar.

/// Basic counts computed over UTF-8 editor text.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub struct TextMetrics {
    pub lines: usize,
    pub words: usize,
    pub chars: usize,
    pub bytes: usize,
}

impl TextMetrics {
    /// Compute line, word, character, and byte counts for `text`.
    /// Empty text reports 1 line, 0 words, 0 chars, 0 bytes (matching editors).
    pub fn from_text(text: &str) -> Self {
        // ASCII fast path: one byte pass computes everything. For ASCII text
        // a byte is a char, and the ASCII Unicode `White_Space` set is
        // exactly what `char::is_whitespace` accepts, so the word count is
        // `split_whitespace`'s count and the char count is the byte count.
        // An empty text still reports 1 line.
        if text.is_ascii() {
            let raw = text.as_bytes();
            let mut lines = 1usize;
            let mut words = 0usize;
            let mut in_word = false;
            let mut i = 0usize;
            while i < raw.len() {
                match raw[i] {
                    b'\r' => {
                        lines += 1;
                        in_word = false;
                        // A `\r\n` pair is one break: consume the `\n`.
                        if i + 1 < raw.len() && raw[i + 1] == b'\n' {
                            i += 1;
                        }
                    }
                    b'\n' => {
                        lines += 1;
                        in_word = false;
                    }
                    b' ' | b'\t' | 0x0B | 0x0C => in_word = false,
                    _ => {
                        if !in_word {
                            words += 1;
                            in_word = true;
                        }
                    }
                }
                i += 1;
            }
            return Self {
                lines,
                words,
                chars: raw.len(),
                bytes: raw.len(),
            };
        }
        let bytes = text.len();
        let chars = text.chars().count();
        let words = text.split_whitespace().count();
        let lines = if text.is_empty() {
            1
        } else {
            let mut count = 1usize;
            let raw = text.as_bytes();
            let mut i = 0;
            while i < raw.len() {
                if raw[i] == b'\r' {
                    count += 1;
                    if i + 1 < raw.len() && raw[i + 1] == b'\n' {
                        i += 1;
                    }
                } else if raw[i] == b'\n' {
                    count += 1;
                }
                i += 1;
            }
            count
        };
        Self {
            lines,
            words,
            chars,
            bytes,
        }
    }
}

/// A single selected directory entry as the footer renders it.
///
/// `size` and `kind` are pre-formatted display segments; `None` (or
/// whitespace-only text) means the segment is omitted from the footer line.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct SelectedItemSummary {
    pub name: String,
    /// Pre-formatted size label (`828.8 KB`, `0 B`, or `—` when the
    /// sizing budget was exceeded); `None` while sizing is still in flight.
    pub size: Option<String>,
    /// Pre-formatted kind label (`JS`, `TXT`, `Folder`); `None` when unknown.
    pub kind: Option<String>,
}

impl SelectedItemSummary {
    fn segment(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
}

/// Typed per-tab summary shared by the pane footer and inspector preview card.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TabSummary {
    Editor {
        language: String,
        metrics: TextMetrics,
    },
    Image {
        format: String,
        dimensions: Option<(u32, u32)>,
        frame_count: Option<usize>,
        /// Selected embedded representation's rail label (#434); `None` for
        /// single-representation images so the footer stays quiet.
        representation: Option<String>,
        zoom_label: String,
        file_size: u64,
        has_size: bool,
    },
    Pdf {
        pages: Option<usize>,
        title: Option<String>,
        zoom_label: String,
        file_size: u64,
        has_size: bool,
    },
    Sheet {
        format: String,
        active_sheet: Option<String>,
        rows: Option<usize>,
        cols: Option<usize>,
        file_size: u64,
        has_size: bool,
    },
    Audio {
        format: String,
        duration: Option<String>,
        speed_label: String,
        sample_rate: Option<String>,
    },
    Doc {
        paragraphs: Option<usize>,
        tables: Option<usize>,
        images: Option<usize>,
        /// Word-processor format label (`DOCX`, `ODT`); shown as-is.
        format: String,
        file_size: u64,
        has_size: bool,
    },
    Markdown {
        blocks: usize,
        truncated: bool,
        file_size: u64,
    },
    JsonTree {
        truncated: Option<bool>,
        file_size: u64,
        has_size: bool,
    },
    LargeFile {
        file_size: u64,
        file_type: String,
    },
    Model3d {
        metadata: crate::model3d::Metadata,
        file_size: Option<u64>,
    },
    /// Presentation tab (#634).
    Slides {
        format: String,
        slides: Option<usize>,
        current: usize,
        file_size: u64,
    },
    /// MusicXML score tab (#667).
    Score {
        format: String,
        title: Option<String>,
        parts: usize,
        measures: usize,
        /// The page in view, from one, and how many there are; `None` until
        /// the score is engraved.
        page: Option<(usize, usize)>,
        /// The measure in view with its mark, key, time and tempo.
        position: Option<String>,
        file_size: u64,
    },
    /// Font specimen tab (#636).
    Font {
        family: String,
        format: String,
        glyphs: Option<u16>,
        file_size: u64,
    },
    /// Video container tab (#407): the footer identifies the container
    /// while playback is still unwired.
    Video {
        /// Detected container label (`MP4`, `MOV`, `M4V`, `MKV`, `WebM`).
        container: String,
        file_size: u64,
        has_size: bool,
    },
    Directory {
        path: Option<String>,
        name: String,
        /// Visible item count (files + subfolders, placeholders excluded).
        items: usize,
        /// Visible hidden (dot-prefixed) item count; meaningful only when
        /// `show_hidden` is set.
        hidden: usize,
        /// Whether hidden files are currently shown in the listing.
        show_hidden: bool,
        /// Number of selected entries in the listing.
        selected_count: usize,
        /// Details of the sole selected entry when exactly one is selected.
        selected_item: Option<SelectedItemSummary>,
    },
    Terminal {
        cwd: String,
    },
    Browser {
        url: String,
    },
    Error,
}

/// Concise left/right summary strings rendered inside a tab's footer strip.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct TabFooterInfo {
    pub left: String,
    pub right: String,
}

impl TabFooterInfo {
    pub fn new(left: impl Into<String>, right: impl Into<String>) -> Self {
        Self {
            left: left.into(),
            right: right.into(),
        }
    }

    /// Build a footer for a text/code/scratch editor buffer.
    pub fn for_text(language: &str, text: &str) -> Self {
        Self::for_metrics(language, TextMetrics::from_text(text))
    }

    fn for_metrics(language: &str, m: TextMetrics) -> Self {
        let lang = if language.trim().is_empty() {
            "Plain Text"
        } else {
            language.trim()
        };
        let line_label = if m.lines == 1 { "line" } else { "lines" };
        let word_label = if m.words == 1 { "word" } else { "words" };
        Self::new(
            format!("{} {line_label} · {} {word_label}", m.lines, m.words),
            format!("{lang} · {}", format_bytes(m.bytes as u64)),
        )
    }

    pub fn prepend(&mut self, label: &str) {
        self.left = format!("{label} · {}", self.left);
    }

    pub fn editor(
        language: &str,
        metrics: TextMetrics,
        line: u32,
        column: u32,
        selected: Option<usize>,
    ) -> Self {
        let mut info = Self::for_metrics(language, metrics);
        info.prepend(&format!("Ln {}, Col {}", line + 1, column + 1));
        match selected {
            Some(0) => (),
            Some(count) => info.prepend(&format!("{count} selected")),
            None => info.prepend("Selection"),
        }
        info
    }

    pub fn byte_range(start: u64, end: u64, size: u64) -> String {
        let percent = end
            .saturating_mul(100)
            .checked_div(size)
            .unwrap_or(0)
            .min(100);
        format!("{start}–{end} / {size} bytes · {percent}%")
    }

    pub fn from_summary(summary: &TabSummary) -> Self {
        let mut left_parts: Vec<String> = Vec::new();
        let mut right_parts: Vec<String> = Vec::new();

        match summary {
            TabSummary::Editor { language, metrics } => {
                return Self::for_metrics(language, *metrics);
            }
            TabSummary::Image {
                format,
                dimensions,
                frame_count,
                representation,
                zoom_label,
                file_size,
                has_size,
            } => {
                if let Some((w, h)) = dimensions {
                    left_parts.push(format!("{w} × {h} px"));
                }
                if let Some(label) = representation {
                    left_parts.push(label.clone());
                }
                if let Some(frames) = frame_count
                    && *frames > 1
                {
                    left_parts.push(format!("{frames} frames"));
                }
                left_parts.push(zoom_label.clone());
                right_parts.push(format.clone());
                if *has_size {
                    right_parts.push(format_bytes(*file_size));
                }
                if left_parts.is_empty() {
                    left_parts.push("Image".to_owned());
                }
            }
            TabSummary::Pdf {
                pages,
                zoom_label,
                file_size,
                has_size,
                ..
            } => {
                if let Some(p) = pages {
                    let label = if *p == 1 { "page" } else { "pages" };
                    left_parts.push(format!("{p} {label}"));
                }
                left_parts.push(zoom_label.clone());
                right_parts.push("PDF".to_owned());
                if *has_size {
                    right_parts.push(format_bytes(*file_size));
                }
            }
            TabSummary::Sheet {
                format,
                active_sheet,
                rows,
                cols,
                file_size,
                has_size,
            } => {
                if let Some(sheet) = active_sheet {
                    left_parts.push(sheet.clone());
                }
                if let Some(r) = rows {
                    left_parts.push(format!("{r} rows"));
                }
                if let Some(c) = cols {
                    left_parts.push(format!("{c} cols"));
                }
                if left_parts.is_empty() {
                    left_parts.push("Sheet".to_owned());
                }
                right_parts.push(format.clone());
                if *has_size {
                    right_parts.push(format_bytes(*file_size));
                }
            }
            TabSummary::Audio {
                format,
                duration,
                speed_label,
                sample_rate,
            } => {
                if let Some(d) = duration {
                    left_parts.push(d.clone());
                }
                left_parts.push(speed_label.clone());
                right_parts.push(format.clone());
                if let Some(sr) = sample_rate {
                    right_parts.push(sr.clone());
                }
            }
            TabSummary::Doc {
                paragraphs,
                tables,
                images,
                format,
                file_size,
                has_size,
            } => {
                if let Some(p) = paragraphs {
                    left_parts.push(format!("{p} paragraphs"));
                }
                if let Some(t) = tables
                    && *t > 0
                {
                    left_parts.push(format!("{t} tables"));
                }
                if let Some(i) = images
                    && *i > 0
                {
                    left_parts.push(format!("{i} images"));
                }
                if left_parts.is_empty() {
                    left_parts.push(format.clone());
                }
                right_parts.push(format.clone());
                if *has_size {
                    right_parts.push(format_bytes(*file_size));
                }
            }
            TabSummary::Markdown {
                blocks,
                truncated,
                file_size,
            } => {
                if *truncated {
                    left_parts.push("Truncated".to_owned());
                }
                left_parts.push(format!("{blocks} blocks"));
                right_parts.push("Markdown".to_owned());
                right_parts.push(format_bytes(*file_size));
            }
            TabSummary::JsonTree {
                truncated,
                file_size,
                has_size,
            } => {
                if *truncated == Some(true) {
                    left_parts.push("Truncated".to_owned());
                } else {
                    left_parts.push(
                        if truncated.is_some() {
                            "Root"
                        } else {
                            "Loading…"
                        }
                        .to_owned(),
                    );
                }
                right_parts.push("JSON Tree".to_owned());
                if *has_size {
                    right_parts.push(format_bytes(*file_size));
                }
            }
            TabSummary::LargeFile {
                file_size,
                file_type,
            } => {
                left_parts.push(format_bytes(*file_size));
                left_parts.push(file_type.clone());
                right_parts.push("Large File".to_owned());
            }
            TabSummary::Model3d {
                metadata,
                file_size,
            } => {
                left_parts.push(metadata.summary());
                right_parts.push(metadata.format.into());
                if let Some(size) = file_size {
                    right_parts.push(format_bytes(*size));
                }
            }
            TabSummary::Slides {
                format,
                slides,
                current,
                file_size,
            } => {
                if let Some(count) = slides.filter(|count| *count > 0) {
                    left_parts.push(format!("Slide {} of {count}", current + 1));
                }
                right_parts.push(format.clone());
                right_parts.push(format_bytes(*file_size));
            }
            TabSummary::Score {
                format,
                title: _,
                parts,
                measures,
                page,
                position,
                file_size,
            } => {
                let count = |n: usize, one: &str| match n {
                    1 => format!("1 {one}"),
                    n => format!("{n} {one}s"),
                };
                if let Some((page, pages)) = page {
                    left_parts.push(format!("Page {page}/{pages}"));
                    left_parts.extend(position.clone());
                } else if *measures > 0 {
                    left_parts.push(count(*parts, "part"));
                    left_parts.push(count(*measures, "measure"));
                } else {
                    left_parts.push("No music".into());
                }
                right_parts.push(format.clone());
                right_parts.push(format_bytes(*file_size));
            }
            TabSummary::Font {
                family,
                format,
                glyphs,
                file_size,
            } => {
                if !family.is_empty() {
                    left_parts.push(family.clone());
                }
                if let Some(glyphs) = glyphs {
                    left_parts.push(format!("{glyphs} glyphs"));
                }
                right_parts.push(format.clone());
                right_parts.push(format_bytes(*file_size));
            }
            TabSummary::Video {
                container,
                file_size,
                has_size,
            } => {
                left_parts.push(container.clone());
                right_parts.push("Video".to_owned());
                if *has_size {
                    right_parts.push(format_bytes(*file_size));
                }
            }
            TabSummary::Directory {
                path,
                name: _,
                items,
                hidden,
                show_hidden,
                selected_count,
                selected_item,
            } => {
                // A blank or missing sole-selected name is invalid: fall
                // through to the counts form instead of an empty segment.
                if *selected_count == 1
                    && let Some(item) = selected_item
                    && !item.name.trim().is_empty()
                {
                    let mut segments = vec![item.name.trim().to_owned()];
                    if let Some(size) = SelectedItemSummary::segment(&item.size) {
                        segments.push(size.to_owned());
                    }
                    if let Some(kind) = SelectedItemSummary::segment(&item.kind) {
                        segments.push(kind.to_owned());
                    }
                    left_parts.push(segments.join(" · "));
                } else if *selected_count > 0 {
                    // Hidden is a listing-level count and comes before the
                    // selected count per the spec's fixed order.
                    let item_label = if *items == 1 { "item" } else { "items" };
                    let mut counts = format!("{items} {item_label}");
                    if *show_hidden {
                        counts.push_str(&format!(", {hidden} hidden"));
                    }
                    counts.push_str(&format!(", {selected_count} selected"));
                    left_parts.push(counts);
                } else {
                    let item_label = if *items == 1 { "item" } else { "items" };
                    let mut counts = format!("{items} {item_label}");
                    if *show_hidden {
                        counts.push_str(&format!(", {hidden} hidden"));
                    }
                    left_parts.push(counts);
                }
                if let Some(p) = path {
                    right_parts.push(p.clone());
                } else {
                    right_parts.push("Directory".to_owned());
                }
            }
            TabSummary::Terminal { cwd } => {
                if cwd.is_empty() {
                    left_parts.push("Terminal".to_owned());
                } else {
                    left_parts.push(cwd.clone());
                }
                right_parts.push("Terminal".to_owned());
            }
            TabSummary::Browser { url } => {
                if url.is_empty() {
                    left_parts.push("Browser".to_owned());
                } else {
                    left_parts.push(url.clone());
                }
                right_parts.push("Browser".to_owned());
            }
            TabSummary::Error => {
                return Self::new("Error", "Unavailable");
            }
        }

        Self::new(left_parts.join(" · "), right_parts.join(" · "))
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Verbose human-readable byte size with exact byte count for inspector rows.
pub fn format_bytes_verbose(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB ({bytes} bytes)", b / GB)
    } else if b >= MB {
        format!("{:.2} MB ({bytes} bytes)", b / MB)
    } else if b >= KB {
        format!("{:.1} KB ({bytes} bytes)", b / KB)
    } else {
        format!("{bytes} bytes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The original three-pass implementation, kept for the differential
    /// check against the ASCII fast path.
    fn legacy_metrics(text: &str) -> TextMetrics {
        let bytes = text.len();
        let chars = text.chars().count();
        let words = text.split_whitespace().count();
        let lines = if text.is_empty() {
            1
        } else {
            let mut count = 1usize;
            let raw = text.as_bytes();
            let mut i = 0;
            while i < raw.len() {
                if raw[i] == b'\r' {
                    count += 1;
                    if i + 1 < raw.len() && raw[i + 1] == b'\n' {
                        i += 1;
                    }
                } else if raw[i] == b'\n' {
                    count += 1;
                }
                i += 1;
            }
            count
        };
        TextMetrics {
            lines,
            words,
            chars,
            bytes,
        }
    }

    #[test]
    fn ascii_fast_path_matches_the_legacy_metrics() {
        let corpus = [
            "",
            "hello world",
            "a\r\nb\nc\rd",
            "  spaced\tout\u{0B}text\u{0C}here  ",
            "one",
            "\n",
            "\r\n\r\n",
            "word word\tword\n\nword",
            "trailing space ",
            " leading\n",
            "a\r\rb",
        ];
        for text in corpus {
            assert!(text.is_ascii(), "corpus entry must take the fast path");
            assert_eq!(
                TextMetrics::from_text(text),
                legacy_metrics(text),
                "fast path mismatch: {text:?}"
            );
        }
    }

    #[test]
    fn unicode_fallback_matches_the_legacy_metrics() {
        for text in ["café résumé\n🚀", "日本語 テキスト\r\n次"] {
            assert!(!text.is_ascii(), "corpus entry must take the fallback");
            assert_eq!(
                TextMetrics::from_text(text),
                legacy_metrics(text),
                "fallback mismatch: {text:?}"
            );
        }
    }

    #[test]
    fn scores_show_their_position_or_their_size() {
        let footer = |parts, measures, page, position: Option<&str>| {
            TabFooterInfo::from_summary(&TabSummary::Score {
                format: "MXL".into(),
                title: Some("Hymn".into()),
                parts,
                measures,
                page,
                position: position.map(str::to_owned),
                file_size: 2048,
            })
        };
        assert_eq!(
            footer(4, 1, None, None),
            TabFooterInfo::new("4 parts · 1 measure", "MXL · 2.0 KB")
        );
        let position = Some("m. 12 · Rehearsal B · F major · 4/4");
        assert_eq!(
            footer(1, 40, Some((2, 9)), position).left,
            "Page 2/9 · m. 12 · Rehearsal B · F major · 4/4"
        );
        assert_eq!(footer(1, 40, Some((1, 9)), None).left, "Page 1/9");
        assert_eq!(footer(0, 0, None, None).left, "No music");
    }

    #[test]
    fn text_metrics_handles_empty_unicode_and_crlf() {
        assert_eq!(
            TextMetrics::from_text(""),
            TextMetrics {
                lines: 1,
                words: 0,
                chars: 0,
                bytes: 0,
            }
        );
        assert_eq!(
            TextMetrics::from_text("hello world"),
            TextMetrics {
                lines: 1,
                words: 2,
                chars: 11,
                bytes: 11,
            }
        );
        assert_eq!(
            TextMetrics::from_text("a\r\nb\nc\rd"),
            TextMetrics {
                lines: 4,
                words: 4,
                chars: 8,
                bytes: 8,
            }
        );
        let uni = TextMetrics::from_text("café résumé\n🚀");
        assert_eq!(uni.lines, 2);
        assert_eq!(uni.words, 3);
        assert!(uni.bytes > uni.chars);
    }

    #[test]
    fn footer_tracks_edits_history_and_reload() {
        let mut buffer = crate::buffers::Buffer::new(String::new(), String::new(), true);
        buffer.apply_edit("a\nb".into());
        let info = TabFooterInfo::editor("Rust", buffer.metrics(), 1, 0, Some(2));
        assert_eq!(info.left, "2 selected · Ln 2, Col 1 · 2 lines · 2 words");
        buffer.undo();
        assert_eq!(buffer.metrics().words, 0);
        buffer.redo();
        assert_eq!(buffer.metrics().words, 2);
        buffer.apply_reload("disk");
        assert_eq!(buffer.metrics(), TextMetrics::from_text("disk"));
    }

    #[test]
    fn page_progress_handles_empty_and_final_page() {
        assert_eq!(TabFooterInfo::byte_range(0, 0, 0), "0–0 / 0 bytes · 0%");
        assert_eq!(
            TabFooterInfo::byte_range(64, 90, 90),
            "64–90 / 90 bytes · 100%"
        );
    }

    #[test]
    fn video_summary_footer_identifies_the_container() {
        let info = TabFooterInfo::from_summary(&TabSummary::Video {
            container: "MP4".into(),
            file_size: 2048,
            has_size: true,
        });
        assert_eq!(info.left, "MP4");
        assert_eq!(info.right, "Video · 2.0 KB");

        let unknown = TabFooterInfo::from_summary(&TabSummary::Video {
            container: "MKV".into(),
            file_size: 0,
            has_size: false,
        });
        assert_eq!(unknown.left, "MKV");
        assert_eq!(unknown.right, "Video");
    }

    #[test]
    fn footer_for_text_uses_singular_and_plural_labels() {
        let one = TabFooterInfo::for_text("Rust", "hello");
        assert_eq!(one.left, "1 line · 1 word");
        assert_eq!(one.right, "Rust · 5 B");

        let many = TabFooterInfo::for_text("", "one two\nthree");
        assert_eq!(many.left, "2 lines · 3 words");
        assert_eq!(many.right, "Plain Text · 13 B");
    }

    #[test]
    fn footer_from_summary_covers_supported_kinds() {
        let img = TabFooterInfo::from_summary(&TabSummary::Image {
            format: "JPEG".into(),
            dimensions: Some((1920, 1080)),
            frame_count: None,
            representation: None,
            zoom_label: "50% (Fit)".into(),
            file_size: 2_516_582,
            has_size: true,
        });
        assert_eq!(img.left, "1920 × 1080 px · 50% (Fit)");
        assert_eq!(img.right, "JPEG · 2.40 MB");

        let animated = TabFooterInfo::from_summary(&TabSummary::Image {
            format: "GIF".into(),
            dimensions: Some((320, 240)),
            frame_count: Some(24),
            representation: None,
            zoom_label: "100% (1:1)".into(),
            file_size: 102_400,
            has_size: true,
        });
        assert_eq!(animated.left, "320 × 240 px · 24 frames · 100% (1:1)");
        assert_eq!(animated.right, "GIF · 100.0 KB");

        // Static 1-frame GIF/WebP omits the frame count from the footer.
        let static_gif = TabFooterInfo::from_summary(&TabSummary::Image {
            format: "GIF".into(),
            dimensions: Some((320, 240)),
            frame_count: Some(1),
            representation: None,
            zoom_label: "100% (1:1)".into(),
            file_size: 4096,
            has_size: true,
        });
        assert_eq!(static_gif.left, "320 × 240 px · 100% (1:1)");

        // #434: the selected representation's label rides the footer between
        // the dimensions and the zoom, and single-representation images
        // (representation: None) stay quiet.
        let icon = TabFooterInfo::from_summary(&TabSummary::Image {
            format: "ICNS".into(),
            dimensions: Some((256, 256)),
            frame_count: None,
            representation: Some("256 × 256 · 32-bit".into()),
            zoom_label: "100% (1:1)".into(),
            file_size: 65_536,
            has_size: true,
        });
        assert_eq!(icon.left, "256 × 256 px · 256 × 256 · 32-bit · 100% (1:1)");
        assert_eq!(icon.right, "ICNS · 64.0 KB");

        let sheet = TabFooterInfo::from_summary(&TabSummary::Sheet {
            format: "CSV".into(),
            active_sheet: Some("sales".into()),
            rows: Some(42),
            cols: Some(5),
            file_size: 1536,
            has_size: true,
        });
        assert_eq!(sheet.left, "sales · 42 rows · 5 cols");
        assert_eq!(sheet.right, "CSV · 1.5 KB");

        let doc = TabFooterInfo::from_summary(&TabSummary::Doc {
            paragraphs: Some(12),
            tables: Some(2),
            images: Some(0),
            format: "DOCX".into(),
            file_size: 4096,
            has_size: true,
        });
        assert_eq!(doc.left, "12 paragraphs · 2 tables");
        assert_eq!(doc.right, "DOCX · 4.0 KB");

        // #402: ODT tabs share the doc summary shape with their own label.
        let odt = TabFooterInfo::from_summary(&TabSummary::Doc {
            paragraphs: Some(3),
            tables: Some(0),
            images: Some(0),
            format: "ODT".into(),
            file_size: 8192,
            has_size: true,
        });
        assert_eq!(odt.left, "3 paragraphs");
        assert_eq!(odt.right, "ODT · 8.0 KB");

        let err = TabFooterInfo::from_summary(&TabSummary::Error);
        assert_eq!(err.left, "Error");
        assert_eq!(err.right, "Unavailable");
    }

    #[test]
    fn footer_directory_counts_singular_plural_and_hidden() {
        let summary = |items, hidden, show_hidden| TabSummary::Directory {
            path: Some("/tmp/src".into()),
            name: "src".into(),
            items,
            hidden,
            show_hidden,
            selected_count: 0,
            selected_item: None,
        };
        assert_eq!(
            TabFooterInfo::from_summary(&summary(0, 0, false)).left,
            "0 items"
        );
        assert_eq!(
            TabFooterInfo::from_summary(&summary(1, 0, false)).left,
            "1 item"
        );
        assert_eq!(
            TabFooterInfo::from_summary(&summary(5, 0, false)).left,
            "5 items"
        );
        // When hidden files are shown the count is always appended, even 0.
        assert_eq!(
            TabFooterInfo::from_summary(&summary(0, 0, true)).left,
            "0 items, 0 hidden"
        );
        assert_eq!(
            TabFooterInfo::from_summary(&summary(1, 1, true)).left,
            "1 item, 1 hidden"
        );
        assert_eq!(
            TabFooterInfo::from_summary(&summary(5, 0, true)).left,
            "5 items, 0 hidden"
        );
    }

    #[test]
    fn footer_directory_path_on_right_with_directory_fallback() {
        let with_path = TabFooterInfo::from_summary(&TabSummary::Directory {
            path: Some("/tmp/src".into()),
            name: "src".into(),
            items: 12,
            hidden: 3,
            show_hidden: true,
            selected_count: 0,
            selected_item: None,
        });
        assert_eq!(with_path.left, "12 items, 3 hidden");
        assert_eq!(with_path.right, "/tmp/src");

        let no_path = TabFooterInfo::from_summary(&TabSummary::Directory {
            path: None,
            name: String::new(),
            items: 0,
            hidden: 0,
            show_hidden: false,
            selected_count: 0,
            selected_item: None,
        });
        assert_eq!(no_path.left, "0 items");
        assert_eq!(no_path.right, "Directory");
    }

    #[test]
    fn footer_directory_single_selection_joins_segments_with_middle_dots() {
        let footer = |name: &str, size: Option<&str>, kind: Option<&str>| {
            TabFooterInfo::from_summary(&TabSummary::Directory {
                path: Some("/tmp/src".into()),
                name: "src".into(),
                items: 48,
                hidden: 0,
                show_hidden: false,
                selected_count: 1,
                selected_item: Some(SelectedItemSummary {
                    name: name.into(),
                    size: size.map(Into::into),
                    kind: kind.map(Into::into),
                }),
            })
            .left
        };

        assert_eq!(
            footer("App.js", Some("828.8 KB"), Some("JS")),
            "App.js · 828.8 KB · JS"
        );
        assert_eq!(
            footer("empty.txt", Some("0 B"), Some("TXT")),
            "empty.txt · 0 B · TXT"
        );
        assert_eq!(
            footer("Makefile", Some("1.2 KB"), Some("Text")),
            "Makefile · 1.2 KB · Text"
        );
        // Sizing still in flight: size omitted without dangling separator.
        assert_eq!(footer("docs", None, Some("Folder")), "docs · Folder");
        // Computed size present.
        assert_eq!(
            footer("docs", Some("1.24 MB"), Some("Folder")),
            "docs · 1.24 MB · Folder"
        );
        // Budget exceeded em dash preserved.
        assert_eq!(
            footer("docs", Some("—"), Some("Folder")),
            "docs · — · Folder"
        );
    }

    #[test]
    fn footer_directory_selection_omits_whitespace_only_segments() {
        let footer = |size: Option<&str>, kind: Option<&str>| {
            TabFooterInfo::from_summary(&TabSummary::Directory {
                path: None,
                name: "src".into(),
                items: 3,
                hidden: 0,
                show_hidden: false,
                selected_count: 1,
                selected_item: Some(SelectedItemSummary {
                    name: "App.js".into(),
                    size: size.map(Into::into),
                    kind: kind.map(Into::into),
                }),
            })
            .left
        };

        assert_eq!(footer(Some("   "), Some("JS")), "App.js · JS");
        assert_eq!(footer(Some("828.8 KB"), Some("  ")), "App.js · 828.8 KB");
        assert_eq!(footer(Some(" "), Some("")), "App.js");
    }

    #[test]
    fn footer_directory_multi_selection_shows_items_and_selected_counts() {
        let footer = |items, selected_count, hidden, show_hidden| {
            TabFooterInfo::from_summary(&TabSummary::Directory {
                path: Some("/tmp/src".into()),
                name: "src".into(),
                items,
                hidden,
                show_hidden,
                selected_count,
                selected_item: Some(SelectedItemSummary {
                    name: "App.js".into(),
                    size: Some("828.8 KB".into()),
                    kind: Some("JS".into()),
                }),
            })
            .left
        };
        assert_eq!(footer(48, 3, 0, false), "48 items, 3 selected");
        assert_eq!(footer(12, 3, 0, false), "12 items, 3 selected");
        assert_eq!(footer(1, 2, 0, false), "1 item, 2 selected");
        // Hidden segment appended only while hidden files are shown; it is a
        // listing-level count, not a per-selection one.
        assert_eq!(footer(48, 3, 2, true), "48 items, 2 hidden, 3 selected");
    }

    #[test]
    fn footer_directory_transitions_0_1_multi_and_back_update_smoothly() {
        // #330: the left line must move between the three formats with no
        // stale text as the selection shrinks and clears.
        let left = |selected_count: usize, show_hidden: bool| {
            TabFooterInfo::from_summary(&TabSummary::Directory {
                path: Some("/tmp/src".into()),
                name: "src".into(),
                items: 48,
                hidden: 4,
                show_hidden,
                selected_count,
                selected_item: if selected_count == 1 {
                    Some(SelectedItemSummary {
                        name: "App.js".into(),
                        size: Some("828.8 KB".into()),
                        kind: Some("JS".into()),
                    })
                } else {
                    None
                },
            })
            .left
        };
        assert_eq!(left(0, false), "48 items");
        assert_eq!(left(1, false), "App.js · 828.8 KB · JS");
        assert_eq!(left(2, false), "48 items, 2 selected");
        assert_eq!(left(5, false), "48 items, 5 selected");
        assert_eq!(left(1, false), "App.js · 828.8 KB · JS");
        assert_eq!(left(0, false), "48 items");
        // Hidden variant tracks the same transitions.
        assert_eq!(left(0, true), "48 items, 4 hidden");
        assert_eq!(left(1, true), "App.js · 828.8 KB · JS");
        assert_eq!(left(3, true), "48 items, 4 hidden, 3 selected");
    }

    #[test]
    fn footer_directory_no_selection_delegates_to_item_counts() {
        let footer = |items, hidden, show_hidden| {
            TabFooterInfo::from_summary(&TabSummary::Directory {
                path: Some("/tmp/src".into()),
                name: "src".into(),
                items,
                hidden,
                show_hidden,
                selected_count: 0,
                selected_item: None,
            })
            .left
        };

        assert_eq!(footer(0, 0, false), "0 items");
        assert_eq!(footer(1, 0, false), "1 item");
        assert_eq!(footer(48, 0, false), "48 items");
        assert_eq!(footer(48, 5, true), "48 items, 5 hidden");
    }

    #[test]
    fn footer_directory_single_selection_with_blank_or_missing_name_falls_back_to_counts() {
        // (a) count 1 with no item details at all.
        let missing = TabFooterInfo::from_summary(&TabSummary::Directory {
            path: Some("/tmp/src".into()),
            name: "src".into(),
            items: 12,
            hidden: 2,
            show_hidden: true,
            selected_count: 1,
            selected_item: None,
        });
        assert_eq!(missing.left, "12 items, 2 hidden, 1 selected");
        // (b) a blank name yields the counts form, never an empty segment.
        let footer = |name: &str| {
            TabFooterInfo::from_summary(&TabSummary::Directory {
                path: None,
                name: "src".into(),
                items: 8,
                hidden: 0,
                show_hidden: false,
                selected_count: 1,
                selected_item: Some(SelectedItemSummary {
                    name: name.into(),
                    size: Some("828.8 KB".into()),
                    kind: Some("JS".into()),
                }),
            })
            .left
        };
        assert_eq!(footer(""), "8 items, 1 selected");
        assert_eq!(footer("   "), "8 items, 1 selected");
    }

    #[test]
    fn format_bytes_verbose_matches_inspector_format() {
        assert_eq!(format_bytes_verbose(512), "512 bytes");
        assert_eq!(format_bytes_verbose(1024), "1.0 KB (1024 bytes)");
        assert_eq!(format_bytes_verbose(1536), "1.5 KB (1536 bytes)");
        assert_eq!(
            format_bytes_verbose(5 * 1024 * 1024),
            "5.00 MB (5242880 bytes)"
        );
        const GB_BYTES: u64 = 3 * 1024 * 1024 * 1024;
        assert_eq!(format_bytes_verbose(GB_BYTES), "3.00 GB (3221225472 bytes)");
    }
}
