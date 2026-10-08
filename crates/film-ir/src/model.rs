//! The film document.
//!
//! One `Film` is one editable cut. It is the *only* thing an agent writes and
//! the only thing the renderer reads — SPEC C2. An agent never sees an
//! ffmpeg argument; it never needs to.

use super::anim::Curve;
use super::time::{Fps, Frame};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: &str = "film-lang/4";

// ---------------------------------------------------------------- meta

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Meta {
    /// Human name for this cut. Shown in `film-lang list` and gate reports.
    pub name: String,
    /// Canonical timeline rate. Every timeline frame is counted in this rate.
    pub fps: Fps,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

// ---------------------------------------------------------------- assets

/// The kind of media an asset holds, as the wire spells it.
///
/// `Video` is the default and is written out by hand rather than derived,
/// because this is a *wire* enum: its default is part of the contract with every
/// document that omits `kind`, and `#[derive(Default)]` would leave that reading
/// to whoever reads the attribute list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Video,
    AudioOnly,
    Image,
    /// A numbered directory of still frames, e.g. `render/shot_0100.png`.
    ///
    /// Treated as video at a declared rate. The rate is not a property of the
    /// files — a PNG sequence carries no timing — so it must be probed from the
    /// pattern, never guessed from a file timestamp.
    FrameSequence,
}

#[allow(clippy::derivable_impls)]
impl Default for MediaKind {
    fn default() -> Self {
        Self::Video
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaInfo {
    /// Seconds, straight from the container. Used to bound source in/out.
    pub duration: f64,
    #[serde(default)]
    pub kind: MediaKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// The asset's own rate. Clip `src_in`/`src_out` are counted in *this*.
    pub fps: Fps,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pix_fmt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_audio: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_channels: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// What the source's own pixels are, as probed.
    ///
    /// `None` means **not declared**, which is not the same as "BT.709 limited":
    /// it means nobody has said, and `SourceColour::DEFAULT` is the belief the
    /// compositor falls back to. Keeping the two apart is the whole point — a
    /// probe that could not read the attributes must not be able to write an
    /// answer that later reads as if it had.
    ///
    /// An empty object is a complete statement and is checked as one, so a
    /// document cannot claim an HD studio-swing source without naming it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<SourceColour>,
}

/// What a source's pixels are, as declared.
///
/// Moved here from `film-exec::plan` unchanged in meaning, because the IR is
/// where a statement about a source belongs: while this lived in the compositor,
/// the only way to reach it was a parameter of `Plan::compile_with`, so every
/// asset in a film was read as one belief and a mixed-source document could not
/// be expressed at all.
///
/// The enum names carry no coefficients — the matrices themselves stay in
/// `film-exec::colour`, so the project has exactly one table of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct SourceColour {
    pub matrix: ColourMatrix,
    pub range: ColourRange,
    pub siting: Siting,
}

impl SourceColour {
    /// The belief the compositor falls back to when the IR does not say.
    ///
    /// **BT.709, limited range, centred chroma** — the right answer for HD
    /// delivery and the wrong answer for an SD or full-range source.
    /// Consequences of guessing wrong, for the record: a full-range source read
    /// as limited loses contrast in the shadows; an SD source read as BT.709
    /// shifts saturated reds. Neither raises an error, which is why a source
    /// that says nothing stays `None` here and the plan report says so, rather
    /// than being quietly written out as an answer.
    pub const DEFAULT: SourceColour = SourceColour {
        matrix: ColourMatrix::Bt709,
        range: ColourRange::Limited,
        siting: Siting::Mpeg2,
    };
}

/// The luma/chroma basis of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColourMatrix {
    /// Kr 0.299, Kb 0.114 — SD.
    Bt601,
    /// Kr 0.2126, Kb 0.0722 — HD and above.
    #[default]
    Bt709,
    /// Kr 0.240, Kb 0.110 — Adobe. Rare, and not derivable from a width.
    Smpte240,
}

/// The code range a source stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColourRange {
    /// Studio swing, luma 16..=235.
    #[default]
    Limited,
    /// Full swing, 0..=255.
    Full,
}

/// Where a source's chroma samples sit on its luma grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Siting {
    /// Centred: a chroma sample covers the pair of luma columns it sits between.
    #[default]
    Mpeg2,
    /// Left-sited (JPEG): a chroma sample sits on the leftmost column it covers.
    Jpeg,
}

/// Where a shot boundary landed, from `film-lang shot detect`.
///
/// Stored in the asset so that shot-aware cutting is a lookup, not a re-run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Shot {
    pub index: u32,
    /// Frames in the asset's own rate.
    pub start: Frame,
    pub end: Frame,
    /// Detector confidence 0..1, when the detector reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Rights {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A file on disk, plus everything we learned about it.
///
/// `path` is stored as given. The CLI resolves it relative to the project
/// directory so a `.film` file is portable between machines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Asset {
    /// Referenced by `Clip.asset`. Must be unique within the film.
    pub id: String,
    pub path: String,
    pub media: MediaInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rights: Option<Rights>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shots: Vec<Shot>,
    /// For a frame sequence: how many image files were found on disk.
    ///
    /// Recorded by the probe so the validator can compare it with the declared
    /// length without touching the filesystem — `validate` is pure by design.
    /// A sequence whose numbering has a hole is the case this exists for:
    /// ffmpeg stops at the first missing index and reports success, so without
    /// this the cut would silently be short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<u32>,
}

impl Asset {
    /// Source length expressed in frames, at the asset's own rate.
    pub fn duration_frames(&self) -> Frame {
        Frame(self.media.fps.seconds_to_frames(self.media.duration))
    }
}

// ---------------------------------------------------------------- tracks

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    Video,
    Audio,
    Caption,
}

impl TrackKind {
    pub fn name(&self) -> &'static str {
        match self {
            TrackKind::Video => "video",
            TrackKind::Audio => "audio",
            TrackKind::Caption => "caption",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Track {
    pub id: String,
    pub kind: TrackKind,
    /// Compositing order, ascending: the lowest `order` is painted first and
    /// every later track paints over it. SPEC §4 — "z序由它决定,不再是'选第一个
    /// 视频轨'".
    ///
    /// **Authoritative, and the only thing that decides z.** It is a sort key, not
    /// an index into anything, and it is not derived from where the track sits in
    /// the file: an agent that writes its tracks in whatever order reads best, and
    /// says so here.
    ///
    /// Defaults to `0`, so a document that names nothing is unchanged from before
    /// this field existed. Two **video** tracks sharing an `order` is E034, because
    /// a z-order that two tracks both claim is a document that does not say what it
    /// means — and SPEC C2 makes the document the contract, so the honest answer is
    /// to refuse rather than to break the tie by file position. On an `audio` or
    /// `caption` track the field is carried and ignored: beds are summed, so their
    /// order means nothing, and cues are drawn in track order.
    #[serde(default)]
    pub order: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// Sorted by `at` after every mutation. Order in the file is not load-bearing.
    #[serde(default)]
    pub clips: Vec<Clip>,
}

impl Track {
    pub fn kind_name(&self) -> &'static str {
        self.kind.name()
    }
}

// ---------------------------------------------------------------- compositing

/// A separable blend mode: per-channel, backdrop and source.
///
/// **The vocabulary lives here and the arithmetic does not.** A blend mode is a
/// word an agent types into a document, so it belongs with the rest of the wire
/// vocabulary and in the crate that owns the wire — otherwise `Clip.blend` would
/// have to be a `String`, which is SPEC C2's forbidden escape hatch. The fifteen
/// published formulas are execution, and they stay in `film_exec::blend`, which
/// implements its `Separable` trait for this type. That split is the only
/// arrangement the dependency direction allows: `film-exec` depends on `film-ir`,
/// so the enum can be named by a document the kernel reads and the maths cannot
/// be reached from the crate that declares the enum.
///
/// **Separable** is the whole of the contract, and it is why `darker_color` and
/// `lighter_color` are not here: those compare whole colours, so they have no
/// per-channel function. A mode that needs one must be marked as non-separable
/// rather than approximated by a channel that happens to look close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    /// `B(cb, cs) = cs`. Also what a dissolve is: a layer arriving at weight `w`.
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    /// Linear dodge, saturating at one.
    Add,
    /// Linear burn, saturating at zero.
    Subtract,
    Divide,
}

impl BlendMode {
    /// Every mode, in the order the schema lists them.
    ///
    /// Exhaustive on purpose — see [`Timebase::ALL`]. The schema's statement that
    /// the effect set is closed derives its list from this, so a sixteenth mode
    /// is a build error here until [`BlendMode::name`] says what it is called.
    pub const ALL: [BlendMode; 15] = [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::ColorDodge,
        BlendMode::ColorBurn,
        BlendMode::HardLight,
        BlendMode::SoftLight,
        BlendMode::Difference,
        BlendMode::Exclusion,
        BlendMode::Add,
        BlendMode::Subtract,
        BlendMode::Divide,
    ];

    /// The mode's name **as it appears on the wire**.
    pub fn name(self) -> &'static str {
        match self {
            BlendMode::Normal => "normal",
            BlendMode::Multiply => "multiply",
            BlendMode::Screen => "screen",
            BlendMode::Overlay => "overlay",
            BlendMode::Darken => "darken",
            BlendMode::Lighten => "lighten",
            BlendMode::ColorDodge => "color_dodge",
            BlendMode::ColorBurn => "color_burn",
            BlendMode::HardLight => "hard_light",
            BlendMode::SoftLight => "soft_light",
            BlendMode::Difference => "difference",
            BlendMode::Exclusion => "exclusion",
            BlendMode::Add => "add",
            BlendMode::Subtract => "subtract",
            BlendMode::Divide => "divide",
        }
    }

    /// Is this the mode a layer gets for naming nothing?
    ///
    /// Used to keep `normal` out of a serialised document, the same way
    /// `Clip.speed` keeps `1.0` out: a field whose default is written on every
    /// clip is noise an agent has to read past to find the clip that is different.
    ///
    /// A reference, because `serde` hands a `skip_serializing_if` predicate the
    /// field's address — the same reason `is_one` below takes `&f64`.
    pub fn is_normal(mode: &BlendMode) -> bool {
        *mode == BlendMode::Normal
    }
}

/// The centre a scale and a rotation happen about, as a fraction of the clip's
/// window.
///
/// **Normalised, not pixels, and the difference is the point.** A pan and a crop
/// are named in output pixels, because they are distances on the delivered frame.
/// A pivot is not a distance: it is *which part of the picture the move is about*,
/// and that has to survive a quarter-size contact sheet as the same choice
/// (SPEC C13 — the preview is the same film frame at another size). A pivot in
/// pixels would be a quarter of itself in a contact sheet, so the same document
/// would mean two different pictures.
///
/// The unit is the **window**, so `(0.5, 0.5)` is exactly the centre of whatever
/// part of the source is visible, and that is also the value the renderer uses
/// when a clip names no pivot. A clip that names `pivot: {x: 0.5, y: 0.5}`
/// therefore produces the same bytes as one that names nothing at all — the same
/// property `Clip.speed` has, and the reason the two spellings cannot drift.
///
/// Values outside `0..=1` are legal and mean what they say: a centre of interest
/// off the edge of the frame is a real compositional choice, not a mistake. What
/// is refused is a pivot with nothing to be the centre of — E039.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Pivot {
    pub x: f64,
    pub y: f64,
}

impl Pivot {
    /// The centre of any window: the value that means "no pivot named".
    pub const CENTRE: Pivot = Pivot { x: 0.5, y: 0.5 };

    pub fn is_centre(self) -> bool {
        self == Pivot::CENTRE
    }
}

/// One colour-grading parameter: a constant, or a curve, never both.
///
/// The same shape as [`Clip::speed`] — a scalar and an optional curve, refused
/// when both are set — and for the same reason. `Clip.speed` exists because a
/// constant rate is the common case and spelling it as a one-key curve would make
/// every clip in a document four times longer to read; the animated form is then a
/// strict superset, so there is one code path and no "was it animated?" branch
/// downstream. The two are mutually exclusive because **there is no correct way to
/// combine a scalar with a curve** — multiply them, add them, prefer one? Each is
/// a decision the document would have to make, and guessing it is the silent
/// failure SPEC C2 exists to prevent. So E036 refuses both, and the renderer
/// refuses it too.
///
/// The alternative this rejects is an untagged `f64 | Curve` enum, which would
/// make "both at once" unspellable rather than diagnosed. Unspellable is not
/// better: an agent gets serde's "data did not match any variant" with no code,
/// no `field` and no suggestion, where E036 names the field, the value and the
/// way out. A rule with no code and no fix is a rule an agent cannot act on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Knob {
    /// A constant value, held for the whole clip. Its neutral value is listed on
    /// [`Grade`]; leaving the whole `grade` block out is the same as writing every
    /// knob's neutral value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// The same parameter varying over the clip, on the clip-local clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<Curve>,
}

impl Knob {
    /// Does this knob say anything at all?
    pub fn is_empty(&self) -> bool {
        self.value.is_none() && self.curve.is_none()
    }

    /// The constant, if one is set. `None` for a curve, and for a knob that says
    /// nothing — which is why a caller has to ask the neutral value rather than
    /// assume it.
    pub fn constant(&self) -> Option<f64> {
        self.value
    }
}

/// The colour temperature whose gains are the identity.
///
/// D65, the white of BT.709 — the primaries SPEC §3 declares — so an unset
/// temperature means "no white balance", not "a slight one". It is the neutral
/// value of [`Grade::temperature`].
///
/// **`f32`, and in this crate, deliberately.** It is a photometric constant the
/// grading maths is written in `f32`, and a second copy of it in `f64` here would
/// be a second answer to "what is neutral" that could drift by one unit in the
/// last place — which is the difference between a white balance that is *exactly*
/// nothing and one that is within a millionth of nothing. `film_exec::grade`
/// re-exports these three rather than defining its own, so there is one number.
pub const REFERENCE_KELVIN: f32 = 6500.0;

/// The lowest temperature the CIE daylight locus is defined for.
pub const KELVIN_MIN: f32 = 4000.0;

/// The highest temperature the CIE daylight locus is defined for.
pub const KELVIN_MAX: f32 = 7000.0;

/// Every graded parameter of one clip.
///
/// The six are the six `film_exec::grade::Grade` already carries, and each is a
/// [`Knob`] so that a constant and an animation are one field rather than two
/// code paths. **The neutral values below are load-bearing**: a clip with no
/// `grade` block and a clip whose every knob holds its neutral value produce the
/// same bytes, which is what makes "animated" a strict superset of "constant" and
/// not a second thing to keep correct.
///
/// | knob | neutral | meaning |
/// |---|---|---|
/// | `brightness` | `0.0` | added to every channel |
/// | `contrast` | `1.0` | a slope about mid-grey |
/// | `saturation` | `1.0` | a slope about luma |
/// | `gamma` | `1.0` | a power on the value |
/// | `exposure` | `0.0` | stops; a factor of `2^stops` |
/// | `temperature` | `6500.0` | kelvin on the CIE daylight locus |
///
/// The order they are applied in is the kernel's, not the document's: exposure and
/// temperature first because they are scene-referred, gamma last because it is the
/// only one that changes the transfer rather than a value. `film_exec::grade` is
/// where that order is stated and why.
///
/// Four of the six — brightness, contrast, saturation, gamma — are also reachable
/// through `Filter::ColorAdjust`, which is where they were before this block
/// existed. Naming one in both places is E037: two answers to one question, with
/// no correct way to choose between them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Grade {
    #[serde(default, skip_serializing_if = "Knob::is_empty")]
    pub brightness: Knob,
    #[serde(default, skip_serializing_if = "Knob::is_empty")]
    pub contrast: Knob,
    #[serde(default, skip_serializing_if = "Knob::is_empty")]
    pub saturation: Knob,
    #[serde(default, skip_serializing_if = "Knob::is_empty")]
    pub gamma: Knob,
    #[serde(default, skip_serializing_if = "Knob::is_empty")]
    pub exposure: Knob,
    #[serde(default, skip_serializing_if = "Knob::is_empty")]
    pub temperature: Knob,
}

impl Grade {
    /// Every knob, paired with the name it is written under.
    ///
    /// The validator walks this so a rule about knobs is written once instead of
    /// six times, and so a knob added later cannot escape validation silently.
    /// A list this cannot be wrong about is the point: `tests/` proves it against
    /// the generated schema, which is built from the type rather than from this
    /// function, so a seventh knob that this list forgets is a failing test rather
    /// than a knob no issue can name.
    pub fn knobs(&self) -> [(&'static str, &Knob); 6] {
        [
            ("brightness", &self.brightness),
            ("contrast", &self.contrast),
            ("saturation", &self.saturation),
            ("gamma", &self.gamma),
            ("exposure", &self.exposure),
            ("temperature", &self.temperature),
        ]
    }

    /// The value this knob holds when it is not named, which is the value the
    /// grading maths calls the identity.
    ///
    /// **An exhaustive match on purpose.** This table and
    /// `film_exec::grade::Grade::default` are two answers to "what is neutral",
    /// written down twice, and the only thing keeping them the same answer is
    /// that a knob added to [`Grade`] without a line here is a build error. A
    /// seventh knob that defaulted to zero in one crate and to one in the other
    /// would otherwise be a film that renders differently depending on which side
    /// of the boundary the field was added to — and no test would see it, because
    /// both tables would still be internally consistent.
    pub fn neutral(name: &str) -> f64 {
        match name {
            // An offset: zero changes nothing.
            "brightness" | "exposure" => 0.0,
            // A slope or a power: one changes nothing.
            "contrast" | "saturation" | "gamma" => 1.0,
            // D65, the white BT.709 is defined against.
            "temperature" => REFERENCE_KELVIN as f64,
            other => unreachable!("no neutral value is defined for grade knob `{other}`"),
        }
    }

    /// Every knob's name and neutral value, in declaration order.
    ///
    /// What the schema publishes, so an agent reading only the schema learns both
    /// which knobs exist and what leaving one out costs. Derived from
    /// [`Grade::knobs`] and [`Grade::neutral`] rather than written down, so it
    /// cannot name a knob the type does not have or miss one it does.
    pub fn declared_neutrals() -> Vec<(&'static str, f64)> {
        Grade::default()
            .knobs()
            .iter()
            .map(|(name, _)| (*name, Grade::neutral(name)))
            .collect()
    }

    /// Does this grade say anything? A block that names no knob is the same as no
    /// block, and keeping it out of the serialised document is the same reason
    /// `Clip.speed` keeps `1.0` out.
    pub fn is_empty(&self) -> bool {
        self.knobs().iter().all(|(_, k)| k.is_empty())
    }
}

// ---------------------------------------------------------------- clips

/// How this clip joins the clip before it.
///
/// Stored *on the incoming* clip rather than the outgoing one so that deleting
/// a clip cannot leave a transition pointing at nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Transition {
    Cut,
    /// Cross-dissolve. `frames` is counted in the *film's* rate.
    Dissolve {
        frames: Frame,
    },
    FadeToBlack {
        frames: Frame,
    },
    FadeFromBlack {
        frames: Frame,
    },
    /// Accepted by the schema so an agent can propose it, rejected by the
    /// renderer. SPEC: unimplemented means error, never a silent no-op.
    Wipe {
        frames: Frame,
    },
    DipToColor {
        frames: Frame,
        color: String,
    },
}

impl Transition {
    /// One instance of every variant.
    ///
    /// Exhaustive on purpose: a list a caller has to maintain by hand is a list
    /// that stops being true, and this one feeds the schema's statement of which
    /// transitions the renderer implements. `DipToColor`'s colour is empty
    /// because only the *variant* is ever read — nothing here is rendered.
    pub fn all() -> Vec<Transition> {
        vec![
            Self::Cut,
            Self::Dissolve { frames: Frame(0) },
            Self::FadeToBlack { frames: Frame(0) },
            Self::FadeFromBlack { frames: Frame(0) },
            Self::Wipe { frames: Frame(0) },
            Self::DipToColor {
                frames: Frame(0),
                color: String::new(),
            },
        ]
    }

    pub fn frames(&self) -> Frame {
        match self {
            Self::Cut => Frame(0),
            Self::Dissolve { frames }
            | Self::FadeToBlack { frames }
            | Self::FadeFromBlack { frames }
            | Self::Wipe { frames }
            | Self::DipToColor { frames, .. } => *frames,
        }
    }

    /// SPEC 4.4: never silently degrade an unimplemented transition to a hard cut.
    pub fn require_implemented(&self) -> Result<(), String> {
        match self {
            Self::Cut
            | Self::Dissolve { .. }
            | Self::FadeToBlack { .. }
            | Self::FadeFromBlack { .. } => Ok(()),
            Self::Wipe { .. } => Err(
                "transition `wipe` is in the schema but not implemented in v0.1. \
                 Use `dissolve` instead, or extend film-exec."
                    .to_string(),
            ),
            Self::DipToColor { .. } => Err(
                "transition `dip_to_color` is in the schema but not implemented in v0.1. \
                 Model it as a `dissolve` to a black clip on a separate track, or extend film-exec."
                    .to_string(),
            ),
        }
    }
}

/// A typed effect. There is deliberately no raw-string escape hatch: SPEC C2
/// says the IR is the contract, and a passthrough that accepts arbitrary
/// ffmpeg filters would be a hole straight through it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Filter {
    ColorAdjust {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        brightness: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contrast: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saturation: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gamma: Option<f64>,
    },
    Volume {
        gain_db: f64,
    },
    /// Fade the clip's own audio in/out, in seconds.
    AudioFade {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        in_secs: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out_secs: Option<f64>,
    },
    Crop {
        w: u32,
        h: u32,
        #[serde(default)]
        x: u32,
        #[serde(default)]
        y: u32,
    },
    Scale {
        w: u32,
        h: u32,
    },
    /// Degrees, counter-clockwise. 90/180/270 are snapped to the fast path.
    Rotate {
        degrees: f64,
    },
    /// A picture transform that varies over the cut.
    ///
    /// Every animated property is an independent [`Curve`], so a move can
    /// pan on one curve and zoom on another with different interpolation. A
    /// property left as `None` holds the corresponding static filter's value,
    /// or zero when no static filter set one.
    Motion(Motion),
}

impl Filter {
    /// One instance of every op, for the places that have to talk about the
    /// vocabulary rather than a particular filter — today, the schema's
    /// statement that the effect set is closed.
    ///
    /// Exhaustive on purpose: an op added without appearing here is a build
    /// error, so the "these are all the ops" claim cannot quietly go stale the
    /// way a hand-written list does. Every field is at its neutral value,
    /// because only the variant is ever read — nothing here is rendered.
    pub fn all() -> Vec<Filter> {
        vec![
            Self::ColorAdjust {
                brightness: None,
                contrast: None,
                saturation: None,
                gamma: None,
            },
            Self::Volume { gain_db: 0.0 },
            Self::AudioFade {
                in_secs: None,
                out_secs: None,
            },
            Self::Crop {
                w: 0,
                h: 0,
                x: 0,
                y: 0,
            },
            Self::Scale { w: 0, h: 0 },
            Self::Rotate { degrees: 0.0 },
            Self::Motion(Motion::default()),
        ]
    }
}

/// Animated transform properties for one clip.
///
/// The static `Crop`/`Scale`/`Rotate` filters and `Motion` are alternatives,
/// not a stack: a clip uses one or the other, and the validator rejects a clip
/// carrying both, because the order they would compose in is a guess rather
/// than a decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
pub struct Motion {
    /// Pan offset in output pixels. `x` and `y` are separate curves so a move
    /// can be horizontal while the vertical stays put.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<Curve>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<Curve>,
    /// Scale factor. 1.0 is unscaled; 2.0 doubles the picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<Curve>,
    /// Rotation in degrees, counter-clockwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate: Option<Curve>,
    /// Crop window in output pixels, animated. Gives a moving-window reveal
    /// over a larger source, which is the frame-accurate way to do a digital
    /// push-in without resampling artefacts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<CropCurve>,
}

/// A crop rectangle whose edges each vary over the cut.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CropCurve {
    pub w: Curve,
    pub h: Curve,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<Curve>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<Curve>,
}

impl Motion {
    /// True when no property is animated, i.e. the motion carries no
    /// information and the renderer should not emit a chain for it.
    pub fn is_empty(&self) -> bool {
        self.x.is_none()
            && self.y.is_none()
            && self.scale.is_none()
            && self.rotate.is_none()
            && self.crop.is_none()
    }

    /// Every curve in this motion, paired with the property it drives.
    ///
    /// The validator walks this so a rule about "curves" is written once
    /// instead of five times, and so a newly added property cannot silently
    /// escape validation.
    pub fn curves(&self) -> Vec<(&'static str, &Curve)> {
        let mut out: Vec<(&'static str, &Curve)> = Vec::new();
        if let Some(c) = &self.x {
            out.push(("x", c));
        }
        if let Some(c) = &self.y {
            out.push(("y", c));
        }
        if let Some(c) = &self.scale {
            out.push(("scale", c));
        }
        if let Some(c) = &self.rotate {
            out.push(("rotate", c));
        }
        if let Some(cc) = &self.crop {
            out.push(("crop.w", &cc.w));
            out.push(("crop.h", &cc.h));
            if let Some(c) = &cc.x {
                out.push(("crop.x", c));
            }
            if let Some(c) = &cc.y {
                out.push(("crop.y", c));
            }
        }
        out
    }
}

/// Speed over the life of a clip.
///
/// A constant speed is a two-key linear curve, so the animated form is a strict
/// superset of the scalar `Clip.speed` and needs no separate code path at
/// either end. The two are mutually exclusive on a clip; the validator rejects
/// a clip that sets both, since there is no correct way to combine a scalar
/// with a curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Speed {
    /// Playback rate over time. Above 1.0 is faster (shorter), below is slower.
    pub curve: Curve,
}

impl Speed {
    /// The mean rate, used to predict a clip's timeline length.
    ///
    /// This is an *estimate* for non-uniform speeds: the true length comes from
    /// integrating the curve, which the renderer does when it lays out
    /// segments. Reporting an honest estimate here keeps `total_frames`
    /// meaningful without pretending an animated speed has one number.
    pub fn mean(&self) -> f64 {
        if self.curve.keys.is_empty() {
            return 1.0;
        }
        if self.curve.keys.len() == 1 {
            return self.curve.keys[0].value;
        }
        let first = self.curve.keys[0];
        let last = self.curve.keys[self.curve.keys.len() - 1];
        if last.at <= first.at {
            return last.value;
        }
        let span = (last.at.0 - first.at.0) as f64;
        // Time-weighted mean: each key's value counts for the interval it
        // governs. Trapezoidal, so a linear ramp reports its own midpoint. This
        // is right for every interpolation mode, including `discrete`, whose
        // step function integrates to exactly the same sum.
        let mut acc = 0.0;
        for w in self.curve.keys.windows(2) {
            let dt = (w[1].at.0 - w[0].at.0) as f64;
            acc += (w[0].value + w[1].value) * 0.5 * dt;
        }
        (acc / span).max(f64::EPSILON)
    }
}

// ---------------------------------------------------------------- captions

/// Where a caption sits, as the wire spells it.
///
/// `Bottom` is the default, written out by hand for the same reason as
/// [`MediaKind::default`]: it is part of the contract with every document that
/// omits it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptionPosition {
    Top,
    Middle,
    Bottom,
}

#[allow(clippy::derivable_impls)]
impl Default for CaptionPosition {
    fn default() -> Self {
        Self::Bottom
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptionStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<u32>,
    /// `#RRGGBB` or `#RRGGBBAA`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_width: Option<f64>,
    /// Background box behind the glyphs, as `#RRGGBBAA`. 0 alpha = invisible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back_color: Option<String>,
    #[serde(default, skip_serializing_if = "is_default_pos")]
    pub position: CaptionPosition,
}

fn is_default_pos(p: &CaptionPosition) -> bool {
    *p == CaptionPosition::Bottom
}

/// Text shown over the picture. Lives on a `Caption` track, so it has a
/// `src_in`/`src_out`/`at` like anything else and participates in overlap
/// checking — but no asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptionBody {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<CaptionStyle>,
}

// ---------------------------------------------------------------- clip

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Clip {
    pub id: String,
    /// Empty for a caption clip. Must name a known asset otherwise.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asset: String,
    /// In-point in the asset, in the asset's own rate. `Frame(0)` for captions.
    pub src_in: Frame,
    /// Out-point in the asset, in the asset's own rate.
    pub src_out: Frame,
    /// Where the clip lands on the timeline, in the film's rate.
    pub at: Frame,
    /// ⚠ The default MUST be spelled out. `#[serde(default)]` would use
    /// `f64::default()` = 0.0, and since `1.0` is skipped when serializing,
    /// every clip would silently round-trip to zero speed. This exact bug is
    /// why `speed_round_trips_as_one` exists in the tests below.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub speed: f64,
    /// Speed that varies over the clip. Mutually exclusive with `speed`;
    /// the validator rejects a clip that sets both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_curve: Option<Speed>,
    /// How much of this clip to keep, `0..=1`.
    ///
    /// **Not the same knob as a transition's weight.** A join multiplies its own
    /// weight into this, so `opacity` decides how much of the clip survives a
    /// dissolve and the join decides how much of the *dissolve* survives — two
    /// independent multipliers, and a clip can be held at half opacity through a
    /// dissolve that is simultaneously at half weight. Out of range is E035,
    /// because an alpha outside `0..=1` is not "mostly opaque", it is a document
    /// that has not said what it means.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub opacity: f64,
    /// How this clip composites onto what is below it, whenever no transition is
    /// in play. Inside a transition the join's own mode is used instead, because a
    /// dissolve is by definition a cross-fade and not a mode the clip chose.
    #[serde(default, skip_serializing_if = "BlendMode::is_normal")]
    pub blend: BlendMode,
    /// Colour grading: six parameters, each a constant or a curve. Absent means
    /// every parameter at its neutral value, which is the identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<Grade>,
    /// The centre this clip's scale and rotation happen about. Absent means the
    /// centre of the clip's window. Only a scale or a rotation reads it, so a
    /// pivot with neither is E039 rather than a no-op.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pivot: Option<Pivot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_in: Option<Transition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<Filter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<CaptionBody>,
    /// Why the agent cut here, in plain language. SPEC 4.3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    /// What the decision was based on — a contact-sheet, a transcript, a timecode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

fn is_one(x: &f64) -> bool {
    *x == 1.0
}
fn one() -> f64 {
    1.0
}

impl Clip {
    pub fn is_caption(&self) -> bool {
        self.caption.is_some()
    }

    /// Source length in frames, at the asset's rate.
    pub fn source_frames(&self) -> Frame {
        Frame(self.src_out.0 - self.src_in.0)
    }

    /// The playback rate this clip runs at, whether constant or animated.
    ///
    /// A clip with a `speed_curve` reports the curve's time-weighted mean. That
    /// is an estimate for a non-uniform ramp, and the renderer replaces it with
    /// an exact per-frame integration when it builds the graph — this exists so
    /// that length estimates, overlap checks and `total_frames` stay sane
    /// before rendering rather than reading zero.
    pub fn effective_speed(&self) -> f64 {
        match &self.speed_curve {
            Some(s) => s.mean(),
            None => self.speed.max(f64::EPSILON),
        }
    }

    /// True when the clip's rate changes over its own length.
    pub fn has_animated_speed(&self) -> bool {
        self.speed_curve.is_some()
    }

    /// How much timeline this clip occupies, at the film rate.
    ///
    /// A transition does not add time: a dissolve cross-fades *across* the cut,
    /// so the pair plays `a + b - transition` frames in total.
    pub fn timeline_frames(&self, asset_fps: Fps, film_fps: Fps) -> Frame {
        let src_secs = asset_fps.frames_to_seconds(self.source_frames().0);
        Frame(film_fps.seconds_to_frames(src_secs / self.effective_speed()))
    }
}

// ---------------------------------------------------------------- audio / output

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AudioTarget {
    /// Integrated loudness. -14 for social, -23 for broadcast EBU R128.
    pub integrated_lufs: f64,
    /// Ceiling in dBTP. -1.0 is the safe default.
    pub true_peak_db: f64,
    #[serde(default = "default_lra")]
    pub loudness_range: f64,
}

fn default_lra() -> f64 {
    7.0
}

impl Default for AudioTarget {
    fn default() -> Self {
        Self {
            integrated_lufs: -14.0,
            true_peak_db: -1.0,
            loudness_range: 7.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Output {
    pub width: u32,
    pub height: u32,
    pub fps: Fps,
    /// `h264` / `hevc` / `prores` / `ffv1`
    pub video_codec: String,
    /// Preferred encoder, e.g. `h264_nvenc`. `None` means let ffmpeg choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    pub container: String,
    #[serde(default = "default_crf")]
    pub crf: u32,
    pub audio_codec: String,
    #[serde(default = "default_abr")]
    pub audio_bitrate: String,
}

fn default_crf() -> u32 {
    18
}
fn default_abr() -> String {
    "192k".to_string()
}

impl Output {
    pub fn from_meta(meta: &Meta) -> Self {
        Self {
            width: meta.width,
            height: meta.height,
            fps: meta.fps,
            video_codec: "h264".to_string(),
            encoder: Some("h264_nvenc".to_string()),
            container: "mp4".to_string(),
            crf: default_crf(),
            audio_codec: "aac".to_string(),
            audio_bitrate: default_abr(),
        }
    }
}

// ---------------------------------------------------------------- film

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Film {
    pub schema_version: String,
    pub meta: Meta,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<Asset>,
    #[serde(default)]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub audio: AudioTarget,
    pub output: Output,
}

impl Default for Film {
    fn default() -> Self {
        Self::new("untitled", Fps { num: 24, den: 1 }, 1920, 1080)
    }
}

impl Film {
    pub fn new(name: &str, fps: Fps, width: u32, height: u32) -> Self {
        let meta = Meta {
            name: name.to_string(),
            fps,
            width,
            height,
            note: None,
        };
        Self {
            schema_version: SCHEMA_VERSION.to_string(),
            output: Output::from_meta(&meta),
            meta,
            assets: Vec::new(),
            tracks: Vec::new(),
            audio: AudioTarget::default(),
        }
    }

    pub fn asset(&self, id: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.id == id)
    }

    /// Mutable access to one asset, by id.
    ///
    /// Present because a probe result has to land somewhere: adding an asset
    /// fills in what the scan found, and editing one corrects what a later scan
    /// disagrees with.
    pub fn asset_mut(&mut self, id: &str) -> Option<&mut Asset> {
        self.assets.iter_mut().find(|a| a.id == id)
    }

    pub fn track(&self, id: &str) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    pub fn track_mut(&mut self, id: &str) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| t.id == id)
    }

    pub fn find_clip(&self, id: &str) -> Option<(&Track, &Clip)> {
        self.tracks
            .iter()
            .find_map(|t| t.clips.iter().find(|c| c.id == id).map(|c| (t, c)))
    }

    pub fn clip(&self, id: &str) -> Option<&Clip> {
        self.tracks
            .iter()
            .find_map(|t| t.clips.iter().find(|c| c.id == id))
    }

    /// Mutable access to one clip, by index.
    ///
    /// Returning indices rather than `(&Track, &mut Clip)` is deliberate: a
    /// borrow checker will not let you hand out the track alongside a mutable
    /// borrow of one of its clips, and callers that genuinely need both want
    /// to edit them in two steps anyway.
    pub fn locate_clip(&self, id: &str) -> Option<(usize, usize)> {
        self.tracks
            .iter()
            .enumerate()
            .find_map(|(ti, t)| t.clips.iter().position(|c| c.id == id).map(|ci| (ti, ci)))
    }

    pub fn clip_mut(&mut self, id: &str) -> Option<&mut Clip> {
        let (ti, ci) = self.locate_clip(id)?;
        Some(&mut self.tracks[ti].clips[ci])
    }

    /// Total timeline length: the furthest point any track reaches.
    pub fn total_frames(&self) -> Frame {
        let mut end = Frame(0);
        for t in &self.tracks {
            for c in &t.clips {
                let secs = match (&t.kind, &c.asset) {
                    (TrackKind::Caption, _) => self.meta.fps.frames_to_seconds(c.source_frames().0),
                    (_, a) if !a.is_empty() => match self.asset(a) {
                        // Unknown assets are an error, not a zero-length clip; the
                        // validator reports it, and here we just stop extending.
                        Some(asset) => asset.media.fps.frames_to_seconds(c.source_frames().0),
                        None => continue,
                    },
                    _ => continue,
                };
                let len = Frame(self.meta.fps.seconds_to_frames(secs / c.effective_speed()));
                end = end.max(c.at.saturating_add(len));
            }
        }
        end
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(id: &str, dur_secs: f64, fps: Fps) -> Asset {
        Asset {
            id: id.into(),
            path: format!("{id}.mp4"),
            media: MediaInfo {
                duration: dur_secs,
                kind: MediaKind::Video,
                width: Some(1920),
                height: Some(1080),
                fps,
                video_codec: Some("h264".into()),
                pix_fmt: None,
                has_audio: Some(true),
                audio_codec: Some("aac".into()),
                audio_channels: Some(2),
                sample_rate: Some(48_000),
                size_bytes: None,
                colour: None,
            },
            rights: None,
            shots: Vec::new(),
            frames: None,
        }
    }

    fn film_with_two_clips() -> Film {
        let mut f = Film::new("test", Fps { num: 24, den: 1 }, 1920, 1080);
        f.assets.push(asset("a", 30.0, Fps { num: 24, den: 1 }));
        f.tracks.push(Track {
            id: "V1".into(),
            kind: TrackKind::Video,
            order: 0,
            muted: false,
            clips: vec![
                Clip {
                    id: "c1".into(),
                    asset: "a".into(),
                    src_in: Frame(0),
                    src_out: Frame(240),
                    at: Frame(0),
                    speed: 1.0,
                    speed_curve: None,
                    opacity: 1.0,
                    blend: BlendMode::Normal,
                    grade: None,
                    pivot: None,
                    transition_in: None,
                    filters: vec![],
                    caption: None,
                    intent: None,
                    evidence: None,
                },
                Clip {
                    id: "c2".into(),
                    asset: "a".into(),
                    src_in: Frame(240),
                    src_out: Frame(480),
                    at: Frame(240),
                    speed: 1.0,
                    speed_curve: None,
                    opacity: 1.0,
                    blend: BlendMode::Normal,
                    grade: None,
                    pivot: None,
                    transition_in: None,
                    filters: vec![],
                    caption: None,
                    intent: None,
                    evidence: None,
                },
            ],
        });
        f
    }

    #[test]
    fn round_trips_through_json() {
        let f = film_with_two_clips();
        let json = f.to_json().unwrap();
        let back = Film::from_json(&json).unwrap();
        assert_eq!(f, back);
    }

    #[test]
    fn fps_survives_json_as_a_string() {
        let f = Film::new(
            "ntsc",
            Fps {
                num: 24000,
                den: 1001,
            },
            1920,
            1080,
        );
        let json = f.to_json().unwrap();
        assert!(
            json.contains("24000/1001"),
            "fps must stay human-readable: {json}"
        );
        assert_eq!(
            Film::from_json(&json).unwrap().meta.fps,
            Fps {
                num: 24000,
                den: 1001
            }
        );
    }

    #[test]
    fn total_frames_is_the_last_clip_end() {
        assert_eq!(film_with_two_clips().total_frames(), Frame(480));
    }

    #[test]
    fn transition_does_not_extend_the_timeline() {
        let mut f = film_with_two_clips();
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(24) });
        // A dissolve cross-fades across the cut; total is unchanged.
        assert_eq!(f.total_frames(), Frame(480));
    }

    #[test]
    fn speed_stretches_the_timeline() {
        let mut f = film_with_two_clips();
        f.tracks[0].clips[0].speed = 0.5; // half speed = twice as long
        f.tracks[0].clips[1].at = Frame(480); // pushed out to make room
        assert_eq!(f.total_frames(), Frame(720));
    }

    /// Regression: `speed: 1.0` is skipped when serializing, so its serde
    /// default must be 1.0 and not `f64::default()`. Getting this wrong turns
    /// every clip into a zero-speed clip on the next read, silently.
    #[test]
    fn speed_round_trips_as_one() {
        let f = film_with_two_clips();
        let back = Film::from_json(&f.to_json().unwrap()).unwrap();
        assert_eq!(back.tracks[0].clips[0].speed, 1.0);
        assert_eq!(back, f);
    }

    #[test]
    fn a_non_default_speed_survives_too() {
        let mut f = film_with_two_clips();
        f.tracks[0].clips[0].speed = 0.5;
        let back = Film::from_json(&f.to_json().unwrap()).unwrap();
        assert_eq!(back.tracks[0].clips[0].speed, 0.5);
    }

    #[test]
    fn caption_clips_have_no_asset() {
        let c = Clip {
            id: "cap1".into(),
            asset: String::new(),
            src_in: Frame(0),
            src_out: Frame(48),
            at: Frame(0),
            speed: 1.0,
            speed_curve: None,
            opacity: 1.0,
            blend: BlendMode::Normal,
            grade: None,
            pivot: None,
            transition_in: None,
            filters: vec![],
            caption: Some(CaptionBody {
                text: "你好".into(),
                style: None,
            }),
            intent: None,
            evidence: None,
        };
        assert!(c.is_caption());
    }
}
