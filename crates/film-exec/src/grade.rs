//! Colour grading: six parameters, every one of them animated, all in the
//! working space.
//!
//! # The order
//!
//! ```text
//! exposure -> temperature -> brightness -> contrast -> saturation -> gamma
//! ```
//!
//! One order for every grade, decided here rather than inherited from the order
//! an author happened to write the filters in. The reasoning is what the two ends
//! of the list are:
//!
//! * **Exposure and temperature are scene-referred.** They describe the light
//!   that was there, so they belong at the front, before anything has an opinion
//!   about how it should look.
//! * **Gamma is last** because it is the only parameter that changes the transfer
//!   rather than the value. Every other parameter is defined on a value, and
//!   applying the transfer first would put all of them outside the domain they are
//!   defined on.
//! * **Grading is after geometry**, which is decided in
//!   [`crate::geom`] and stated there. The two do not commute for a non-linear
//!   parameter: resampling averages light, so averaging first and then applying
//!   the look is the order in which each average is the average of light rather
//!   than the average of an already-graded signal.
//!
//! # Why the working space is the interesting part of exposure
//!
//! Exposure is a count of **stops**: one stop is a factor of two in *luminance*.
//! That is only true of a multiplication in linear light, and this module applies
//! the multiplication to **working values** — whatever `colour.working_space`
//! declares — so the two settings are not the same operation wearing one name.
//!
//! | working value | +1 stop under `linear` | +1 stop under `gamma_srgb` |
//! |---|---|---|
//! | `0.10` | `0.20`, luminance x2 exactly | code `0.20`, luminance x3.302 = **1.72 stops** |
//! | `0.25` | `0.50`, luminance x2 exactly | code `0.50`, luminance x4.209 = **2.07 stops** |
//! | `0.50` | `1.00`, luminance x2 exactly | code `1.00`, luminance x4.672 = **2.22 stops**, and clipped |
//!
//! The numbers are `srgb_to_linear` evaluated on paper, and they are the whole
//! point: under `gamma_srgb` the gain is a function of level, it grows with
//! level, and it saturates — so `+1 stop` there is a *display* operation that
//! brightens the shadows by nearly two stops and blows out the highlights, and
//! two documents differing only in `working_space` differ by more than a
//! transfer function away. Under the project's default (`linear`, SPEC §3) the
//! parameter is what it says it is. The other five parameters are ratios,
//! offsets and powers, which have no such photometric reading either way, and
//! that is why only this one is worth a paragraph.
//!
//! # Temperature
//!
//! Kelvin, on the **CIE daylight locus**, which is a published polynomial rather
//! than a fit invented here, and over the range that locus is defined for:
//! `4000..=7000` K. Outside it the value is **clamped**, for the same reason
//! `Curve::evaluate` clamps outside its keys: a held value is visible, an
//! extrapolated one is a colour nobody chose.
//!
//! The chromaticity is turned into per-channel gains normalised so that **BT.709
//! luma is preserved exactly**. That normalisation is why a temperature grades
//! without also grading exposure, and the test asserts it at every temperature
//! because a white balance that brightened the picture would be a second
//! parameter wearing one name. The reference is 6500 K, and the gains there are
//! the identity to within the published matrix's precision — see
//! [`kelvin_gains`] for why that is "to within" and not "exactly", and
//! [`Setting::is_neutral`] for the guard that makes an unset temperature
//! *exactly* nothing.
//!
//! The XYZ to RGB table here is a **CIE XYZ** matrix, not a YUV matrix. The YUV
//! matrices are in `crate::colour` and stay there; this is a different pair
//! of primaries in a different space, and duplicating the YUV table to reach it
//! would have been a second table of a matrix that already has one.

use film_ir::Frame;
use serde::{Deserialize, Serialize};

use crate::colour::{Rgb, YuvMatrix};
use crate::property::Property;

/// The colour temperature whose gains are the identity.
///
/// D65, the white of BT.709 — the primaries SPEC §3 declares — so an unset
/// temperature means "no white balance", not "a slight one".
///
/// The number lives in [`film_ir`], because a validator that has to answer "is
/// this constant on the daylight locus?" needs the same three numbers and a
/// second copy is a second answer. The type is `f32` rather than `f64` on
/// purpose: this is the only place the working domain is `f32`, and widening it
/// here would change the gains the published matrix produces.
pub use film_ir::REFERENCE_KELVIN;

/// The lowest temperature the CIE daylight locus is defined for.
pub use film_ir::KELVIN_MIN;

/// The highest temperature the CIE daylight locus is defined for.
pub use film_ir::KELVIN_MAX;

/// Every graded parameter of one clip, each with its own cursor.
///
/// A constant is a one-key curve, exactly as `Film.speed` is a two-key one: the
/// animated form is a strict superset of the scalar form, so there is one path
/// and no "was it animated?" branch anywhere downstream. The four scalars
/// `Filter::ColorAdjust` already carries lower into the first four properties as
/// constants, which is what makes a film written before exposure and temperature
/// existed render through the same code as one written after.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grade {
    /// Added to every channel, in the working space.
    pub brightness: Property,
    /// A slope about mid-grey: `0.5 + c * (v - 0.5)`.
    pub contrast: Property,
    /// A slope about luma: `luma + s * (v - luma)`.
    pub saturation: Property,
    /// A power on the value.
    pub gamma: Property,
    /// Stops. A factor of `2^stops` on the working value.
    pub exposure: Property,
    /// Kelvin, on the CIE daylight locus.
    pub temperature: Property,
}

impl Default for Grade {
    /// Every parameter at its neutral value, which is the identity on every
    /// working value. A clip with no grade and a clip whose every curve holds its
    /// neutral value produce the same bytes, and that is what makes "animated" a
    /// strict superset of "constant" rather than a second thing to keep correct.
    fn default() -> Grade {
        Grade {
            brightness: Property::constant(0.0),
            contrast: Property::one(),
            saturation: Property::one(),
            gamma: Property::one(),
            exposure: Property::constant(0.0),
            temperature: Property::constant(REFERENCE_KELVIN as f64),
        }
    }
}

impl Grade {
    /// Can any parameter of this grade move?
    pub fn is_identity(&self) -> bool {
        self.brightness.is_constant()
            && self.contrast.is_constant()
            && self.saturation.is_constant()
            && self.gamma.is_constant()
            && self.exposure.is_constant()
            && self.temperature.is_constant()
    }

    /// Resolve a clip's grade from its document.
    ///
    /// Two carriers, and the order between them is a decision rather than an
    /// accident. [`film_ir::Clip::grade`] is the superset: it names all six
    /// parameters, each as a constant or a curve, and `Filter::ColorAdjust` is
    /// the older spelling of four of them as constants. The block is read first
    /// and the filter second, so **the filter wins** where both are present —
    /// and the validator refuses that case as E037 rather than letting the
    /// precedence decide it silently. Reading them in the other order would make
    /// the block unreachable for those four knobs.
    ///
    /// Every knob lowers to a [`Property`]: a constant is a one-key curve, which
    /// is the whole of the "constant is a curve" relation and the reason there is
    /// no "was it animated?" branch anywhere downstream. A knob that says
    /// nothing at all leaves the neutral value in place, so an absent block, an
    /// empty block and a block of six neutrals all produce the same bytes.
    ///
    /// A curve's keys are counted in whichever clock the IR declared and are
    /// rewritten onto the clip-local one by [`crate::geom::local`], exactly as
    /// a motion curve is. Getting that wrong moves every key by `src_in`, and it
    /// is invisible on a clip at frame zero and wrong on every other clip.
    ///
    /// The position of the `ColorAdjust` filter in the clip's filter list does not
    /// matter: the order is the module's, not the document's.
    pub fn from_clip(clip: &film_ir::Clip) -> Grade {
        use film_ir::Filter;
        let mut grade = Grade::default();
        if let Some(block) = &clip.grade {
            let animated = |knob: &film_ir::Curve| {
                Property::from_curve(crate::geom::local(knob, clip.src_in, clip.at))
            };
            let knob = |property: &mut Property, knob: &film_ir::Knob| {
                match (knob.constant(), &knob.curve) {
                    (Some(_), Some(curve)) => {
                        // E036, and unreachable through the validator. Both are
                        // stated here so a plan built from a hand-written struct
                        // rather than a validated document is not silently
                        // wrong: the curve wins, which is the animated reading of
                        // a knob that also holds a constant.
                        *property = animated(curve);
                    }
                    (Some(value), None) => *property = Property::constant(value),
                    (None, Some(curve)) => *property = animated(curve),
                    (None, None) => {}
                }
            };
            knob(&mut grade.brightness, &block.brightness);
            knob(&mut grade.contrast, &block.contrast);
            knob(&mut grade.saturation, &block.saturation);
            knob(&mut grade.gamma, &block.gamma);
            knob(&mut grade.exposure, &block.exposure);
            knob(&mut grade.temperature, &block.temperature);
        }
        for filter in &clip.filters {
            let Filter::ColorAdjust {
                brightness,
                contrast,
                saturation,
                gamma,
            } = filter
            else {
                continue;
            };
            if let Some(value) = brightness {
                grade.brightness = Property::constant(*value);
            }
            if let Some(value) = contrast {
                grade.contrast = Property::constant(*value);
            }
            if let Some(value) = saturation {
                grade.saturation = Property::constant(*value);
            }
            if let Some(value) = gamma {
                grade.gamma = Property::constant(*value);
            }
        }
        grade
    }

    /// The grade at a clip-local frame.
    pub fn at(&mut self, local: Frame) -> Setting {
        Setting {
            brightness: self.brightness.at(local) as f32,
            contrast: self.contrast.at(local) as f32,
            saturation: self.saturation.at(local) as f32,
            gamma: self.gamma.at(local) as f32,
            exposure: self.exposure.at(local) as f32,
            temperature: self.temperature.at(local) as f32,
        }
    }

    /// How many cursor rewinds this grade's parameters have taken.
    pub fn rewinds(&self) -> u64 {
        self.brightness.rewinds()
            + self.contrast.rewinds()
            + self.saturation.rewinds()
            + self.gamma.rewinds()
            + self.exposure.rewinds()
            + self.temperature.rewinds()
    }

    /// Forget every walk, for a frame loop that starts over.
    pub fn rewind(&mut self) {
        self.brightness.rewind();
        self.contrast.rewind();
        self.saturation.rewind();
        self.gamma.rewind();
        self.exposure.rewind();
        self.temperature.rewind();
    }
}

/// One frame's grade, resolved.
///
/// Plain `f32` working values rather than keys: by the time one of these exists
/// the curves have been evaluated, and a test can write a grade down without
/// inventing keys to express it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Setting {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub gamma: f32,
    /// Stops.
    pub exposure: f32,
    /// Kelvin.
    pub temperature: f32,
}

impl Default for Setting {
    fn default() -> Setting {
        Setting {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            exposure: 0.0,
            temperature: REFERENCE_KELVIN,
        }
    }
}

impl Setting {
    /// Is every parameter at its neutral value?
    ///
    /// The check a caller makes to decide whether a grade is worth running at all,
    /// and the reason a neutral grade is *bit-exact* rather than *nearly* so.
    pub fn is_neutral(&self) -> bool {
        *self == Setting::default()
    }

    /// Apply to every interleaved triple in `values`.
    ///
    /// **The working space is deliberately not a parameter.** The arithmetic is
    /// identical in both domains — a factor of two is a factor of two — and what
    /// differs is what the number *means*, which is this module's first section
    /// and not a branch in a loop. A signature that took the space and behaved
    /// identically for it would invite the reader to believe the space reaches the
    /// maths, and it is the one belief that would make the exposure table above
    /// look like a bug rather than a consequence.
    pub fn apply(&self, values: &mut [f32]) {
        for triple in values.chunks_exact_mut(3) {
            self.apply_pixel(triple);
        }
    }

    /// Apply to the triples `covered` marks, and to no others.
    ///
    /// A geometry hole holds zeroes, and grading a zero is not a no-op — a
    /// brightness of `0.1` would put `0.1` in it. So a layer that covers part of
    /// the canvas is graded only where it covers, and the rest is left exactly as
    /// the layer below left it.
    pub fn apply_covered(&self, values: &mut [f32], covered: &[bool]) {
        for (index, triple) in values.chunks_exact_mut(3).enumerate() {
            if covered.get(index).copied().unwrap_or(false) {
                self.apply_pixel(triple);
            }
        }
    }

    /// One pixel, in the order the module states.
    ///
    /// Each parameter is guarded on its own neutral value, and every guard earns
    /// its place:
    ///
    /// * A factor of one must be *exactly* the identity, and `a * 1.0` is only
    ///   exactly `a` for some values. Same for a slope of one about a pivot and a
    ///   power of one, and the difference is one unit in the last place of an
    ///   `f32` — invisible, and enough to make two documents that mean the same
    ///   thing produce different bytes. A checksum is a checksum.
    /// * Gamma is the only parameter whose arithmetic is undefined somewhere, and
    ///   where it is undefined it is left alone rather than invented: a negative
    ///   working value is out of gamut, `v.powf(0.5)` on one is `NaN`, and a `NaN`
    ///   pixel is the one thing no gate can see. So non-positive values pass
    ///   through whatever the gamma, which also makes `gamma = 1.0` the identity
    ///   on the whole domain without the guard above having to be the only thing
    ///   keeping `NaN` out.
    fn apply_pixel(&self, triple: &mut [f32]) {
        if self.exposure != 0.0 {
            let gain = 2.0f32.powf(self.exposure);
            for value in triple.iter_mut() {
                *value *= gain;
            }
        }
        if self.temperature != REFERENCE_KELVIN {
            let gains = kelvin_gains(self.temperature);
            triple[0] *= gains.r;
            triple[1] *= gains.g;
            triple[2] *= gains.b;
        }
        if self.brightness != 0.0 {
            for value in triple.iter_mut() {
                *value += self.brightness;
            }
        }
        if self.contrast != 1.0 {
            for value in triple.iter_mut() {
                *value = 0.5 + self.contrast * (*value - 0.5);
            }
        }
        if self.saturation != 1.0 {
            let luma = luma_of(&triple[0], &triple[1], &triple[2]);
            for value in triple.iter_mut() {
                *value = luma + self.saturation * (*value - luma);
            }
        }
        if self.gamma != 1.0 {
            for value in triple.iter_mut() {
                if *value > 0.0 {
                    *value = value.powf(self.gamma);
                }
            }
        }
    }
}

/// BT.709 luma, from the published matrix rather than a second table.
///
/// The coefficients live in `crate::colour`'s BT.709 YUV matrix, and this
/// goes through that function to reach them. A grader that spelled `0.2126,
/// 0.7152, 0.0722` out again would be a second table of the same numbers, free to
/// drift from the first.
pub fn luma_of(r: &f32, g: &f32, b: &f32) -> f32 {
    YuvMatrix::Bt709
        .rgb_to_yuv(Rgb {
            r: *r,
            g: *g,
            b: *b,
        })
        .y
}

/// CIE XYZ to linear RGB, BT.709 / sRGB primaries, D65 white.
///
/// The published six-decimal table. Those six decimals are the point: the same
/// six-decimal argument `crate::colour` makes for the YUV matrices applies
/// here, and it is the reason the reference is not *exactly* the identity — see
/// [`kelvin_gains`].
const XYZ_TO_RGB: [[f32; 3]; 3] = [
    [3.2406, -1.5372, -0.4986],
    [-0.9689, 1.8758, 0.0415],
    [0.0557, -0.2040, 1.0570],
];

/// The CIE 1931 chromaticity of a daylight temperature, in kelvin.
///
/// The published daylight locus (CIE 015:2004), which is a cubic in `1/T` below
/// 7000 K and a different cubic above it, with a shared quadratic in `x` for
/// `y`. The two branches agree in value at 7000 K, which is the check that makes
/// it a locus rather than two curves that happen to be near each other, and the
/// test asserts it.
///
/// At 6500 K it gives `(0.3127790, 0.3291836)`, and the published chromaticity of
/// D65 is `(0.3127, 0.3290)`: the difference is the daylight locus' own
/// approximation of D65, about `1e-4` in `x`, which is why the reference is taken
/// from this function rather than from a table.
pub fn daylight_locus(kelvin: f32) -> (f32, f32) {
    let t = kelvin.clamp(KELVIN_MIN, KELVIN_MAX);
    let x = if t <= 7000.0 {
        -4.6070e9 / t.powi(3) + 2.9678e6 / t.powi(2) + 0.09911e3 / t + 0.244063
    } else {
        -2.0064e9 / t.powi(3) + 1.9018e6 / t.powi(2) + 0.24748e3 / t + 0.237040
    };
    (x, -3.000 * x * x + 2.870 * x - 0.275)
}

/// Per-channel gains that take a picture lit at 6500 K to one lit at `kelvin`.
///
/// **Luma-preserving by construction, and identity at the reference to within the
/// matrix's precision.** The two claims come apart, and the difference is worth
/// stating:
///
/// * *Luma-preserving* is exact for every temperature. The gains are divided by
///   their own BT.709 luma, so the triple's luma is one by construction and any
///   linear combination of the endpoints is one too.
/// * *Identity at the reference* is exact too — the reference is taken from
///   [`daylight_locus`] at the same argument, so the ratio is `(1, 1, 1)` before
///   the luma division — but the luma of `(1, 1, 1)` in `f32` is not *quite* one,
///   because three rounded coefficients do not sum to exactly one. The residual is
///   about `1e-7` in luma and is the reason
///   [`Setting::apply_pixel`] skips a parameter at its neutral value instead of
///   relying on this function being the identity: an unset white balance has to be
///   exactly nothing, not something within a millionth of nothing.
///
/// The alternative would be to divide by the luma of the reference rather than
/// the luma of the result, which would make the reference exactly one and the
/// luma preservation only as good as the matrix's own white point — trading a
/// millionth of luma error on *every* white balance for a millionth of gain error
/// on one of them.
pub fn kelvin_gains(kelvin: f32) -> Rgb {
    let ratio = {
        let measured = xyz_to_rgb(xy_to_xyz(daylight_locus(kelvin)));
        let reference = xyz_to_rgb(xy_to_xyz(daylight_locus(REFERENCE_KELVIN)));
        Rgb {
            r: measured.r / reference.r,
            g: measured.g / reference.g,
            b: measured.b / reference.b,
        }
    };
    let luma = luma_of(&ratio.r, &ratio.g, &ratio.b);
    Rgb {
        r: ratio.r / luma,
        g: ratio.g / luma,
        b: ratio.b / luma,
    }
}

/// CIE 1931 `xy` to XYZ, normalised to `Y = 1`.
fn xy_to_xyz((x, y): (f32, f32)) -> [f32; 3] {
    [x / y, 1.0, (1.0 - x - y) / y]
}

/// XYZ to linear RGB.
fn xyz_to_rgb([x, y, z]: [f32; 3]) -> Rgb {
    Rgb {
        r: XYZ_TO_RGB[0][0] * x + XYZ_TO_RGB[0][1] * y + XYZ_TO_RGB[0][2] * z,
        g: XYZ_TO_RGB[1][0] * x + XYZ_TO_RGB[1][1] * y + XYZ_TO_RGB[1][2] * z,
        b: XYZ_TO_RGB[2][0] * x + XYZ_TO_RGB[2][1] * y + XYZ_TO_RGB[2][2] * z,
    }
}
