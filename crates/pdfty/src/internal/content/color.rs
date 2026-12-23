//! Color spaces and their conversion to RGB.
//!
//! Every color is converted to sRGB before it reaches a device: an ICCBased
//! space by its profile ([`IccProfile`]), and DeviceCMYK by the press
//! profile of the document's output intent, or without one by that of a
//! common press, bundled with the crate. DeviceGray and DeviceRGB are taken
//! as sRGB. Separation and DeviceN go through their
//! tint transform to their alternate space, or are drawn as gray by tint
//! when it cannot be read; a space with spot inks mixes them as an
//! overprint simulation does, one `Colorant` per ink.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use crate::internal::core::error::Result;
use crate::internal::core::store::Store;
use crate::internal::core::syntax::{Dictionary, Object, ObjectId};

use crate::internal::content::function::Function;
use crate::internal::content::icc::{IccProfile, lab_to_xyz, xyz_to_srgb};
use crate::internal::content::interp::is_fatal;
use crate::internal::content::stream::decode_stream;

// ========================================================================
// Constants
// ========================================================================

/// How deep color spaces may nest (Indexed over ICCBased, and so on).
const MAX_NESTING: u32 = 8;

/// The largest `hival` an Indexed space may have.
const MAX_INDEX: usize = 255;

/// How many components RGB and CMYK colors have.
const RGB_COMPONENTS: usize = 3;
const CMYK_COMPONENTS: usize = 4;

/// The press DeviceCMYK means in a file that names none: web offset
/// printing on coated paper to the US SWOP standard, by its measurements
/// (CGATS TR 001), as other viewers have it. See `profiles/` in the crate.
static PRESS: LazyLock<Option<IccProfile>> = LazyLock::new(|| {
    IccProfile::read(include_bytes!("../../../profiles/CGATS001Compat-v2-micro.icc"), CMYK_COMPONENTS)
});

/// The process colorants, in CMYK order, that a DeviceN or Separation
/// space may name.
const PROCESS_COLORANTS: [&[u8]; 4] = [b"Cyan", b"Magenta", b"Yellow", b"Black"];

/// The colorant every plate takes.
const ALL_COLORANT: &[u8] = b"All";

/// The colorant no plate takes.
const NO_COLORANT: &[u8] = b"None";

/// How deeply nested forms a page's spot inks are looked for in.
const MAX_INK_DEPTH: u32 = 32;

/// Where an ICC profile's header names the space of its data, and the
/// name of Lab there.
const ICC_SPACE: std::ops::Range<usize> = 16..20;
const ICC_LAB: &[u8] = b"Lab ";

/// The ranges of a* and b* in an ICC Lab profile.
const ICC_LAB_RANGE: [f32; 4] = [-128.0, 127.0, -128.0, 127.0];

/// Lab's default ranges for a* and b*.
const DEFAULT_LAB_RANGE: [f32; 4] = [-100.0, 100.0, -100.0, 100.0];

// ========================================================================
// Data Structures
// ========================================================================

/// The spot inks a page names, each given a plate of its own, with each
/// ink at full strength: see [`page_spot_inks`].
pub type SpotInks = HashMap<Vec<u8>, SpotInk>;

/// A spot ink at full strength, as CMYK.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SpotInk {
    /// Inks that plainly add up to the ink's color, which a file gives in
    /// a space other than DeviceCMYK: no press changes it.
    Plain([f32; 4]),
    /// The press inks that stand for it.
    Press([f32; 4]),
}

/// A color space, read from a name or an array.
#[derive(Clone, Debug, PartialEq)]
pub enum ColorSpace {
    /// `DeviceCMYK`, or a space drawn as it.
    DeviceCmyk,
    /// `DeviceGray`, or a space drawn as it.
    DeviceGray,
    /// `DeviceRGB`, or a space drawn as it.
    DeviceRgb,
    /// `ICCBased`, or a device space the document gives a profile for:
    /// colors of the profile's device.
    Icc(Arc<IccProfile>),
    /// `Indexed`: a lookup table into a base space.
    Indexed(Arc<Indexed>),
    /// `Lab`, with its a*, b* ranges.
    Lab(Lab),
    /// `Pattern`, with the space an uncolored pattern's color is given in,
    /// if the space names one.
    Pattern(Option<Arc<ColorSpace>>),
    /// `Separation` or `DeviceN`: tints mapped into an alternate space.
    Tinted(Arc<Tinted>),
}

/// The space read from a profile's stream, for the number of components
/// it was read as.
struct ProfileSpace {
    components: usize,
    space: ColorSpace,
}

/// A Separation or DeviceN space's alternate space and tint transform.
#[derive(Clone, Debug, PartialEq)]
pub struct Tinted {
    /// The space the tint transform's outputs are in.
    alternate: ColorSpace,
    /// Each tint's colorant, if any is a spot ink: see [`Colorant`].
    colorants: Option<Vec<Colorant>>,
    /// How many tints a color has.
    components: usize,
    /// From tints to the alternate space, or `None` to draw gray.
    transform: Option<Arc<Function>>,
}

/// What a tint of a space with spot inks marks: a page with spot inks is
/// rendered to CMYK and a plate per ink, then each plate is added in by
/// its tint times the ink at full strength. So a tint transform is read only
/// at full strength, and tints in between mix linearly.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Colorant {
    /// `None`: marks nothing.
    Nothing,
    /// A process colorant: its index in CMYK.
    Process(usize),
    /// A spot ink at full strength.
    Spot(SpotInk),
}

/// Which of the two scans for spot inks runs: Separations first, so
/// an ink that both name takes its color from the Separation.
#[derive(Clone, Copy, Debug)]
enum InkScan {
    /// The names of DeviceN spaces.
    DeviceN,
    /// Separation spaces, an Indexed space's base, and a DeviceN space's
    /// `/Colorants`.
    Separations,
}

/// An Indexed color space's base and table.
#[derive(Clone, Debug, PartialEq)]
pub struct Indexed {
    /// The space the table's entries are in.
    pub base: ColorSpace,
    /// The base space's components for each index, in order.
    pub lookup: Vec<u8>,
    /// The largest index.
    pub max_index: usize,
}

/// A Lab color space's a* and b* ranges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lab {
    /// The ranges of a* and b*: min a, max a, min b, max b.
    pub range: [f32; 4],
}

/// One of the two planes a page that blends in CMYK is drawn as: each
/// color goes on both as the complements of its inks, which compositing
/// treats as RGB, so blending them blends the inks as the specification
/// has a subtractive space blend. [`combine_planes`] turns the two into
/// the page's RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Plane {
    /// Which inks the plane holds.
    pub inks: PlaneInks,
    /// Whether the group drawn blends in RGB, inside the CMYK page: its
    /// inks stand for RGB, so overprinting keeps none of those below.
    pub through_rgb: bool,
}

/// The inks a [`Plane`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaneInks {
    /// Black's complement, in all three channels.
    Black,
    /// Cyan's, magenta's and yellow's complements, as red, green and blue.
    Process,
}

/// A color as a device receives it, each channel from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    /// Alpha: 0 is transparent, 1 opaque.
    pub a: f32,
    /// Blue.
    pub b: f32,
    /// Green.
    pub g: f32,
    /// Red.
    pub r: f32,
}

// ========================================================================
// ColorSpace
// ========================================================================

impl ColorSpace {
    /// Reads a color space from a resolved name or array. A space that
    /// cannot be read is `None`, so the caller can warn and keep the
    /// current space.
    pub fn from_object(store: &Store, object: &Object) -> Result<Option<Self>> {
        Self::read(store, object, 0, None)
    }

    /// Reads a color space as [`Self::from_object`] does, on a page with
    /// spot `inks`: a space whose spots are all among them mixes its tints
    /// as the inks' plates do.
    pub fn from_object_on_page(store: &Store, object: &Object, inks: &SpotInks) -> Result<Option<Self>> {
        Self::read(store, object, 0, Some(inks))
    }

    /// The space for a name that needs no resources, such as `DeviceRGB` or
    /// the abbreviation `RGB` that inline images use.
    #[must_use]
    pub fn from_device_name(name: &[u8]) -> Option<Self> {
        Some(match name {
            b"DeviceGray" | b"G" | b"CalGray" => Self::DeviceGray,
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Self::DeviceRgb,
            b"DeviceCMYK" | b"CMYK" => Self::DeviceCmyk,
            b"Pattern" => Self::Pattern(None),
            _ => return None,
        })
    }

    fn read(store: &Store, object: &Object, depth: u32, inks: Option<&SpotInks>) -> Result<Option<Self>> {
        if depth > MAX_NESTING {
            return Ok(None);
        }
        let object = store.resolve(object)?;
        let items = match &*object {
            Object::Name(name) => return Self::from_name(store, name.as_bytes()),
            Object::Array(items) => items,
            Object::Boolean(_)
            | Object::Dictionary(_)
            | Object::Integer(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::Stream(_)
            | Object::String(_) => return Ok(None),
        };
        let Some(Object::Name(family)) = items.first() else { return Ok(None) };
        Ok(match family.as_bytes() {
            b"ICCBased" => Self::read_icc(store, items.get(1), depth)?,
            b"Indexed" | b"I" => Self::read_indexed(store, items, depth, inks)?,
            b"Lab" => Some(Self::Lab(Lab::read(store, items.get(1))?)),
            b"Separation" => Some(Self::Tinted(Arc::new(Tinted::read(store, items, 1, depth, inks)?))),
            b"DeviceN" => {
                let names = items.get(1).map(|names| store.resolve(names)).transpose()?;
                let count = names.as_deref().and_then(|names| names.as_array().ok()).map_or(1, <[Object]>::len);
                Some(Self::Tinted(Arc::new(Tinted::read(store, items, count.max(1), depth, inks)?)))
            }
            b"Pattern" => {
                let base = items.get(1).map(|base| Self::read(store, base, depth + 1, inks)).transpose()?.flatten();
                Some(Self::Pattern(base.map(Arc::new)))
            }
            other => Self::from_name(store, other)?,
        })
    }

    /// The space for a name that needs no resources, DeviceCMYK being
    /// [`Self::cmyk_of`] the document.
    pub fn from_name(store: &Store, name: &[u8]) -> Result<Option<Self>> {
        Ok(match Self::from_device_name(name) {
            Some(Self::DeviceCmyk) => Some(Self::cmyk_of(store)?),
            space => space,
        })
    }

    /// DeviceCMYK as the document means it: the space of the press profile
    /// its `/OutputIntents` name, or the plain device space.
    /// What of it does not read counts as not there.
    pub fn cmyk_of(store: &Store) -> Result<Self> {
        match Self::output_intent(store) {
            Ok(space) => Ok(space.unwrap_or(Self::DeviceCmyk)),
            Err(error) if is_fatal(&error) => Err(error),
            Err(_) => Ok(Self::DeviceCmyk),
        }
    }

    /// The space of the first press profile among the output intents.
    fn output_intent(store: &Store) -> Result<Option<Self>> {
        let catalog = store.catalog()?;
        let Some(intents) = store.get_key(catalog.as_dict()?, b"OutputIntents")? else { return Ok(None) };
        for intent in intents.as_array()? {
            let intent = store.resolve(intent)?;
            let profile = intent.as_dict().ok().and_then(|intent| intent.get(b"DestOutputProfile"));
            if let Some(profile) = profile
                && let Some(space @ Self::Icc(_)) = Self::read_profile(store, profile, CMYK_COMPONENTS)?
            {
                return Ok(Some(space));
            }
        }
        Ok(None)
    }

    /// An ICCBased space, converted by its profile. One whose profile does
    /// not read is drawn as the device space with as many components, but
    /// a Lab profile as Lab: as its `/Alternate` says, or with ICC's Lab
    /// ranges if its header says so.
    fn read_icc(store: &Store, profile: Option<&Object>, depth: u32) -> Result<Option<Self>> {
        let Some(object) = profile else { return Ok(None) };
        let profile = store.resolve(object)?;
        let Ok(stream) = profile.as_stream() else { return Ok(None) };
        let components = store.get_key(&stream.dict, b"N")?.and_then(|n| n.as_integer().ok());
        let Some(components) = components.and_then(|n| usize::try_from(n).ok()) else { return Ok(None) };
        if components == RGB_COMPONENTS
            && let Some(alternate) = stream.dict.get(b"Alternate")
            && let Some(lab @ Self::Lab(_)) = Self::read(store, alternate, depth + 1, None)?
        {
            return Ok(Some(lab));
        }
        Self::read_profile(store, object, components)
    }

    /// The space of the ICC profile in stream `object`, for colors of
    /// `components` channels.
    fn read_profile(store: &Store, object: &Object, components: usize) -> Result<Option<Self>> {
        let device = match components {
            1 => Self::DeviceGray,
            RGB_COMPONENTS => Self::DeviceRgb,
            CMYK_COMPONENTS => Self::DeviceCmyk,
            _ => return Ok(None),
        };
        let resolved = store.resolve(object)?;
        let Ok(stream) = resolved.as_stream() else { return Ok(None) };
        let read = || -> Result<Self> {
            let data = match decode_stream(store, stream) {
                Ok(data) => data,
                Err(error) if is_fatal(&error) => return Err(error),
                // A profile that does not inflate is no profile.
                Err(_) => return Ok(device),
            };
            if components == RGB_COMPONENTS && data.get(ICC_SPACE) == Some(ICC_LAB) {
                return Ok(Self::Lab(Lab { range: ICC_LAB_RANGE }));
            }
            Ok(match IccProfile::read(&data, components) {
                Some(profile) if !profile.is_srgb() => Self::Icc(Arc::new(profile)),
                Some(_) | None => device,
            })
        };
        // A profile used again is not read again.
        match object.as_reference() {
            Some(id) => {
                let known = store.derived(id, || Ok(ProfileSpace { components, space: read()? }))?;
                // Two uses may disagree on the number of components.
                Ok((known.components == components).then(|| known.space.clone()))
            }
            None => read().map(Some),
        }
    }

    fn read_indexed(store: &Store, items: &[Object], depth: u32, inks: Option<&SpotInks>) -> Result<Option<Self>> {
        let (Some(base), Some(max_index), Some(lookup)) = (items.get(1), items.get(2), items.get(3)) else {
            return Ok(None);
        };
        let Some(base) = Self::read(store, base, depth + 1, inks)? else { return Ok(None) };
        let max_index = store.resolve(max_index)?.as_integer().ok().and_then(|max| usize::try_from(max).ok());
        let Some(max_index) = max_index.map(|max| max.min(MAX_INDEX)) else { return Ok(None) };
        let lookup = match &*store.resolve(lookup)? {
            Object::String(string) => string.bytes.to_vec(),
            Object::Stream(stream) => decode_stream(store, stream)?.to_vec(),
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Dictionary(_)
            | Object::Integer(_)
            | Object::Name(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_) => return Ok(None),
        };
        Ok(Some(Self::Indexed(Arc::new(Indexed { base, lookup, max_index }))))
    }

    /// Whether the space's colors are amounts of cyan, magenta, yellow and
    /// black ink.
    #[must_use]
    pub fn is_cmyk(&self) -> bool {
        match self {
            Self::DeviceCmyk => true,
            Self::Icc(profile) => profile.components() == CMYK_COMPONENTS,
            Self::DeviceGray
            | Self::DeviceRgb
            | Self::Indexed(_)
            | Self::Lab(_)
            | Self::Pattern(_)
            | Self::Tinted(_) => false,
        }
    }

    /// How many components a color in this space has.
    #[must_use]
    pub fn components(&self) -> usize {
        match self {
            Self::DeviceGray | Self::Indexed(_) | Self::Pattern(_) => 1,
            Self::DeviceRgb | Self::Lab(_) => RGB_COMPONENTS,
            Self::DeviceCmyk => CMYK_COMPONENTS,
            Self::Icc(profile) => profile.components(),
            Self::Tinted(tinted) => tinted.components,
        }
    }

    /// The color a space starts with when `cs` or `CS` selects it.
    #[must_use]
    pub fn initial_color(&self) -> Vec<f32> {
        match self {
            Self::Tinted(tinted) => vec![1.0; tinted.components],
            Self::DeviceCmyk
            | Self::DeviceGray
            | Self::DeviceRgb
            | Self::Icc(_)
            | Self::Indexed(_)
            | Self::Lab(_)
            | Self::Pattern(_) => {
                let mut color = vec![0.0; self.components()];
                if self.is_cmyk() {
                    color[CMYK_COMPONENTS - 1] = 1.0;
                }
                color
            }
        }
    }

    /// The color `components` in this space as RGB, or as drawn on
    /// `plane` when the page is drawn as two. The planes hold the inks
    /// that plainly add up to the color's RGB, whatever its space, so
    /// that [`combine_planes`] gives every color back.
    #[must_use]
    pub fn to_drawn(&self, components: &[f32], plane: Option<Plane>) -> [f32; 3] {
        let rgb = self.to_rgb(components);
        let Some(plane) = plane else { return rgb };
        // Overprinting leaves a plane alone where a color has none of its
        // inks, so a color without black is all on the other.
        if self.is_cmyk() && components.get(CMYK_COMPONENTS - 1).is_none_or(|&black| black <= 0.0) {
            return match plane.inks {
                PlaneInks::Black => [1.0; 3],
                PlaneInks::Process => rgb,
            };
        }
        plane.rgb(rgb)
    }

    /// The ink that `components` of this space, a Separation or DeviceN,
    /// say: as the press inks they come to where the alternate space is
    /// DeviceCMYK, else as the color they show.
    fn spot_ink(&self, components: &[f32]) -> SpotInk {
        if let Self::Tinted(tinted) = self
            && matches!(tinted.alternate, Self::DeviceCmyk)
        {
            let inks = tinted.transform.as_ref().map(|transform| transform.evaluate(components));
            return SpotInk::Press(match inks.as_deref() {
                Some(&[c, m, y, k, ..]) => [c, m, y, k].map(|ink| ink.clamp(0.0, 1.0)),
                // Without a transform, the darkest tint as black.
                Some(_) | None => [0.0, 0.0, 0.0, components.iter().copied().fold(0.0, f32::max)],
            });
        }
        SpotInk::Plain(rgb_to_cmyk(self.to_rgb(components)))
    }

    /// The color `components` in this space, as sRGB. Missing components
    /// read as 0 and every value is clamped to its range.
    #[must_use]
    pub fn to_rgb(&self, components: &[f32]) -> [f32; 3] {
        let at = |index: usize| components.get(index).copied().unwrap_or(0.0);
        let unit = |index: usize| at(index).clamp(0.0, 1.0);
        match self {
            Self::DeviceGray => [unit(0); 3],
            Self::DeviceRgb => [unit(0), unit(1), unit(2)],
            Self::DeviceCmyk => press_to_rgb([unit(0), unit(1), unit(2), unit(3)]),
            Self::Icc(profile) => profile.to_rgb(components),
            Self::Indexed(indexed) => indexed.to_rgb(at(0)),
            Self::Lab(lab) => lab.to_rgb([at(0), at(1), at(2)]),
            // A pattern paints its own colors; black stands in for them.
            Self::Pattern(_) => [0.0; 3],
            Self::Tinted(tinted) => {
                let tints: Vec<f32> = (0..tinted.components).map(unit).collect();
                tinted.to_rgb(&tints)
            }
        }
    }
}

// ========================================================================
// Plane
// ========================================================================

impl Plane {
    /// `rgb` as drawn on this plane, its gray going to black.
    #[must_use]
    pub fn rgb(self, rgb: [f32; 3]) -> [f32; 3] {
        let [c, m, y, k] = rgb_to_cmyk(rgb);
        match self.inks {
            PlaneInks::Black => [1.0 - k; 3],
            PlaneInks::Process => [1.0 - c, 1.0 - m, 1.0 - y],
        }
    }
}

/// A channel of the page's RGB from the same channel on the [`Plane`]s,
/// each a byte: black adds to the ink, undoing [`rgb_to_cmyk`].
#[cfg(feature = "render")]
#[must_use]
pub fn combine_planes(inks: u8, black: u8) -> u8 {
    // Their sum less a full channel is at most a full channel.
    u8::try_from((u16::from(inks) + u16::from(black)).saturating_sub(u16::from(u8::MAX))).unwrap_or(u8::MAX)
}

// ========================================================================
// Indexed
// ========================================================================

impl Indexed {
    fn to_rgb(&self, index: f32) -> [f32; 3] {
        self.base.to_rgb(&self.base_components(index))
    }

    /// The base space's components at `index`.
    fn base_components(&self, index: f32) -> Vec<f32> {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            clippy::cast_sign_loss,
            reason = "max_index is at most 255 and the index is clamped to it"
        )]
        let index = index.round().clamp(0.0, self.max_index as f32) as usize;
        let width = self.base.components();
        let start = index * width;
        let base: Vec<f32> = (start..start + width)
            .map(|at| f32::from(self.lookup.get(at).copied().unwrap_or(0)) / f32::from(u8::MAX))
            .collect();
        // A Lab base's table holds the components scaled to their ranges.
        match &self.base {
            ColorSpace::Lab(lab) => lab.scale_from_unit(&base),
            ColorSpace::DeviceCmyk
            | ColorSpace::DeviceGray
            | ColorSpace::DeviceRgb
            | ColorSpace::Icc(_)
            | ColorSpace::Indexed(_)
            | ColorSpace::Pattern(_)
            | ColorSpace::Tinted(_) => base,
        }
    }
}

// ========================================================================
// Tinted
// ========================================================================

impl Tinted {
    /// `[/Separation name alternate tintTransform]` or `[/DeviceN names
    /// alternate tintTransform ...]`, with `components` tints, on a page
    /// with spot `inks` if known.
    fn read(store: &Store, items: &[Object], components: usize, depth: u32, inks: Option<&SpotInks>) -> Result<Self> {
        let alternate = match items.get(2) {
            Some(alternate) => ColorSpace::read(store, alternate, depth + 1, None)?,
            None => None,
        };
        let transform = match items.get(3) {
            Some(transform) => Function::read(store, transform)?,
            None => None,
        };
        let (alternate, transform) = match alternate {
            Some(alternate) => (alternate, transform),
            None => (ColorSpace::DeviceGray, None),
        };
        let mut tinted = Self { alternate, colorants: None, components, transform };
        let names = match items.get(1).map(|names| store.resolve(names)).transpose()?.as_deref() {
            Some(Object::Name(name)) => vec![name.as_bytes().to_vec()],
            Some(Object::Array(names)) => {
                names.iter().map(|name| name.as_name().map(<[u8]>::to_vec).unwrap_or_default()).collect()
            }
            Some(_) | None => Vec::new(),
        };
        tinted.colorants = inks.and_then(|inks| tinted.read_colorants(&names, inks));
        Ok(tinted)
    }

    /// Each tint's colorant, if the names hold a spot ink, every spot is
    /// among the page's `inks`, and every tint has a name; `All` keeps the
    /// tint transform, as do process colorants alone, which need no plate.
    fn read_colorants(&self, names: &[Vec<u8>], inks: &SpotInks) -> Option<Vec<Colorant>> {
        let spots = || names.iter().filter(|name| is_spot_ink(name));
        let usable = names.len() == self.components && !names.iter().any(|name| name == ALL_COLORANT);
        if !usable || spots().next().is_none() || !spots().all(|name| inks.contains_key(name)) {
            return None;
        }
        let colorant = |name: &Vec<u8>| {
            if name == NO_COLORANT {
                return Colorant::Nothing;
            }
            if let Some(process) = PROCESS_COLORANTS.iter().position(|process| process == name) {
                return Colorant::Process(process);
            }
            Colorant::Spot(inks.get(name).copied().unwrap_or(SpotInk::Plain([0.0; 4])))
        };
        Some(names.iter().map(colorant).collect())
    }

    fn to_rgb(&self, tints: &[f32]) -> [f32; 3] {
        match &self.colorants {
            Some(colorants) => mix_colorants(colorants, tints),
            None => self.transformed_rgb(tints),
        }
    }

    /// The tints through the tint transform, in RGB.
    fn transformed_rgb(&self, tints: &[f32]) -> [f32; 3] {
        if let Some(transform) = &self.transform {
            let alternate = transform.evaluate(tints);
            if alternate.len() >= self.alternate.components() {
                return self.alternate.to_rgb(&alternate);
            }
        }
        // Without a transform, the darkest tint as gray.
        let tint = tints.iter().copied().fold(0.0, f32::max);
        [1.0 - tint; 3]
    }
}

// ========================================================================
// Lab
// ========================================================================

impl Lab {
    fn read(store: &Store, dict: Option<&Object>) -> Result<Self> {
        let dict = match dict.map(|dict| store.resolve(dict)).transpose()? {
            Some(dict) => dict.as_dict().cloned().unwrap_or_default(),
            None => Dictionary::new(),
        };
        let numbers = |key: &[u8]| -> Result<Option<Vec<f32>>> {
            let Some(array) = store.get_key(&dict, key)? else { return Ok(None) };
            #[expect(clippy::cast_possible_truncation, reason = "color parameters are f32")]
            let numbers = array.as_array().ok().map(|items| {
                items.iter().map(|item| item.as_number().map(|value| value as f32)).collect::<Result<Vec<_>>>()
            });
            Ok(numbers.and_then(std::result::Result::ok))
        };
        let range = numbers(b"Range")?.and_then(|values| values.try_into().ok()).unwrap_or(DEFAULT_LAB_RANGE);
        Ok(Self { range })
    }

    /// Maps components from 0..1 to L* 0..100 and the a*, b* ranges.
    fn scale_from_unit(&self, unit: &[f32]) -> Vec<f32> {
        let at = |index: usize| unit.get(index).copied().unwrap_or(0.0);
        let [a_min, a_max, b_min, b_max] = self.range;
        vec![at(0) * 100.0, a_min + at(1) * (a_max - a_min), b_min + at(2) * (b_max - b_min)]
    }

    /// The file's `/WhitePoint` is not read: the space's white draws white
    /// whatever it is, and nearly every file has D50, which is what the
    /// conversion is under.
    fn to_rgb(self, [l, a, b]: [f32; 3]) -> [f32; 3] {
        let [a_min, a_max, b_min, b_max] = self.range;
        // `clamp` panics where a damaged range is upside down.
        let within = |value: f32, low: f32, high: f32| value.min(high).max(low);
        xyz_to_srgb(lab_to_xyz([l.clamp(0.0, 100.0), within(a, a_min, a_max), within(b, b_min, b_max)]))
    }
}

// ========================================================================
// Spot inks
// ========================================================================

/// The spot inks a page with `resources` names, found where the plates
/// to render are: in the color spaces, shadings and images of the resources,
/// and of the forms among them, but not of patterns. Each ink's color is
/// that of the first space to name it, Separations before DeviceN names.
/// What cannot be read names none.
#[must_use]
pub fn page_spot_inks(store: &Store, resources: &Dictionary) -> SpotInks {
    let mut inks = SpotInks::new();
    for scan in [InkScan::Separations, InkScan::DeviceN] {
        add_resource_inks(store, resources, scan, &mut inks, &mut HashSet::new(), 0);
    }
    inks
}

fn add_resource_inks(
    store: &Store,
    resources: &Dictionary,
    scan: InkScan,
    inks: &mut SpotInks,
    seen: &mut HashSet<ObjectId>,
    depth: u32,
) {
    if depth > MAX_INK_DEPTH {
        return;
    }
    let entries = |key: &[u8]| -> Vec<Object> {
        let dict = store.get_key(resources, key).ok().flatten();
        dict.and_then(|dict| dict.as_dict().ok().map(|dict| dict.iter().map(|(_, value)| value.clone()).collect()))
            .unwrap_or_default()
    };
    for space in entries(b"ColorSpace") {
        add_space_inks(store, &space, scan, inks, 0);
    }
    for entry in entries(b"Shading").into_iter().chain(entries(b"XObject")) {
        if let Some(id) = entry.as_reference()
            && !seen.insert(id)
        {
            continue;
        }
        let Ok(entry) = store.resolve(&entry) else { continue };
        let dict = match &*entry {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            Object::Array(_)
            | Object::Boolean(_)
            | Object::Integer(_)
            | Object::Name(_)
            | Object::Null
            | Object::Real(_)
            | Object::Reference(_)
            | Object::String(_) => continue,
        };
        if let Some(space) = dict.get(b"ColorSpace") {
            add_space_inks(store, space, scan, inks, 0);
        }
        if let Some(Ok(resources)) = store.get_key(dict, b"Resources").ok().flatten().map(|res| res.as_dict().cloned())
        {
            add_resource_inks(store, &resources, scan, inks, seen, depth + 1);
        }
    }
}

/// Adds the spot inks `space` names in this `scan`: a Separation's, an
/// Indexed base's and those of a DeviceN's `/Colorants`, or a DeviceN's
/// own names. Each new ink is what the space says with its tint full and
/// the others none.
fn add_space_inks(store: &Store, space: &Object, scan: InkScan, inks: &mut SpotInks, depth: u32) {
    if depth > MAX_NESTING {
        return;
    }
    let Ok(resolved) = store.resolve(space) else { return };
    let Ok(items) = resolved.as_array() else { return };
    let name = |object: Option<&Object>| {
        object.and_then(|object| store.resolve(object).ok()).and_then(|name| name.as_name().ok().map(<[u8]>::to_vec))
    };
    let mut add = |ink: Vec<u8>, position: usize| {
        if !is_spot_ink(&ink) || inks.contains_key(&ink) {
            return;
        }
        let Ok(Some(color_space)) = ColorSpace::from_object(store, &resolved) else { return };
        let mut full = vec![0.0; color_space.components()];
        if let Some(tint) = full.get_mut(position) {
            *tint = 1.0;
        }
        inks.insert(ink, color_space.spot_ink(&full));
    };
    let family = name(items.first());
    match scan {
        InkScan::Separations => match family.as_deref() {
            Some(b"Separation") => {
                if let Some(ink) = name(items.get(1)) {
                    add(ink, 0);
                }
            }
            Some(b"Indexed" | b"I") => {
                if let Some(base) = items.get(1) {
                    add_space_inks(store, base, scan, inks, depth + 1);
                }
            }
            Some(b"DeviceN") => {
                let attributes = items.get(4).and_then(|attributes| store.resolve(attributes).ok());
                let colorants = attributes
                    .as_deref()
                    .and_then(|attributes| attributes.as_dict().ok())
                    .and_then(|attributes| store.get_key(attributes, b"Colorants").ok().flatten());
                if let Some(Ok(colorants)) = colorants.map(|colorants| colorants.as_dict().cloned()) {
                    for (_, separation) in colorants.iter() {
                        add_space_inks(store, separation, scan, inks, depth + 1);
                    }
                }
            }
            Some(_) | None => {}
        },
        InkScan::DeviceN => {
            if family.as_deref() == Some(b"DeviceN") {
                let names = items.get(1).and_then(|names| store.resolve(names).ok());
                let names = names.as_deref().and_then(|names| names.as_array().ok()).unwrap_or_default();
                for (position, ink) in names.iter().enumerate() {
                    if let Ok(ink) = ink.as_name() {
                        add(ink.to_vec(), position);
                    }
                }
            }
        }
    }
}

/// Whether `name` is a spot ink, not a process colorant, `All` or `None`.
fn is_spot_ink(name: &[u8]) -> bool {
    !PROCESS_COLORANTS.contains(&name) && name != ALL_COLORANT && name != NO_COLORANT
}

// ========================================================================
// Conversion
// ========================================================================

/// The color that `tints` of `colorants` mix to, each plate added in: the
/// press inks together, as they print, then the plain ones over them.
fn mix_colorants(colorants: &[Colorant], tints: &[f32]) -> [f32; 3] {
    let (mut press, mut plain) = ([0.0; 4], [0.0; 4]);
    for (colorant, &tint) in colorants.iter().zip(tints) {
        let tint = tint.clamp(0.0, 1.0);
        let (inks, full) = match colorant {
            Colorant::Nothing => continue,
            Colorant::Process(process) => {
                press[*process] += tint;
                continue;
            }
            Colorant::Spot(SpotInk::Plain(full)) => (&mut plain, full),
            Colorant::Spot(SpotInk::Press(full)) => (&mut press, full),
        };
        for (ink, full) in inks.iter_mut().zip(full) {
            *ink += tint * full;
        }
    }
    let printed = press_to_rgb(press.map(|ink: f32| ink.min(1.0)));
    if plain.iter().all(|&ink| ink <= 0.0) {
        return printed;
    }
    let [c, m, y, k] = rgb_to_cmyk(printed);
    let black = k + plain[3];
    [c + plain[0], m + plain[1], y + plain[2]].map(|ink| (1.0 - ink - black).clamp(0.0, 1.0))
}

/// The profile of [`PRESS`], for images to convert by.
pub(super) fn press_profile() -> Option<&'static IccProfile> {
    PRESS.as_ref()
}

/// The color [`PRESS`] prints the inks as.
fn press_to_rgb(inks: [f32; 4]) -> [f32; 3] {
    let [c, m, y, k] = inks;
    // The bundled profile always reads; plain arithmetic stands in for it.
    press_profile().map_or_else(|| [c, m, y].map(|ink| 1.0 - (ink + k).min(1.0)), |press| press.to_rgb(&inks))
}

/// `rgb` as inks that plainly add up to it: the gray all three channels
/// share is black.
fn rgb_to_cmyk(rgb: [f32; 3]) -> [f32; 4] {
    let [c, m, y] = rgb.map(|value| 1.0 - value);
    let k = c.min(m).min(y);
    [c - k, m - k, y - k, k]
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use crate::internal::core::limits::Limits;
    use crate::internal::core::syntax::{Dictionary, Name, Stream};

    use super::*;

    #[test]
    fn test_separation_runs_its_tint_transform() {
        // A spot red: tint 1 is CMYK 0 1 1 0.
        let store = Store::new(Limits::default());
        let numbers = |values: [i64; 4]| Object::Array(values.map(Object::Integer).to_vec());
        let transform = Dictionary::from_iter([
            (Name::from(b"FunctionType"), Object::Integer(2)),
            (Name::from(b"Domain"), Object::Array(vec![Object::Integer(0), Object::Integer(1)])),
            (Name::from(b"C0"), numbers([0, 0, 0, 0])),
            (Name::from(b"C1"), numbers([0, 1, 1, 0])),
            (Name::from(b"N"), Object::Integer(1)),
        ]);
        let space = Object::Array(vec![
            Object::Name(Name::from(b"Separation")),
            Object::Name(Name::from(b"SpotRed")),
            Object::Name(Name::from(b"DeviceCMYK")),
            Object::Dictionary(transform),
        ]);
        let space = ColorSpace::from_object(&store, &space).unwrap().unwrap();
        assert_eq!(space.to_rgb(&[1.0]), ColorSpace::DeviceCmyk.to_rgb(&[0.0, 1.0, 1.0, 0.0]));
    }

    #[test]
    fn test_spot_tints_mix_linearly_from_full_strength() {
        // A spot whose transform squares its tint into gray: at full
        // strength gray 0, so half a tint takes half the white away, not
        // three quarters.
        let store = Store::new(Limits::default());
        let numbers = |values: &[i64]| Object::Array(values.iter().map(|&value| Object::Integer(value)).collect());
        let transform = Dictionary::from_iter([
            (Name::from(b"FunctionType"), Object::Integer(2)),
            (Name::from(b"Domain"), numbers(&[0, 1])),
            (Name::from(b"C0"), numbers(&[1])),
            (Name::from(b"C1"), numbers(&[0])),
            (Name::from(b"N"), Object::Integer(2)),
        ]);
        let space = |names: Object| {
            let items = vec![
                Object::Name(Name::from(b"DeviceN")),
                names,
                Object::Name(Name::from(b"DeviceGray")),
                Object::Dictionary(transform.clone()),
            ];
            let inks = SpotInks::from([(b"Ink".to_vec(), SpotInk::Plain([0.0, 0.0, 0.0, 1.0]))]);
            ColorSpace::from_object_on_page(&store, &Object::Array(items), &inks).unwrap().unwrap()
        };
        let spot = space(Object::Array(vec![Object::Name(Name::from(b"Ink"))]));
        assert!(spot.to_rgb(&[0.5]).iter().all(|channel| (channel - 0.5).abs() < 1e-3));
        // A spot the page does not name runs the transform: 1 - 0.5^2.
        let unlisted = space(Object::Array(vec![Object::Name(Name::from(b"Other"))]));
        assert_eq!(unlisted.to_rgb(&[0.5]), [0.75; 3]);
        // So does a process colorant alone.
        let black = space(Object::Array(vec![Object::Name(Name::from(b"Black"))]));
        assert_eq!(black.to_rgb(&[0.5]), [0.75; 3]);
    }

    #[test]
    fn test_spot_inks_mix_as_the_file_gives_them() {
        let store = Store::new(Limits::default());
        let names = [b"Printed", b"Colored"].map(|name| Object::Name(Name::from(name)));
        let items = vec![
            Object::Name(Name::from(b"DeviceN")),
            Object::Array(names.to_vec()),
            Object::Name(Name::from(b"DeviceCMYK")),
            Object::Null,
        ];
        let inks = SpotInks::from([
            (b"Printed".to_vec(), SpotInk::Press([0.9, 0.0, 0.0, 0.6])),
            (b"Colored".to_vec(), SpotInk::Plain([0.0, 0.6, 1.0, 0.2])),
        ]);
        let space = ColorSpace::from_object_on_page(&store, &Object::Array(items), &inks).unwrap().unwrap();
        // Press inks add up before they print: half the ink is not half of
        // its color.
        assert_eq!(space.to_rgb(&[0.5, 0.0]), ColorSpace::DeviceCmyk.to_rgb(&[0.45, 0.0, 0.0, 0.3]));
        // A color given in another space is not run through a press.
        assert_eq!(bytes(space.to_rgb(&[0.0, 1.0])), [204, 51, 0]);
    }

    #[test]
    fn test_page_spot_inks_take_the_separations_color_first() {
        let store = Store::new(Limits::default());
        let numbers = |values: &[i64]| Object::Array(values.iter().map(|&value| Object::Integer(value)).collect());
        let cyan = Dictionary::from_iter([
            (Name::from(b"FunctionType"), Object::Integer(2)),
            (Name::from(b"Domain"), numbers(&[0, 1])),
            (Name::from(b"C0"), numbers(&[0, 0, 0, 0])),
            (Name::from(b"C1"), numbers(&[1, 0, 0, 0])),
            (Name::from(b"N"), Object::Integer(1)),
        ]);
        let gold = Object::Name(Name::from(b"Gold"));
        // The DeviceN comes first, but the Separation, which has no
        // transform and so marks black, names the ink.
        let device_n = Object::Array(vec![
            Object::Name(Name::from(b"DeviceN")),
            Object::Array(vec![gold.clone()]),
            Object::Name(Name::from(b"DeviceCMYK")),
            Object::Dictionary(cyan),
        ]);
        let separation = Object::Array(vec![
            Object::Name(Name::from(b"Separation")),
            gold,
            Object::Name(Name::from(b"DeviceCMYK")),
            Object::Null,
        ]);
        let spaces = Dictionary::from_iter([(Name::from(b"A"), device_n), (Name::from(b"B"), separation)]);
        let resources = Dictionary::from_iter([(Name::from(b"ColorSpace"), Object::Dictionary(spaces))]);
        let inks = page_spot_inks(&store, &resources);
        assert_eq!(inks.get(b"Gold".as_slice()), Some(&SpotInk::Press([0.0, 0.0, 0.0, 1.0])));
    }

    #[test]
    fn test_page_spot_inks_skip_patterns_and_process_colorants() {
        let mut store = Store::new(Limits::default());
        let separation = |ink: &[u8]| {
            Object::Array(vec![
                Object::Name(Name::from(b"Separation")),
                Object::Name(Name::from(ink)),
                Object::Name(Name::from(b"DeviceGray")),
                Object::Null,
            ])
        };
        let dict = |entries: Vec<(&[u8], Object)>| {
            Object::Dictionary(entries.into_iter().map(|(key, value)| (Name::from(key), value)).collect())
        };
        // A form names Gold in its resources; a pattern names Silver.
        let form_resources = dict(vec![(b"ColorSpace", dict(vec![(b"G", separation(b"Gold"))]))]);
        let form = Dictionary::from_iter([(Name::from(b"Resources"), form_resources)]);
        let form = store.insert(Object::Stream(Stream::new(form, Vec::new())));
        let pattern_resources = dict(vec![(b"ColorSpace", dict(vec![(b"S", separation(b"Silver"))]))]);
        let resources = Dictionary::from_iter([
            (Name::from(b"ColorSpace"), dict(vec![(b"K", separation(b"Black"))])),
            (Name::from(b"XObject"), dict(vec![(b"F", Object::Reference(form))])),
            (Name::from(b"Pattern"), dict(vec![(b"P", dict(vec![(b"Resources", pattern_resources)]))])),
        ]);
        let inks = page_spot_inks(&store, &resources);
        assert_eq!(inks.keys().collect::<Vec<_>>(), [b"Gold"]);
    }

    #[test]
    fn test_indexed_reads_the_base_components_of_its_index() {
        let indexed = Indexed { base: ColorSpace::DeviceRgb, lookup: vec![0, 0, 0, 255, 0, 51], max_index: 1 };
        let space = ColorSpace::Indexed(Arc::new(indexed));
        assert_eq!(space.to_rgb(&[1.0]), [1.0, 0.0, 0.2]);
        // An index past the table is clamped to the last entry.
        assert_eq!(space.to_rgb(&[7.0]), [1.0, 0.0, 0.2]);
    }

    #[test]
    fn test_icc_lab_profile_reads_as_lab() {
        let mut store = Store::new(Limits::default());
        let icc = |store: &mut Store, alternate: Option<Object>, header: &[u8]| {
            let mut dict = Dictionary::from_iter([(Name::from(b"N"), Object::Integer(3))]);
            if let Some(alternate) = alternate {
                dict.insert(b"Alternate", alternate);
            }
            let mut data = vec![0_u8; 128];
            data[ICC_SPACE].copy_from_slice(header);
            let profile = store.insert(Object::Stream(Stream::new(dict, data)));
            let space = Object::Array(vec![Object::Name(Name::from(b"ICCBased")), Object::Reference(profile)]);
            ColorSpace::read(store, &space, 0, None).unwrap()
        };
        let lab_alternate =
            Object::Array(vec![Object::Name(Name::from(b"Lab")), Object::Dictionary(Dictionary::new())]);
        assert!(matches!(icc(&mut store, Some(lab_alternate), b"RGB "), Some(ColorSpace::Lab(_))));
        assert!(matches!(icc(&mut store, None, ICC_LAB), Some(ColorSpace::Lab(_))));
        assert_eq!(icc(&mut store, None, b"RGB "), Some(ColorSpace::DeviceRgb));
    }

    #[test]
    fn test_lab_white_and_black() {
        let lab = ColorSpace::Lab(Lab { range: DEFAULT_LAB_RANGE });
        let white = lab.to_rgb(&[100.0, 0.0, 0.0]);
        assert!(white.iter().all(|&channel| channel > 0.99), "{white:?}");
        assert_eq!(lab.to_rgb(&[0.0, 0.0, 0.0]), [0.0; 3]);
    }

    #[test]
    fn test_lab_ignores_the_files_white_point() {
        // A Lab space naming [2 1 2.3] drew a gray as purple when the white
        // point was honored, where common viewers draw gray.
        let store = Store::new(Limits::default());
        let read = |dict: Dictionary| {
            let space = Object::Array(vec![Object::Name(Name::from(b"Lab")), Object::Dictionary(dict)]);
            ColorSpace::read(&store, &space, 0, None).unwrap().unwrap()
        };
        let odd = read(Dictionary::from_iter([(
            Name::from(b"WhitePoint"),
            Object::Array(vec![Object::Real(2.0), Object::Real(1.0), Object::Real(2.3)]),
        )]));
        assert_eq!(odd, read(Dictionary::new()));
        // L* 20 is a dark gray, 0.19 in sRGB; the file's white point drew it (0.37, 0.01, 0.29).
        let gray = odd.to_rgb(&[20.0, 0.0, 0.0]);
        assert!(gray.iter().all(|&channel| (channel - 0.19).abs() < 0.01), "{gray:?}");
    }

    /// `rgb` in bytes.
    #[expect(clippy::cast_possible_truncation, reason = "a color channel")]
    fn bytes(rgb: [f32; 3]) -> [i32; 3] {
        rgb.map(|value| (value * 255.0).round() as i32)
    }

    #[test]
    fn test_cmyk_without_a_profile_is_the_color_a_press_prints() {
        // What LittleCMS makes of the US SWOP profile's inks.
        let cases = [
            ([0.0, 0.0, 0.0, 0.0], [255, 255, 255]),
            ([0.0, 0.0, 0.0, 1.0], [35, 31, 32]),
            ([1.0, 0.0, 0.0, 0.0], [0, 174, 239]),
            ([0.0, 1.0, 0.0, 0.0], [236, 0, 140]),
            ([0.0, 0.0, 1.0, 0.0], [255, 242, 0]),
            ([1.0, 1.0, 1.0, 1.0], [0, 0, 0]),
            // A link color of the ACM paper classes.
            ([0.7, 1.0, 0.15, 0.0], [113, 45, 129]),
        ];
        for (inks, printed) in cases {
            let rgb = bytes(ColorSpace::DeviceCmyk.to_rgb(&inks));
            let off = rgb.iter().zip(printed).map(|(a, b)| (a - b).abs()).max();
            assert!(off <= Some(1), "{inks:?} is {rgb:?}, not {printed:?}");
        }
    }

    #[cfg(feature = "render")]
    #[test]
    fn test_planes_give_every_color_back() {
        let through_rgb = false;
        let on = |inks| Some(Plane { inks, through_rgb });
        let byte = |channel: i32| u8::try_from(channel).unwrap();
        for inks in [[1.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0], [0.2, 0.5, 0.1, 0.4]] {
            let space = ColorSpace::DeviceCmyk;
            let [process, black] =
                [PlaneInks::Process, PlaneInks::Black].map(|plane| bytes(space.to_drawn(&inks, on(plane))));
            // Without black ink nothing is on black's plane, which
            // overprinting would skip.
            assert_eq!(black == [255; 3], inks[3] == 0.0, "{inks:?}");
            let rgb = bytes(space.to_rgb(&inks));
            for channel in 0..3 {
                let combined = combine_planes(byte(process[channel]), byte(black[channel]));
                assert!((i32::from(combined) - rgb[channel]).abs() <= 1, "{inks:?}");
            }
        }
    }
}
