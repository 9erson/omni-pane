//! The Inspector's structured image metadata: EXIF, TIFF, IPTC, JFIF, PNG,
//! ColorSync and GPS groups. A group heading is a row with an empty value.

use crate::image_container::*;
use crate::image_location::{Position, position};
use crate::image_metadata::EXIF_ROW_BUDGET;

/// Longest value shown; maker notes and similar blobs run to kilobytes.
const VALUE_CHARS: usize = 120;

type Rows = Vec<(String, String)>;

fn short(value: &str) -> String {
    let mut out: String = value.chars().take(VALUE_CHARS).collect();
    if out.len() < value.len() {
        out.push('…');
    }
    out
}

fn push_group(out: &mut Rows, name: &str, mut rows: Rows) {
    if rows.is_empty() {
        return;
    }
    let total = rows.len();
    if total > EXIF_ROW_BUDGET {
        rows.truncate(EXIF_ROW_BUDGET);
        rows.push((
            "More".into(),
            format!("… {} more fields not shown", total - EXIF_ROW_BUDGET),
        ));
    }
    out.push((name.into(), String::new()));
    out.extend(rows);
}

/// Every group the file has something for.
pub fn group_rows(bytes: &[u8]) -> Rows {
    let (mut tiff, mut camera, mut gps) = (Rows::new(), Rows::new(), Rows::new());
    if let Ok(exif) = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)) {
        for field in exif.fields() {
            if field.ifd_num != exif::In::PRIMARY {
                continue;
            }
            let value = field.display_value().with_unit(&exif).to_string();
            let row = (field.tag.to_string(), short(&value));
            match field.tag.context() {
                exif::Context::Tiff => tiff.push(row),
                exif::Context::Gps => {
                    // The coordinates lead the group in decimal form.
                    if !matches!(
                        field.tag,
                        exif::Tag::GPSLatitude | exif::Tag::GPSLongitude | exif::Tag::GPSAltitude
                    ) {
                        gps.push(row);
                    }
                }
                _ => camera.push(row),
            }
        }
    }
    let mut coordinates = Rows::new();
    if let Some(Position {
        latitude,
        longitude,
        altitude,
    }) = position(bytes)
    {
        coordinates.push(("Latitude".into(), format!("{latitude:.6}°")));
        coordinates.push(("Longitude".into(), format!("{longitude:.6}°")));
        if let Some(altitude) = altitude {
            coordinates.push(("Altitude".into(), format!("{altitude:.1} m")));
        }
    }
    coordinates.extend(gps);

    let mut out = Rows::new();
    push_group(&mut out, "EXIF", camera);
    push_group(&mut out, "TIFF", tiff);
    push_group(&mut out, "XMP", xmp_rows(bytes));
    push_group(&mut out, "IPTC", iptc_rows(bytes));
    push_group(&mut out, "JFIF", jfif_rows(bytes));
    push_group(&mut out, "PNG", png_rows(bytes));
    push_group(&mut out, "ColorSync Profile", icc_rows(bytes));
    push_group(&mut out, "GPS", coordinates);
    out
}

fn xmp_rows(bytes: &[u8]) -> Rows {
    let (packet, _) = crate::image_keywords::sources(bytes).unwrap_or_default();
    packet
        .map(|packet| crate::xmp::fields(&packet))
        .unwrap_or_default()
        .into_iter()
        .map(|(label, value)| (label.to_owned(), short(&value)))
        .collect()
}

fn iptc_rows(bytes: &[u8]) -> Rows {
    let (_, iim) = crate::image_keywords::sources(bytes).unwrap_or_default();
    let datasets = iim_datasets(&iim).unwrap_or_default();
    let keywords = datasets
        .iter()
        .filter(|d| d.record == 2 && d.number == 25)
        .map(|d| String::from_utf8_lossy(&d.value).into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    let mut rows: Rows = datasets
        .into_iter()
        .filter(|d| d.record == 2 && d.number != 0 && d.number != 25)
        .map(|d| {
            let label = match d.number {
                5 => "Object name".to_owned(),
                55 => "Date created".to_owned(),
                60 => "Time created".to_owned(),
                80 => "Byline".to_owned(),
                85 => "Byline title".to_owned(),
                90 => "City".to_owned(),
                92 => "Sublocation".to_owned(),
                95 => "Province/State".to_owned(),
                100 => "Country code".to_owned(),
                101 => "Country".to_owned(),
                105 => "Headline".to_owned(),
                110 => "Credit".to_owned(),
                115 => "Source".to_owned(),
                116 => "Copyright notice".to_owned(),
                120 => "Caption".to_owned(),
                122 => "Caption writer".to_owned(),
                other => format!("Dataset 2:{other}"),
            };
            (label, short(&String::from_utf8_lossy(&d.value)))
        })
        .collect();
    if !keywords.is_empty() {
        rows.push(("Keywords".into(), short(&keywords)));
    }
    rows
}

fn jfif_rows(bytes: &[u8]) -> Rows {
    let Ok((segments, _)) = jpeg_image(bytes, 0) else {
        return Rows::new();
    };
    let Some(data) = segments
        .iter()
        .filter(|s| s.marker == 0xE0)
        .find_map(|s| bytes[s.payload.clone()].strip_prefix(b"JFIF\0"))
        .filter(|data| data.len() >= 7)
    else {
        return Rows::new();
    };
    let unit = match data[2] {
        1 => "dpi",
        2 => "dots/cm",
        _ => "aspect ratio",
    };
    let x = u16::from_be_bytes([data[3], data[4]]);
    let y = u16::from_be_bytes([data[5], data[6]]);
    vec![
        ("JFIF version".into(), format!("{}.{:02}", data[0], data[1])),
        ("Density".into(), format!("{x} × {y} {unit}")),
    ]
}

fn png_rows(bytes: &[u8]) -> Rows {
    let Ok((chunks, _)) = png_chunks(bytes) else {
        return Rows::new();
    };
    let mut rows = Rows::new();
    for chunk in chunks {
        let data = &bytes[chunk.data];
        match &chunk.kind {
            b"IHDR" if data.len() >= 13 => {
                rows.push(("Bit depth".into(), data[8].to_string()));
                let color = match data[9] {
                    0 => "Grayscale",
                    2 => "RGB",
                    3 => "Indexed",
                    4 => "Grayscale + alpha",
                    6 => "RGB + alpha",
                    _ => "Unknown",
                };
                rows.push(("Color type".into(), color.into()));
                let interlace = if data[12] == 1 { "Adam7" } else { "None" };
                rows.push(("Interlace".into(), interlace.into()));
            }
            b"pHYs" if data.len() >= 9 => {
                let x = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                let y = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                let unit = if data[8] == 1 { "px/m" } else { "aspect ratio" };
                rows.push(("Density".into(), format!("{x} × {y} {unit}")));
            }
            b"tEXt" => {
                let mut parts = data.splitn(2, |&b| b == 0);
                let key = String::from_utf8_lossy(parts.next().unwrap_or_default());
                let value = String::from_utf8_lossy(parts.next().unwrap_or_default());
                if !key.to_ascii_lowercase().starts_with("raw profile") {
                    rows.push((format!("Text {}", short(&key)), short(&value)));
                }
            }
            _ => {}
        }
    }
    rows
}

fn icc_rows(bytes: &[u8]) -> Rows {
    let profile = crate::image_color::jpeg_extract_icc(bytes)
        .or_else(|| crate::image_color::png_extract_icc(bytes).map(|(_, data)| data))
        .and_then(|data| crate::image_color::IccProfile::parse(&data));
    let Some(profile) = profile else {
        return Rows::new();
    };
    let mut rows = vec![("Color space".into(), profile.color_space_label())];
    if let Some(name) = &profile.description {
        rows.insert(0, ("Profile name".into(), short(name)));
    }
    rows
}

/// Largest image the Inspector reads for structured metadata.
const INSPECT_BYTES: u64 = 64 * 1024 * 1024;

/// What one background read of an image tells the Inspector.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageInsight {
    pub rows: Rows,
    pub position: Option<Position>,
    /// Remove Location Info has something to do (or something to refuse).
    pub has_location: bool,
    pub keywords: Vec<String>,
}

pub fn inspect(bytes: &[u8]) -> ImageInsight {
    let position = position(bytes);
    let changes =
        crate::image_location::remove_location(bytes).is_ok_and(|cleaned| cleaned != bytes);
    ImageInsight {
        rows: group_rows(bytes),
        position,
        has_location: changes || position.is_some(),
        keywords: crate::image_keywords::read_keywords(bytes),
    }
}

pub fn inspect_file(path: &std::path::Path) -> ImageInsight {
    inspect_file_with_limit(path, INSPECT_BYTES)
}

fn inspect_file_with_limit(path: &std::path::Path, limit: u64) -> ImageInsight {
    let Ok(meta) = std::fs::metadata(path) else {
        return ImageInsight::default();
    };
    if !meta.is_file() {
        return ImageInsight::default();
    }
    if meta.len() > limit {
        let mib = limit / (1024 * 1024);
        let notice = if mib > 0 {
            format!("Not inspected (image exceeds {mib} MiB)")
        } else {
            format!("Not inspected (image exceeds {limit} bytes)")
        };
        return ImageInsight {
            rows: vec![("GPS".into(), String::new()), ("Status".into(), notice)],
            ..ImageInsight::default()
        };
    }
    std::fs::read(path)
        .map(|bytes| inspect(&bytes))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_image_reports_explicit_gps_not_inspected_notice() {
        let path = std::env::temp_dir().join(format!("omni-meta-limit-{}", std::process::id()));
        std::fs::write(&path, vec![0u8; 32]).unwrap();
        let insight = inspect_file_with_limit(&path, 16);
        let _ = std::fs::remove_file(&path);
        assert!(
            insight.rows.iter().any(|(k, v)| k == "GPS" && v.is_empty()),
            "includes GPS group header"
        );
        assert!(
            insight
                .rows
                .iter()
                .any(|(_, v)| v.contains("Not inspected")),
            "explains GPS metadata was not inspected: {:?}",
            insight.rows
        );
        assert!(!insight.has_location);
        assert!(insight.position.is_none());
    }
}
