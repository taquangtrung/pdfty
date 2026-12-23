//! Packets (ITU-T T.800, Annex B): which code-blocks each precinct holds,
//! and which of their passes each packet adds.

use super::super::work::{Failure, Work};
use super::blocks::{Band, Segment, passes_together};
use super::codestream::{Area, BlockStyle, Order, OrderChange, TileData, halve};

// ========================================================================
// Constants
// ========================================================================

/// What a marker before a packet and one after its header start with, and
/// the length of the former.
const PACKET_START: [u8; 2] = [0xFF, 0x91];
const PACKET_START_LEN: usize = 6;
const HEADER_END: [u8; 2] = [0xFF, 0x92];

/// The bits a code-block's lengths start with.
const START_LENGTH_BITS: u32 = 3;
/// The most bits a length has; the data is never as long.
const MAX_LENGTH_BITS: u32 = 32;

/// More empty planes than any code-block has.
const MAX_EMPTY_PLANES: u32 = 80;

/// A precinct costs a packet at least a byte, but data that is cut short
/// may have fewer: how many precincts any tile may have.
const FREE_PRECINCTS: u64 = 1 << 18;

/// The work of one precinct or code-block: its memory, mostly.
const PRECINCT_WORK: u64 = 256;
const BLOCK_WORK: u64 = 256;

// ========================================================================
// Data Structures
// ========================================================================

/// A tile's component, by resolution from the lowest.
pub(super) struct TileComponent {
    pub(super) resolutions: Vec<Resolution>,
    pub(super) style: BlockStyle,
}

pub(super) struct Resolution {
    pub(super) bands: Vec<BandArea>,
    /// Whether the image is made with it, or only its packets' lengths
    /// matter.
    pub(super) is_kept: bool,
    /// The log2 of its code-blocks' sides.
    block_bits: [u32; 2],
    precinct_bits: [u32; 2],
    /// How many precincts there are across and down.
    precinct_grid: [u32; 2],
    pub(super) precincts: Vec<Precinct>,
    /// How many reference grid places one of its own is.
    scale: [u64; 2],
    size: Area,
}

/// One band of a resolution.
#[derive(Clone, Copy, Debug)]
pub(super) struct BandArea {
    pub(super) area: Area,
    pub(super) kind: Band,
    /// Where it lies in the component's plane of coefficients.
    pub(super) place: [usize; 2],
}

/// The code-blocks of each band that lie in one precinct. They are made
/// with its first packet.
#[derive(Default)]
pub(super) struct Precinct {
    pub(super) bands: Vec<PrecinctBand>,
    is_made: bool,
    layers_read: u16,
}

pub(super) struct PrecinctBand {
    pub(super) blocks: Vec<Block>,
    empty_planes: TagTree,
    first_layers: TagTree,
    /// How many code-blocks there are across.
    grid_width: u32,
}

/// A code-block, and the data read of it.
pub(super) struct Block {
    pub(super) area: Area,
    chunks: Vec<Chunk>,
    pub(super) empty_planes: u32,
    is_included: bool,
    length_bits: u32,
    passes: u32,
    /// How many passes there are once those coded as one with the last are
    /// all read.
    run_end: u32,
}

/// Passes that one packet adds to a code-block.
#[derive(Clone, Copy, Debug)]
struct Chunk {
    /// Whether their data is cut short.
    is_cut: bool,
    /// Whether they start a new run of passes coded as one.
    is_start: bool,
    len: usize,
    passes: u32,
    /// Where their data starts in the tile's.
    start: usize,
}

/// A tree of numbers, each node the least of up to four below it, of which
/// a packet tells only as much as it needs.
struct TagTree {
    /// For each level from the leaves up, where it starts and its width.
    levels: Vec<(u32, u32)>,
    nodes: Vec<Node>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Node {
    /// Whether the number is `least`, or only no less.
    is_known: bool,
    least: u32,
}

/// The bits of packets' headers.
struct HeaderBits<'a> {
    data: &'a [u8],
    last: u8,
    left: u32,
    position: usize,
}

/// One precinct's place in the order.
#[derive(Clone, Copy, Debug)]
struct Place {
    component: u16,
    precinct: u32,
    resolution: u8,
    /// Its first place on the reference grid, by row.
    start: [u64; 2],
}

// ========================================================================
// TagTree
// ========================================================================

impl TagTree {
    fn new(width: u32, height: u32) -> Self {
        let (mut width, mut height) = (width, height);
        let (mut levels, mut count) = (Vec::new(), 0);
        loop {
            levels.push((count, width));
            count += width * height;
            if width * height <= 1 {
                break;
            }
            (width, height) = (width.div_ceil(2), height.div_ceil(2));
        }
        Self { levels, nodes: vec![Node::default(); count as usize] }
    }

    /// Whether the number at `x` and `y` is less than `limit`, reading the
    /// bits that say so.
    fn is_below(&mut self, [x, y]: [u32; 2], limit: u32, bits: &mut HeaderBits<'_>) -> Result<bool, Failure> {
        let mut least = 0;
        let mut is_known = false;
        for (level, &(start, width)) in self.levels.iter().enumerate().rev() {
            let node = &mut self.nodes[(start + (y >> level) * width + (x >> level)) as usize];
            node.least = node.least.max(least);
            while !node.is_known && node.least < limit {
                if bits.read(1)? == 1 {
                    node.is_known = true;
                } else {
                    node.least += 1;
                }
            }
            (least, is_known) = (node.least, node.is_known);
        }
        Ok(is_known && least < limit)
    }
}

// ========================================================================
// HeaderBits
// ========================================================================

impl HeaderBits<'_> {
    /// The next `count` bits, at most 32, as a number. After a byte of
    /// ones, the next has seven.
    fn read(&mut self, count: u32) -> Result<u32, Failure> {
        let mut bits = 0;
        for _ in 0..count {
            if self.left == 0 {
                let next = *self.data.get(self.position).ok_or(Failure::Damaged("the packets are cut short"))?;
                let is_after_ones = self.last == 0xFF;
                if is_after_ones && next & 0x80 != 0 {
                    return Err(Failure::Damaged("a marker inside a packet's header"));
                }
                self.left = if is_after_ones { 7 } else { 8 };
                self.last = next;
                self.position += 1;
            }
            self.left -= 1;
            bits = bits << 1 | u32::from(self.last >> self.left & 1);
        }
        Ok(bits)
    }

    /// Ends a header: the next starts on a byte.
    fn align(&mut self) {
        if self.last == 0xFF {
            self.position += 1;
        }
        (self.last, self.left) = (0, 0);
    }

    /// How many passes a packet adds to a code-block.
    fn passes(&mut self) -> Result<u32, Failure> {
        if self.read(1)? == 0 {
            return Ok(1);
        }
        if self.read(1)? == 0 {
            return Ok(2);
        }
        Ok(match self.read(2)? {
            3 => match self.read(5)? {
                31 => 37 + self.read(7)?,
                more => 6 + more,
            },
            more => 3 + more,
        })
    }

    /// Skips `marker`, `len` bytes with its parameters, if it comes next.
    fn skip_marker(&mut self, marker: [u8; 2], len: usize) {
        if self.data.get(self.position..).is_some_and(|rest| rest.starts_with(&marker)) {
            self.position += len;
        }
    }
}

// ========================================================================
// Resolution
// ========================================================================

impl Resolution {
    /// A resolution of `bands` that lies in `size`, each place of which is
    /// `scale` places of the reference grid, for a tile of `data_len`
    /// bytes. The bits are the log2 of the sides of its code-blocks and
    /// precincts.
    pub(super) fn new(
        size: Area,
        bands: Vec<BandArea>,
        [block_bits, precinct_bits]: [[u32; 2]; 2],
        scale: [u64; 2],
        is_kept: bool,
        data_len: usize,
        work: &mut Work<'_>,
    ) -> Result<Self, Failure> {
        // Above the lowest resolution, a band has half a precinct's sides.
        let halving = u32::from(bands.len() > 1);
        if precinct_bits.iter().any(|&bits| bits < halving) {
            return Err(Failure::Damaged("a precinct smaller than a pixel"));
        }
        let precinct_grid = if size.is_empty() {
            [0, 0]
        } else {
            [0, 1].map(|axis| {
                let bits = precinct_bits[axis];
                halve(size.end[axis], bits) - (size.start[axis] >> bits)
            })
        };
        let count = u64::from(precinct_grid[0]) * u64::from(precinct_grid[1]);
        if count > FREE_PRECINCTS.max(data_len as u64) {
            return Err(Failure::Exhausted);
        }
        work.spend(count * PRECINCT_WORK)?;
        Ok(Self {
            block_bits: [0, 1].map(|axis| block_bits[axis].min(precinct_bits[axis] - halving)),
            bands,
            is_kept,
            precinct_bits,
            precinct_grid,
            precincts: (0..count).map(|_| Precinct::default()).collect(),
            scale,
            size,
        })
    }

    /// Where the precinct `index` starts, in the resolution's own places.
    fn precinct_start(&self, index: u32) -> [u64; 2] {
        let place = [index % self.precinct_grid[0], index / self.precinct_grid[0]];
        [0, 1].map(|axis| {
            let bits = self.precinct_bits[axis];
            u64::from((self.size.start[axis] >> bits) + place[axis]) << bits
        })
    }

    /// Makes the code-blocks of the precinct `index`.
    fn make_precinct(&mut self, index: u32, work: &mut Work<'_>) -> Result<(), Failure> {
        let start = self.precinct_start(index);
        let halving = u32::from(self.bands.len() > 1);
        let mut bands = Vec::with_capacity(self.bands.len());
        for band in &self.bands {
            let edge = |axis: usize, places: u64| {
                let at = (start[axis] + (places << self.precinct_bits[axis])) >> halving;
                at.min(u32::MAX.into()) as u32
            };
            let precinct = Area { end: [edge(0, 1), edge(1, 1)], start: [edge(0, 0), edge(1, 0)] };
            let area = band.area.within(precinct);
            let bits = self.block_bits;
            let grid = if area.is_empty() {
                Area { end: [0, 0], start: [0, 0] }
            } else {
                Area {
                    end: [halve(area.end[0], bits[0]), halve(area.end[1], bits[1])],
                    start: [area.start[0] >> bits[0], area.start[1] >> bits[1]],
                }
            };
            work.spend(u64::from(grid.width()) * u64::from(grid.height()) * BLOCK_WORK)?;
            let mut blocks = Vec::with_capacity(grid.width() as usize * grid.height() as usize);
            for y in grid.start[1]..grid.end[1] {
                for x in grid.start[0]..grid.end[0] {
                    let start = [x << bits[0], y << bits[1]];
                    let end = [0, 1].map(|axis| start[axis].saturating_add(1 << bits[axis]));
                    blocks.push(Block::new(Area { end, start }.within(area)));
                }
            }
            bands.push(PrecinctBand {
                blocks,
                empty_planes: TagTree::new(grid.width(), grid.height()),
                first_layers: TagTree::new(grid.width(), grid.height()),
                grid_width: grid.width(),
            });
        }
        let precinct = &mut self.precincts[index as usize];
        precinct.bands = bands;
        precinct.is_made = true;
        Ok(())
    }
}

// ========================================================================
// Block
// ========================================================================

impl Block {
    fn new(area: Area) -> Self {
        Self {
            area,
            chunks: Vec::new(),
            empty_planes: 0,
            is_included: false,
            length_bits: START_LENGTH_BITS,
            passes: 0,
            run_end: 0,
        }
    }

    /// Reads how many passes a packet adds and how long their data is.
    /// Their place in the tile's data is not known yet.
    fn read_lengths(&mut self, style: BlockStyle, bits: &mut HeaderBits<'_>) -> Result<(), Failure> {
        let mut left = bits.passes()?;
        while bits.read(1)? == 1 {
            self.length_bits += 1;
        }
        while left > 0 {
            // Passes coded as one may come in several packets.
            let is_start = self.passes == self.run_end;
            if is_start {
                self.run_end = self.passes.saturating_add(passes_together(style, self.passes));
            }
            let room = self.run_end - self.passes;
            let passes = left.min(room);
            let length_bits = self.length_bits + passes.ilog2();
            if length_bits > MAX_LENGTH_BITS {
                return Err(Failure::Damaged("a code-block too long"));
            }
            let len = bits.read(length_bits)? as usize;
            self.chunks.push(Chunk { is_cut: false, is_start, len, passes, start: 0 });
            self.passes += passes;
            left -= passes;
        }
        Ok(())
    }

    /// The passes read, by how they are coded together. `joined` holds the
    /// data of those that came in several pieces.
    pub(super) fn segments<'a>(&self, data: &'a [u8], joined: &'a mut Vec<u8>) -> Vec<Segment<'a>> {
        joined.clear();
        let runs = || self.chunks.chunk_by(|_, next| !next.is_start);
        let piece = |chunk: &Chunk| data.get(chunk.start..chunk.start + chunk.len).unwrap_or_default();
        for run in runs().filter(|run| run.len() > 1) {
            joined.extend(run.iter().flat_map(piece));
        }
        let mut rest = &joined[..];
        runs()
            .map(|run| {
                let data = if let [chunk] = run {
                    piece(chunk)
                } else {
                    let (data, after) = rest.split_at(run.iter().map(|chunk| piece(chunk).len()).sum());
                    rest = after;
                    data
                };
                Segment {
                    data,
                    is_cut: run.iter().any(|chunk| chunk.is_cut),
                    passes: run.iter().map(|chunk| chunk.passes).sum(),
                }
            })
            .collect()
    }
}

// ========================================================================
// Packets
// ========================================================================

/// Reads a tile's packets into `components`, as far as they go.
pub(super) fn read_packets(
    tile: &TileData<'_>,
    tile_start: [u32; 2],
    components: &mut [TileComponent],
    work: &mut Work<'_>,
) -> Result<(), Failure> {
    let body = &tile.data[..];
    let mut reader = PacketReader {
        body: HeaderBits { data: body, last: 0, left: 0, position: 0 },
        headers: tile.headers.as_deref().map(|data| HeaderBits { data, last: 0, left: 0, position: 0 }),
        added: Vec::new(),
    };
    let places = places(components, tile_start);
    let settings = &tile.settings;
    let whole = OrderChange {
        component_end: u16::MAX,
        component_start: 0,
        layer_end: settings.layers,
        order: settings.order,
        resolution_end: u8::MAX,
        resolution_start: 0,
    };
    let changes = if settings.order_changes.is_empty() { &[whole][..] } else { &settings.order_changes };
    for change in changes {
        let mut places: Vec<Place> = places
            .iter()
            .filter(|place| {
                (change.component_start..change.component_end).contains(&place.component)
                    && (change.resolution_start..change.resolution_end).contains(&place.resolution)
            })
            .copied()
            .collect();
        work.spend(places.len() as u64)?;
        places.sort_by_key(|place| place.key(change.order));
        let layers = change.layer_end.min(settings.layers);
        // The places that go through their layers together: all of them by
        // layer, those of a resolution by resolution, or else each alone.
        let is_together = |one: &Place, next: &Place| match change.order {
            Order::Layer => true,
            Order::Resolution => one.resolution == next.resolution,
            Order::ComponentPosition | Order::PositionComponent | Order::ResolutionPosition => false,
        };
        for places in places.chunk_by(is_together) {
            for layer in 0..layers {
                work.spend(places.len() as u64)?;
                for place in places {
                    let component = &mut components[usize::from(place.component)];
                    let style = component.style;
                    let resolution = &mut component.resolutions[usize::from(place.resolution)];
                    // An earlier order may have had the layer.
                    if resolution.precincts[place.precinct as usize].layers_read != layer {
                        continue;
                    }
                    if !resolution.precincts[place.precinct as usize].is_made {
                        resolution.make_precinct(place.precinct, work)?;
                    }
                    reader.read(&mut resolution.precincts[place.precinct as usize], layer, style)?;
                }
            }
        }
    }
    Ok(())
}

/// Every precinct of a tile that starts at `tile_start`.
fn places(components: &[TileComponent], tile_start: [u32; 2]) -> Vec<Place> {
    let mut places = Vec::new();

    for (component, number) in components.iter().zip(0..) {
        for (resolution, index) in component.resolutions.iter().zip(0..) {
            places.extend((0..resolution.precincts.len() as u32).map(|precinct| {
                let start = resolution.precinct_start(precinct);
                // The first precinct of a row or column may start before
                // the tile, which then is where it counts.
                let place = |axis: usize| {
                    if start[axis] < resolution.size.start[axis].into() {
                        tile_start[axis].into()
                    } else {
                        start[axis].saturating_mul(resolution.scale[axis])
                    }
                };
                Place { component: number, precinct, resolution: index, start: [place(1), place(0)] }
            }));
        }
    }
    places
}

impl Place {
    /// What places are sorted by in `order`; the layers come where
    /// [`read_packets`] puts them.
    fn key(&self, order: Order) -> [u64; 5] {
        let [y, x] = self.start;
        let (component, resolution) = (u64::from(self.component), u64::from(self.resolution));
        let precinct = u64::from(self.precinct);
        match order {
            Order::ComponentPosition => [component, y, x, resolution, precinct],
            Order::Layer | Order::Resolution => [resolution, component, precinct, 0, 0],
            Order::PositionComponent => [y, x, component, resolution, precinct],
            Order::ResolutionPosition => [resolution, y, x, component, precinct],
        }
    }
}

/// Reads packets off a tile's data.
struct PacketReader<'a> {
    /// The blocks a packet adds chunks to: the band, the block, and how
    /// many it had.
    added: Vec<(usize, usize, usize)>,
    body: HeaderBits<'a>,
    headers: Option<HeaderBits<'a>>,
}

impl PacketReader<'_> {
    /// Reads the next packet, which adds the layer `layer` to `precinct`.
    fn read(&mut self, precinct: &mut Precinct, layer: u16, style: BlockStyle) -> Result<(), Failure> {
        self.added.clear();
        self.body.skip_marker(PACKET_START, PACKET_START_LEN);
        let bits = self.headers.as_mut().unwrap_or(&mut self.body);
        if bits.read(1)? == 1 {
            for (band_index, band) in precinct.bands.iter_mut().enumerate() {
                for (index, block) in band.blocks.iter_mut().enumerate() {
                    let place = [index as u32 % band.grid_width, index as u32 / band.grid_width];
                    let has_more = if block.is_included {
                        bits.read(1)? == 1
                    } else {
                        band.first_layers.is_below(place, u32::from(layer) + 1, bits)?
                    };
                    if !has_more {
                        continue;
                    }
                    if !block.is_included {
                        block.is_included = true;
                        while !band.empty_planes.is_below(place, block.empty_planes + 1, bits)? {
                            block.empty_planes += 1;
                            if block.empty_planes > MAX_EMPTY_PLANES {
                                return Err(Failure::Damaged("a code-block of too many planes"));
                            }
                        }
                    }
                    self.added.push((band_index, index, block.chunks.len()));
                    block.read_lengths(style, bits)?;
                }
            }
        }
        bits.align();
        bits.skip_marker(HEADER_END, HEADER_END.len());
        precinct.layers_read = layer + 1;
        for &(band, block, before) in &self.added {
            for chunk in &mut precinct.bands[band].blocks[block].chunks[before..] {
                let left = self.body.data.len().saturating_sub(self.body.position);
                chunk.start = self.body.position.min(self.body.data.len());
                self.body.position = self.body.position.saturating_add(chunk.len);
                // What is there of data cut short is still good.
                chunk.is_cut = chunk.len > left;
                chunk.len = chunk.len.min(left);
            }
        }
        Ok(())
    }
}
