//! A minimal font built in memory, for tests here and in the app.

/// A TrueType font with `.notdef`, `space` and a square `A`, in family
/// `family`.
pub fn minimal_ttf(family: &str) -> Vec<u8> {
    fn be(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }
    let mut head = be(&[1, 0, 1, 0, 0, 0, 0x5F0F, 0x3CF5, 0, 1000]);
    head.extend([0; 16]); // created, modified
    head.extend(be(&[0, 0, 500, 700, 0, 8, 2, 0, 0]));
    let mut hhea = be(&[1, 0, 800, 0xFF38, 0, 600, 0, 0, 500, 1, 0, 0]);
    hhea.extend(be(&[0, 0, 0, 0, 0, 3]));
    let maxp = be(&[1, 0, 3, 4, 1, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
    let hmtx = be(&[500, 0, 300, 0, 600, 0]);
    // Format 4: space -> 1, A -> 2, then the required closing segment.
    let cmap = be(&[
        0, 1, 3, 1, 0, 12, 4, 40, 0, 6, 4, 1, 2, 32, 65, 0xFFFF, 0, 32, 65, 0xFFFF, 0xFFE1, 0xFFC1,
        1, 0, 0, 0,
    ]);
    // One contour, four on-curve points: a 500 x 700 box.
    let mut glyf = be(&[1, 0, 0, 500, 700, 3, 0]);
    glyf.extend([1, 1, 1, 1]);
    glyf.extend(be(&[0, 500, 0, 0xFE0C, 0, 0, 700, 0]));
    let loca = be(&[0, 0, 0, (glyf.len() / 2) as u16]);
    let strings = [
        (0u16, "Copyright Omni"),
        (1, family),
        (2, "Regular"),
        (4, family),
        (5, "Version 1.0"),
        (13, "OFL"),
    ];
    let mut name = be(&[0, strings.len() as u16, 6 + 12 * strings.len() as u16]);
    let mut storage = Vec::new();
    for (id, text) in strings {
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        name.extend(be(&[
            3,
            1,
            0x409,
            id,
            utf16.len() as u16,
            storage.len() as u16,
        ]));
        storage.extend(utf16);
    }
    name.extend(storage);
    let mut post = be(&[3, 0]);
    post.extend([0; 28]);
    let tables: [(&[u8; 4], Vec<u8>); 9] = [
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
        (b"name", name),
        (b"post", post),
    ];
    let mut out = vec![0, 1, 0, 0];
    out.extend(be(&[tables.len() as u16, 128, 3, 16]));
    let mut offset = 12 + 16 * tables.len();
    let mut body = Vec::new();
    for (tag, data) in &tables {
        let sum = data.chunks(4).fold(0u32, |sum, chunk| {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            sum.wrapping_add(u32::from_be_bytes(word))
        });
        out.extend(*tag);
        for value in [sum, offset as u32, data.len() as u32] {
            out.extend(value.to_be_bytes());
        }
        let padded = data.len().div_ceil(4) * 4;
        body.extend_from_slice(data);
        body.resize(body.len() + padded - data.len(), 0);
        offset += padded;
    }
    out.extend(body);
    out
}
