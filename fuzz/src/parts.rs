//! The parts of a page, and how an input is split into them.

// ========================================================================
// Data Structures
// ========================================================================

/// The parts of a page, each a slice of the input in turn.
#[derive(Clone, Copy, Debug, Default)]
pub struct Parts<'a> {
    /// The content stream, before the operators that use every resource.
    pub content: &'a [u8],
    /// A font program, of the kind `font_kind` picks; a Type 3 glyph's
    /// procedure.
    pub program: &'a [u8],
    /// The `/ToUnicode` CMap program.
    pub to_unicode: &'a [u8],
    /// The `/Encoding` CMap of a Type 0 font.
    pub encoding: &'a [u8],
    /// The image's encoded data, and its `/DecodeParms` values.
    pub image: &'a [u8],
    /// The shading's mesh data, for the mesh kinds.
    pub mesh: &'a [u8],
    /// The shading function's stream, for the sampled and PostScript kinds.
    pub function: &'a [u8],
    /// What the first bytes of the input pick: the font kind, the image's
    /// filter, color space, size and bits, the shading and function types.
    pub choices: [u8; 10],
}

// ========================================================================
// Parts
// ========================================================================

impl<'a> Parts<'a> {
    /// Splits `data` into its parts: ten choice bytes, then the rest in
    /// seven shares of its length.
    #[must_use]
    pub fn split(data: &'a [u8]) -> Self {
        let choices = first_ten(data);
        let rest = &data[data.len().min(choices.len())..];
        let share = rest.len() / 7;
        Self {
            content: &rest[..share],
            encoding: &rest[3 * share..4 * share],
            function: &rest[6 * share..],
            image: &rest[4 * share..5 * share],
            mesh: &rest[5 * share..6 * share],
            program: &rest[share..2 * share],
            to_unicode: &rest[2 * share..3 * share],
            choices,
        }
    }

    /// The input that [`Parts::split`] takes these parts from: each part
    /// padded with spaces to the length of the longest.
    #[must_use]
    pub fn join(&self) -> Vec<u8> {
        let parts = [self.content, self.program, self.to_unicode, self.encoding, self.image, self.mesh, self.function];
        self.join_shares(&parts)
    }

    /// The input that [`Parts::split_font`] takes these parts from, padded
    /// as [`Parts::join`] pads.
    #[must_use]
    pub fn join_font(&self) -> Vec<u8> {
        self.join_shares(&[self.program, self.to_unicode, self.encoding])
    }

    /// The choice bytes, then `shares`, each padded to the longest.
    fn join_shares(&self, shares: &[&[u8]]) -> Vec<u8> {
        let share = shares.iter().map(|part| part.len()).max().unwrap_or(0);
        let mut input = self.choices.to_vec();
        for part in shares {
            input.extend_from_slice(part);
            input.resize(input.len() + share - part.len(), b' ');
        }
        input
    }

    /// Splits `data` for the `font` target: ten choice bytes, then the
    /// font program, the `/ToUnicode` and the `/Encoding` CMaps in three
    /// shares, so the font parsers get every byte the fuzzer adds.
    #[must_use]
    pub fn split_font(data: &'a [u8]) -> Self {
        let choices = first_ten(data);
        let rest = &data[data.len().min(choices.len())..];
        let share = rest.len() / 3;
        Self {
            content: &[],
            encoding: &rest[2 * share..],
            function: &[],
            image: &[],
            mesh: &[],
            program: &rest[..share],
            to_unicode: &rest[share..2 * share],
            choices,
        }
    }

    /// Splits `data` for the `image` target: ten choice bytes, then the
    /// image's encoded data whole, so a codec's input boundary never moves.
    #[must_use]
    pub fn split_image(data: &'a [u8]) -> Self {
        let choices = first_ten(data);
        Self {
            content: &[],
            encoding: &[],
            function: &[],
            image: &data[data.len().min(choices.len())..],
            mesh: &[],
            program: &[],
            to_unicode: &[],
            choices,
        }
    }
}

// ========================================================================
// Functions
// ========================================================================

/// The first ten bytes of `data`, zero where it is shorter.
fn first_ten(data: &[u8]) -> [u8; 10] {
    let mut out = [0_u8; 10];
    let taken = out.len().min(data.len());
    out[..taken].copy_from_slice(&data[..taken]);
    out
}
