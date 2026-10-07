//! The working space, and the only two boundaries where it can be observed.
//!
//! SPEC §3 declares the working space in the IR and not in the environment,
//! because a machine-dependent colour decision breaks reproducibility (SPEC C3):
//! the same IR has to render the same pixels everywhere. So this is a value that
//! is threaded through, and it has exactly one job — to say what arithmetic the
//! compositor does between reading a sample and writing it back.
//!
//! * [`WorkingSpace::Linear`] composites in linear light, which is the
//!   physically correct average and the default.
//! * [`WorkingSpace::GammaSrgb`] composites on encoded values, which darkens
//!   every dissolve relative to its endpoints. SPEC §3 keeps it because someone
//!   wants it, and names it as a structural defect rather than a feature.
//!
//! The two modes differ **only** in [`WorkingSpace::decode`] and
//! [`WorkingSpace::encode`]. Nothing about geometry, layout or pixel ordering can
//! consult the working space and still be correct for both, because a half-pixel
//! does not move when a transfer function changes.

/// The domain the compositor's arithmetic happens in.
///
/// The name is the value of the IR's `colour.working_space` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkingSpace {
    /// Linear light. The default, and the only one that makes averaging correct.
    #[default]
    Linear,
    /// Gamma-encoded sRGB values. Blending happens on the encoded numbers.
    GammaSrgb,
}

impl WorkingSpace {
    /// The read boundary: a stored sample to a working value.
    ///
    /// Identity for [`WorkingSpace::GammaSrgb`] because the stored samples of a
    /// gamma-encoded file are already in the working domain. For
    /// [`WorkingSpace::Linear`] it is the sRGB inverse transfer function
    /// (IEC 61966-2-1), which is the whole reason the same file renders
    /// differently under the two settings.
    pub fn decode(&self, stored: f32) -> f32 {
        match self {
            WorkingSpace::Linear => srgb_to_linear(stored),
            WorkingSpace::GammaSrgb => stored,
        }
    }

    /// The write boundary: a working value to a stored sample.
    ///
    /// The inverse of [`WorkingSpace::decode`] at the domain's endpoints: `0` and
    /// `1` are fixed by both, so black and white cannot tell the two modes apart.
    /// Only the interior can.
    pub fn encode(&self, working: f32) -> f32 {
        match self {
            WorkingSpace::Linear => linear_to_srgb(working),
            WorkingSpace::GammaSrgb => working,
        }
    }

    /// The mix, on working values.
    ///
    /// Deliberately free of the space's identity: the same two numbers blend the
    /// same way in both modes. That is the whole claim of "the modes differ only
    /// at the boundaries", and a mix that inspected the enum would make the claim
    /// untestable.
    pub fn blend(&self, under: f32, over: f32, alpha: f32) -> f32 {
        under + alpha * (over - under)
    }

    /// Read one stored sample, mix two of them, write the result back out.
    ///
    /// The composition of [`WorkingSpace::decode`], [`WorkingSpace::blend`] and
    /// [`WorkingSpace::encode`], in that order. The mode is observable here and
    /// nowhere else.
    pub fn mix(&self, under: f32, over: f32, alpha: f32) -> f32 {
        self.encode(self.blend(self.decode(under), self.decode(over), alpha))
    }
}

/// The 8-bit quantiser, for a value already on the `0..=255` code scale.
///
/// Round half away from zero, then saturate. The scale is part of the name on
/// purpose: everything else in this module is normalised to `0..=1`, so a
/// function that quietly multiplied by 255 would be a live footgun for anyone
/// arriving from a transfer function.
///
/// Half away from zero rather than half to even because these ties are visible
/// and have to be a contract: a half-and-half mix of black and white encodes to
/// exactly `127.5` under [`WorkingSpace::GammaSrgb`], and this is the rule that
/// decides whether that lands on `128` or `127`.
pub fn quantize_code(code: f32) -> u8 {
    code.round().clamp(0.0, 255.0) as u8
}

/// The sRGB inverse transfer function: an encoded value to linear light.
///
/// The exponent `2.4` and the toe at `0.04045` are the published IEC 61966-2-1
/// constants. The toe exists because a pure power law cannot represent zero
/// without a discontinuity, and the two constants are chosen so the two branches
/// agree in value at the join — which is itself a testable fact rather than an
/// assumption.
pub fn srgb_to_linear(encoded: f32) -> f32 {
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

/// The sRGB transfer function: linear light to an encoded value.
///
/// The exact inverse of [`srgb_to_linear`].
pub fn linear_to_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}
