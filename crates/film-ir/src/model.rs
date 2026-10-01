//! The film document.
//!
//! One `Film` is one editable cut. It is the *only* thing an agent writes and
//! the only thing the renderer reads — SPEC C2. An agent never sees an
//! ffmpeg argument; it never needs to.

use super::time::{Frame, Fps};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: &str = "film-lang/1";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Video,
    AudioOnly,
    Image,
}

impl Default for MediaKind {
    fn default() -> Self { Self::Video }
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// Sorted by `at` after every mutation. Order in the file is not load-bearing.
    #[serde(default)]
    pub clips: Vec<Clip>,
}

impl Track {
    pub fn kind_name(&self) -> &'static str { self.kind.name() }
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
    Dissolve { frames: Frame },
    FadeToBlack { frames: Frame },
    FadeFromBlack { frames: Frame },
    /// Accepted by the schema so an agent can propose it, rejected by the
    /// renderer. SPEC: unimplemented means error, never a silent no-op.
    Wipe { frames: Frame },
    DipToColor {
        frames: Frame,
        color: String,
    },
}

impl Transition {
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
                 Use `dissolve` instead, or extend film-render."
                    .to_string(),
            ),
            Self::DipToColor { .. } => Err(
                "transition `dip_to_color` is in the schema but not implemented in v0.1. \
                 Model it as a `dissolve` to a black clip on a separate track, or extend film-render."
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
    Volume { gain_db: f64 },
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
    Scale { w: u32, h: u32 },
    /// Degrees, counter-clockwise. 90/180/270 are snapped to the fast path.
    Rotate { degrees: f64 },
}

// ---------------------------------------------------------------- captions

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptionPosition {
    Top,
    Middle,
    Bottom,
}

impl Default for CaptionPosition {
    fn default() -> Self { Self::Bottom }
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

fn is_default_pos(p: &CaptionPosition) -> bool { *p == CaptionPosition::Bottom }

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

fn is_one(x: &f64) -> bool { *x == 1.0 }
fn one() -> f64 { 1.0 }

impl Clip {
    pub fn is_caption(&self) -> bool { self.caption.is_some() }

    /// Source length in frames, at the asset's rate.
    pub fn source_frames(&self) -> Frame {
        Frame(self.src_out.0 - self.src_in.0)
    }

    /// How much timeline this clip occupies, at the film rate.
    ///
    /// A transition does not add time: a dissolve cross-fades *across* the cut,
    /// so the pair plays `a + b - transition` frames in total.
    pub fn timeline_frames(&self, asset_fps: Fps, film_fps: Fps) -> Frame {
        let src_secs = asset_fps.frames_to_seconds(self.source_frames().0);
        Frame(film_fps.seconds_to_frames(src_secs / self.speed.max(f64::EPSILON)))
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

fn default_lra() -> f64 { 7.0 }

impl Default for AudioTarget {
    fn default() -> Self {
        Self { integrated_lufs: -14.0, true_peak_db: -1.0, loudness_range: 7.0 }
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

fn default_crf() -> u32 { 18 }
fn default_abr() -> String { "192k".to_string() }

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
        self.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == id))
    }

    /// Mutable access to one clip, by index.
    ///
    /// Returning indices rather than `(&Track, &mut Clip)` is deliberate: a
    /// borrow checker will not let you hand out the track alongside a mutable
    /// borrow of one of its clips, and callers that genuinely need both want
    /// to edit them in two steps anyway.
    pub fn locate_clip(&self, id: &str) -> Option<(usize, usize)> {
        self.tracks.iter().enumerate().find_map(|(ti, t)| {
            t.clips
                .iter()
                .position(|c| c.id == id)
                .map(|ci| (ti, ci))
        })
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
                    (TrackKind::Caption, _) => {
                        self.meta.fps.frames_to_seconds(c.source_frames().0)
                    }
                    (_, a) if !a.is_empty() => match self.asset(a) {
                        // Unknown assets are an error, not a zero-length clip; the
                        // validator reports it, and here we just stop extending.
                        Some(asset) => asset
                            .media
                            .fps
                            .frames_to_seconds(c.source_frames().0),
                        None => continue,
                    },
                    _ => continue,
                };
                let len = Frame(self.meta.fps.seconds_to_frames(secs / c.speed.max(f64::EPSILON)));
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
            },
            rights: None,
            shots: Vec::new(),
        }
    }

    fn film_with_two_clips() -> Film {
        let mut f = Film::new("test", Fps { num: 24, den: 1 }, 1920, 1080);
        f.assets.push(asset("a", 30.0, Fps { num: 24, den: 1 }));
        f.tracks.push(Track {
            id: "V1".into(),
            kind: TrackKind::Video,
            muted: false,
            clips: vec![
                Clip {
                    id: "c1".into(),
                    asset: "a".into(),
                    src_in: Frame(0),
                    src_out: Frame(240),
                    at: Frame(0),
                    speed: 1.0,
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
        let f = Film::new("ntsc", Fps { num: 24000, den: 1001 }, 1920, 1080);
        let json = f.to_json().unwrap();
        assert!(json.contains("24000/1001"), "fps must stay human-readable: {json}");
        assert_eq!(Film::from_json(&json).unwrap().meta.fps, Fps { num: 24000, den: 1001 });
    }

    #[test]
    fn total_frames_is_the_last_clip_end() {
        assert_eq!(film_with_two_clips().total_frames(), Frame(480));
    }

    #[test]
    fn transition_does_not_extend_the_timeline() {
        let mut f = film_with_two_clips();
        f.tracks[0].clips[1].transition_in =
            Some(Transition::Dissolve { frames: Frame(24) });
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
            transition_in: None,
            filters: vec![],
            caption: Some(CaptionBody { text: "你好".into(), style: None }),
            intent: None,
            evidence: None,
        };
        assert!(c.is_caption());
    }
}
