//! A minimal ICC v2 sRGB display profile, built here from the published
//! primaries and transfer curve so that no third-party profile is bundled.

fn fixed(value: f64) -> [u8; 4] {
    ((value * 65536.0).round() as i32).to_be_bytes()
}

fn xyz(values: [f64; 3]) -> Vec<u8> {
    let mut tag = b"XYZ \0\0\0\0".to_vec();
    values.into_iter().for_each(|v| tag.extend(fixed(v)));
    tag
}

pub fn srgb_profile() -> Vec<u8> {
    let mut description = b"desc\0\0\0\0".to_vec();
    let text = b"sRGB IEC61966-2.1\0";
    description.extend((text.len() as u32).to_be_bytes());
    description.extend(text);
    // Empty Unicode and ScriptCode descriptions.
    description.extend([0; 4 + 4 + 2 + 1 + 67]);
    let mut copyright = b"text\0\0\0\0".to_vec();
    copyright.extend(b"No copyright, use freely\0");
    let mut curve = b"curv\0\0\0\0".to_vec();
    curve.extend(1024u32.to_be_bytes());
    for i in 0..1024 {
        let x = f64::from(i) / 1023.0;
        let y = if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        };
        curve.extend(((y * 65535.0).round() as u16).to_be_bytes());
    }
    let tags: [(&[u8; 4], Vec<u8>); 7] = [
        (b"desc", description),
        (b"cprt", copyright),
        (b"wtpt", xyz([0.9642, 1.0, 0.8249])),
        // Adapted to the D50 connection space.
        (b"rXYZ", xyz([0.43607, 0.22249, 0.01392])),
        (b"gXYZ", xyz([0.38515, 0.71687, 0.09710])),
        (b"bXYZ", xyz([0.14307, 0.06061, 0.71410])),
        (b"rTRC", curve),
    ];
    let count = tags.len() + 2;
    let mut table = (count as u32).to_be_bytes().to_vec();
    let mut data = Vec::new();
    let start = 128 + 4 + count * 12;
    let mut shared = (0, 0);
    for (signature, tag) in tags {
        while data.len() % 4 != 0 {
            data.push(0);
        }
        shared = ((start + data.len()) as u32, tag.len() as u32);
        table.extend(signature);
        table.extend(shared.0.to_be_bytes());
        table.extend(shared.1.to_be_bytes());
        data.extend(tag);
    }
    // Green and blue use the red curve.
    for signature in [b"gTRC", b"bTRC"] {
        table.extend(signature);
        table.extend(shared.0.to_be_bytes());
        table.extend(shared.1.to_be_bytes());
    }
    let size = 128 + table.len() + data.len();
    let mut out = vec![0; 128];
    out[0..4].copy_from_slice(&(size as u32).to_be_bytes());
    out[8..12].copy_from_slice(&[2, 0x10, 0, 0]);
    out[12..16].copy_from_slice(b"mntr");
    out[16..20].copy_from_slice(b"RGB ");
    out[20..24].copy_from_slice(b"XYZ ");
    // 2000-01-01.
    out[24..30].copy_from_slice(&[0x07, 0xD0, 0, 1, 0, 1]);
    out[36..40].copy_from_slice(b"acsp");
    out[68..72].copy_from_slice(&fixed(0.9642));
    out[72..76].copy_from_slice(&fixed(1.0));
    out[76..80].copy_from_slice(&fixed(0.8249));
    out.extend(table);
    out.extend(data);
    out
}
