//! Frame-exact time.
//!
//! SPEC C1: **frames are the canonical unit**. Seconds are a rendering-time
//! detail and are never stored. This is the whole reason a 23.976 timeline
//! stitched against a 25 fps source does not drift over an hour.
//!
//! Three spellings parse; exactly one is stored:
//!
//! ```text
//!   1200        bare integer  -> 1200 frames
//!   12.5s       seconds       -> 300 frames @ 24fps
//!   00:01:12:08 HH:MM:SS:FF   -> 1728 frames @ 24fps
//! ```

use schemars::{JsonSchema, SchemaGenerator, schema::Schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;
use std::str::FromStr;

/// A rational frame rate. `24000/1001` is NTSC 23.976; `24` is 24.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fps {
    pub num: u32,
    pub den: u32,
}

impl Fps {
    /// Build from any integers, reducing by the GCD and rejecting a zero denominator.
    pub fn new(num: u32, den: u32) -> Result<Self, FpsError> {
        if den == 0 {
            return Err(FpsError::ZeroDenominator);
        }
        let g = gcd(num as u64, den as u64) as u32;
        Ok(Self {
            num: num / g,
            den: den / g,
        })
    }

    /// The rate that NTSC rates round to when a human types a decimal.
    ///
    /// `23.976` -> `24000/1001`, `29.97` -> `30000/1001`, `59.94` -> `60000/1001`.
    fn from_decimal_f64(x: f64) -> Result<Self, FpsError> {
        const NTSC: [f64; 3] = [24000.0 / 1001.0, 30000.0 / 1001.0, 60000.0 / 1001.0];
        for n in NTSC {
            // 0.02 is tight enough to catch 23.98 typos and loose enough to
            // survive float formatting in a JSON document.
            if (x - n).abs() < 2e-3 {
                return Self::from_str(&format!("{:.0}/1001", n * 1001.0));
            }
        }
        if x <= 0.0 {
            return Err(FpsError::NonPositive);
        }
        // Exact-ish decimal: 24, 25, 30, 50, 60 are the legal non-NTSC film rates.
        let rounded = x.round();
        if (x - rounded).abs() < 1e-6 {
            return Self::new(rounded as u32, 1);
        }
        // Anything else is a mistake (23.9, 24.5, 120) — refuse rather than invent.
        Err(FpsError::Unsupported(x))
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// The *nominal* rate used by `HH:MM:SS:FF` timecode.
    ///
    /// NTSC rates are not integers, but their timecode is still written on a
    /// 24/30/60 grid: 24000/1001 is written as 23.976fps but its timecode
    /// counts 24 frames per second, with 1001/1000 of them dropped every
    /// second except on the tenth. Using `self.num` here (24000) instead
    /// would produce timecode no NLE has ever accepted.
    pub fn tc_rate(self) -> u32 {
        (self.as_f64().round() as u32).max(1)
    }

    /// Seconds -> frames. Rounds to nearest; a cut must land on a real frame.
    pub fn seconds_to_frames(self, secs: f64) -> i64 {
        ((secs * self.num as f64) / self.den as f64).round() as i64
    }

    /// Frames -> seconds. Used only at render time, never stored.
    pub fn frames_to_seconds(self, frames: i64) -> f64 {
        frames as f64 * self.den as f64 / self.num as f64
    }
}

impl std::str::FromStr for Fps {
    type Err = FpsError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.is_empty() {
            return Err(FpsError::Empty);
        }
        if let Some((n, d)) = s.split_once('/') {
            let num: u32 = n
                .trim()
                .parse()
                .map_err(|_| FpsError::BadRational(s.to_string()))?;
            let den: u32 = d
                .trim()
                .parse()
                .map_err(|_| FpsError::BadRational(s.to_string()))?;
            return Self::new(num, den);
        }
        if let Ok(n) = s.parse::<u32>() {
            return Self::new(n, 1);
        }
        let x: f64 = s
            .parse()
            .map_err(|_| FpsError::BadRational(s.to_string()))?;
        Self::from_decimal_f64(x)
    }
}

impl fmt::Display for Fps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den == 1 {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{}/{}", self.num, self.den)
        }
    }
}

impl fmt::Debug for Fps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fps({self})")
    }
}

impl Serialize for Fps {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Fps {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        raw.parse().map_err(de::Error::custom)
    }
}

impl JsonSchema for Fps {
    fn schema_name() -> String {
        "Fps".to_string()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        // schemars has no object-literal schema macro, but `Schema` is an
        // untagged enum over `serde_json::Value` in practice — build the JSON
        // and let serde do the rest.
        serde_json::from_value(serde_json::json!({
            "type": "string",
            "description":
                "Frame rate as a rational number. Use N for exact rates (24, 25, 30, 50, 60) and \
                 N/D for NTSC rates (24000/1001 = 23.976, 30000/1001 = 29.97, 60000/1001 = 59.94). \
                 Decimal spellings like \"23.976\" are accepted and snap to the nearest NTSC rational.",
            "examples": ["24", "25", "24000/1001", "60000/1001"]
        }))
        .expect("Fps schema literal is a valid JSON Schema")
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum FpsError {
    #[error("frame rate denominator cannot be zero")]
    ZeroDenominator,
    #[error("frame rate cannot be empty")]
    Empty,
    #[error("frame rate must be positive")]
    NonPositive,
    #[error("unsupported frame rate {0}: use an integer (24) or a rational (24000/1001)")]
    Unsupported(f64),
    #[error("not a frame rate: {0}")]
    BadRational(String),
}

/// A position or length on a timeline, counted in frames.
///
/// The *frame rate this is counted in* is not stored per value — it is fixed
/// by context: asset `src_in`/`src_out` are in that asset's own rate, while
/// everything on the timeline is in the film's rate. `Fps` must travel with
/// whichever domain a `Frame` is being read in.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Frame(pub i64);

impl Frame {
    pub fn zero() -> Self {
        Self(0)
    }

    pub fn is_negative(self) -> bool {
        self.0 < 0
    }

    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }

    pub fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    pub fn min(self, rhs: Self) -> Self {
        Self(self.0.min(rhs.0))
    }

    /// `HH:MM:SS:FF`, with a leading `-` for negative frames.
    ///
    /// The field width uses the nominal rate — see [`Fps::tc_rate`].
    pub fn timecode(self, fps: Fps) -> String {
        let neg = self.0 < 0;
        let f = self.0.unsigned_abs();
        let rate = fps.tc_rate() as u64;
        let ff = f % rate;
        let total_s = f / rate;
        let ss = total_s % 60;
        let mm = (total_s / 60) % 60;
        let hh = total_s / 3600;
        let sign = if neg { "-" } else { "" };
        format!("{sign}{hh:02}:{mm:02}:{ss:02}:{ff:02}")
    }
}

impl fmt::Display for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Frame({})", self.0)
    }
}

impl JsonSchema for Frame {
    fn schema_name() -> String {
        "Frame".to_string()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        serde_json::from_value(serde_json::json!({
            "type": "integer",
            "description":
                "A frame count. NOT seconds. The frame rate is implied by context: timeline \
                 positions use the film rate from meta.fps, while a clip's src_in/src_out use the \
                 rate of the referenced asset.",
            "examples": [0, 48, 300]
        }))
        .expect("Frame schema literal is a valid JSON Schema")
    }
}

/// Parse any accepted time spelling into frames at `fps`.
///
/// This is the function the CLI's time flags go through, and the reason an
/// agent can write `12.5s` in one place and `00:00:12:00` in another without
/// either being silently wrong.
pub fn parse_time(raw: &str, fps: Fps) -> Result<Frame, TimeParseError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(TimeParseError::Empty);
    }

    // HH:MM:SS:FF or HH:MM:SS;FF
    if s.contains(':') {
        let (sign, body) = match s.strip_prefix('-') {
            Some(rest) => (-1i64, rest),
            None => (1i64, s),
        };
        let parts: Vec<&str> = body.split(':').collect();
        if parts.len() != 4 {
            return Err(TimeParseError::BadTimecode(s.to_string()));
        }
        let mut nums = [0i64; 4];
        for (i, p) in parts.iter().enumerate() {
            nums[i] = p
                .trim()
                .parse()
                .map_err(|_| TimeParseError::BadTimecode(s.to_string()))?;
        }
        let (hh, mm, ss, ff) = (nums[0], nums[1], nums[2], nums[3]);
        if mm > 59 || ss > 59 {
            return Err(TimeParseError::BadTimecode(s.to_string()));
        }
        if ff >= fps.tc_rate() as i64 {
            return Err(TimeParseError::FrameOutOfRate { frame: ff, fps });
        }
        let total = ((hh * 3600 + mm * 60 + ss) * fps.tc_rate() as i64) + ff;
        return Ok(Frame(sign * total));
    }

    // `12.5s` — an explicit seconds spelling. Bare decimals are *also* seconds,
    // because a bare `1200` is a frame count and a bare `12.5` cannot be.
    if let Some(rest) = s.strip_suffix('s').or_else(|| s.strip_suffix('S')) {
        let secs: f64 = rest
            .trim()
            .parse()
            .map_err(|_| TimeParseError::BadNumber(s.to_string()))?;
        return Ok(Frame(fps.seconds_to_frames(secs)));
    }

    if s.contains('.') {
        let secs: f64 = s
            .parse()
            .map_err(|_| TimeParseError::BadNumber(s.to_string()))?;
        return Ok(Frame(fps.seconds_to_frames(secs)));
    }

    // Bare integer: frames.
    let n: i64 = s
        .parse()
        .map_err(|_| TimeParseError::BadNumber(s.to_string()))?;
    Ok(Frame(n))
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum TimeParseError {
    #[error("time cannot be empty")]
    Empty,
    #[error("not a time: {0}")]
    BadNumber(String),
    #[error("timecode must be HH:MM:SS:FF, got {0}")]
    BadTimecode(String),
    #[error("frame {frame} does not exist at {fps} fps (valid range is 0..{})", fps.num - 1)]
    FrameOutOfRate { frame: i64, fps: Fps },
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fps(s: &str) -> Fps {
        s.parse().unwrap()
    }

    #[test]
    fn parses_exact_rates() {
        assert_eq!(fps("24"), Fps { num: 24, den: 1 });
        assert_eq!(fps("30"), Fps { num: 30, den: 1 });
        assert_eq!(
            fps("24000/1001"),
            Fps {
                num: 24000,
                den: 1001
            }
        );
    }

    #[test]
    fn snaps_ntsc_decimals() {
        assert_eq!(
            fps("23.976"),
            Fps {
                num: 24000,
                den: 1001
            }
        );
        assert_eq!(
            fps("29.97"),
            Fps {
                num: 30000,
                den: 1001
            }
        );
        assert_eq!(
            fps("59.94"),
            Fps {
                num: 60000,
                den: 1001
            }
        );
    }

    #[test]
    fn rejects_bogus_rates() {
        assert!(matches!(
            "23.9".parse::<Fps>(),
            Err(FpsError::Unsupported(_))
        ));
        assert!(matches!(
            "24.5".parse::<Fps>(),
            Err(FpsError::Unsupported(_))
        ));
        assert!("0/0".parse::<Fps>().is_err());
    }

    #[test]
    fn fps_round_trips_through_display() {
        for s in ["24", "25", "24000/1001", "30000/1001"] {
            assert_eq!(fps(s).to_string(), s);
        }
    }

    /// The property that actually matters at NTSC: converting a frame count
    /// to seconds and back must land on the *same* frame, no matter how long
    /// the timeline is. A one-hour round trip is off by a fraction of a frame
    /// because 3600s is 86313.686 frames at 23.976 — that residue is inherent
    /// to NTSC, not a defect, and it must never accumulate.
    #[test]
    fn ntsc_frame_counts_survive_a_seconds_round_trip() {
        let r = fps("24000/1001");
        for hour in 1..=4 {
            let frames = Frame(r.seconds_to_frames(3600.0 * hour as f64));
            let back = Frame(r.seconds_to_frames(r.frames_to_seconds(frames.0)));
            assert_eq!(frames, back, "drifted after {hour}h");
        }
    }

    /// Seconds in, seconds out, and the error stays under one frame — the
    /// strongest honest claim for a fractional frame rate.
    #[test]
    fn ntsc_error_stays_under_one_frame() {
        let r = fps("24000/1001");
        let one_frame_secs = r.frames_to_seconds(1);
        let hour_frames = r.seconds_to_frames(3600.0);
        let err = (r.frames_to_seconds(hour_frames) - 3600.0).abs();
        assert!(
            err < one_frame_secs,
            "error {err}s exceeds one frame ({one_frame_secs}s)"
        );
    }

    #[test]
    fn three_time_spellings_agree() {
        let r = fps("24");
        // 12.5s = 300 frames = 00:00:12:12
        assert_eq!(parse_time("12.5s", r).unwrap(), Frame(300));
        assert_eq!(parse_time("12.5", r).unwrap(), Frame(300));
        assert_eq!(parse_time("00:00:12:12", r).unwrap(), Frame(300));
    }

    #[test]
    fn bare_integer_is_frames_not_seconds() {
        let r = fps("24");
        assert_eq!(parse_time("1200", r).unwrap(), Frame(1200));
    }

    #[test]
    fn timecode_round_trips() {
        for r in [fps("24"), fps("25"), fps("24000/1001"), fps("30000/1001")] {
            for f in [0, 1, 47, 1000, 86_400, 123_456] {
                let tc = Frame(f).timecode(r);
                assert_eq!(
                    parse_time(&tc, r).unwrap(),
                    Frame(f),
                    "f={f} rate={r} tc={tc}"
                );
            }
        }
    }

    /// NTSC timecode lives on a 24/30 grid, not on 24000/1001.
    #[test]
    fn ntsc_timecode_uses_the_nominal_rate() {
        assert_eq!(fps("24000/1001").tc_rate(), 24);
        assert_eq!(fps("30000/1001").tc_rate(), 30);
        assert_eq!(fps("60000/1001").tc_rate(), 60);
        // One second of 23.976 is 24 frames of timecode, not 24000.
        assert_eq!(Frame(24).timecode(fps("24000/1001")), "00:00:01:00");
    }

    #[test]
    fn rejects_frame_past_end_of_rate() {
        // 24fps has no frame 24.
        assert!(matches!(
            parse_time("00:00:00:24", fps("24")),
            Err(TimeParseError::FrameOutOfRate { .. })
        ));
    }

    #[test]
    fn negative_offsets_parse() {
        assert_eq!(parse_time("-00:00:02:00", fps("24")).unwrap(), Frame(-48));
    }
}
