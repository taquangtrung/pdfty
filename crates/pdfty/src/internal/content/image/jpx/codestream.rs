//! The codestream's markers (ITU-T T.800, Annex A): the image's size, how
//! each tile and component is coded, and where the coded data lies.

use std::borrow::Cow;
use std::rc::Rc;

use super::super::work::{Failure, Fields, Work};

// ========================================================================
// Constants
// ========================================================================

/// What a codestream starts with: its first marker, and the second, which
/// must be the image's size.
pub(super) const START: [u8; 4] = [0xFF, 0x4F, 0xFF, 0x51];

const SIZE: u16 = 0xFF51;
const CODING: u16 = 0xFF52;
const COMPONENT_CODING: u16 = 0xFF53;
const QUANTIZATION: u16 = 0xFF5C;
const COMPONENT_QUANTIZATION: u16 = 0xFF5D;
const REGION: u16 = 0xFF5E;
const PROGRESSION_CHANGES: u16 = 0xFF5F;
const PACKED_HEADERS: u16 = 0xFF60;
const TILE_PACKED_HEADERS: u16 = 0xFF61;
const TILE_PART: u16 = 0xFF90;
const DATA: u16 = 0xFF93;
const END: u16 = 0xFFD9;

/// Markers that stand alone, without a length and parameters.
const BARE_MARKERS: std::ops::RangeInclusive<u16> = 0xFF30..=0xFF3F;

/// The bytes of a tile part before its header: its marker and that one's
/// parameters.
const TILE_PART_LEN: usize = 12;

const MAX_COMPONENTS: u16 = 16_384;
pub(super) const MAX_DEPTH: u8 = 38;
const MAX_LEVELS: u8 = 32;
/// The most tiles a tile part's number can name.
const MAX_TILES: u64 = 65_535;

/// Component numbers take two bytes from this many components on.
const WIDE_COMPONENTS: usize = 257;

/// The log2 of a precinct's sides when none are stated.
const WHOLE_PRECINCT: (u8, u8) = (15, 15);

/// The log2 of the least and most sides of a code-block, and of its area.
const MIN_BLOCK_BITS: u8 = 2;
const MAX_BLOCK_BITS: u8 = 10;
const MAX_BLOCK_AREA_BITS: u8 = 12;

/// The work of one marker or tile part, beside its data.
const MARKER_WORK: u64 = 64;

// ========================================================================
// Data Structures
// ========================================================================

/// A codestream, taken apart.
pub(super) struct Codestream<'a> {
    pub(super) size: ImageSize,
    /// Each tile there is data of, in the order they came.
    pub(super) tiles: Vec<TileData<'a>>,
}

/// The image's size and its tiles', on the reference grid.
#[derive(Clone, Debug)]
pub(super) struct ImageSize {
    pub(super) components: Vec<ComponentSize>,
    /// How many tiles there are across and down.
    pub(super) grid: [u32; 2],
    pub(super) image: Area,
    tile: [u32; 2],
    tile_start: [u32; 2],
}

/// A rectangle from its first column and row up to its last ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Area {
    pub(super) end: [u32; 2],
    pub(super) start: [u32; 2],
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ComponentSize {
    pub(super) depth: u8,
    /// How many reference grid places its samples are apart.
    pub(super) step: [u32; 2],
}

/// One tile's coded data.
pub(super) struct TileData<'a> {
    pub(super) data: Cow<'a, [u8]>,
    /// The packets' headers, if they are not among the data.
    pub(super) headers: Option<Vec<u8>>,
    pub(super) index: u32,
    pub(super) settings: Rc<Settings>,
}

/// How a tile is coded.
#[derive(Clone, Debug)]
pub(super) struct Settings {
    pub(super) components: Vec<ComponentSettings>,
    /// Whether components are transformed together.
    pub(super) is_mixed: bool,
    pub(super) layers: u16,
    pub(super) order: Order,
    /// Changes of the order, each for a part of the packets.
    pub(super) order_changes: Vec<OrderChange>,
}

/// How a component of a tile is coded.
#[derive(Clone, Debug)]
pub(super) struct ComponentSettings {
    pub(super) coding: Rc<Coding>,
    /// Whether `coding` is its own and not that of all components.
    has_own_coding: bool,
    has_own_quantization: bool,
    pub(super) quantization: Rc<Quantization>,
    /// How many bits a region of interest is shifted up by.
    pub(super) region_shift: u8,
}

#[derive(Debug)]
pub(super) struct Coding {
    /// The log2 of a code-block's sides.
    pub(super) block_bits: [u8; 2],
    pub(super) is_reversible: bool,
    pub(super) levels: u8,
    /// The log2 of the precincts' sides, by resolution; the last goes on.
    precincts: Vec<(u8, u8)>,
    pub(super) style: BlockStyle,
}

/// The flags of a code-block's coding style.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct BlockStyle(u8);

#[derive(Debug)]
pub(super) struct Quantization {
    pub(super) guard_bits: u8,
    /// Whether only the lowest band's step is stated.
    is_derived: bool,
    /// Each band's exponent and mantissa.
    steps: Vec<(u8, u16)>,
}

/// The order packets come in: by layer, resolution, component and
/// position, the slowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Order {
    ComponentPosition,
    Layer,
    PositionComponent,
    Resolution,
    ResolutionPosition,
}

/// An order, and the packets it is for: from the starts up to the ends.
#[derive(Clone, Copy, Debug)]
pub(super) struct OrderChange {
    pub(super) component_end: u16,
    pub(super) component_start: u16,
    pub(super) layer_end: u16,
    pub(super) order: Order,
    pub(super) resolution_end: u8,
    pub(super) resolution_start: u8,
}

/// What the headers say, of the image or of a tile, as they are read.
#[derive(Default)]
struct Headers<'a> {
    /// Whether order changes were read here, and do not come from the main
    /// header.
    has_own_changes: bool,
    /// Pieces of packets' headers, by number.
    packed: Vec<(u8, &'a [u8])>,
    settings: Settings,
}

/// One part of a tile's data.
struct TilePart<'a> {
    /// Its header and data.
    body: &'a [u8],
    /// What comes after it.
    rest: &'a [u8],
    tile: u32,
}

/// A tile, as its parts are read.
struct OpenTile<'a> {
    headers: Headers<'a>,
    index: u32,
    /// The packets' headers from the main header.
    packed: Vec<u8>,
    parts: Vec<&'a [u8]>,
}

// ========================================================================
// Reading
// ========================================================================

impl<'a> Codestream<'a> {
    /// Takes `data` apart. What is damaged after the main header ends it.
    pub(super) fn read(data: &'a [u8], work: &mut Work<'_>) -> Result<Self, Failure> {
        let mut fields = Fields(data.strip_prefix(&START[..2]).ok_or(Failure::Damaged("no codestream"))?);
        if fields.half()? != SIZE {
            return Err(Failure::Damaged("the image's size does not come first"));
        }
        let len = fields.half()?;
        let size = ImageSize::read(Fields(fields.take(usize::from(len).saturating_sub(2))?))?;
        let mut main = None;
        let at_tiles = read_headers(&mut fields, &size, &mut main, TILE_PART, work)?;
        let mut main = main.ok_or(Failure::Damaged("no coding style"))?;
        main.has_own_changes = false;
        for component in &mut main.settings.components {
            // A tile's own defaults go before the main header's exceptions.
            component.has_own_coding = false;
            component.has_own_quantization = false;
        }
        let mut packed = split_packed(&mut main.packed)?.into_iter();
        let mut tiles: Vec<OpenTile<'a>> = Vec::new();
        // Where each tile is among `tiles`.
        let mut places = std::collections::HashMap::new();
        let mut rest = at_tiles;
        while let Ok(Some(part)) = TilePart::split(rest) {
            let index = part.tile;
            rest = part.rest;
            work.spend(MARKER_WORK)?;
            if u64::from(index) >= size.tile_count() {
                continue;
            }
            let place = *places.entry(index).or_insert(tiles.len());
            if place == tiles.len() {
                work.spend(size.components.len() as u64)?;
                let headers = Headers { has_own_changes: false, packed: Vec::new(), settings: main.settings.clone() };
                tiles.push(OpenTile { headers, index, packed: Vec::new(), parts: Vec::new() });
            }
            let tile = &mut tiles[place];
            tile.packed.extend(packed.next().unwrap_or_default());
            let mut headers = Some(std::mem::take(&mut tile.headers));
            let mut fields = Fields(part.body);
            let read = read_headers(&mut fields, &size, &mut headers, DATA, work);
            tile.headers = headers.unwrap_or_default();
            match read {
                Ok(body) => tile.parts.push(body.get(2..).unwrap_or_default()),
                // A part may hold no more than the start of a header.
                Err(Failure::Damaged(_)) => {}
                Err(failure @ (Failure::Cancelled | Failure::Exhausted)) => return Err(failure),
            }
        }
        if tiles.is_empty() {
            return Err(Failure::Damaged("no tiles"));
        }
        let tiles = tiles.into_iter().map(OpenTile::finish).collect();
        Ok(Self { size, tiles })
    }
}

impl<'a> OpenTile<'a> {
    fn finish(mut self) -> TileData<'a> {
        let mut headers = self.packed;
        self.headers.packed.sort_by_key(|&(number, _)| number);
        headers.extend(self.headers.packed.iter().flat_map(|(_, piece)| *piece));
        TileData {
            data: match self.parts[..] {
                [part] => Cow::Borrowed(part),
                _ => Cow::Owned(self.parts.concat()),
            },
            headers: (!headers.is_empty()).then_some(headers),
            index: self.index,
            settings: Rc::new(self.headers.settings),
        }
    }
}

impl<'a> TilePart<'a> {
    /// Splits the next tile part off `data`. `None` at the end of the
    /// codestream.
    fn split(data: &'a [u8]) -> Result<Option<Self>, Failure> {
        let mut fields = Fields(data);
        if fields.half()? != TILE_PART {
            return Ok(None);
        }
        fields.half()?;
        let index = fields.half()?;
        let len = fields.word()? as usize;
        // The part's number and how many there are.
        fields.half()?;
        let len = match len {
            // The last part goes on to the end.
            0 => match data {
                [body @ .., 0xFF, 0xD9] => body.len(),
                _ => data.len(),
            },
            len => len.clamp(TILE_PART_LEN, data.len()),
        };
        let (part, rest) = data.split_at(len);
        Ok(Some(Self { body: &part[TILE_PART_LEN..], rest, tile: index.into() }))
    }
}

/// Joins the packets' headers of the main header, and splits them by tile
/// part.
fn split_packed(pieces: &mut [(u8, &[u8])]) -> Result<Vec<Vec<u8>>, Failure> {
    pieces.sort_by_key(|&(number, _)| number);
    let joined = pieces.iter().map(|&(_, piece)| piece).collect::<Vec<_>>().concat();
    let mut fields = Fields(&joined);
    let mut parts = Vec::new();
    while !fields.0.is_empty() {
        let len = fields.word()? as usize;
        parts.push(fields.take(len.min(fields.0.len()))?.to_vec());
    }
    Ok(parts)
}

/// Reads markers into `headers` up to the marker `until`, and gives the
/// data from there on.
fn read_headers<'a>(
    fields: &mut Fields<'a>,
    size: &ImageSize,
    headers: &mut Option<Headers<'a>>,
    until: u16,
    work: &mut Work<'_>,
) -> Result<&'a [u8], Failure> {
    // The main header's markers come in any order, so what goes by the
    // coding style waits for it.
    let mut waiting = Vec::new();
    loop {
        work.spend(MARKER_WORK)?;
        let at = fields.0;
        let marker = fields.half()?;
        if marker == until {
            for (marker, body) in waiting {
                if let Some(headers) = headers {
                    headers.read_marker(marker, Fields(body), size, work)?;
                }
            }
            return Ok(at);
        }
        if BARE_MARKERS.contains(&marker) {
            continue;
        }
        if marker == END || marker < 0xFF00 {
            return Err(Failure::Damaged("a marker where none should be"));
        }
        let len = usize::from(fields.half()?).checked_sub(2).ok_or(Failure::Damaged("a marker of no length"))?;
        let body = fields.take(len)?;
        match headers {
            Some(headers) => headers.read_marker(marker, Fields(body), size, work)?,
            None if marker == CODING => *headers = Some(Headers::new(Fields(body), size, work)?),
            None => waiting.push((marker, body)),
        }
    }
}

impl<'a> Headers<'a> {
    /// The headers of a codestream by its default coding style.
    fn new(fields: Fields<'a>, size: &ImageSize, work: &mut Work<'_>) -> Result<Self, Failure> {
        work.spend(size.components.len() as u64)?;
        let quantization = Rc::new(Quantization { guard_bits: 0, is_derived: false, steps: Vec::new() });
        let component = ComponentSettings {
            coding: Rc::new(Coding {
                block_bits: [MIN_BLOCK_BITS; 2],
                is_reversible: true,
                levels: 0,
                precincts: Vec::new(),
                style: BlockStyle::default(),
            }),
            has_own_coding: false,
            has_own_quantization: false,
            quantization,
            region_shift: 0,
        };
        let settings = Settings { components: vec![component; size.components.len()], ..Settings::default() };
        let mut headers = Self { settings, ..Self::default() };
        headers.read_marker(CODING, fields, size, work)?;
        Ok(headers)
    }

    fn read_marker(
        &mut self,
        marker: u16,
        mut fields: Fields<'a>,
        size: &ImageSize,
        work: &mut Work<'_>,
    ) -> Result<(), Failure> {
        let settings = &mut self.settings;
        let count = settings.components.len();
        let is_wide = count >= WIDE_COMPONENTS;
        let component = |fields: &mut Fields<'_>| {
            let number = if is_wide { fields.half()? } else { fields.byte()?.into() };
            Ok(usize::from(number))
        };
        match marker {
            CODING => {
                work.spend(count as u64)?;
                let flags = fields.byte()?;
                settings.order = Order::from_number(fields.byte()?)?;
                settings.layers = fields.half()?;
                settings.is_mixed = fields.byte()? != 0 && size.components.len() >= 3;
                let coding = Rc::new(Coding::read(fields, flags & 1 != 0)?);
                for component in settings.components.iter_mut().filter(|component| !component.has_own_coding) {
                    component.coding = Rc::clone(&coding);
                }
            }
            COMPONENT_CODING => {
                let number = component(&mut fields)?;
                let flags = fields.byte()?;
                let coding = Coding::read(fields, flags & 1 != 0)?;
                if let Some(component) = settings.components.get_mut(number) {
                    component.coding = Rc::new(coding);
                    component.has_own_coding = true;
                }
            }
            QUANTIZATION => {
                work.spend(count as u64)?;
                let quantization = Rc::new(Quantization::read(fields)?);
                for component in settings.components.iter_mut().filter(|component| !component.has_own_quantization) {
                    component.quantization = Rc::clone(&quantization);
                }
            }
            COMPONENT_QUANTIZATION => {
                let number = component(&mut fields)?;
                let quantization = Quantization::read(fields)?;
                if let Some(component) = settings.components.get_mut(number) {
                    component.quantization = Rc::new(quantization);
                    component.has_own_quantization = true;
                }
            }
            REGION => {
                let number = component(&mut fields)?;
                fields.byte()?;
                let shift = fields.byte()?;
                if let Some(component) = settings.components.get_mut(number) {
                    component.region_shift = shift;
                }
            }
            PROGRESSION_CHANGES => {
                if !self.has_own_changes {
                    self.has_own_changes = true;
                    settings.order_changes.clear();
                }
                while !fields.0.is_empty() {
                    settings.order_changes.push(OrderChange::read(&mut fields, is_wide)?);
                }
            }
            PACKED_HEADERS | TILE_PACKED_HEADERS => {
                let number = fields.byte()?;
                self.packed.push((number, fields.0));
            }
            // Comments, and what helps to find or check the packets.
            _ => {}
        }
        Ok(())
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self { components: Vec::new(), is_mixed: false, layers: 1, order: Order::Layer, order_changes: Vec::new() }
    }
}

// ========================================================================
// Areas
// ========================================================================

impl Area {
    pub(super) fn width(&self) -> u32 {
        self.end[0].saturating_sub(self.start[0])
    }

    pub(super) fn height(&self) -> u32 {
        self.end[1].saturating_sub(self.start[1])
    }

    pub(super) fn is_empty(&self) -> bool {
        self.width() == 0 || self.height() == 0
    }

    /// The area with each coordinate changed by `change`, which gets the
    /// axis and the coordinate.
    pub(super) fn map(&self, change: impl Fn(usize, u32) -> u32) -> Self {
        let both = |corner: [u32; 2]| [change(0, corner[0]), change(1, corner[1])];
        Self { end: both(self.end), start: both(self.start) }
    }

    /// What of the area is in `other` too.
    pub(super) fn within(&self, other: Self) -> Self {
        let start = [0, 1].map(|axis| self.start[axis].max(other.start[axis]));
        let end = [0, 1].map(|axis| self.end[axis].min(other.end[axis]).max(start[axis]));
        Self { end, start }
    }

    /// The area when each side is halved `levels` times.
    pub(super) fn halved(&self, levels: u32) -> Self {
        self.map(|_, at| halve(at, levels))
    }
}

/// `at` over two to the power `levels`, rounded up.
pub(super) fn halve(at: u32, levels: u32) -> u32 {
    let whole = 1_u64.checked_shl(levels).unwrap_or(u64::MAX);
    u64::from(at).div_ceil(whole) as u32
}

// ========================================================================
// ImageSize
// ========================================================================

impl ImageSize {
    fn read(mut fields: Fields<'_>) -> Result<Self, Failure> {
        const DAMAGED: Failure = Failure::Damaged("a bad image size");
        // What parts of the standard a decoder needs.
        fields.half()?;
        let mut pair = || Ok([fields.word()?, fields.word()?]);
        let (end, start, tile, tile_start) = (pair()?, pair()?, pair()?, pair()?);
        let image = Area { end, start };
        let count = fields.half()?;
        let is_covered = |axis: usize| {
            tile_start[axis] <= start[axis] && u64::from(tile_start[axis]) + u64::from(tile[axis]) > start[axis].into()
        };
        if image.is_empty() || !is_covered(0) || !is_covered(1) || !(1..=MAX_COMPONENTS).contains(&count) {
            return Err(DAMAGED);
        }
        let mut components = Vec::with_capacity(count.into());
        for _ in 0..count {
            let [depth, x, y] = fields.array()?;
            let component = ComponentSize { depth: (depth & 0x7F) + 1, step: [x.into(), y.into()] };
            if x == 0 || y == 0 || component.depth > MAX_DEPTH {
                return Err(DAMAGED);
            }
            components.push(component);
        }
        let grid = [0, 1].map(|axis| (end[axis] - tile_start[axis]).div_ceil(tile[axis]));
        let size = Self { components, grid, image, tile, tile_start };
        if size.tile_count() > MAX_TILES {
            return Err(DAMAGED);
        }
        Ok(size)
    }

    /// How far apart the samples of every component are; the grid's own
    /// places, if they differ.
    pub(super) fn common_step(&self) -> [u32; 2] {
        let step = self.components[0].step;
        if self.components.iter().all(|component| component.step == step) { step } else { [1, 1] }
    }

    /// Whether, of three components, only the first has a sample for each
    /// place.
    pub(super) fn has_sparse_chroma(&self) -> bool {
        let steps: Vec<[u32; 2]> = self.components.iter().map(|component| component.step).collect();
        matches!(steps[..], [[1, 1], second, third] if second == third && second != [1, 1])
    }

    fn tile_count(&self) -> u64 {
        u64::from(self.grid[0]) * u64::from(self.grid[1])
    }

    /// Where the tile `index` lies.
    pub(super) fn tile_area(&self, index: u32) -> Area {
        let place = [index % self.grid[0], index / self.grid[0]];
        let start = |axis: usize, place: u32| {
            let start = u64::from(self.tile_start[axis]) + u64::from(place) * u64::from(self.tile[axis]);
            start.min(u32::MAX.into()) as u32
        };
        let tile = Area {
            end: [start(0, place[0] + 1), start(1, place[1] + 1)],
            start: [start(0, place[0]), start(1, place[1])],
        };
        tile.within(self.image)
    }
}

// ========================================================================
// Settings
// ========================================================================

impl Coding {
    /// Reads what the default and a component's own coding style share.
    fn read(mut fields: Fields<'_>, has_precincts: bool) -> Result<Self, Failure> {
        let [levels, width, height, style, transform] = fields.array()?;
        let block_bits = [width, height].map(|bits| bits.saturating_add(MIN_BLOCK_BITS));
        let is_block = block_bits.iter().all(|&bits| bits <= MAX_BLOCK_BITS)
            && block_bits[0] + block_bits[1] <= MAX_BLOCK_AREA_BITS;
        if levels > MAX_LEVELS || !is_block || transform > 1 {
            return Err(Failure::Damaged("a bad coding style"));
        }
        let precincts = if has_precincts { fields.0 } else { &[] };
        Ok(Self {
            block_bits,
            is_reversible: transform == 1,
            levels,
            precincts: precincts.iter().map(|&sides| (sides & 0xF, sides >> 4)).collect(),
            style: BlockStyle(style),
        })
    }

    /// The log2 of the sides of the precincts of a resolution.
    pub(super) fn precinct_bits(&self, resolution: u8) -> [u32; 2] {
        let stated = self.precincts.get(usize::from(resolution)).or(self.precincts.last());
        let (width, height) = stated.copied().unwrap_or(WHOLE_PRECINCT);
        [width.into(), height.into()]
    }
}

impl BlockStyle {
    /// Whether the lower planes' first two passes are written as plain
    /// bits.
    pub(super) fn has_plain_passes(self) -> bool {
        self.0 & 1 != 0
    }

    /// Whether the contexts start anew at each pass.
    pub(super) fn resets_contexts(self) -> bool {
        self.0 & 2 != 0
    }

    /// Whether each pass is coded by itself.
    pub(super) fn ends_each_pass(self) -> bool {
        self.0 & 4 != 0
    }

    /// Whether contexts leave out the stripe below.
    pub(super) fn is_causal(self) -> bool {
        self.0 & 8 != 0
    }

    /// Whether a mark follows each plane.
    pub(super) fn has_marks(self) -> bool {
        self.0 & 32 != 0
    }
}

impl Quantization {
    fn read(mut fields: Fields<'_>) -> Result<Self, Failure> {
        let flags = fields.byte()?;
        let steps = match flags & 0x1F {
            0 => fields.0.iter().map(|&exponent| (exponent >> 3, 0)).collect(),
            1 | 2 => {
                let steps = fields.0.as_chunks().0.iter().map(|step| u16::from_be_bytes(*step));
                steps.map(|step| ((step >> 11) as u8, step & 0x7FF)).collect()
            }
            _ => return Err(Failure::Damaged("a bad quantization")),
        };
        Ok(Self { guard_bits: flags >> 5, is_derived: flags & 0x1F == 1, steps })
    }

    /// The exponent and mantissa of the step of the band `band` of
    /// `resolution`, counted from the lowest.
    pub(super) fn step(&self, resolution: u8, band: usize) -> Option<(u8, u16)> {
        if self.is_derived {
            let (exponent, mantissa) = *self.steps.first()?;
            return Some((exponent.saturating_sub(resolution.saturating_sub(1)), mantissa));
        }
        let before = usize::from(resolution).saturating_sub(1) * 3 + usize::from(resolution > 0);
        self.steps.get(before + band).copied()
    }
}

impl Order {
    fn from_number(number: u8) -> Result<Self, Failure> {
        Ok(match number {
            0 => Self::Layer,
            1 => Self::Resolution,
            2 => Self::ResolutionPosition,
            3 => Self::PositionComponent,
            4 => Self::ComponentPosition,
            _ => return Err(Failure::Damaged("a bad progression order")),
        })
    }
}

impl OrderChange {
    fn read(fields: &mut Fields<'_>, is_wide: bool) -> Result<Self, Failure> {
        let component = |fields: &mut Fields<'_>| if is_wide { fields.half() } else { fields.byte().map(u16::from) };
        Ok(Self {
            resolution_start: fields.byte()?,
            component_start: component(fields)?,
            layer_end: fields.half()?,
            resolution_end: fields.byte()?,
            component_end: match component(fields)? {
                // The count of components does not fit when it is 256.
                0 => u16::MAX,
                end => end,
            },
            order: Order::from_number(fields.byte()?)?,
        })
    }
}
