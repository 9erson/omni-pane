//! Central Conversion Registry (#622): GPUI-free single source of truth for
//! supported formats, operations, declarative option schemas, Tier 1/2/3 engine
//! routing, dynamic fidelity disclosures, and collision-free sibling preview
//! naming.

pub(crate) mod batch;
pub mod exec;
mod pdf_routes;
#[cfg(test)]
mod raster_tests;
pub(crate) mod routes;
pub mod schema;
mod viewer_routes;
pub use pdf_routes::PdfExportKind;

pub use batch::{
    BatchItem, BatchPlan, BatchRequest, BatchSource, ItemPlan, OutputPolicy, batch_applicable,
    batch_targets, claim_free, plan_batch, plan_batch_with_engine,
};
pub use schema::{
    OptionField, OptionKind, OptionSchema, OptionValue, OptionValues, Secret, ValidationError,
    VisibilityCondition, parse_color_hex, parse_page_range, validate_options, validate_options_for,
};

use crate::audio_edit::convert::Target as AudioTarget;
use crate::export::Export;
use crate::tools::{Detection, ToolCapabilities, ToolId};
use crate::vector_convert::VectorOp;
use std::path::{Path, PathBuf};

/// Coarse category grouping for formats in the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FormatCategory {
    Image,
    Video,
    Audio,
    Document,
    Spreadsheet,
    Presentation,
    Ebook,
    Archive,
    Vector,
    Font,
    Cad3d,
    DataText,
    Web,
}

impl FormatCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Document => "Document",
            Self::Spreadsheet => "Spreadsheet",
            Self::Presentation => "Presentation",
            Self::Ebook => "Ebook",
            Self::Archive => "Archive",
            Self::Vector => "Vector",
            Self::Font => "Font",
            Self::Cad3d => "3D / CAD",
            Self::DataText => "Text / Data",
            Self::Web => "Web",
        }
    }
}

/// Canonical format identifier across the Conversion Registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FormatId {
    // Images
    Png,
    Jpeg,
    WebP,
    Bmp,
    Tiff,
    Gif,
    Heic,
    Heif,
    Avif,
    Ico,
    Icns,
    Jpeg2000,
    // Vector
    Svg,
    Eps,
    Ps,
    Ai,
    Wmf,
    Emf,
    // 2D CAD and 3D meshes (#646)
    Dxf,
    Dwg,
    Obj,
    Stl,
    Ply,
    Glb,
    Gltf,
    Usdz,
    // Presentations (#634)
    Pptx,
    Ppsx,
    Ppt,
    Odp,
    Key,
    // Fonts (#636)
    Ttf,
    Otf,
    Ttc,
    Woff,
    Woff2,
    Eot,
    // Audio
    Wav,
    Flac,
    Mp3,
    M4a,
    Aac,
    Opus,
    Ogg,
    Aiff,
    Caf,
    Alac,
    M4r,
    Wma,
    Ac3,
    Amr,
    // Text / Config / Markup / Web
    Markdown,
    Html,
    PlainText,
    Json,
    JsonLines,
    Yaml,
    Toml,
    Csv,
    Tsv,
    Plist,
    Srt,
    Vtt,
    Python,
    Notebook,
    // Documents / Ebooks
    Pdf,
    Docx,
    Odt,
    Rtf,
    Epub,
    Fb2,
    Mobi,
    Azw3,
    Pdb,
    Lrf,
    Cbz,
    Cbr,
    Latex,
    Rst,
    Ods,
    Xlsx,
    // Video
    Mp4,
    Mov,
    M4v,
    Mkv,
    Webm,
    Avi,
    Flv,
    Wmv,
    Mpeg,
    ThreeGp,
    Ts,
    // Archives (#649): the first seven can be written, the rest only read.
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    Rar,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl FormatId {
    pub const ALL: &'static [Self] = &[
        Self::Png,
        Self::Jpeg,
        Self::WebP,
        Self::Bmp,
        Self::Tiff,
        Self::Gif,
        Self::Heic,
        Self::Heif,
        Self::Avif,
        Self::Ico,
        Self::Icns,
        Self::Jpeg2000,
        Self::Svg,
        Self::Eps,
        Self::Ps,
        Self::Ai,
        Self::Wmf,
        Self::Emf,
        Self::Dxf,
        Self::Dwg,
        Self::Obj,
        Self::Stl,
        Self::Ply,
        Self::Glb,
        Self::Gltf,
        Self::Usdz,
        Self::Pptx,
        Self::Ppsx,
        Self::Ppt,
        Self::Odp,
        Self::Key,
        Self::Ttf,
        Self::Otf,
        Self::Ttc,
        Self::Woff,
        Self::Woff2,
        Self::Eot,
        Self::Wav,
        Self::Flac,
        Self::Mp3,
        Self::M4a,
        Self::Aac,
        Self::Opus,
        Self::Ogg,
        Self::Aiff,
        Self::Caf,
        Self::Alac,
        Self::M4r,
        Self::Wma,
        Self::Ac3,
        Self::Amr,
        Self::Markdown,
        Self::Html,
        Self::PlainText,
        Self::Json,
        Self::JsonLines,
        Self::Yaml,
        Self::Toml,
        Self::Csv,
        Self::Tsv,
        Self::Plist,
        Self::Srt,
        Self::Vtt,
        Self::Python,
        Self::Notebook,
        Self::Pdf,
        Self::Docx,
        Self::Odt,
        Self::Rtf,
        Self::Epub,
        Self::Fb2,
        Self::Mobi,
        Self::Azw3,
        Self::Pdb,
        Self::Lrf,
        Self::Cbz,
        Self::Cbr,
        Self::Latex,
        Self::Rst,
        Self::Ods,
        Self::Xlsx,
        Self::Mp4,
        Self::Mov,
        Self::M4v,
        Self::Mkv,
        Self::Webm,
        Self::Avi,
        Self::Flv,
        Self::Wmv,
        Self::Mpeg,
        Self::ThreeGp,
        Self::Ts,
        Self::Zip,
        Self::SevenZ,
        Self::Tar,
        Self::TarGz,
        Self::TarBz2,
        Self::TarXz,
        Self::TarZst,
        Self::Rar,
        Self::Gzip,
        Self::Bzip2,
        Self::Xz,
        Self::Zstd,
    ];

    pub fn category(self) -> FormatCategory {
        match self {
            Self::Png
            | Self::Jpeg
            | Self::WebP
            | Self::Bmp
            | Self::Tiff
            | Self::Gif
            | Self::Heic
            | Self::Heif
            | Self::Avif
            | Self::Ico
            | Self::Icns
            | Self::Jpeg2000 => FormatCategory::Image,
            Self::Svg | Self::Eps | Self::Ps | Self::Ai | Self::Wmf | Self::Emf => {
                FormatCategory::Vector
            }
            Self::Dxf
            | Self::Dwg
            | Self::Obj
            | Self::Stl
            | Self::Ply
            | Self::Glb
            | Self::Gltf
            | Self::Usdz => FormatCategory::Cad3d,
            Self::Pptx | Self::Ppsx | Self::Ppt | Self::Odp | Self::Key => {
                FormatCategory::Presentation
            }
            Self::Ttf | Self::Otf | Self::Ttc | Self::Woff | Self::Woff2 | Self::Eot => {
                FormatCategory::Font
            }
            Self::Wav
            | Self::Flac
            | Self::Mp3
            | Self::M4a
            | Self::Aac
            | Self::Opus
            | Self::Ogg
            | Self::Aiff
            | Self::Caf
            | Self::Alac
            | Self::M4r
            | Self::Wma
            | Self::Ac3
            | Self::Amr => FormatCategory::Audio,
            Self::Html => FormatCategory::Web,
            Self::Markdown
            | Self::PlainText
            | Self::Json
            | Self::JsonLines
            | Self::Yaml
            | Self::Toml
            | Self::Csv
            | Self::Tsv
            | Self::Plist
            | Self::Srt
            | Self::Vtt
            | Self::Python
            | Self::Notebook => FormatCategory::DataText,
            Self::Pdf | Self::Docx | Self::Odt | Self::Rtf => FormatCategory::Document,
            Self::Latex | Self::Rst => FormatCategory::DataText,
            Self::Ods | Self::Xlsx => FormatCategory::Spreadsheet,
            Self::Epub
            | Self::Fb2
            | Self::Mobi
            | Self::Azw3
            | Self::Pdb
            | Self::Lrf
            | Self::Cbz
            | Self::Cbr => FormatCategory::Ebook,
            Self::Mp4
            | Self::Mov
            | Self::M4v
            | Self::Mkv
            | Self::Webm
            | Self::Avi
            | Self::Flv
            | Self::Wmv
            | Self::Mpeg
            | Self::ThreeGp
            | Self::Ts => FormatCategory::Video,
            Self::Zip
            | Self::SevenZ
            | Self::Tar
            | Self::TarGz
            | Self::TarBz2
            | Self::TarXz
            | Self::TarZst
            | Self::Rar
            | Self::Gzip
            | Self::Bzip2
            | Self::Xz
            | Self::Zstd => FormatCategory::Archive,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::WebP => "WebP",
            Self::Bmp => "BMP",
            Self::Tiff => "TIFF",
            Self::Gif => "GIF",
            Self::Heic => "HEIC",
            Self::Heif => "HEIF",
            Self::Avif => "AVIF",
            Self::Ico => "ICO",
            Self::Icns => "ICNS",
            Self::Jpeg2000 => "JPEG 2000",
            Self::Svg => "SVG",
            Self::Eps => "EPS",
            Self::Ps => "PostScript",
            Self::Ai => "Illustrator",
            Self::Wmf => "WMF",
            Self::Emf => "EMF",
            Self::Dxf => "DXF",
            Self::Dwg => "DWG",
            Self::Obj => "OBJ",
            Self::Stl => "STL",
            Self::Ply => "PLY",
            Self::Glb => "GLB",
            Self::Gltf => "glTF",
            Self::Usdz => "USDZ",
            Self::Pptx => "PPTX",
            Self::Ppsx => "PPSX",
            Self::Ppt => "PPT",
            Self::Odp => "ODP",
            Self::Key => "Keynote",
            Self::Ttf => "TTF",
            Self::Otf => "OTF",
            Self::Ttc => "TTC",
            Self::Woff => "WOFF",
            Self::Woff2 => "WOFF2",
            Self::Eot => "EOT",
            Self::Wav => "WAV",
            Self::Flac => "FLAC",
            Self::Mp3 => "MP3",
            Self::M4a => "M4A",
            Self::Aac => "AAC",
            Self::Opus => "Opus",
            Self::Ogg => "OGG",
            Self::Aiff => "AIFF",
            Self::Caf => "CAF",
            Self::Alac => "ALAC",
            Self::M4r => "M4R Ringtone",
            Self::Wma => "WMA",
            Self::Ac3 => "AC3",
            Self::Amr => "AMR",
            Self::Markdown => "Markdown",
            Self::Html => "HTML",
            Self::PlainText => "Plain Text",
            Self::Json => "JSON",
            Self::JsonLines => "JSON Lines",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::Plist => "Plist",
            Self::Srt => "SRT",
            Self::Vtt => "VTT",
            Self::Python => "Python",
            Self::Notebook => "Jupyter Notebook",
            Self::Pdf => "PDF",
            Self::Docx => "DOCX",
            Self::Odt => "ODT",
            Self::Rtf => "RTF",
            Self::Epub => "EPUB",
            Self::Fb2 => "FB2",
            Self::Mobi => "MOBI",
            Self::Azw3 => "AZW3",
            Self::Pdb => "PDB",
            Self::Lrf => "LRF",
            Self::Cbz => "CBZ",
            Self::Cbr => "CBR",
            Self::Latex => "LaTeX",
            Self::Rst => "reStructuredText",
            Self::Ods => "ODS",
            Self::Xlsx => "XLSX",
            Self::Mp4 => "MP4",
            Self::Mov => "MOV",
            Self::M4v => "M4V",
            Self::Mkv => "MKV",
            Self::Webm => "WebM",
            Self::Avi => "AVI",
            Self::Flv => "FLV",
            Self::Wmv => "WMV",
            Self::Mpeg => "MPEG",
            Self::ThreeGp => "3GP",
            Self::Ts => "MPEG-TS",
            Self::Zip => "ZIP",
            Self::SevenZ => "7Z",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::TarBz2 => "TAR.BZ2",
            Self::TarXz => "TAR.XZ",
            Self::TarZst => "TAR.ZST",
            Self::Rar => "RAR",
            Self::Gzip => "GZ",
            Self::Bzip2 => "BZ2",
            Self::Xz => "XZ",
            Self::Zstd => "ZST",
        }
    }

    pub fn extension(self) -> &'static str {
        self.extensions()[0]
    }

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Png => &["png"],
            Self::Jpeg => &["jpg", "jpeg"],
            Self::WebP => &["webp"],
            Self::Bmp => &["bmp"],
            Self::Tiff => &["tiff", "tif"],
            Self::Gif => &["gif"],
            Self::Heic => &["heic"],
            Self::Heif => &["heif"],
            Self::Avif => &["avif"],
            Self::Ico => &["ico"],
            Self::Icns => &["icns"],
            Self::Jpeg2000 => &["jp2"],
            Self::Svg => &["svg"],
            Self::Eps => &["eps"],
            Self::Ps => &["ps"],
            Self::Ai => &["ai"],
            Self::Wmf => &["wmf"],
            Self::Emf => &["emf"],
            Self::Dxf => &["dxf"],
            Self::Dwg => &["dwg"],
            Self::Obj => &["obj"],
            Self::Stl => &["stl"],
            Self::Ply => &["ply"],
            Self::Glb => &["glb"],
            Self::Gltf => &["gltf"],
            Self::Usdz => &["usdz"],
            Self::Pptx => &["pptx"],
            Self::Ppsx => &["ppsx"],
            Self::Ppt => &["ppt"],
            Self::Odp => &["odp"],
            Self::Key => &["key"],
            Self::Ttf => &["ttf"],
            Self::Otf => &["otf"],
            Self::Ttc => &["ttc"],
            Self::Woff => &["woff"],
            Self::Woff2 => &["woff2"],
            Self::Eot => &["eot"],
            Self::Wav => &["wav"],
            Self::Flac => &["flac"],
            Self::Mp3 => &["mp3"],
            Self::M4a => &["m4a"],
            Self::Aac => &["aac"],
            Self::Opus => &["opus"],
            Self::Ogg => &["ogg"],
            Self::Aiff => &["aiff", "aif"],
            Self::Caf => &["caf"],
            // Listed after M4A in `ALL`, so `.m4a` keeps resolving to M4A.
            Self::Alac => &["m4a"],
            Self::M4r => &["m4r"],
            Self::Wma => &["wma"],
            Self::Ac3 => &["ac3"],
            Self::Amr => &["amr"],
            Self::Markdown => &["md", "markdown"],
            Self::Html => &["html", "htm", "xhtml"],
            Self::PlainText => &["txt"],
            Self::Json => &["json"],
            Self::JsonLines => &["jsonl", "ndjson"],
            Self::Yaml => &["yaml", "yml"],
            Self::Toml => &["toml"],
            Self::Csv => &["csv"],
            Self::Tsv => &["tsv"],
            Self::Plist => &["plist"],
            Self::Srt => &["srt"],
            Self::Vtt => &["vtt"],
            Self::Python => &["py"],
            Self::Notebook => &["ipynb"],
            Self::Pdf => &["pdf"],
            Self::Docx => &["docx"],
            Self::Odt => &["odt"],
            Self::Rtf => &["rtf"],
            Self::Epub => &["epub"],
            Self::Fb2 => &["fb2"],
            Self::Mobi => &["mobi"],
            Self::Azw3 => &["azw3"],
            Self::Pdb => &["pdb"],
            Self::Lrf => &["lrf"],
            Self::Cbz => &["cbz"],
            Self::Cbr => &["cbr"],
            Self::Latex => &["tex"],
            Self::Rst => &["rst"],
            Self::Ods => &["ods"],
            Self::Xlsx => &["xlsx", "xlsm", "xls"],
            Self::Mp4 => &["mp4"],
            Self::Mov => &["mov"],
            Self::M4v => &["m4v"],
            Self::Mkv => &["mkv"],
            Self::Webm => &["webm"],
            Self::Avi => &["avi"],
            Self::Flv => &["flv"],
            Self::Wmv => &["wmv"],
            Self::Mpeg => &["mpg", "mpeg"],
            Self::ThreeGp => &["3gp"],
            Self::Ts => &["ts", "m2ts", "mts"],
            Self::Zip => &["zip"],
            Self::SevenZ => &["7z"],
            Self::Tar => &["tar"],
            Self::TarGz => &["tar.gz", "tgz"],
            Self::TarBz2 => &["tar.bz2", "tbz2"],
            Self::TarXz => &["tar.xz", "txz"],
            Self::TarZst => &["tar.zst", "tzst"],
            Self::Rar => &["rar"],
            Self::Gzip => &["gz"],
            Self::Bzip2 => &["bz2"],
            Self::Xz => &["xz"],
            Self::Zstd => &["zst"],
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        let lower = ext.trim_start_matches('.').to_ascii_lowercase();
        // `.ts` is far more often TypeScript than an MPEG transport stream.
        if lower == "ts" {
            return None;
        }
        Self::ALL
            .iter()
            .copied()
            .find(|fmt| fmt.extensions().contains(&lower.as_str()))
    }

    /// Content-first detection with extension fallback.
    pub fn from_path(path: &Path) -> Option<Self> {
        if let Some(label) = crate::viewer::detect_image_format(path) {
            return match label {
                "PNG" => Some(Self::Png),
                "JPEG" => Some(Self::Jpeg),
                "WebP" => Some(Self::WebP),
                "BMP" => Some(Self::Bmp),
                "TIFF" => Some(Self::Tiff),
                "GIF" => Some(Self::Gif),
                "HEIC" => Some(Self::Heic),
                "HEIF" => Some(Self::Heif),
                "AVIF" => Some(Self::Avif),
                "ICO" => Some(Self::Ico),
                "ICNS" => Some(Self::Icns),
                "JP2" => Some(Self::Jpeg2000),
                "SVG" => Some(Self::Svg),
                "DXF" => Some(Self::Dxf),
                "CBZ" => Some(Self::Cbz),
                "CBR" => Some(Self::Cbr),
                _ => None,
            };
        }
        if let Some(format) = crate::archive_convert::compound_format(path) {
            return Some(format);
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        match Self::from_extension(ext) {
            // Modern Illustrator files are PDF documents inside.
            Some(Self::Ai) if starts_like_pdf(path) => Some(Self::Pdf),
            format => format,
        }
    }

    pub fn supports_alpha(self) -> bool {
        matches!(
            self,
            Self::Png
                | Self::WebP
                | Self::Tiff
                | Self::Gif
                | Self::Heic
                | Self::Heif
                | Self::Avif
                | Self::Ico
                | Self::Icns
                | Self::Jpeg2000
                | Self::Svg
        )
    }

    pub fn is_lossy(self) -> bool {
        matches!(
            self,
            Self::Jpeg
                | Self::Heic
                | Self::Heif
                | Self::Avif
                | Self::Jpeg2000
                | Self::Mp3
                | Self::M4a
                | Self::Aac
                | Self::Opus
                | Self::Ogg
                | Self::M4r
                | Self::Wma
                | Self::Ac3
                | Self::Amr
        )
    }

    pub fn is_lossless_audio(self) -> bool {
        matches!(
            self,
            Self::Wav | Self::Flac | Self::Aiff | Self::Caf | Self::Alac
        )
    }
}

/// Operations represented in the Conversion Registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OperationKind {
    Convert,
    Optimize,
    Resize,
    Watermark,
    MergeToPdf,
    ArchiveCreate,
    ArchiveExtract,
    CaptureWebsite,
    Thumbnail,
    ContactSheet,
    MetadataRead,
    MetadataWrite,
    Trim,
    Subtitles,
    /// Pull embedded images out of a PDF (#587).
    ExtractImages,
    /// An archival PDF/A-2b copy (#596).
    ArchivePdf,
}

impl OperationKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Convert => "Convert",
            Self::Optimize => "Optimize / Compress",
            Self::Resize => "Resize",
            Self::Watermark => "Watermark",
            Self::MergeToPdf => "Merge to PDF",
            Self::ArchiveCreate => "Create Archive",
            Self::ArchiveExtract => "Extract Archive",
            Self::CaptureWebsite => "Capture Website",
            Self::Thumbnail => "Thumbnail",
            Self::ContactSheet => "Contact Sheet",
            Self::MetadataRead => "Read Metadata",
            Self::MetadataWrite => "Write Metadata",
            Self::Trim => "Trim",
            Self::Subtitles => "Subtitles",
            Self::ExtractImages => "Extract Images",
            Self::ArchivePdf => "PDF/A-2b",
        }
    }
}

/// Execution tier priority: Tier 1 Built-in -> Tier 2 Native macOS -> Tier 3 Optional CLI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EngineTier {
    BuiltIn,
    NativeMacOS,
    OptionalCli(ToolId),
}

impl EngineTier {
    pub fn rank(self) -> u8 {
        match self {
            Self::BuiltIn => 1,
            Self::NativeMacOS => 2,
            Self::OptionalCli(_) => 3,
        }
    }

    pub fn badge_label(self) -> String {
        match self {
            Self::BuiltIn => "Built-in".into(),
            Self::NativeMacOS => "Native macOS".into(),
            Self::OptionalCli(tool) => tool.name().into(),
        }
    }
}

/// Availability verdict for a route's engine under a given [`ToolCapabilities`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineAvailability {
    Available,
    MissingTool {
        tool: ToolId,
        reason: String,
    },
    BrokenTool {
        tool: ToolId,
        path: PathBuf,
        reason: String,
    },
    MissingEncoder {
        tool: ToolId,
        encoder: &'static str,
        reason: String,
    },
    PlatformUnavailable {
        reason: String,
    },
}

impl EngineAvailability {
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::MissingTool { reason, .. }
            | Self::BrokenTool { reason, .. }
            | Self::MissingEncoder { reason, .. }
            | Self::PlatformUnavailable { reason } => Some(reason.as_str()),
        }
    }
}

/// Metadata describing the source item for dynamic visibility and fidelity notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceInfo {
    pub format: FormatId,
    pub path: Option<PathBuf>,
    pub has_alpha: bool,
    pub is_animated: bool,
    pub page_count: Option<usize>,
    pub dimensions: Option<(u32, u32)>,
    pub is_json_text: bool,
    /// Video length from the container header, when known.
    pub duration_ms: Option<u64>,
    /// Text held by an editor tab, which the file viewers' exports cannot read.
    pub in_editor: bool,
}

impl SourceInfo {
    pub fn new(format: FormatId) -> Self {
        Self {
            format,
            path: None,
            has_alpha: false,
            is_animated: false,
            page_count: None,
            dimensions: None,
            is_json_text: format == FormatId::Json,
            duration_ms: None,
            in_editor: false,
        }
    }

    pub fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn with_alpha(mut self, has_alpha: bool) -> Self {
        self.has_alpha = has_alpha;
        self
    }

    pub fn with_animated(mut self, is_animated: bool) -> Self {
        self.is_animated = is_animated;
        self
    }

    pub fn with_dimensions(mut self, width: u32, height: u32) -> Self {
        self.dimensions = Some((width, height));
        self
    }

    pub fn with_json_text(mut self, is_json: bool) -> Self {
        self.is_json_text = is_json;
        self
    }

    /// Build a [`SourceInfo`] by inspecting the file at `path` lightly.
    pub fn from_path(path: &Path) -> Option<Self> {
        let format = FormatId::from_path(path)?;
        let mut info = Self::new(format).with_path(path);
        if format.category() == FormatCategory::Video {
            info.duration_ms = crate::video_convert::duration_ms(path);
        }
        if format.category() == FormatCategory::Image {
            if path.is_file() {
                info.is_animated =
                    crate::viewer::inspect_image_animation(path).is_some_and(|a| a.is_animated());
                info.dimensions = crate::media_transforms::source_dimensions(path);
                if let Some(native) = crate::media_transforms::probe_native_image_info(path) {
                    info.has_alpha = native.has_alpha.unwrap_or(format.supports_alpha());
                } else {
                    info.has_alpha = format.supports_alpha() && probe_rgba_alpha(path);
                }
            } else {
                info.has_alpha = format.supports_alpha();
            }
        }
        // An SVG canvas is transparent unless its artwork covers it.
        info.has_alpha |= format == FormatId::Svg;
        Some(info)
    }

    /// Extension-only [`SourceInfo`] with zero disk I/O for palette gating.
    pub fn from_path_hint(path: &Path) -> Option<Self> {
        let ext = path.extension().and_then(|e| e.to_str())?;
        let format = match crate::archive_convert::compound_format(path) {
            Some(format) => format,
            None => FormatId::from_extension(ext)?,
        };
        Some(Self::new(format).with_path(path))
    }

    /// Source metadata for an open text editor tab (including unsaved scratchpads).
    pub fn for_editor(path: Option<&Path>, is_json_text: bool) -> Self {
        let format = if is_json_text {
            FormatId::Json
        } else {
            path.and_then(FormatId::from_path)
                .filter(|f| f.category() != FormatCategory::Presentation)
                .unwrap_or(FormatId::PlainText)
        };
        let mut info = Self::new(format).with_json_text(is_json_text);
        info.path = path.map(Path::to_path_buf);
        info.in_editor = true;
        info
    }

    /// Extension-only editor [`SourceInfo`] with zero disk I/O for palette gating.
    pub fn for_editor_hint(path: Option<&Path>, is_json_text: bool) -> Self {
        let format = if is_json_text {
            FormatId::Json
        } else {
            path.and_then(|p| p.extension().and_then(|e| e.to_str()))
                .and_then(FormatId::from_extension)
                .filter(|f| f.category() != FormatCategory::Presentation)
                .unwrap_or(FormatId::PlainText)
        };
        let mut info = Self::new(format).with_json_text(is_json_text);
        info.path = path.map(Path::to_path_buf);
        info.in_editor = true;
        info
    }
}

fn starts_like_pdf(path: &Path) -> bool {
    use std::io::Read as _;
    let mut head = [0; 5];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut head))
        .is_ok_and(|()| &head == b"%PDF-")
}

fn probe_rgba_alpha(path: &Path) -> bool {
    use image::ImageDecoder as _;
    let Ok(reader) = image::ImageReader::open(path).and_then(|r| r.with_guessed_format()) else {
        return false;
    };
    reader
        .into_decoder()
        .is_ok_and(|decoder| decoder.color_type().has_alpha())
}

/// Severity level for a [`FidelityNote`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FidelitySeverity {
    Info,
    Warning,
}

/// Honest disclosure explaining lossy transformations, flattening, or limitations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FidelityNote {
    pub severity: FidelitySeverity,
    pub title: String,
    pub detail: String,
}

/// Execution backend binding for a registered route.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RouteProvider {
    /// A PDF rewrite in process (#577).
    PdfStamp,
    Image {
        target: FormatId,
    },
    TextExport {
        export: Export,
    },
    Audio {
        target: AudioTarget,
    },
    /// Native AVFoundation video operations (#627).
    Video {
        target: FormatId,
    },
    /// CSV/TSV dialect, encoding and ODS output (#645).
    Table {
        target: FormatId,
    },
    /// Document cross-conversion by Pandoc or LibreOffice (#645).
    Office {
        engine: ToolId,
        target: FormatId,
    },
    /// Local FFmpeg video transcode, remux and audio extraction (#638).
    Ffmpeg {
        target: FormatId,
    },
    /// Vector optimize, trace, PDF export and PostScript / metafiles (#630).
    Vector {
        op: VectorOp,
        target: FormatId,
    },
    /// Print through the app's WebKit seam (#595). Runs only on the desktop
    /// app, which owns the web view.
    WebPdf,
    /// Many images as one PDF, or one each ([`crate::images_to_pdf`], #591).
    ImagesToPdf,
    /// Archive repack (#649).
    Archive {
        target: FormatId,
    },
    /// WebKit page screenshot (#633). Built by [`crate::capture::targets`];
    /// no registry route uses it.
    Capture,
    /// Capture Website URL… (#642), built by
    /// [`crate::capture::website::targets`]; no registry route uses it.
    Website,
    /// Thumbnails and contact sheets (#643). Built by
    /// [`crate::thumbnail::targets`]; no registry route uses it.
    Still {
        target: FormatId,
    },
    /// Web-font wrapping, subsetting, outline changes and EOT (#636).
    Font {
        target: FormatId,
    },
    /// E-book creation, e-book exports and comic exports (#635).
    Book {
        target: FormatId,
    },
    /// Presentation exports: built in, or through LibreOffice (#634).
    Slides {
        target: FormatId,
    },
    /// PDF, spreadsheet and Word exports run by the desktop viewers (#625).
    Viewer {
        target: FormatId,
    },
    /// `Convert From PDF` (#581), run by the desktop app.
    PdfExport(PdfExportKind),
    /// Cross-platform PDF compression (#582).
    PdfCompress,
    /// Declared in the registry for honest capability discovery; execution lands in a companion spec.
    PlannedOnly,
}

impl RouteProvider {
    /// Whether a plain background job can run it, as batches and presets do.
    pub fn is_batchable(self) -> bool {
        !matches!(
            self,
            Self::PlannedOnly
                | Self::Viewer { .. }
                | Self::PdfExport(_)
                | Self::WebPdf
                | Self::ImagesToPdf
                | Self::Capture
                | Self::Website
        )
    }
}

/// One declarative conversion route in the registry.
#[derive(Clone, Debug, PartialEq)]
pub struct ConversionRoute {
    pub id: &'static str,
    pub sources: &'static [FormatId],
    pub operation: OperationKind,
    pub target: FormatId,
    pub engine: EngineTier,
    /// For FFmpeg routes, at least one listed encoder must be present.
    pub required_encoders: &'static [&'static str],
    pub schema: OptionSchema,
    pub summary: &'static str,
    pub provider: RouteProvider,
}

impl ConversionRoute {
    pub fn supports_source(&self, source: &SourceInfo) -> bool {
        if source.in_editor && matches!(self.provider, RouteProvider::Viewer { .. }) {
            return false;
        }
        if self.sources.contains(&source.format) {
            return true;
        }
        // JSON-sniffed scratchpads and text files unlock JSON routes.
        source.is_json_text && self.sources.contains(&FormatId::Json)
    }

    pub fn availability(&self, caps: &ToolCapabilities, native_macos: bool) -> EngineAvailability {
        match self.engine {
            EngineTier::BuiltIn => EngineAvailability::Available,
            EngineTier::NativeMacOS => {
                if native_macos {
                    EngineAvailability::Available
                } else {
                    EngineAvailability::PlatformUnavailable {
                        reason: match self.provider {
                            RouteProvider::Video { .. } => crate::video_convert::UNAVAILABLE,
                            RouteProvider::WebPdf => crate::web_pdf::UNAVAILABLE,
                            RouteProvider::Vector {
                                op: VectorOp::Mesh, ..
                            } => crate::mesh_convert::USDZ_UNAVAILABLE,
                            _ => "Requires macOS ImageIO (unavailable on this platform)",
                        }
                        .into(),
                    }
                }
            }
            // PostScript reaches SVG through a Ghostscript PDF, so both
            // engines are needed.
            EngineTier::OptionalCli(tool @ ToolId::Inkscape)
                if matches!(
                    self.provider,
                    RouteProvider::Vector {
                        op: VectorOp::PostScript,
                        ..
                    }
                ) && !matches!(caps.detection(ToolId::Ghostscript), Detection::Ready(_)) =>
            {
                EngineAvailability::MissingTool {
                    tool: ToolId::Ghostscript,
                    reason: format!(
                        "Requires Ghostscript and {} (Ghostscript is missing)",
                        tool.name()
                    ),
                }
            }
            EngineTier::OptionalCli(tool) => match caps.detection(tool) {
                Detection::Missing => EngineAvailability::MissingTool {
                    tool,
                    reason: format!("Requires {} (not installed)", tool.name()),
                },
                Detection::Broken(path) => EngineAvailability::BrokenTool {
                    tool,
                    path: path.clone(),
                    reason: format!(
                        "Requires {} (found at {}, but does not run)",
                        tool.name(),
                        path.display()
                    ),
                },
                Detection::Ready(info) => {
                    if self.required_encoders.is_empty()
                        || self
                            .required_encoders
                            .iter()
                            .any(|enc| info.audio_encoders.has(enc) || info.video_encoders.has(enc))
                    {
                        EngineAvailability::Available
                    } else {
                        let encoder = self.required_encoders[0];
                        EngineAvailability::MissingEncoder {
                            tool,
                            encoder,
                            reason: format!(
                                "{} is missing required encoder '{encoder}'",
                                tool.name()
                            ),
                        }
                    }
                }
            },
        }
    }
}

/// Summary of one target format returned by [`available_targets_for`].
#[derive(Clone, Debug, PartialEq)]
pub struct TargetOption {
    pub route_id: &'static str,
    pub target: FormatId,
    pub operation: OperationKind,
    pub engine: EngineTier,
    pub availability: EngineAvailability,
    pub schema: OptionSchema,
    pub notes: Vec<FidelityNote>,
    pub summary: &'static str,
    pub provider: RouteProvider,
}

impl TargetOption {
    pub fn is_available(&self) -> bool {
        self.availability.is_available()
    }
}

impl From<ResolvedRoute> for TargetOption {
    fn from(resolved: ResolvedRoute) -> Self {
        Self {
            route_id: resolved.route.id,
            target: resolved.route.target,
            operation: resolved.route.operation,
            engine: resolved.route.engine,
            availability: resolved.availability,
            schema: resolved.route.schema,
            notes: resolved.notes,
            summary: resolved.route.summary,
            provider: resolved.route.provider,
        }
    }
}

/// The engines that can run this conversion here, for the manual picker: the
/// default first, then by tier.
pub fn engine_choices(
    source: &SourceInfo,
    operation: OperationKind,
    target: FormatId,
    caps: &ToolCapabilities,
) -> Vec<EngineTier> {
    let native_macos = native_macos_available();
    let Some(default) = resolve_route(source, operation, target, None, caps) else {
        return Vec::new();
    };
    let mut engines: Vec<EngineTier> = registry_routes()
        .into_iter()
        .filter(|route| {
            route.operation == operation
                && route.target == target
                && route.provider != RouteProvider::PlannedOnly
                && route.supports_source(source)
                && route.availability(caps, native_macos).is_available()
        })
        .map(|route| route.engine)
        .collect();
    engines.sort_by_key(|engine| (*engine != default.route.engine, engine.rank()));
    let mut seen = std::collections::HashSet::new();
    engines.retain(|engine| seen.insert(*engine));
    engines
}

/// The sheet's entry for `target`, run by `engine` when the user picked one.
pub fn target_option(
    source: &SourceInfo,
    operation: OperationKind,
    target: FormatId,
    engine: Option<EngineTier>,
    caps: &ToolCapabilities,
) -> Option<TargetOption> {
    resolve_route(source, operation, target, engine, caps).map(Into::into)
}

/// Full route resolution result including alternate engines for the same target.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedRoute {
    pub route: ConversionRoute,
    pub availability: EngineAvailability,
    pub alternates: Vec<(EngineTier, EngineAvailability)>,
    pub notes: Vec<FidelityNote>,
}

/// True when the current build runs on macOS (Tier 2 ImageIO available).
pub const fn native_macos_available() -> bool {
    cfg!(target_os = "macos")
}

/// All registered routes in the central Conversion Registry.
pub fn registry_routes() -> Vec<ConversionRoute> {
    routes::all_routes()
}

/// Whether `Convert…` has at least one registered target for `source`.
pub fn supports_convert(source: &SourceInfo) -> bool {
    registry_routes().iter().any(|route| {
        route.operation == OperationKind::Convert
            && route.supports_source(source)
            && (route.target != source.format
                || matches!(
                    route.provider,
                    RouteProvider::Video { .. } | RouteProvider::Ffmpeg { .. }
                )
                || matches!(
                    route.provider,
                    RouteProvider::TextExport {
                        export: Export::BinaryPlist
                    }
                ))
    })
}

/// Whether `Optimize / Compress…` has at least one registered route for `source`.
pub fn supports_optimize(source: &SourceInfo) -> bool {
    registry_routes()
        .iter()
        .any(|route| route.operation == OperationKind::Optimize && route.supports_source(source))
}

/// Whether `Watermark Image…` can write `source`'s format.
pub fn supports_watermark(source: &SourceInfo) -> bool {
    // Video has its own command (#648).
    source.format.category() != FormatCategory::Video
        && registry_routes().iter().any(|route| {
            route.operation == OperationKind::Watermark
            // PDF tabs have their own `Add Watermark…` (#583).
            && route.provider != RouteProvider::PdfStamp
            && route.supports_source(source)
        })
}

/// Return all target formats compatible with `source` for `operation`, deduplicated
/// by target format with the highest-priority engine selected (Tier 1 -> Tier 2 -> Tier 3).
pub fn available_targets_for_source(
    source: &SourceInfo,
    operation: OperationKind,
    caps: &ToolCapabilities,
) -> Vec<TargetOption> {
    available_targets_for_source_with_platform(source, operation, caps, native_macos_available())
}

pub fn available_targets_for_source_with_platform(
    source: &SourceInfo,
    operation: OperationKind,
    caps: &ToolCapabilities,
    native_macos: bool,
) -> Vec<TargetOption> {
    let mut targets: Vec<FormatId> = Vec::new();
    for route in registry_routes() {
        if route.operation != operation || !route.supports_source(source) {
            continue;
        }
        // Skip convert-to-self unless it's a container rewrite like XML->binary plist.
        if operation == OperationKind::Convert
            && route.target == source.format
            && !matches!(
                route.provider,
                RouteProvider::Video { .. }
                    | RouteProvider::Ffmpeg { .. }
                    | RouteProvider::Table { .. }
            )
            && !matches!(
                route.provider,
                RouteProvider::TextExport {
                    export: Export::BinaryPlist
                }
            )
        {
            continue;
        }
        if !targets.contains(&route.target) {
            targets.push(route.target);
        }
    }
    let mut options: Vec<TargetOption> = Vec::with_capacity(targets.len());
    for target in targets {
        if let Some(resolved) =
            resolve_route_with_platform(source, operation, target, None, caps, native_macos)
        {
            options.push(resolved.into());
        }
    }
    // Present available targets before unavailable optional-CLI targets, preserving registry order within each group.
    options.sort_by_key(|opt| (!opt.is_available(), opt.engine.rank()));
    options
}

/// Return target formats for a slice of sources (single or batch). For multiple
/// sources, returns targets supported by every source in the slice (empty if none).
pub fn available_targets_for(sources: &[SourceInfo], caps: &ToolCapabilities) -> Vec<TargetOption> {
    let Some((first, rest)) = sources.split_first() else {
        return Vec::new();
    };
    let mut options = available_targets_for_source(first, OperationKind::Convert, caps);
    for other in rest {
        let allowed = available_targets_for_source(other, OperationKind::Convert, caps);
        options.retain(|opt| {
            allowed
                .iter()
                .any(|candidate| candidate.target == opt.target)
        });
    }
    options
}

/// Resolve the winning route for `(source, operation, target)` under injected
/// [`ToolCapabilities`]. Prefers Tier 1 (`BuiltIn`) -> Tier 2 (`NativeMacOS`) ->
/// Tier 3 (`OptionalCli`) unless `preferred_engine` explicitly requests one.
pub fn resolve_route(
    source: &SourceInfo,
    operation: OperationKind,
    target: FormatId,
    preferred_engine: Option<EngineTier>,
    caps: &ToolCapabilities,
) -> Option<ResolvedRoute> {
    resolve_route_with_platform(
        source,
        operation,
        target,
        preferred_engine,
        caps,
        native_macos_available(),
    )
}

/// [`resolve_route`] for a request that already names its options: a video
/// preset or script written for AVFoundation (`resolution`) keeps working when
/// FFmpeg would otherwise lead.
pub fn resolve_route_for_options<'a>(
    source: &SourceInfo,
    operation: OperationKind,
    target: FormatId,
    keys: impl Iterator<Item = &'a String> + Clone,
    caps: &ToolCapabilities,
) -> Option<ResolvedRoute> {
    let chosen = resolve_route(source, operation, target, None, caps)?;
    let accepts = |route: &ConversionRoute| {
        keys.clone()
            .all(|key| route.schema.fields.iter().any(|f| f.key == key.as_str()))
    };
    if !matches!(chosen.route.provider, RouteProvider::Ffmpeg { .. }) || accepts(&chosen.route) {
        return Some(chosen);
    }
    let native = resolve_route(
        source,
        operation,
        target,
        Some(EngineTier::NativeMacOS),
        caps,
    )
    .filter(|r| r.availability.is_available() && accepts(&r.route));
    Some(native.unwrap_or(chosen))
}

pub fn resolve_route_with_platform(
    source: &SourceInfo,
    operation: OperationKind,
    target: FormatId,
    preferred_engine: Option<EngineTier>,
    caps: &ToolCapabilities,
    native_macos: bool,
) -> Option<ResolvedRoute> {
    let candidates: Vec<(ConversionRoute, EngineAvailability)> = registry_routes()
        .into_iter()
        .filter(|route| {
            route.operation == operation && route.target == target && route.supports_source(source)
        })
        .map(|route| {
            let availability = route.availability(caps, native_macos);
            (route, availability)
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }

    let chosen_index = if let Some(preferred) = preferred_engine {
        candidates
            .iter()
            .position(|(route, _)| route.engine == preferred)
    } else {
        None
    }
    .unwrap_or_else(|| {
        candidates
            .iter()
            .enumerate()
            .min_by_key(|(_, (route, avail))| {
                // Available always wins; among equally available routes, Tier 1 -> 2 -> 3,
                // except that a capable FFmpeg leads for video.
                let video_ffmpeg = matches!(route.provider, RouteProvider::Ffmpeg { .. })
                    && crate::video_convert::ffmpeg::preferred(caps);
                let rank = if video_ffmpeg {
                    0
                } else {
                    route.engine.rank() + 1
                };
                (!avail.is_available(), rank)
            })
            .map(|(i, _)| i)
            .unwrap_or(0)
    });

    let mut candidates = candidates;
    let (route, availability) = candidates.remove(chosen_index);
    let alternates = candidates.into_iter().map(|(r, a)| (r.engine, a)).collect();
    let defaults = route.schema.defaults(source);
    let notes = fidelity_notes(&route, source, &defaults);

    Some(ResolvedRoute {
        route,
        availability,
        alternates,
        notes,
    })
}

/// Derive honest, dynamic [`FidelityNote`] disclosures from the route, source
/// metadata, and the user's current option values.
pub fn fidelity_notes(
    route: &ConversionRoute,
    source: &SourceInfo,
    values: &OptionValues,
) -> Vec<FidelityNote> {
    let mut notes = Vec::new();
    let target = route.target;

    if let RouteProvider::Slides { .. } = route.provider {
        let (title, detail) = match (route.engine, target) {
            (EngineTier::BuiltIn, FormatId::Zip) => (
                "Embedded media only",
                "Original pictures, audio and video are copied; slides are not rendered.",
            ),
            (EngineTier::BuiltIn, _) => (
                "Text and speaker notes only",
                "Layout, pictures, charts and animations are left out.",
            ),
            _ => (
                "Rendered by LibreOffice",
                "Fonts, layout and animations may differ from the authoring app.",
            ),
        };
        notes.push(FidelityNote {
            severity: FidelitySeverity::Info,
            title: title.into(),
            detail: detail.into(),
        });
    }

    if route.provider == RouteProvider::PdfCompress {
        notes.push(FidelityNote {
            severity: FidelitySeverity::Info,
            title: "Digital signatures".into(),
            detail: "Signatures in a signed PDF are no longer valid in the compressed copy.".into(),
        });
    }

    if let RouteProvider::Font { .. } = route.provider {
        if route.operation == OperationKind::Optimize {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Characters are removed".into(),
                detail: "Text outside the chosen ranges will not render in the new font. Check \
                         that the license allows modification."
                    .into(),
            });
        }
        if matches!(route.engine, EngineTier::OptionalCli(ToolId::FontForge)) {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Outlines may be rebuilt".into(),
                detail: "Converting between CFF and TrueType curves approximates shapes and can \
                         drop hinting."
                    .into(),
            });
        }
    }

    // Image disclosures.
    if (source.format.category() == FormatCategory::Image || source.format == FormatId::Svg)
        && target.category() == FormatCategory::Image
    {
        let keep_alpha = values
            .get("keep_alpha")
            .and_then(OptionValue::as_bool)
            .unwrap_or(target.supports_alpha());
        if source.has_alpha && (!target.supports_alpha() || !keep_alpha) {
            let matte = values
                .get("matte")
                .and_then(OptionValue::as_text)
                .unwrap_or("#FFFFFF");
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Transparency will be flattened".into(),
                detail: format!(
                    "{} output flattens alpha pixels onto matte {matte}.",
                    target.label()
                ),
            });
        }
        let animation_kept = [source.format, target]
            .iter()
            .all(|f| matches!(f, FormatId::Gif | FormatId::WebP));
        if source.is_animated && !animation_kept {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Animation will be flattened".into(),
                detail: format!(
                    "Only the first frame is written when converting to {}.",
                    target.label()
                ),
            });
        }
        let flag = |key: &str| values.get(key).and_then(OptionValue::as_bool);
        if target == FormatId::Png && flag("quantize") == Some(true) {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Colors will be reduced".into(),
                detail: "Palette quantization changes pixels and can band gradients.".into(),
            });
        }
        if target == FormatId::WebP
            && route.engine == EngineTier::BuiltIn
            && flag("lossless") != Some(false)
        {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Info,
                title: "Lossless WebP".into(),
                detail: "Every pixel is kept exactly. Turn off Lossless for smaller files.".into(),
            });
        }
        if source.format == FormatId::Svg {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Vector artwork will be rasterized".into(),
                detail: if matches!(target, FormatId::Ico | FormatId::Icns) {
                    "The SVG is drawn once at the largest icon size.".into()
                } else {
                    "The SVG is drawn once, at the size chosen here.".into()
                },
            });
        }
        if target == FormatId::Gif {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "GIF limits".into(),
                detail: "At most 256 colours, on/off transparency, no DPI or colour profile."
                    .into(),
            });
        }
        if target.is_lossy() && !source.format.is_lossy() {
            let quality = values
                .get("quality")
                .and_then(OptionValue::as_int)
                .unwrap_or(85);
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Lossy compression".into(),
                detail: format!(
                    "Converting {} to {} (quality {quality}%) discards detail.",
                    source.format.label(),
                    target.label()
                ),
            });
        }
        let has_strip_toggle = route
            .schema
            .fields
            .iter()
            .any(|f| f.key == "strip_metadata");
        if !has_strip_toggle
            || values
                .get("strip_metadata")
                .and_then(OptionValue::as_bool)
                .unwrap_or(false)
        {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Info,
                title: "Metadata stripped".into(),
                detail: "EXIF, XMP, and IPTC metadata are omitted from the new copy.".into(),
            });
        }
    }

    // Vector disclosures.
    if let RouteProvider::Vector { op, .. } = route.provider {
        let info = |title: &str, detail: &str| FidelityNote {
            severity: FidelitySeverity::Info,
            title: title.into(),
            detail: detail.into(),
        };
        match op {
            VectorOp::Cad => notes.push(info(
                "Flat 2D projection",
                "Geometry and text are drawn on white, grouped by layer. Line types, hatches, \
                 dimensions and fonts are not reproduced.",
            )),
            VectorOp::Mesh => notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Geometry only".into(),
                detail: match target {
                    FormatId::Stl => "STL omits colors, UVs, textures and materials.".into(),
                    _ => "Materials, textures, UVs, colors, normals and the node hierarchy are \
                          not carried over."
                        .into(),
                },
            }),
            VectorOp::Trace => notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Tracing approximates".into(),
                detail: "Best for logos and diagrams. Large images are downscaled first.".into(),
            }),
            VectorOp::SvgOptimize => notes.push(info(
                "Editor data removed",
                "Comments, editor metadata and empty groups are not kept in the copy.",
            )),
            VectorOp::PostScript if target == FormatId::Png => notes.push(info(
                "Rasterized",
                "Each page becomes a PNG at the chosen DPI.",
            )),
            _ => {}
        }
    }

    // Audio disclosures.
    if source.format.category() == FormatCategory::Audio
        && target.category() == FormatCategory::Audio
    {
        if source.format.is_lossy() && target.is_lossless_audio() {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Lossy source to lossless format".into(),
                detail: format!(
                    "Converting {} to {} increases file size without restoring lost detail.",
                    source.format.label(),
                    target.label()
                ),
            });
        } else if target.is_lossy() {
            let rate = match values.get("rate_mode").and_then(OptionValue::as_choice) {
                Some("vbr") => "variable bitrate".to_owned(),
                _ if target == FormatId::Amr => "target 12.2 kbps".to_owned(),
                _ => format!(
                    "target {} kbps",
                    values
                        .get("bitrate")
                        .and_then(OptionValue::as_choice)
                        .unwrap_or("192")
                ),
            };
            notes.push(FidelityNote {
                severity: FidelitySeverity::Warning,
                title: "Lossy audio encoding".into(),
                detail: format!("{} output uses lossy compression ({rate}).", target.label()),
            });
        }
        let mut info = |title: &str, detail: &str| {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Info,
                title: title.into(),
                detail: detail.into(),
            });
        };
        if target == FormatId::Amr {
            info(
                "Voice quality",
                "AMR is written as 8 kHz mono speech audio.",
            );
        }
        if target == FormatId::M4r {
            info(
                "Ringtone length",
                "iOS ignores ringtones longer than 40 seconds; set a trim range.",
            );
        }
        if values.get("loudness").and_then(OptionValue::as_bool) == Some(true) {
            info(
                "Loudness normalization",
                "One-pass EBU R128; the result can differ slightly from the target.",
            );
        }
    }

    // Video disclosures.
    if source.format.category() == FormatCategory::Video {
        let codec = values.get("codec").and_then(OptionValue::as_choice);
        let copies = codec == Some("copy");
        let ffmpeg = matches!(route.provider, RouteProvider::Ffmpeg { .. });
        let (title, detail) = match target.category() {
            FormatCategory::Image => ("Single frame", "One still image at the chosen time."),
            FormatCategory::Audio => (
                "Audio only",
                match target {
                    FormatId::Mp3 => "The audio is re-encoded as MP3.",
                    FormatId::Opus => "The audio is re-encoded as Opus.",
                    FormatId::Wav => "The audio is decoded to 16-bit WAV.",
                    FormatId::Flac => "The audio is decoded and stored as FLAC.",
                    _ => "The audio is re-encoded as AAC.",
                },
            ),
            _ if copies => (
                "No re-encode",
                "Streams are copied; cut points may land on nearby keyframes.",
            ),
            _ if codec == Some("auto") => (
                "Copy where possible",
                "Streams that already fit are copied; others are re-encoded and lose some detail.",
            ),
            _ => (
                "Lossy re-encode",
                "Video and audio are compressed again and lose some detail.",
            ),
        };
        notes.push(FidelityNote {
            severity: FidelitySeverity::Info,
            title: title.into(),
            detail: detail.into(),
        });
        if ffmpeg && target.category() == FormatCategory::Video {
            notes.push(FidelityNote {
                severity: FidelitySeverity::Info,
                title: "Subtitles".into(),
                detail: "Subtitle tracks are not carried into the new copy.".into(),
            });
        }
    }

    if let RouteProvider::PdfExport(kind) = route.provider {
        let (title, detail) = pdf_routes::note(kind);
        notes.push(FidelityNote {
            severity: FidelitySeverity::Warning,
            title: title.into(),
            detail: detail.into(),
        });
        return notes;
    }
    if let RouteProvider::Viewer { .. } = route.provider {
        let (title, detail) = viewer_routes::note(source.format, target);
        notes.push(FidelityNote {
            severity: FidelitySeverity::Warning,
            title: title.into(),
            detail: detail.into(),
        });
        return notes;
    }
    if values.get("layout").and_then(OptionValue::as_choice) == Some("text") {
        notes.push(FidelityNote {
            severity: FidelitySeverity::Warning,
            title: "Text-only pagination".into(),
            detail: "Pictures, styles and page setup are ignored by the built-in paginator.".into(),
        });
    }

    // Text / config disclosures.
    if let RouteProvider::Office { .. } = route.provider {
        notes.push(FidelityNote {
            severity: FidelitySeverity::Warning,
            title: "Layout may change".into(),
            detail: "Page layout, fonts and some features differ between formats. Linked files are not fetched."
                .into(),
        });
    }
    if let RouteProvider::Table { .. } = route.provider {
        notes.push(FidelityNote {
            severity: FidelitySeverity::Info,
            title: "Values stay text".into(),
            detail: "Leading zeros and line breaks are kept. No number or date types are guessed."
                .into(),
        });
    } else if matches!(target, FormatId::Csv | FormatId::Tsv) {
        notes.push(FidelityNote {
            severity: FidelitySeverity::Warning,
            title: "Flat table required".into(),
            detail: "Nested objects, arrays, or null cells are rejected to avoid silent loss."
                .into(),
        });
    }
    if target == FormatId::Html && source.format == FormatId::Markdown {
        notes.push(FidelityNote {
            severity: FidelitySeverity::Info,
            title: "Sandboxed HTML output".into(),
            detail:
                "Raw HTML tags are escaped and a strict Content-Security-Policy header is added."
                    .into(),
        });
    }

    notes
}

/// First base output filename (before collision numbering) for `(source, operation, target)`.
pub fn base_output_name(source: &Path, operation: OperationKind, target: FormatId) -> String {
    let (mut stem, _) = crate::archive_convert::split_name(source);
    if stem.is_empty() {
        stem = "output".into();
    }
    let ext = target.extension();
    // `Convert From PDF` (#581) names, shown in the sheet before it runs.
    if source
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    {
        match (operation, target) {
            (OperationKind::ExtractImages, _) => return format!("{stem}-images"),
            (OperationKind::ArchivePdf, _) => return format!("{stem}-pdfa.pdf"),
            (OperationKind::Convert, FormatId::Png | FormatId::Jpeg | FormatId::WebP) => {
                return format!("{stem}-page-1.{ext}");
            }
            (OperationKind::Convert, FormatId::Xlsx | FormatId::Csv) => {
                return format!("{stem}-tables.{ext}");
            }
            _ => {}
        }
    }
    match operation {
        OperationKind::Optimize => format!("{stem}-compressed.{ext}"),
        OperationKind::Convert => {
            let same_ext = source
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext));
            if same_ext {
                format!("{stem}-converted.{ext}")
            } else {
                format!("{stem}.{ext}")
            }
        }
        other => {
            let slug = other.label().to_ascii_lowercase().replace(' ', "-");
            format!("{stem}-{slug}.{ext}")
        }
    }
}

/// Wanted destination path before collision numbering (matches the `requested`
/// argument passed to `JobContext::publish(&staged, &wanted, Collision::NumberFrom(1))`).
pub fn wanted_output_path(source: &Path, operation: OperationKind, target: FormatId) -> PathBuf {
    let name = base_output_name(source, operation, target);
    let parent = source.parent().unwrap_or_else(|| Path::new(""));
    parent.join(name)
}

/// Collision-free sibling path matching [`crate::jobs::publish_no_clobber`] with
/// `Collision::NumberFrom(1)`. Checks `symlink_metadata` so dangling symlinks
/// and the source file itself are never overwritten.
pub fn preview_output_path(source: &Path, operation: OperationKind, target: FormatId) -> PathBuf {
    first_free(source, wanted_output_path(source, operation, target))
}

/// `wanted` with `suffix` appended to its stem (preset output naming, #626).
pub fn suffixed_path(wanted: &Path, suffix: &str) -> PathBuf {
    let (stem, extension) = crate::archive_convert::split_name(wanted);
    let name = match extension {
        Some(ext) => format!("{stem}{suffix}.{ext}"),
        None => format!("{stem}{suffix}"),
    };
    wanted.with_file_name(name)
}

/// [`preview_output_name`] for a form that may carry a naming suffix.
pub fn preview_suffixed_name(
    source: &Path,
    operation: OperationKind,
    target: FormatId,
    suffix: Option<&str>,
) -> String {
    let Some(suffix) = suffix else {
        return preview_output_name(source, operation, target);
    };
    let wanted = suffixed_path(&wanted_output_path(source, operation, target), suffix);
    first_free(source, wanted)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn first_free(source: &Path, wanted: PathBuf) -> PathBuf {
    if wanted != source && wanted.symlink_metadata().is_err() {
        return wanted;
    }
    let (stem, ext) = crate::archive_convert::split_name(&wanted);
    let ext = ext.unwrap_or_default();
    let parent = wanted.parent().unwrap_or_else(|| Path::new(""));
    for n in 1..10_000u32 {
        let candidate = parent.join(format!("{stem}-{n}.{ext}"));
        if candidate != source && candidate.symlink_metadata().is_err() {
            return candidate;
        }
    }
    wanted
}

/// Collision-free sibling filename (basename only) for display in `ConvertSheet`.
pub fn preview_output_name(source: &Path, operation: OperationKind, target: FormatId) -> String {
    preview_output_path(source, operation, target)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| base_output_name(source, operation, target))
}

#[cfg(test)]
mod tests;
