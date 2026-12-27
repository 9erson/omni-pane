//! The TrueType faces PDF text is written with, by the file names macOS gives
//! them. Other systems have the same designs under other names.

/// The font file `file`, such as `Arial Bold.ttf`.
#[cfg(target_os = "macos")]
pub(crate) fn read(file: &str) -> Option<Vec<u8>> {
    ["/System/Library/Fonts/Supplemental", "/Library/Fonts"]
        .iter()
        .find_map(|dir| std::fs::read(std::path::Path::new(dir).join(file)).ok())
}

/// The installed face that stands for macOS's `file`: the same font, else one
/// with the same widths.
#[cfg(not(target_os = "macos"))]
pub(crate) fn read(file: &str) -> Option<Vec<u8>> {
    use std::sync::LazyLock;
    use usvg::fontdb::{Database, Family, Query, Stretch, Style, Weight};

    static INSTALLED: LazyLock<Database> = LazyLock::new(|| {
        let mut fonts = Database::new();
        fonts.load_system_fonts();
        fonts
    });

    let (name, bold, italic) = split(file);
    names(name).iter().find_map(|name| {
        let id = INSTALLED.query(&Query {
            families: &[Family::Name(name)],
            weight: if bold { Weight::BOLD } else { Weight::NORMAL },
            stretch: Stretch::Normal,
            style: if italic { Style::Italic } else { Style::Normal },
        })?;
        INSTALLED.with_face_data(id, |data, index| {
            // PDF text is written with TrueType outlines from a plain file.
            let face = ttf_parser::Face::parse(data, index).ok()?;
            let plain = index == 0
                && data.first() != Some(&b't')
                && face.tables().glyf.is_some()
                && face.is_bold() == bold;
            plain.then(|| data.to_vec())
        })?
    })
}

/// `Arial Bold Italic.ttf` as its family and style.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn split(file: &str) -> (&str, bool, bool) {
    let name = file.strip_suffix(".ttf").unwrap_or(file);
    let (name, italic) = match name.strip_suffix(" Italic") {
        Some(name) => (name, true),
        None => (name, false),
    };
    match name.strip_suffix(" Bold") {
        Some(name) => (name, true, italic),
        None => (name, false, italic),
    }
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn names(family: &str) -> Vec<&str> {
    let same: &[&str] = match family {
        "Arial" => &["Liberation Sans", "Arimo"],
        "Times New Roman" => &["Liberation Serif", "Tinos"],
        "Courier New" => &["Liberation Mono", "Cousine"],
        "Arial Unicode" => &["Arial Unicode MS", "Noto Sans", "DejaVu Sans"],
        _ => &[],
    };
    std::iter::once(family)
        .chain(same.iter().copied())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_names_a_family_and_a_style() {
        assert_eq!(split("Arial.ttf"), ("Arial", false, false));
        assert_eq!(split("Courier New Bold.ttf"), ("Courier New", true, false));
        assert_eq!(
            split("Times New Roman Bold Italic.ttf"),
            ("Times New Roman", true, true)
        );
        assert_eq!(names("Arial"), ["Arial", "Liberation Sans", "Arimo"]);
        assert_eq!(names("Zapfino"), ["Zapfino"]);
    }
}
