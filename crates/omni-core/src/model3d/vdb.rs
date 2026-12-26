//! Bounded OpenVDB reader: one scalar grid, resampled onto a small dense
//! lattice and polygonized with surface nets. Level sets give their zero
//! surface; fog volumes give a faint isosurface used for framing, picking and
//! the renderers that only draw triangles. Every size in the file is checked
//! against the bytes that are really there, so hostile input fails cleanly.
use super::Mesh;
use super::mesh::MAX_TRIANGLES;

/// OpenVDB files are read whole, so they have their own cap.
pub const VDB_LIMIT: u64 = 128 * 1024 * 1024;
/// Largest lattice edge; the grid is point-sampled down to fit.
const LATTICE: usize = 128;
const MAX_GRIDS: u32 = 256;
/// Decoded voxel values across one grid (about 2 GB of traffic, never held).
const MAX_VALUES: usize = 512 * 1024 * 1024;
/// Tiles kept (about 100 MB). Inactive ones restored from a node's mask take
/// no bytes in the file, so the file's size does not bound them.
const MAX_TILES: usize = 4 << 20;

const ZIP: u32 = 1;
const ACTIVE_MASK: u32 = 2;
const BLOSC: u32 = 4;

type Result<T> = std::result::Result<T, String>;
type Matrix = [[f64; 4]; 4];

fn too_many() -> String {
    "Too many voxels for the viewport.".into()
}

fn broken() -> String {
    "Truncated or damaged OpenVDB file.".into()
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(count).ok_or_else(broken)?;
        let slice = self.bytes.get(self.at..end).ok_or_else(broken)?;
        self.at = end;
        Ok(slice)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("exact length"))
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_le_bytes)
    }
    fn i64(&mut self) -> Result<i64> {
        self.array().map(i64::from_le_bytes)
    }
    fn coord(&mut self) -> Result<[i32; 3]> {
        let mut out = [0; 3];
        for v in &mut out {
            *v = self.array().map(i32::from_le_bytes)?;
        }
        Ok(out)
    }
    fn vec3(&mut self) -> Result<[f64; 3]> {
        let mut out = [0.; 3];
        for v in &mut out {
            *v = self.array().map(f64::from_le_bytes)?;
        }
        Ok(out)
    }
    fn text(&mut self) -> Result<String> {
        let length = self.u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(length)?).into_owned())
    }
    fn seek(&mut self, at: u64) -> Result<()> {
        self.at = usize::try_from(at)
            .ok()
            .filter(|at| *at <= self.bytes.len())
            .ok_or_else(broken)?;
        Ok(())
    }
    /// Metadata entries as `(name, type, bytes)`.
    fn metadata(&mut self) -> Result<Vec<(String, String, &'a [u8])>> {
        let mut entries = Vec::new();
        for _ in 0..self.u32()? {
            let (name, kind) = (self.text()?, self.text()?);
            let length = self.u32()? as usize;
            entries.push((name, kind, self.take(length)?));
        }
        Ok(entries)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridClass {
    LevelSet,
    Fog,
}

/// A readable scalar grid named by the file's directory.
#[derive(Clone, Debug)]
struct Grid {
    name: String,
    class: GridClass,
    double: bool,
    half: bool,
    compression: u32,
    /// Offset of the transform, after the grid's metadata.
    body: usize,
    blocks: u64,
}

/// What the viewport needs from a VDB file.
pub(super) struct Volume {
    pub mesh: Mesh,
    pub grid: String,
    pub class: GridClass,
    /// File format version; Apple's Storm plugin rejects files before 222.
    pub version: u32,
}

/// `(version, readable grids)`.
fn directory(bytes: &[u8]) -> Result<(u32, Vec<Grid>)> {
    let mut r = Reader { bytes, at: 0 };
    if r.take(8)? != b" BDV\0\0\0\0" {
        return Err("Not an OpenVDB file.".into());
    }
    let version = r.u32()?;
    if !(220..=224).contains(&version) {
        return Err(format!("OpenVDB file format {version} is not supported."));
    }
    r.take(8)?; // library version
    if r.u8()? == 0 {
        return Err("OpenVDB files without grid offsets are not supported.".into());
    }
    let mut compression = ZIP | ACTIVE_MASK;
    if version < 222 {
        compression = if r.u8()? != 0 { ZIP } else { 0 };
    }
    r.take(36)?; // UUID
    r.metadata()?;
    let count = r.u32()?;
    if count > MAX_GRIDS {
        return Err("Too many OpenVDB grids.".into());
    }
    let mut grids = Vec::new();
    for _ in 0..count {
        let name = r.text()?;
        let kind = r.text()?;
        let parent = r.text()?;
        let [start, blocks, end] =
            [r.i64()?, r.i64()?, r.i64()?].map(|at| u64::try_from(at).unwrap_or(u64::MAX));
        let half = kind.ends_with("_HalfFloat");
        let tree = kind.trim_end_matches("_HalfFloat");
        let double = tree == "Tree_double_5_4_3";
        // Instanced grids carry no tree of their own.
        if (double || tree == "Tree_float_5_4_3") && parent.is_empty() {
            r.seek(start)?;
            let compression = if version >= 222 {
                r.u32()?
            } else {
                compression
            };
            let metadata = r.metadata()?;
            let level_set = metadata
                .iter()
                .any(|(name, _, value)| name == "class" && *value == b"level set");
            grids.push(Grid {
                // Duplicate names carry a `\x1e<index>` suffix.
                name: name.split('\x1e').next().unwrap_or_default().to_owned(),
                class: if level_set {
                    GridClass::LevelSet
                } else {
                    GridClass::Fog
                },
                double,
                half,
                compression,
                body: r.at,
                blocks,
            });
        }
        r.seek(end)?;
    }
    Ok((version, grids))
}

/// Index space to world space, row-vector convention.
fn transform(r: &mut Reader<'_>) -> Result<Matrix> {
    let scaled = |[x, y, z]: [f64; 3], [tx, ty, tz]: [f64; 3]| {
        [
            [x, 0., 0., 0.],
            [0., y, 0., 0.],
            [0., 0., z, 0.],
            [tx, ty, tz, 1.],
        ]
    };
    let kind = r.text()?;
    Ok(match kind.as_str() {
        "UniformScaleMap" | "ScaleMap" => {
            let scale = r.vec3()?;
            r.take(4 * 24)?;
            scaled(scale, [0.; 3])
        }
        "UniformScaleTranslateMap" | "ScaleTranslateMap" => {
            let translation = r.vec3()?;
            let scale = r.vec3()?;
            r.take(4 * 24)?;
            scaled(scale, translation)
        }
        "TranslationMap" => scaled([1.; 3], r.vec3()?),
        "AffineMap" | "UnitaryMap" => {
            let mut matrix = [[0.; 4]; 4];
            for value in matrix.iter_mut().flatten() {
                *value = r.array().map(f64::from_le_bytes)?;
            }
            matrix
        }
        _ => return Err(format!("OpenVDB {kind} transforms are not supported.")),
    })
}

fn bit(mask: &[u8], index: usize) -> bool {
    mask[index / 8] >> (index % 8) & 1 == 1
}

fn ones(mask: &[u8]) -> usize {
    mask.iter().map(|b| b.count_ones() as usize).sum()
}

struct Decoder<'g> {
    grid: &'g Grid,
    version: u32,
    background: f32,
    budget: usize,
}

impl Decoder<'_> {
    fn scalar(&self, r: &mut Reader<'_>) -> Result<f32> {
        Ok(if self.grid.double {
            f64::from_le_bytes(r.array()?) as f32
        } else {
            f32::from_le_bytes(r.array()?)
        })
    }

    /// `count` packed values, decompressed.
    fn raw(&mut self, r: &mut Reader<'_>, count: usize) -> Result<Vec<f32>> {
        self.budget = self.budget.checked_sub(count).ok_or_else(too_many)?;
        let width = match (self.grid.half, self.grid.double) {
            (true, _) => 2,
            (false, true) => 8,
            (false, false) => 4,
        };
        let size = count * width;
        let unpacked;
        let data: &[u8] = if self.grid.compression & (BLOSC | ZIP) != 0 {
            let stored = r.i64()?;
            let length = usize::try_from(stored.unsigned_abs()).map_err(|_| broken())?;
            let packed = r.take(length)?;
            if stored <= 0 {
                packed
            } else if self.grid.compression & BLOSC != 0 {
                unpacked = blosc(packed, size).ok_or_else(broken)?;
                &unpacked
            } else {
                unpacked = inflate(packed, size)?;
                &unpacked
            }
        } else {
            r.take(size)?
        };
        if data.len() != size {
            return Err(broken());
        }
        Ok(match width {
            2 => data
                .chunks_exact(2)
                .map(|b| half(u16::from_le_bytes([b[0], b[1]])))
                .collect(),
            4 => data
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().expect("four bytes")))
                .collect(),
            _ => data
                .chunks_exact(8)
                .map(|b| f64::from_le_bytes(b.try_into().expect("eight bytes")) as f32)
                .collect(),
        })
    }

    /// A node's values with inactive ones restored from their mask.
    fn values(&mut self, r: &mut Reader<'_>, count: usize, active: &[u8]) -> Result<Vec<f32>> {
        if self.version < 222 {
            return self.raw(r, count);
        }
        let flag = r.u8()?;
        if flag > 6 {
            return Err(broken());
        }
        let mut off = if flag == 0 {
            self.background
        } else {
            -self.background
        };
        let mut alternate = self.background;
        if matches!(flag, 2 | 4 | 5) {
            off = self.scalar(r)?;
            if flag == 5 {
                alternate = self.scalar(r)?;
            }
        }
        let selection = if matches!(flag, 3..=5) {
            Some(r.take(count / 8)?)
        } else {
            None
        };
        if self.grid.compression & ACTIVE_MASK == 0 || flag == 6 {
            return self.raw(r, count);
        }
        let mut packed = self.raw(r, ones(active))?.into_iter();
        (0..count)
            .map(|i| {
                if bit(active, i) {
                    packed.next().ok_or_else(broken)
                } else if selection.is_some_and(|mask| bit(mask, i)) {
                    Ok(alternate)
                } else {
                    Ok(off)
                }
            })
            .collect()
    }
}

/// IEEE half to single precision.
fn half(bits: u16) -> f32 {
    let sign = if bits >> 15 == 1 { -1. } else { 1. };
    let mantissa = f32::from(bits & 0x3ff);
    match bits >> 10 & 0x1f {
        0 => sign * mantissa * 2f32.powi(-24),
        31 if mantissa == 0. => sign * f32::INFINITY,
        31 => f32::NAN,
        exponent => sign * (1. + mantissa / 1024.) * 2f32.powi(i32::from(exponent) - 15),
    }
}

fn inflate(packed: &[u8], size: usize) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let mut out = Vec::with_capacity(size);
    flate2::read::ZlibDecoder::new(packed)
        .take(size as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| broken())?;
    Ok(out)
}

/// One Blosc 1 frame of exactly `size` bytes, as OpenVDB writes them: LZ4
/// blocks with an optional byte shuffle.
fn blosc(frame: &[u8], size: usize) -> Option<Vec<u8>> {
    const SHUFFLED: u8 = 1;
    const STORED: u8 = 2;
    const BIT_SHUFFLED: u8 = 4;
    const UNSPLIT: u8 = 16;
    let word = |at: usize| super::le32(frame, at).map(|v| v as usize);
    let (flags, width) = (*frame.get(2)?, usize::from(*frame.get(3)?).max(1));
    let block = word(8)?;
    if word(4)? != size || flags & BIT_SHUFFLED != 0 {
        return None;
    }
    if flags & STORED != 0 {
        return frame.get(16..16 + size).map(<[u8]>::to_vec);
    }
    if flags >> 5 != 1 || block == 0 {
        return None;
    }
    let mut out = Vec::with_capacity(size);
    for index in 0..size.div_ceil(block) {
        let length = block.min(size - index * block);
        let split = flags & UNSPLIT == 0 && width <= 16 && block / width >= 128 && length == block;
        let parts = if split { width } else { 1 };
        let part = length / parts;
        let mut at = word(16 + index * 4)?;
        let mut data = Vec::with_capacity(length);
        for _ in 0..parts {
            let packed = word(at)?;
            let source = frame.get(at + 4..(at + 4).checked_add(packed)?)?;
            at += 4 + packed;
            if packed == part {
                data.extend_from_slice(source);
            } else {
                data.extend(lz4(source, part)?);
            }
        }
        if data.len() != length {
            return None;
        }
        if flags & SHUFFLED != 0 && width > 1 {
            let count = length / width;
            let start = out.len();
            out.resize(start + length, 0);
            for (i, byte) in data.iter().enumerate() {
                let to = if i < count * width {
                    i % count * width + i / count
                } else {
                    i
                };
                out[start + to] = *byte;
            }
        } else {
            out.extend(data);
        }
    }
    Some(out)
}

/// One raw LZ4 block of exactly `size` bytes.
fn lz4(mut source: &[u8], size: usize) -> Option<Vec<u8>> {
    fn length(source: &mut &[u8], nibble: u8) -> Option<usize> {
        let mut total = usize::from(nibble);
        if nibble == 15 {
            loop {
                let byte = *source.split_off_first()?;
                total += usize::from(byte);
                if byte != 255 {
                    break;
                }
            }
        }
        Some(total)
    }
    let mut out = Vec::with_capacity(size);
    loop {
        let token = *source.split_off_first()?;
        let literals = length(&mut source, token >> 4)?;
        out.extend_from_slice(source.split_off(..literals)?);
        if source.is_empty() {
            return (out.len() == size).then_some(out);
        }
        let offset = source.split_off(..2)?;
        let offset = usize::from(u16::from_le_bytes([offset[0], offset[1]]));
        let count = length(&mut source, token & 15)? + 4;
        let from = out.len().checked_sub(offset).filter(|_| offset > 0)?;
        if out.len() + count > size {
            return None;
        }
        for i in from..from + count {
            out.push(out[i]);
        }
    }
}

/// Point samples of the grid, `step` voxels apart, with one sample of
/// background around the data so every surface closes.
struct Lattice {
    origin: [i32; 3],
    step: i32,
    size: [usize; 3],
    values: Vec<f32>,
    /// Samples written so far; overlapping nodes in a hostile file would
    /// otherwise cost the whole lattice each.
    written: usize,
}

impl Lattice {
    fn new(min: [i32; 3], max: [i32; 3], step: i32, background: f32) -> Self {
        let origin = min.map(|v| (v.div_euclid(step) - 1) * step);
        let size: [usize; 3] = std::array::from_fn(|i| {
            ((i64::from(max[i]) - i64::from(origin[i])) / i64::from(step)) as usize + 2
        });
        Self {
            origin,
            step,
            size,
            values: vec![background; size.iter().product()],
            written: 0,
        }
    }
    fn index(&self, [x, y, z]: [usize; 3]) -> usize {
        (z * self.size[1] + y) * self.size[0] + x
    }
    /// Lattice samples inside the `dim`-wide cube at `origin`.
    fn samples(&self, origin: [i32; 3], dim: i32) -> [std::ops::Range<usize>; 3] {
        std::array::from_fn(|i| {
            let from = i64::from(origin[i]) - i64::from(self.origin[i]);
            let step = i64::from(self.step);
            let clamp = |v: i64| {
                (v + step - 1)
                    .div_euclid(step)
                    .clamp(0, self.size[i] as i64) as usize
            };
            clamp(from)..clamp(from + i64::from(dim))
        })
    }
    fn fill(
        &mut self,
        origin: [i32; 3],
        dim: i32,
        value: impl Fn([usize; 3]) -> f32,
    ) -> Result<()> {
        let [xs, ys, zs] = self.samples(origin, dim);
        self.written += xs.len() * ys.len() * zs.len();
        if self.written > 64 * LATTICE.pow(3) {
            return Err(broken());
        }
        for z in zs {
            for y in ys.clone() {
                for x in xs.clone() {
                    let at = [x, y, z];
                    // Offset of this sample inside the cube, in voxels.
                    let local = std::array::from_fn(|i| {
                        (at[i] as i64 * i64::from(self.step) + i64::from(self.origin[i])
                            - i64::from(origin[i])) as usize
                    });
                    let index = self.index(at);
                    self.values[index] = value(local);
                }
            }
        }
        Ok(())
    }
}

struct Internal {
    origin: [i32; 3],
    /// Edge of one child, in voxels.
    child: i32,
    log: usize,
    children: Vec<u8>,
    active: Vec<u8>,
    values: Vec<f32>,
}

impl Internal {
    fn read(
        r: &mut Reader<'_>,
        decoder: &mut Decoder<'_>,
        origin: [i32; 3],
        log: usize,
        child: i32,
    ) -> Result<Self> {
        let count = 1usize << (3 * log);
        let children = r.take(count / 8)?.to_vec();
        let active = r.take(count / 8)?.to_vec();
        let values = if decoder.version >= 222 {
            decoder.values(r, count, &active)?
        } else {
            // Older files store values only where there is no child.
            let mut packed = decoder.raw(r, count - ones(&children))?.into_iter();
            (0..count)
                .map(|i| {
                    if bit(&children, i) {
                        0.
                    } else {
                        packed.next().unwrap_or_default()
                    }
                })
                .collect()
        };
        Ok(Self {
            origin,
            child,
            log,
            children,
            active,
            values,
        })
    }
    /// Child origins are x-major: `x << 2log | y << log | z`.
    fn place(&self, index: usize) -> Result<[i32; 3]> {
        let mask = (1 << self.log) - 1;
        let local = [
            index >> (2 * self.log),
            index >> self.log & mask,
            index & mask,
        ];
        let mut out = self.origin;
        for (value, i) in out.iter_mut().zip(local) {
            *value = value
                .checked_add(i as i32 * self.child)
                .ok_or_else(broken)?;
        }
        Ok(out)
    }
    fn child_origins(&self) -> Result<Vec<[i32; 3]>> {
        (0..self.values.len())
            .filter(|i| bit(&self.children, *i))
            .map(|i| self.place(i))
            .collect()
    }
}

struct Tile {
    origin: [i32; 3],
    dim: i32,
    value: f32,
    active: bool,
}

/// Tree topology in file order.
struct Tree {
    background: f32,
    tiles: Vec<Tile>,
    leaves: Vec<[i32; 3]>,
}

const LEAF: i32 = 8;
const LOWER: i32 = LEAF * 16;
const UPPER: i32 = LOWER * 32;

fn topology(r: &mut Reader<'_>, decoder: &mut Decoder<'_>) -> Result<Tree> {
    if r.u32()? != 1 {
        return Err("OpenVDB trees with several buffers are not supported.".into());
    }
    decoder.background = decoder.scalar(r)?;
    let mut tree = Tree {
        background: decoder.background,
        tiles: Vec::new(),
        leaves: Vec::new(),
    };
    let (tiles, roots) = (r.u32()?, r.u32()?);
    if tiles as usize > MAX_TILES {
        return Err(too_many());
    }
    for _ in 0..tiles {
        tree.tiles.push(Tile {
            origin: r.coord()?,
            dim: UPPER,
            value: decoder.scalar(r)?,
            active: r.u8()? != 0,
        });
    }
    let background = tree.background;
    let node_tiles = |node: &Internal, tiles: &mut Vec<Tile>| -> Result<()> {
        for (i, value) in node.values.iter().enumerate() {
            let active = bit(&node.active, i);
            if !bit(&node.children, i) && (active || *value != background) {
                if tiles.len() >= MAX_TILES {
                    return Err(too_many());
                }
                tiles.push(Tile {
                    origin: node.place(i)?,
                    dim: node.child,
                    value: *value,
                    active,
                });
            }
        }
        Ok(())
    };
    for _ in 0..roots {
        let origin = r.coord()?;
        let upper = Internal::read(r, decoder, origin, 5, LOWER)?;
        node_tiles(&upper, &mut tree.tiles)?;
        for origin in upper.child_origins()? {
            let lower = Internal::read(r, decoder, origin, 4, LEAF)?;
            node_tiles(&lower, &mut tree.tiles)?;
            for origin in lower.child_origins()? {
                r.take(64)?; // value mask, repeated with the buffer
                tree.leaves.push(origin);
            }
        }
    }
    Ok(tree)
}

/// The grid the viewport shows: a level set first, then `density`, then
/// whatever scalar grid comes first.
fn choose(grids: Vec<Grid>) -> Option<Grid> {
    grids.into_iter().min_by_key(|grid| {
        (
            grid.class != GridClass::LevelSet,
            !grid.name.eq_ignore_ascii_case("density"),
        )
    })
}

/// Active index-space bounds across leaves and active tiles.
fn grid_bounds(tree: &Tree) -> Result<([i32; 3], [i32; 3])> {
    let mut min = [i32::MAX; 3];
    let mut max = [i32::MIN; 3];
    let extents = tree.leaves.iter().map(|origin| (*origin, LEAF)).chain(
        tree.tiles
            .iter()
            .filter(|tile| tile.active)
            .map(|tile| (tile.origin, tile.dim)),
    );
    for (origin, dim) in extents {
        // Far beyond any real grid, and keeps lattice arithmetic in range.
        if origin.iter().any(|v| v.unsigned_abs() > 1 << 30) {
            return Err(broken());
        }
        for i in 0..3 {
            min[i] = min[i].min(origin[i]);
            max[i] = max[i].max(origin[i].checked_add(dim).ok_or_else(broken)?);
        }
    }
    if min[0] > max[0] {
        return Err("The OpenVDB grid is empty.".into());
    }
    Ok((min, max))
}

fn world_bounds(matrix: &Matrix, min: [i32; 3], max: [i32; 3]) -> ([f32; 3], [f32; 3]) {
    let corners = (0..8).map(|c| {
        let at = std::array::from_fn(|i| f64::from(if c >> i & 1 == 0 { min[i] } else { max[i] }));
        place(matrix, at)
    });
    let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for corner in corners {
        for i in 0..3 {
            lo[i] = lo[i].min(corner[i]);
            hi[i] = hi[i].max(corner[i]);
        }
    }
    (lo, hi)
}

fn box_triangles(lo: [f32; 3], hi: [f32; 3]) -> Vec<[[f32; 3]; 3]> {
    let c = [
        [lo[0], lo[1], lo[2]],
        [hi[0], lo[1], lo[2]],
        [lo[0], hi[1], lo[2]],
        [hi[0], hi[1], lo[2]],
        [lo[0], lo[1], hi[2]],
        [hi[0], lo[1], hi[2]],
        [lo[0], hi[1], hi[2]],
        [hi[0], hi[1], hi[2]],
    ];
    vec![
        [c[0], c[2], c[3]],
        [c[0], c[3], c[1]],
        [c[4], c[5], c[7]],
        [c[4], c[7], c[6]],
        [c[0], c[1], c[5]],
        [c[0], c[5], c[4]],
        [c[2], c[6], c[7]],
        [c[2], c[7], c[3]],
        [c[0], c[4], c[6]],
        [c[0], c[6], c[2]],
        [c[1], c[3], c[7]],
        [c[1], c[7], c[5]],
    ]
}

/// Fast topology-only bounding-box preview mesh for progressive loading.
/// Reads directory, transform, and tree topology without decompressing leaf
/// voxel buffers or running surface nets.
pub fn preview_bounds(bytes: &[u8]) -> Result<Mesh> {
    if bytes.len() as u64 > VDB_LIMIT {
        return Err("OpenVDB files are limited to 128 MiB in the viewport.".into());
    }
    let (version, grids) = directory(bytes)?;
    let grid = choose(grids).ok_or("No float or double OpenVDB grid to display.")?;
    let mut r = Reader {
        bytes,
        at: grid.body,
    };
    let matrix = transform(&mut r)?;
    if !matrix.iter().flatten().all(|v| v.is_finite()) {
        return Err(broken());
    }
    let mut decoder = Decoder {
        grid: &grid,
        version,
        background: 0.,
        budget: MAX_VALUES,
    };
    let tree = topology(&mut r, &mut decoder)?;
    let (min, max) = grid_bounds(&tree)?;
    let (lo, hi) = world_bounds(&matrix, min, max);
    let mut mesh = Mesh::from_triangles(box_triangles(lo, hi)).map_err(str::to_owned)?;
    mesh.set_bounds(lo, hi).map_err(str::to_owned)?;
    Ok(mesh)
}

pub(super) fn load(bytes: &[u8]) -> Result<Volume> {
    if bytes.len() as u64 > VDB_LIMIT {
        return Err("OpenVDB files are limited to 128 MiB in the viewport.".into());
    }
    let (version, grids) = directory(bytes)?;
    let grid = choose(grids).ok_or("No float or double OpenVDB grid to display.")?;
    let mut r = Reader {
        bytes,
        at: grid.body,
    };
    let matrix = transform(&mut r)?;
    if !matrix.iter().flatten().all(|v| v.is_finite()) {
        return Err(broken());
    }
    let mut decoder = Decoder {
        grid: &grid,
        version,
        background: 0.,
        budget: MAX_VALUES,
    };
    let tree = topology(&mut r, &mut decoder)?;
    let (min, max) = grid_bounds(&tree)?;
    let span = (0..3)
        .map(|i| i64::from(max[i]) - i64::from(min[i]))
        .max()
        .unwrap_or(1);
    let mut step =
        i32::try_from((span + LATTICE as i64 - 1) / LATTICE as i64).map_err(|_| broken())?;
    let leaves = r.at;
    loop {
        r.seek(if version >= 222 {
            grid.blocks
        } else {
            leaves as u64
        })?;
        decoder.budget = MAX_VALUES;
        let mut lattice = Lattice::new(min, max, step, tree.background);
        for tile in &tree.tiles {
            lattice.fill(tile.origin, tile.dim, |_| tile.value)?;
        }
        for origin in &tree.leaves {
            let active = r.take(64)?;
            if version < 222 {
                r.take(12)?;
                if r.u8()? != 1 {
                    return Err("OpenVDB leaves with several buffers are not supported.".into());
                }
            }
            let values = decoder.values(&mut r, 512, active)?;
            lattice.fill(*origin, LEAF, |[x, y, z]| values[x << 6 | y << 3 | z])?;
        }
        let (iso, solid_above) = match grid.class {
            GridClass::LevelSet => (0., false),
            GridClass::Fog => {
                let peak = lattice
                    .values
                    .iter()
                    .copied()
                    .filter(|v| v.is_finite())
                    .fold(0f32, f32::max);
                (peak * 0.05, true)
            }
        };
        let triangles = surface(&lattice, iso, solid_above, &matrix);
        if triangles.len() > MAX_TRIANGLES {
            step = step.checked_mul(2).ok_or_else(broken)?;
            continue;
        }
        let mut mesh =
            Mesh::from_triangles(triangles).map_err(|_| "The OpenVDB grid has no surface.")?;
        if grid.class == GridClass::Fog {
            // Fog reaches past its isosurface: frame every active voxel.
            let (lo, hi) = world_bounds(&matrix, min, max);
            mesh.set_bounds(lo, hi)?;
        }
        return Ok(Volume {
            mesh,
            grid: grid.name.clone(),
            class: grid.class,
            version,
        });
    }
}

fn place(matrix: &Matrix, index: [f64; 3]) -> [f32; 3] {
    std::array::from_fn(|c| {
        (index[0] * matrix[0][c] + index[1] * matrix[1][c] + index[2] * matrix[2][c] + matrix[3][c])
            as f32
    })
}

/// Naive surface nets: one vertex per crossing cell, one quad per crossing
/// edge, wound to face away from the solid side.
fn surface(lattice: &Lattice, iso: f32, solid_above: bool, matrix: &Matrix) -> Vec<[[f32; 3]; 3]> {
    let [nx, ny, nz] = lattice.size;
    // Signed distance-like value: negative inside.
    let field = |at: [usize; 3]| {
        let v = lattice.values[lattice.index(at)] - iso;
        let v = if v.is_finite() { v } else { 1. };
        if solid_above { -v } else { v }
    };
    let world = |p: [f32; 3]| -> [f32; 3] {
        let index: [f64; 3] = std::array::from_fn(|i| {
            f64::from(lattice.origin[i]) + f64::from(p[i]) * f64::from(lattice.step)
        });
        place(matrix, index)
    };
    let mirrored = {
        let m = matrix;
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
            < 0.
    };
    let mut vertices = Vec::new();
    let mut cells = vec![u32::MAX; lattice.values.len()];
    for z in 0..nz - 1 {
        for y in 0..ny - 1 {
            for x in 0..nx - 1 {
                let corner = |i: usize| [x + (i & 1), y + (i >> 1 & 1), z + (i >> 2)];
                let values: [f32; 8] = std::array::from_fn(|i| field(corner(i)));
                let inside = values.iter().filter(|v| **v < 0.).count();
                if inside == 0 || inside == 8 {
                    continue;
                }
                let (mut sum, mut crossings) = ([0f32; 3], 0f32);
                for a in 0..8 {
                    for axis in 0..3 {
                        let b = a | 1 << axis;
                        if b == a || (values[a] < 0.) == (values[b] < 0.) {
                            continue;
                        }
                        let t = values[a] / (values[a] - values[b]);
                        for (i, value) in sum.iter_mut().enumerate() {
                            *value += (a >> i & 1) as f32 + if i == axis { t } else { 0. };
                        }
                        crossings += 1.;
                    }
                }
                cells[lattice.index([x, y, z])] = vertices.len() as u32;
                vertices.push(world([
                    x as f32 + sum[0] / crossings,
                    y as f32 + sum[1] / crossings,
                    z as f32 + sum[2] / crossings,
                ]));
            }
        }
    }
    let mut triangles = Vec::new();
    for z in 1..nz - 1 {
        for y in 1..ny - 1 {
            for x in 1..nx - 1 {
                let at = [x, y, z];
                let here = field(at) < 0.;
                for axis in 0..3 {
                    let mut next = at;
                    next[axis] += 1;
                    if here == (field(next) < 0.) {
                        continue;
                    }
                    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                    // The four cells around this edge, counterclockwise
                    // about the positive axis.
                    let quad = [(1, 1), (0, 1), (0, 0), (1, 0)].map(|(du, dv)| {
                        let mut cell = at;
                        cell[u] -= du;
                        cell[v] -= dv;
                        cells[lattice.index(cell)]
                    });
                    if quad.contains(&u32::MAX) {
                        continue;
                    }
                    let [a, b, c, d] = quad.map(|i| vertices[i as usize]);
                    if here != mirrored {
                        triangles.extend([[a, b, c], [a, c, d]]);
                    } else {
                        triangles.extend([[a, c, b], [a, d, c]]);
                    }
                }
            }
        }
    }
    triangles
}

#[cfg(test)]
pub(super) mod tests;
