use super::*;

/// `blosc.compress(struct.pack("<512f", *[round(sin(i / 9) * 4) / 4 …]))`
/// from python-blosc 1.11 with LZ4, byte shuffle and clevel 9, which is how
/// OpenVDB calls it.
const BLOSC_FRAME: &str = "0201210400080000000800001f010000140000000c0000001f000100ffe85000000000000c0000001f000100ffe85000000000008a000000b40000808000000040404080010040404040401700108005000f1c0002013400012100002c00043800118038000f1c00070155000321000f7100160f55000d045000005a000c8d000171000fc6000e028d0009ff00035500013d000c5500031c0001e7000fc600160045000334000f5500090f1c000201c600033d000f7100160f370111508000000080590000005f00003e3e3f0100018f3e3e3e0000bebebf01000220bebe38000f3900050038000f3900030038000f7100420faa000510be72000fe2000403aa000fe1000212bf38000fe200070f7100280f1b01070f71005b50be0000003e";

/// A file with one ball of radius 10 voxels around voxel (16, 16, 16), at a
/// scale of 0.5 and moved 100 units along X.
pub struct Fixture {
    pub version: u32,
    pub compression: u32,
    pub half: bool,
    pub level_set: bool,
    /// Extra root children holding nothing but inactive interior tiles.
    pub hollow_roots: usize,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            version: 224,
            compression: 0,
            half: false,
            level_set: true,
            hollow_roots: 0,
        }
    }
}

impl Fixture {
    fn value(&self, [x, y, z]: [i32; 3]) -> f32 {
        let d = [x, y, z]
            .map(|v| (v - 16) as f32)
            .iter()
            .map(|v| v * v)
            .sum::<f32>()
            .sqrt();
        if self.level_set {
            (d - 10.).clamp(-3., 3.)
        } else {
            (1. - d / 10.).max(0.)
        }
    }

    fn values(&self, out: &mut Vec<u8>, values: &[f32], active: &[u8]) {
        // Everything stored, or only active values plus one inactive one.
        let masked = self.version >= 222 && self.compression & ACTIVE_MASK != 0;
        let outside = if self.level_set { 3f32 } else { 0. };
        let negative = |i: usize| self.level_set && values[i] < 0.;
        let mut stored = values.to_vec();
        if self.version >= 222 {
            out.push(if masked { 3 } else { 6 });
        }
        if masked {
            // Flag 3: the mask picks the background over its negative.
            let mut mask = vec![0u8; values.len() / 8];
            for i in 0..values.len() {
                if !negative(i) {
                    mask[i / 8] |= 1 << (i % 8);
                }
                assert!(bit(active, i) || values[i].abs() == outside);
            }
            out.extend(mask);
            stored = (0..values.len())
                .filter(|i| bit(active, *i))
                .map(|i| values[i])
                .collect();
        }
        let raw: Vec<u8> = if self.half {
            stored
                .iter()
                .flat_map(|v| {
                    // Quarter steps are exact in half precision.
                    let v = (v * 4.).round() / 4.;
                    if v == 0. {
                        return [0, 0];
                    }
                    let exponent = v.abs().log2().floor() as i32;
                    let mantissa = ((v.abs() / 2f32.powi(exponent) - 1.) * 1024.) as u16;
                    let sign = u16::from(v < 0.) << 15;
                    (sign | ((exponent + 15) as u16) << 10 | mantissa).to_le_bytes()
                })
                .collect()
        } else {
            stored.iter().flat_map(|v| v.to_le_bytes()).collect()
        };
        if self.compression & BLOSC != 0 {
            let mut frame = vec![2, 1, 2 | 1 << 5, 4];
            for v in [raw.len(), raw.len(), raw.len() + 16] {
                frame.extend((v as u32).to_le_bytes());
            }
            frame.extend(&raw);
            out.extend((frame.len() as i64).to_le_bytes());
            out.extend(frame);
        } else if self.compression & ZIP != 0 {
            use std::io::Write as _;
            let mut zip = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
            zip.write_all(&raw).unwrap();
            let packed = zip.finish().unwrap();
            out.extend((packed.len() as i64).to_le_bytes());
            out.extend(packed);
        } else {
            out.extend(raw);
        }
    }

    fn node(&self, out: &mut Vec<u8>, log: usize, children: &[usize]) {
        let count = 1 << (3 * log);
        let mut mask = vec![0u8; count / 8];
        for i in children {
            mask[i / 8] |= 1 << (i % 8);
        }
        let active = vec![0u8; count / 8];
        out.extend(&mask);
        out.extend(&active);
        let background = if self.level_set { 3. } else { 0. };
        let stored = if self.version >= 222 {
            count
        } else {
            count - children.len()
        };
        self.values(out, &vec![background; stored], &active);
    }

    pub fn bytes(&self) -> Vec<u8> {
        fn text(out: &mut Vec<u8>, s: &str) {
            out.extend((s.len() as u32).to_le_bytes());
            out.extend(s.as_bytes());
        }
        let mut out = b" BDV\0\0\0\0".to_vec();
        for v in [self.version, 9, 0] {
            out.extend(v.to_le_bytes());
        }
        out.push(1);
        if self.version < 222 {
            out.push(u8::from(self.compression & ZIP != 0));
        }
        out.extend([b'0'; 36]);
        out.extend(0u32.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        text(&mut out, "density");
        text(
            &mut out,
            if self.half {
                "Tree_float_5_4_3_HalfFloat"
            } else {
                "Tree_float_5_4_3"
            },
        );
        text(&mut out, "");
        let offsets = out.len();
        out.extend([0; 24]);
        let start = out.len() as i64;
        if self.version >= 222 {
            out.extend(self.compression.to_le_bytes());
        }
        out.extend(1u32.to_le_bytes());
        text(&mut out, "class");
        text(&mut out, "string");
        text(
            &mut out,
            if self.level_set {
                "level set"
            } else {
                "fog volume"
            },
        );
        text(&mut out, "UniformScaleTranslateMap");
        for v in [
            [100., 0., 0.],
            [0.5; 3],
            [0.5; 3],
            [2.; 3],
            [4.; 3],
            [1.; 3],
        ] {
            out.extend(v.into_iter().flat_map(f64::to_le_bytes));
        }
        out.extend(1u32.to_le_bytes());
        out.extend(if self.level_set { 3f32 } else { 0. }.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend((1 + self.hollow_roots as u32).to_le_bytes());
        out.extend([0; 12]);
        self.node(&mut out, 5, &[0]);
        let leaves: Vec<[i32; 3]> = (0..64).map(|i| [i >> 4, i >> 2 & 3, i & 3]).collect();
        let indices: Vec<usize> = leaves
            .iter()
            .map(|[x, y, z]| (x << 8 | y << 4 | z) as usize)
            .collect();
        self.node(&mut out, 4, &indices);
        let leaf = |[x, y, z]: [i32; 3]| {
            let values: Vec<f32> = (0..512)
                .map(|i| self.value([x * 8 + (i >> 6), y * 8 + (i >> 3 & 7), z * 8 + (i & 7)]))
                .collect();
            let mut active = vec![0u8; 64];
            for (i, v) in values.iter().enumerate() {
                if self.level_set && v.abs() < 3. || !self.level_set && *v > 0. {
                    active[i / 8] |= 1 << (i % 8);
                }
            }
            (values, active)
        };
        for at in &leaves {
            out.extend(leaf(*at).1);
        }
        for i in 1..=self.hollow_roots {
            out.extend(
                [i as i32 * UPPER, 0, 0]
                    .into_iter()
                    .flat_map(i32::to_le_bytes),
            );
            let none = vec![0u8; 4096];
            out.extend(&none);
            out.extend(&none);
            self.values(&mut out, &vec![-3.; 32768], &none);
        }
        let blocks = out.len() as i64;
        for at in &leaves {
            let (values, active) = leaf(*at);
            out.extend(&active);
            if self.version < 222 {
                out.extend(at.iter().flat_map(|v| (v * 8).to_le_bytes()));
                out.push(1);
            }
            self.values(&mut out, &values, &active);
        }
        let end = out.len() as i64;
        for (i, v) in [start, blocks, end].into_iter().enumerate() {
            out[offsets + i * 8..][..8].copy_from_slice(&v.to_le_bytes());
        }
        out
    }
}

/// The ball in world units: center (108, 8, 8), radius 5.
fn assert_ball(volume: &Volume, tolerance: f32) {
    let mesh = &volume.mesh;
    assert!(mesh.triangle_count() > 500, "{}", mesh.triangle_count());
    for triangle in &mesh.triangles {
        let from_center = triangle.map(|[x, y, z]| [x - 108., y - 8., z - 8.]);
        for [x, y, z] in from_center {
            let r = x.hypot(y).hypot(z);
            assert!((r - 5.).abs() < tolerance, "radius {r}");
        }
        // Counterclockwise from outside, like every other loaded mesh.
        let [a, b, c] = from_center;
        let sub = |p: [f32; 3], q: [f32; 3]| -> [f32; 3] { std::array::from_fn(|i| p[i] - q[i]) };
        let (u, v) = (sub(b, a), sub(c, a));
        let normal = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        let facing: f32 = (0..3).map(|i| normal[i] * a[i]).sum();
        assert!(facing >= -1e-4, "inward face {facing}");
    }
}

#[test]
fn level_sets_polygonize_under_every_encoding() {
    for (version, compression, half) in [
        (224, 0, false),
        (224, ZIP, false),
        (224, ZIP | ACTIVE_MASK, false),
        (224, BLOSC | ACTIVE_MASK, false),
        (222, ACTIVE_MASK, true),
        (220, ZIP, false),
        (220, 0, true),
    ] {
        let bytes = Fixture {
            version,
            compression,
            half,
            level_set: true,
            ..Default::default()
        }
        .bytes();
        let volume = load(&bytes).unwrap_or_else(|e| panic!("{version}/{compression}: {e}"));
        assert_eq!(volume.class, GridClass::LevelSet);
        assert_eq!(volume.version, version);
        assert_ball(&volume, if half { 0.12 } else { 0.05 });
    }
}

#[test]
fn fog_volumes_give_a_faint_isosurface() {
    let fixture = Fixture {
        level_set: false,
        compression: ZIP | ACTIVE_MASK,
        ..Default::default()
    };
    let volume = load(&fixture.bytes()).unwrap();
    assert_eq!(
        (volume.class, volume.grid.as_str()),
        (GridClass::Fog, "density")
    );
    // All 32 stored voxels are framed, not just the surface.
    assert_eq!(volume.mesh.bounds(), ([100., 0., 0.], [116., 16., 16.]));
    let radius = |p: &[f32; 3]| (p[0] - 108.).hypot(p[1] - 8.).hypot(p[2] - 8.);
    for p in volume.mesh.triangles.iter().flatten() {
        assert!((4.4..5.01).contains(&radius(p)), "{}", radius(p));
    }
}

#[test]
fn real_blosc_frames_decode() {
    let frame: Vec<u8> = (0..BLOSC_FRAME.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&BLOSC_FRAME[i..i + 2], 16).unwrap())
        .collect();
    let bytes = blosc(&frame, 2048).unwrap();
    for (i, value) in bytes.chunks_exact(4).enumerate() {
        let expected = ((i as f64 / 9.).sin() * 4.).round() / 4.;
        assert_eq!(
            f64::from(f32::from_le_bytes(value.try_into().unwrap())),
            expected
        );
    }
    assert!(blosc(&frame, 2047).is_none());
    for cut in 0..frame.len() {
        assert!(blosc(&frame[..cut], 2048).is_none(), "{cut}");
    }
}

#[test]
fn half_floats_cover_every_class() {
    for (bits, value) in [
        (0x3c00, 1.),
        (0xc100, -2.5),
        (0x0001, 2f32.powi(-24)),
        (0x0400, 2f32.powi(-14)),
        (0x7bff, 65504.),
        (0x7c00, f32::INFINITY),
    ] {
        assert_eq!(half(bits), value);
    }
    assert!(half(0x7e00).is_nan());
}

#[test]
fn inactive_tiles_are_bounded() {
    let hollow = |hollow_roots| {
        Fixture {
            compression: ZIP | ACTIVE_MASK,
            hollow_roots,
            ..Default::default()
        }
        .bytes()
    };
    assert_ball(&load(&hollow(1)).unwrap(), 0.05);
    // 129 upper nodes of 32768 tiles each, from under 2 MB.
    let bytes = hollow(129);
    assert!(bytes.len() < 2 << 20, "{}", bytes.len());
    let message = load(&bytes).err().unwrap();
    assert!(message.contains("Too many"), "{message}");
}

#[test]
fn damaged_files_fail_without_panicking() {
    let good = Fixture {
        compression: ZIP | ACTIVE_MASK,
        ..Default::default()
    }
    .bytes();
    for cut in (0..good.len()).step_by(97) {
        assert!(load(&good[..cut]).is_err(), "{cut}");
    }
    // Every header byte, saturated: lengths, counts, offsets, transforms.
    for at in 0..700 {
        let mut bad = good.clone();
        bad[at] = 0xff;
        let _ = load(&bad);
    }
    assert!(load(b"not a volume").is_err());
    let mut old = good;
    old[8] = 200;
    let message = load(&old).err().unwrap();
    assert!(message.contains("200"), "{message}");
}

/// `OMNI_VDB=file.vdb cargo test -p omni-core -- --ignored real_volume`
#[test]
#[ignore = "reads the file named by OMNI_VDB"]
fn real_volume() {
    let path = std::env::var("OMNI_VDB").unwrap();
    let start = std::time::Instant::now();
    let volume = load(&std::fs::read(&path).unwrap()).unwrap();
    println!(
        "{path}: v{} {} {:?} {} triangles {:?} in {:?}",
        volume.version,
        volume.grid,
        volume.class,
        volume.mesh.triangle_count(),
        volume.mesh.bounds(),
        start.elapsed()
    );
}
