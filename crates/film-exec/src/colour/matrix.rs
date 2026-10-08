//! Full-chroma YUV to RGB, and the three named choices that make it ambiguous.
//!
//! Nothing here knows ffmpeg exists. A YUV sample is only meaningful once three
//! things are declared: which matrix luma and chroma are expressed in, which
//! code range the samples are stored in, and — for anything that came from a
//! subsampled source — where the chroma samples sit on the luma grid. Each is an
//! explicit named value here rather than a default, because each one silently
//! changes every pixel and none of them can be recovered from the samples
//! themselves.
//!
//! The coefficients are the **published** six-decimal tables rather than values
//! recomputed from the luma coefficients at run time. That is a contract, not an
//! approximation: these are the numbers decoders, encoders and every other
//! implementation in the pipeline agree on, and a matrix that is internally
//! self-consistent but disagrees with every file that exists is worse than one
//! that is reproducible. The price is that the round trip is exact only to the
//! tables' published precision — about `1e-6`, some three hundred times finer
//! than an 8-bit code step — and that bound is what the tests assert.
//!
//! Chroma subsampling never appears here. Per SPEC C15 the compositor is
//! full-chroma: subsampled chroma exists only at the decode boundary, where the
//! decoder upconverts once, and [`ChromaSiting`] says how. The one function
//! that places subsampled samples on the full-chroma grid is
//! `resample::upconvert_chroma_row`; there is deliberately no 4:2:0 decode path
//! in this module, because a second place that knew about chroma subsampling
//! would be a second place that could disagree about where a chroma edge is.

/// A colour in the working space, normalised to `0..=1`.
///
/// No clamping: an out-of-gamut or over-range result is a real value that a
/// later stage may want to see, and silently clamping here would make the
/// matrix's own error invisible.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgb {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

/// A full-chroma YUV sample with the range already divided out.
///
/// `y` is offset luma in `0..=1`; `cb` and `cr` are the colour differences
/// centred on zero. Keeping the range out of the type is what makes
/// [`Range`] and [`YuvMatrix`] independent: a limited-range sample and a
/// full-range sample with the same numbers here are the same colour, and a test
/// can change one without the other.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Yuv {
    pub y: f32,
    pub cb: f32,
    pub cr: f32,
}

/// The code range a decoder produced and the encoder must be told to expect.
///
/// Not a formality. The two ranges disagree by about two code values at the
/// middle of the range and by seven and a half at black, so an image that was
/// decoded with the wrong one is wrong everywhere, and the error grows towards
/// the shadows where it is hardest to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// Studio swing: luma `16..=235`, chroma `16..=240`.
    ///
    /// The two spans have different widths and that is not a typo — it is what
    /// the range is. Chroma's nominal span is 224 codes to luma's 219, so the
    /// same normalised colour difference needs a larger denominator here. A
    /// conversion that used 219 for chroma would be consistent-looking and would
    /// move every saturated pixel by about 2%.
    Limited,
    /// Full swing: every channel `0..=255`.
    Full,
}

impl Range {
    /// The lowest luma code this range stores.
    pub const fn luma_black(&self) -> u8 {
        match self {
            Range::Limited => 16,
            Range::Full => 0,
        }
    }

    /// The highest luma code this range stores, exclusive of the digit count:
    /// `235` for limited and `255` for full.
    pub const fn luma_white_code(&self) -> u8 {
        match self {
            Range::Limited => 235,
            Range::Full => 255,
        }
    }

    /// The width of the luma span, which is the denominator of its normalisation.
    pub const fn luma_span(&self) -> f32 {
        match self {
            Range::Limited => 219.0,
            Range::Full => 255.0,
        }
    }

    /// The width of the chroma span. Different from [`Range::luma_span`] on
    /// purpose; see [`Range::Limited`].
    pub const fn chroma_span(&self) -> f32 {
        match self {
            Range::Limited => 224.0,
            Range::Full => 255.0,
        }
    }

    /// An 8-bit luma code to normalised luma.
    ///
    /// Limited range is `(code - 16) / 219`; full range is `code / 255`. The
    /// offsets differ, which is the whole reason the two ranges cannot be
    /// approximated as one scale factor.
    pub fn decode_luma(&self, code: u8) -> f32 {
        (code as f32 - self.luma_black() as f32) / self.luma_span()
    }

    /// An 8-bit chroma code to a centred colour difference.
    ///
    /// Both ranges centre on code `128`, so this is `(code - 128) / span` with
    /// the span of [`Range::chroma_span`].
    pub fn decode_chroma(&self, code: u8) -> f32 {
        (code as f32 - 128.0) / self.chroma_span()
    }

    /// Normalised luma to an 8-bit code.
    pub fn encode_luma(&self, value: f32) -> u8 {
        super::space::quantize_code(value * self.luma_span() + self.luma_black() as f32)
    }

    /// A centred colour difference to an 8-bit chroma code.
    ///
    /// Saturates. The nominal full-range span is `0..=255` around `128`, so the
    /// most positive colour difference the matrices produce — exactly `+0.5`,
    /// which pure BT.709 blue reaches — lands on code `255.5` and is one half
    /// of a code above the last code there is. That is inherited from the ITU
    /// definitions rather than introduced here, and it is why 8-bit full-range
    /// BT.709 blue is `(... , 255, ...)` and not `(... , 256, ...)`.
    pub fn encode_chroma(&self, value: f32) -> u8 {
        super::space::quantize_code(value * self.chroma_span() + 128.0)
    }
}

/// Which luma/chroma basis the samples are expressed in.
///
/// The two matrices agree on grey and disagree about every other colour, which
/// is exactly why grey is a poor smoke test for a colour path and a saturated
/// colour is the right one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvMatrix {
    /// Kr `0.299`, Kb `0.114`. The historical broadcast basis.
    Bt601,
    /// Kr `0.2126`, Kb `0.0722`. HD and above.
    Bt709,
    /// Kr `0.240`, Kb `0.110`. Adobe's basis, rare in the wild and not derivable
    /// from a width the way the other two are.
    ///
    /// It is here because `film_ir::ColourMatrix` can now say `smpte240`, and the
    /// alternative — mapping it to BT.709 — would decode a real BT.240 source
    /// with the wrong matrix and report nothing. Every coefficient below is
    /// derived from Kr and Kb by the same arithmetic as the two above it:
    /// `2(1-Kr)`, `2(1-Kb)`, `2(1-Kb)Kb/Kg` and `2(1-Kr)Kr/Kg`.
    Bt240,
}

impl YuvMatrix {
    /// Full-chroma YUV to RGB.
    ///
    /// Offset luma in, three signed gains per row, chroma added to the rows that
    /// it belongs to. The rows sum to `1` in luma and to `0` in both colour
    /// differences, which is the whole reason grey is a fixed point of the round
    /// trip and the reason the reconstruction cannot invent colour.
    pub fn yuv_to_rgb(&self, yuv: Yuv) -> Rgb {
        match self {
            YuvMatrix::Bt601 => Rgb {
                r: yuv.y + 1.402 * yuv.cr,
                g: yuv.y - 0.344136 * yuv.cb - 0.714136 * yuv.cr,
                b: yuv.y + 1.772 * yuv.cb,
            },
            YuvMatrix::Bt709 => Rgb {
                r: yuv.y + 1.5748 * yuv.cr,
                g: yuv.y - 0.187324 * yuv.cb - 0.468124 * yuv.cr,
                b: yuv.y + 1.8556 * yuv.cb,
            },
            // Kr 0.240, Kb 0.110, Kg 0.650: `2(1-Kr)`, `2(1-Kb)`,
            // `2(1-Kb)Kb/Kg` and `2(1-Kr)Kr/Kg`.
            YuvMatrix::Bt240 => Rgb {
                r: yuv.y + 1.52 * yuv.cr,
                g: yuv.y - 0.301231 * yuv.cb - 0.561231 * yuv.cr,
                b: yuv.y + 1.78 * yuv.cb,
            },
        }
    }

    /// RGB to full-chroma YUV.
    pub fn rgb_to_yuv(&self, rgb: Rgb) -> Yuv {
        match self {
            YuvMatrix::Bt601 => Yuv {
                y: 0.299 * rgb.r + 0.587 * rgb.g + 0.114 * rgb.b,
                cb: -0.168736 * rgb.r - 0.331264 * rgb.g + 0.5 * rgb.b,
                cr: 0.5 * rgb.r - 0.418688 * rgb.g - 0.081312 * rgb.b,
            },
            YuvMatrix::Bt709 => Yuv {
                y: 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b,
                cb: -0.114572 * rgb.r - 0.385428 * rgb.g + 0.5 * rgb.b,
                cr: 0.5 * rgb.r - 0.454153 * rgb.g - 0.045847 * rgb.b,
            },
            // Kr 0.240, Kb 0.110, Kg 0.650. The chroma rows are the same
            // `-0.5*K/(1-Kother)` pattern as the two above, so this is a
            // derivation rather than a second table of magic numbers: an
            // earlier version of this file had six digits that were invented,
            // and a round-trip test caught them immediately.
            YuvMatrix::Bt240 => Yuv {
                y: 0.24 * rgb.r + 0.65 * rgb.g + 0.11 * rgb.b,
                cb: -0.134831 * rgb.r - 0.365169 * rgb.g + 0.5 * rgb.b,
                cr: 0.5 * rgb.r - 0.427632 * rgb.g - 0.072368 * rgb.b,
            },
        }
    }
}

/// Where a chroma sample sits on the luma grid it was sampled from.
///
/// Only observable through an interpolating reconstruction, and that is the
/// whole hazard: under nearest-neighbour replication the two conventions below
/// produce the **same** full-chroma plane, because a chroma sample and the
/// replication of it both report the same pair of luma columns. The conventions
/// part company the moment the chroma plane is interpolated — which is to say,
/// the moment anything is scaled. A half-sample of horizontal position is one
/// quarter of a chroma sample, so getting this wrong is a colour edge in the
/// wrong place and nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromaSiting {
    /// Centred: chroma sample `j` sits at the midpoint of the luma columns it
    /// covers, half a luma sample to the right of the left one.
    Mpeg2,
    /// Left-sited: chroma sample `j` sits on the leftmost luma column it covers,
    /// also called co-sited, also called JPEG siting.
    Jpeg,
}

impl ChromaSiting {
    /// The horizontal position of a chroma sample relative to the leftmost luma
    /// sample it covers, in luma samples.
    ///
    /// This is the entire difference between the conventions, so it is the whole
    /// of what a wrong choice costs. It is half a sample and not one because the
    /// two conventions disagree about where the *centre* of the covered pair is,
    /// not about how many columns the sample is responsible for.
    ///
    /// Vertical siting is deliberately not modelled. A vertical chroma offset is
    /// only observable on vertically subsampled chroma, and SPEC C15 says the
    /// compositor never sees any; the vertical 4:2:0 upconversion belongs to the
    /// decoder, and will arrive with the decode boundary in a later phase.
    pub fn offset(&self) -> f32 {
        match self {
            ChromaSiting::Mpeg2 => 0.5,
            ChromaSiting::Jpeg => 0.0,
        }
    }
}
