//! Static validation of a `Film`.
//!
//! Pure: no filesystem, no ffmpeg, no clock. That is deliberate — it means
//! every rule here is unit-testable, and it means an agent gets the *same*
//! answer whether it validates locally or in CI.
//!
//! SPEC C4 in the IR half: problems are numbers and locations, not vibes.
//! Every issue carries a code, a place, and a `fix` that says what to do.

use crate::model::{Clip, Film, KELVIN_MAX, KELVIN_MIN, TrackKind};
use crate::time::Frame;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Can this clip's pivot reach anything?
///
/// The two transform operations that happen *about* a centre, as opposed to the
/// two that do not: a pan is applied after the rotation and a crop decides which
/// pixels exist before either. Written once so the rule and the implementation of
/// "what a pivot is for" cannot be two different lists.
fn has_scale_or_rotation(clip: &Clip) -> bool {
    clip.filters.iter().any(|f| match f {
        crate::model::Filter::Scale { .. } | crate::model::Filter::Rotate { .. } => true,
        crate::model::Filter::Motion(m) => m.scale.is_some() || m.rotate.is_some(),
        _ => false,
    })
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Blocks render.
    Error,
    /// Does not block render, but the gate will flag the result.
    Warning,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Issue {
    /// Stable identifier, e.g. `E010`. Safe for an agent to branch on.
    pub code: String,
    pub severity: Severity,
    /// Where it is: `track V1 / clip c3`.
    #[serde(rename = "at")]
    pub location: String,
    pub message: String,
    /// What to do about it, in terms the agent can act on. Never "invalid input".
    pub fix: String,
    /// A concrete value that would satisfy the rule, when one can be computed.
    ///
    /// This is what makes hand-authoring an IR practical. "src_out is out of
    /// range" sends the agent back to the source data; "src_out 99999 exceeds
    /// 144; use 144" lets it just fix the number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    /// The offending field, as a dotted path, e.g. `tracks[0].clips[2].src_out`.
    ///
    /// **Invariant: one spelling for every code.** A consumer that branches on
    /// `field` cannot also read the path out of `suggestion`, so a path that is
    /// written differently here is a field it silently sees as absent — which is
    /// exactly the bug W003 (no path at all) and E033 (a dot-separated,
    /// asset-id-keyed path) both were. Every path is a sequence of bracket
    /// indices into the document, followed by the field name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl Issue {
    fn error(
        code: &str,
        location: impl Into<String>,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Error,
            location: location.into(),
            message: message.into(),
            fix: fix.into(),
            suggestion: None,
            field: None,
        }
    }

    fn warn(
        code: &str,
        location: impl Into<String>,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Warning,
            location: location.into(),
            message: message.into(),
            fix: fix.into(),
            suggestion: None,
            field: None,
        }
    }

    /// Attach a value that would satisfy the rule.
    pub fn suggest(mut self, s: impl Into<String>) -> Self {
        self.suggestion = Some(s.into());
        self
    }

    /// Attach the offending field's dotted path.
    pub fn at_field(mut self, path: impl Into<String>) -> Self {
        self.field = Some(path.into());
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Report {
    pub issues: Vec<Issue>,
    pub error_count: usize,
    pub warning_count: usize,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.error_count == 0
    }

    pub fn errors(&self) -> impl Iterator<Item = &Issue> {
        self.issues.iter().filter(|i| i.is_error())
    }

    /// Human-facing one-liner per issue.
    pub fn render(&self) -> String {
        if self.issues.is_empty() {
            return "no issues".to_string();
        }
        self.issues
            .iter()
            .map(|i| {
                let tag = match i.severity {
                    Severity::Error => "ERROR",
                    Severity::Warning => "WARN ",
                };
                let mut line = format!(
                    "{tag} [{}] {} — {}\n         fix: {}",
                    i.code, i.location, i.message, i.fix
                );
                if let Some(s) = &i.suggestion {
                    line.push_str(&format!("\n         use: {s}"));
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.render())
    }
}

impl std::error::Error for Report {}

/// Timeline length of a clip, in film-rate frames.
///
/// `None` when the length cannot be computed — which only happens for a clip
/// pointing at an unknown asset, and that is reported separately as `E016`.
pub fn clip_len(film: &Film, clip: &Clip) -> Option<Frame> {
    if clip.is_caption() {
        return Some(Frame(film.meta.fps.seconds_to_frames(
            film.meta.fps.frames_to_seconds(clip.source_frames().0) / clip.effective_speed(),
        )));
    }
    let asset = film.asset(&clip.asset)?;
    Some(clip.timeline_frames(asset.media.fps, film.meta.fps))
}

/// Check one animated curve.
///
/// Written once and called for every curve in a clip so a new animated property
/// inherits these rules instead of needing its own copy — the alternative is a
/// class of bug where the third curve type is the only one that is unchecked.
///
/// `key_fields` names the two fields of a key in agent-facing terms, so the
/// error can say `keys[2].at` rather than an index into an internal struct.
fn check_curve(
    issues: &mut Vec<Issue>,
    loc: &str,
    field_base: &str,
    curve: &crate::anim::Curve,
    key_fields: &[&str; 2],
) {
    if curve.keys.is_empty() {
        issues.push(
            Issue::error(
                "E026",
                loc,
                format!("curve at `{field_base}` has no keys"),
                "A curve needs at least one key. For a value that never changes, use a \
                 single key rather than an empty list.",
            )
            .at_field(field_base.to_string()),
        );
        return;
    }
    for (n, key) in curve.keys.iter().enumerate() {
        if !key.value.is_finite() {
            issues.push(
                Issue::error(
                    "E027",
                    loc,
                    format!(
                        "curve at `{field_base}` key {n} has value {}, which is not a number",
                        key.value
                    ),
                    "Values must be finite. Check for a division by zero or a missing key.",
                )
                .at_field(format!("{field_base}.keys[{n}].{}", key_fields[1])),
            );
        }
    }
    if curve.keys.len() == 1 {
        return;
    }
    for n in 1..curve.keys.len() {
        let prev = curve.keys[n - 1];
        let cur = curve.keys[n];
        if cur.at == prev.at {
            issues.push(
                Issue::error(
                    "E028",
                    loc,
                    format!(
                        "curve at `{field_base}` has two keys both at frame {}",
                        cur.at.0
                    ),
                    "Each key needs its own position, otherwise there is no interval to \
                     interpolate across.",
                )
                .at_field(format!("{field_base}.keys[{n}].{}", key_fields[0])),
            );
        } else if cur.at < prev.at {
            issues.push(
                Issue::error(
                    "E028",
                    loc,
                    format!(
                        "curve at `{field_base}` is out of order: key {n} is at frame {} but \
                         key {} is at {}",
                        cur.at.0,
                        n - 1,
                        prev.at.0
                    ),
                    "Keys must ascend. Sort them by position.",
                )
                .at_field(format!("{field_base}.keys[{n}].{}", key_fields[0])),
            );
        }
    }
}

pub fn validate(film: &Film) -> Report {
    let mut issues: Vec<Issue> = Vec::new();

    // ---- document level
    if film.schema_version != crate::model::SCHEMA_VERSION {
        issues.push(Issue::error(
            "E001",
            "film",
            format!(
                "schema_version is `{}` but this build only understands `{}`",
                film.schema_version,
                crate::model::SCHEMA_VERSION
            ),
            "Recreate the project with `film-lang init`, or migrate it.".to_string(),
        ));
    }
    if film.meta.width == 0 || film.meta.height == 0 {
        issues.push(Issue::error(
            "E002",
            "meta",
            "frame size has a zero dimension".to_string(),
            "Run `film-lang meta set --width W --height H` with real values.".to_string(),
        ));
    }
    if film.tracks.is_empty() {
        issues.push(Issue::error(
            "E003",
            "film",
            "the film has no tracks".to_string(),
            "Add a video track: `film-lang track add --kind video --id V1`.".to_string(),
        ));
    } else if !film.tracks.iter().any(|t| t.kind == TrackKind::Video) {
        issues.push(Issue::error(
            "E004",
            "film",
            "no video track".to_string(),
            "Add one: `film-lang track add --kind video --id V1`.".to_string(),
        ));
    }

    // ---- asset ids unique
    let mut seen_assets: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, a) in film.assets.iter().enumerate() {
        *seen_assets.entry(a.id.as_str()).or_insert(0) += 1;
        if a.id.trim().is_empty() {
            issues.push(Issue::error(
                "E005",
                format!("assets[{i}]"),
                "asset id is empty".to_string(),
                "Re-add it with `--id <name>`; the id is how clips reference it.".to_string(),
            ));
        }
        if a.media.duration <= 0.0 {
            issues.push(Issue::error(
                "E006",
                format!("asset {}", a.id),
                format!("probed duration is {}s", a.media.duration),
                "Re-probe: `film-lang asset reprobe`. The file may be truncated or not a media file."
                    .to_string(),
            ));
        }
    }
    for (id, n) in seen_assets {
        if n > 1 {
            issues.push(Issue::error(
                "E007",
                format!("asset {id}"),
                format!("asset id is used {n} times"),
                "Ids must be unique. Rename one: `film-lang asset rename --from OLD --to NEW`."
                    .to_string(),
            ));
        }
    }

    // ---- clip ids unique across the whole film
    let mut clip_seen: BTreeMap<&str, usize> = BTreeMap::new();
    for t in &film.tracks {
        for c in &t.clips {
            *clip_seen.entry(c.id.as_str()).or_insert(0) += 1;
        }
    }
    for (id, n) in &clip_seen {
        if *n > 1 {
            issues.push(Issue::error(
                "E008",
                format!("clip {id}"),
                format!("clip id is used {n} times"),
                "Clip ids must be unique so gates and diffs can point at one clip. \
                 `film-lang clip set-id --clip ID --to NEW`."
                    .to_string(),
            ));
        }
    }

    // ---- track order (SPEC §4: z comes from `order`, not from file position)
    //
    // Video tracks only. A bed is summed and a cue list is drawn in track order,
    // so neither has a z-order to be ambiguous about, and refusing an audio track
    // for sharing a number with a video track would be refusing a document that
    // does mean something.
    let mut order_seen: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, track) in film.tracks.iter().enumerate() {
        if track.kind == TrackKind::Video {
            order_seen.entry(track.order).or_default().push(i);
        }
    }
    for (order, holders) in &order_seen {
        if holders.len() < 2 {
            continue;
        }
        let named: Vec<&str> = holders
            .iter()
            .map(|i| film.tracks[*i].id.as_str())
            .collect();
        for i in holders {
            issues.push(
                Issue::error(
                    "E034",
                    format!("track {}", film.tracks[*i].id),
                    format!(
                        "tracks {} all declare `order: {order}`, so none of them is \
                         unambiguously in front",
                        named.join(", ")
                    ),
                    "Give every video track its own `order`. `order` decides which track \
                     paints over which, and two tracks claiming the same one is a \
                     document that does not say what it means — it is not tie-broken by \
                     the order they appear in the file.",
                )
                .at_field(format!("tracks[{i}].order")),
            );
        }
    }

    // ---- per track
    for (track_index, track) in film.tracks.iter().enumerate() {
        if track.id.trim().is_empty() {
            issues.push(Issue::error(
                "E009",
                "track",
                "track id is empty".to_string(),
                "Give it one: `film-lang track add --kind <k> --id <ID>`.".to_string(),
            ));
        }

        // Keep the original index alongside each clip: `field` paths have to
        // point at the position in the document, not in sort order.
        let mut ordered: Vec<(usize, &Clip)> = track.clips.iter().enumerate().collect();
        ordered.sort_by_key(|(_, c)| c.at.0);

        for (i, (clip_index, clip)) in ordered.iter().enumerate() {
            let clip = *clip;
            let clip_index = *clip_index;
            let loc = format!("track {} / clip {}", track.id, clip.id);
            let field_base = format!("tracks[{track_index}].clips[{clip_index}]");

            // -- kind agreement
            if clip.is_caption() && track.kind != TrackKind::Caption {
                issues.push(Issue::error(
                    "E010",
                    &loc,
                    "this clip carries caption text but sits on a non-caption track".to_string(),
                    "Move it to a caption track: `film-lang clip move --clip ID --to C1`."
                        .to_string(),
                ));
            }
            if !clip.is_caption() && track.kind == TrackKind::Caption {
                issues.push(Issue::error(
                    "E011",
                    &loc,
                    "clip is on a caption track but has no caption text".to_string(),
                    "Either set `caption.text`, or move the clip to a video/audio track."
                        .to_string(),
                ));
            }

            // -- time sanity
            if clip.at.is_negative() {
                issues.push(Issue::error(
                    "E012",
                    &loc,
                    format!("starts at frame {} on the timeline", clip.at.0),
                    "Timeline positions cannot be negative. Move it with `film-lang clip move --clip ID --at <T>`."
                        .to_string(),
                ));
            }
            if !clip.is_caption() && clip.src_in.is_negative() {
                issues.push(Issue::error(
                    "E013",
                    &loc,
                    format!("src_in is {} frames", clip.src_in.0),
                    "Source in-points cannot be negative. Use 0 or later.".to_string(),
                ));
            }
            if clip.source_frames().0 <= 0 {
                issues.push(
                    Issue::error(
                        "E014",
                        &loc,
                        format!(
                            "empty or reversed source range: src_in {} -> src_out {}",
                            clip.src_in.0, clip.src_out.0
                        ),
                        "A clip must cover at least one frame of source.",
                    )
                    .at_field(format!("{field_base}.src_out")),
                );
            }
            if !clip.speed.is_finite() || clip.speed <= 0.0 {
                issues.push(Issue::error(
                    "E015",
                    &loc,
                    format!("speed is {}", clip.speed),
                    "Speed must be a positive number; 1.0 is real time.".to_string(),
                ));
            }

            // -- source within the asset
            if !clip.is_caption() && !clip.asset.is_empty() {
                match film.asset(&clip.asset) {
                    None => {
                        let guess = film
                            .assets
                            .iter()
                            .map(|a| (levenshtein(&a.id, &clip.asset), a.id.clone()))
                            .min();
                        let mut issue = Issue::error(
                            "E016",
                            &loc,
                            format!("references unknown asset `{}`", clip.asset),
                            "Every clip must name an asset that exists in `assets[]`.",
                        )
                        .at_field(format!("{field_base}.asset"));
                        if let Some((d, id)) = &guess {
                            if *d > 0 && *d <= 3 {
                                issue = issue.suggest(format!("asset `{id}` (one edit away)"));
                            }
                        }
                        if film.assets.is_empty() {
                            issue = issue.suggest(
                                "register the media first: `film-lang asset add <file> --id <id>`",
                            );
                        }
                        issues.push(issue);
                    }
                    Some(asset) => {
                        let dur = asset.duration_frames();
                        if clip.src_out.0 > dur.0 {
                            issues.push(
                                Issue::error(
                                    "E017",
                                    &loc,
                                    format!(
                                        "src_out is frame {} but asset `{}` is only {} frames \
                                         ({:.3}s at {})",
                                        clip.src_out.0,
                                        asset.id,
                                        dur.0,
                                        asset.media.duration,
                                        asset.media.fps
                                    ),
                                    "The out-point has to land inside the source media.",
                                )
                                .suggest(format!("{} ({})", dur.0, dur.timecode(asset.media.fps)))
                                .at_field(format!("{field_base}.src_out")),
                            );
                        }
                        if asset.media.duration <= 0.0 {
                            issues.push(
                                Issue::error(
                                    "E024",
                                    &loc,
                                    format!(
                                        "asset `{}` has no probed duration, so its length is \
                                         unknown",
                                        asset.id
                                    ),
                                    "An asset must be probed before a clip can point into it.",
                                )
                                .suggest(format!(
                                    "probe it: `film-lang asset add {} --id {}`",
                                    asset.path, asset.id
                                ))
                                .at_field(format!("{field_base}.asset")),
                            );
                        }
                        if track.kind == TrackKind::Audio && asset.media.has_audio == Some(false) {
                            issues.push(
                                Issue::error(
                                    "E018",
                                    &loc,
                                    format!("asset `{}` has no audio track", asset.id),
                                    "Pick a different asset, or move the clip to a video track.",
                                )
                                .at_field(format!("{field_base}.asset")),
                            );
                        }
                    }
                }
            }

            // -- transitions
            if let Some(tr) = &clip.transition_in {
                if let Err(why) = tr.require_implemented() {
                    issues.push(Issue::error(
                        "E019",
                        &loc,
                        why,
                        "See `film-lang transition list` for what v0.1 implements.".to_string(),
                    ));
                }
                if !matches!(tr, crate::model::Transition::Cut) {
                    let tf = tr.frames().0;
                    if tf <= 0 {
                        issues.push(Issue::error(
                            "E020",
                            &loc,
                            "transition has a zero-length duration".to_string(),
                            "Give it at least 1 frame, or use `--type cut`.".to_string(),
                        ));
                    }
                    if i > 0 {
                        let prev = ordered[i - 1].1;
                        let prev_len = clip_len(film, prev);
                        let cur_len = clip_len(film, clip);
                        if let (Some(pl), Some(cl)) = (prev_len, cur_len) {
                            let longest = pl.0.min(cl.0);
                            if tf > longest {
                                issues.push(
                                    Issue::error(
                                        "E021",
                                        &loc,
                                        format!(
                                            "transition of {tf} frames is longer than the shorter \
                                             adjacent clip ({} frames: `{}` is {}f, `{}` is {}f)",
                                            longest, prev.id, pl.0, clip.id, cl.0
                                        ),
                                        "A blend cannot be longer than the clip it blends.",
                                    )
                                    .suggest(format!("{longest} frames"))
                                    .at_field(format!("{field_base}.transition_in.frames")),
                                );
                            }
                        }
                    } else {
                        issues.push(Issue::warn(
                            "E022",
                            &loc,
                            "this is the first clip on the track, so its transition has no \
                             preceding clip to blend from"
                                .to_string(),
                            "Drop the transition, or use `fade_from_black` if you meant an \
                             opening fade."
                                .to_string(),
                        ));
                    }
                }
            }

            // -- animated speed
            if let Some(sc) = &clip.speed_curve {
                check_curve(
                    &mut issues,
                    &loc,
                    &format!("{field_base}.speed_curve.curve"),
                    &sc.curve,
                    &["at", "value"],
                );
                // A rate of zero or below is not a slow clip, it is a clip that
                // never finishes. It has to be rejected here rather than
                // producing a division by zero in the rendered chain.
                for (n, key) in sc.curve.keys.iter().enumerate() {
                    if key.value <= 0.0 {
                        issues.push(
                            Issue::error(
                                "E029",
                                &loc,
                                format!(
                                    "speed key {n} is {}x, which is not a playback rate",
                                    key.value
                                ),
                                "A clip must play forwards. Use a value above 0 (1.0 is \
                                 normal speed, 2.0 is twice as fast).",
                            )
                            .at_field(format!("{field_base}.speed_curve.curve.keys[{n}].value")),
                        );
                    }
                }
            }
            if clip.speed_curve.is_some() && (clip.speed - 1.0).abs() > 1e-9 {
                issues.push(
                    Issue::error(
                        "E030",
                        &loc,
                        format!(
                            "clip sets both `speed` ({}) and `speed_curve`, which contradict \
                             each other",
                            clip.speed
                        ),
                        "Keep one. An animated rate replaces the constant one entirely.",
                    )
                    .at_field(format!("{field_base}.speed")),
                );
            }

            // -- layer opacity
            if !clip.opacity.is_finite() || !(0.0..=1.0).contains(&clip.opacity) {
                issues.push(
                    Issue::error(
                        "E035",
                        &loc,
                        format!("opacity is {}, which is not a fraction", clip.opacity),
                        "Opacity runs from 0.0 (invisible) to 1.0 (fully there). It is \
                         multiplied into whatever weight a transition gives this clip, so \
                         it is a separate knob from the transition's own ramp.",
                    )
                    .at_field(format!("{field_base}.opacity"))
                    .suggest(
                        if clip.opacity.is_finite() && clip.opacity > 1.0 {
                            "1.0".to_string()
                        } else {
                            "0.0".to_string()
                        },
                    ),
                );
            }

            // -- grade
            //
            // One walk over the knobs, so the rules are written once and a knob
            // added later cannot escape them by being added to the wrong place.
            if let Some(grade) = &clip.grade {
                // The four knobs `Filter::ColorAdjust` also carries, as scalars.
                // Naming one in both places is two answers to one question.
                let color_adjust: Vec<&str> = clip
                    .filters
                    .iter()
                    .filter_map(|f| match f {
                        crate::model::Filter::ColorAdjust {
                            brightness: Some(_),
                            ..
                        } => Some("brightness"),
                        crate::model::Filter::ColorAdjust {
                            contrast: Some(_), ..
                        } => Some("contrast"),
                        crate::model::Filter::ColorAdjust {
                            saturation: Some(_),
                            ..
                        } => Some("saturation"),
                        crate::model::Filter::ColorAdjust { gamma: Some(_), .. } => Some("gamma"),
                        _ => None,
                    })
                    .collect();
                for (knob_name, knob) in grade.knobs() {
                    let knob_base = format!("{field_base}.grade.{knob_name}");
                    // -- a scalar and a curve are not combinable
                    if knob.value.is_some() && knob.curve.is_some() {
                        issues.push(
                            Issue::error(
                                "E036",
                                &loc,
                                format!(
                                    "`grade.{knob_name}` sets both a value ({}) and a curve, \
                                     which contradict each other",
                                    knob.value.unwrap_or_default()
                                ),
                                "Keep one. An animated parameter replaces the constant one \
                                 entirely; there is no defined way to hold a curve at a \
                                 value the curve also passes through.",
                            )
                            .at_field(format!("{knob_base}.value")),
                        );
                    }
                    if let Some(curve) = &knob.curve {
                        check_curve(
                            &mut issues,
                            &loc,
                            &format!("{knob_base}.curve"),
                            curve,
                            &["at", "value"],
                        );
                    }
                    if knob.value.is_some() && color_adjust.contains(&knob_name) {
                        issues.push(
                            Issue::error(
                                "E037",
                                &loc,
                                format!(
                                    "`grade.{knob_name}` and the clip's `color_adjust` filter \
                                     both set {knob_name}"
                                ),
                                "Name it once. `grade` is the superset — it can hold an \
                                 animation as well as a value — so move the number or the \
                                 curve there and drop it from the filter.",
                            )
                            .at_field(format!("{knob_base}.value")),
                        );
                    }
                    // -- a white balance outside the locus it is defined on
                    //
                    // The kernel *clamps* a temperature outside the daylight locus rather
                    // than refusing it, because a curve is allowed to leave the locus
                    // between its keys and a held value is the only honest answer there.
                    // A single number is different: `550` where `5500` was meant clamps
                    // to 4000 K and grades the picture a colour nobody chose, with exit
                    // code 0. So the constant is refused and the curve is not, and the
                    // asymmetry is the whole reason this rule exists.
                    if knob_name == "temperature"
                        && let Some(value) = knob.value
                        && !(KELVIN_MIN as f64..=KELVIN_MAX as f64).contains(&value)
                    {
                        issues.push(
                            Issue::error(
                                "E038",
                                &loc,
                                format!(
                                    "temperature is {value} K, outside the {}..={} K the CIE \
                                     daylight locus is defined for",
                                    KELVIN_MIN, KELVIN_MAX
                                ),
                                "Kelvin, on the daylight locus. Outside it the value is a \
                                 colour nobody chose, so it is refused rather than clamped.",
                            )
                            .at_field(format!("{knob_base}.value"))
                            .suggest(format!(
                                "{}",
                                if value < KELVIN_MIN as f64 {
                                    KELVIN_MIN
                                } else {
                                    KELVIN_MAX
                                }
                            )),
                        );
                    }
                }
            }

            // -- transform pivot
            //
            // A pivot is the centre a *scale* and a *rotation* happen about. A pan
            // is an offset applied afterwards and a crop is a choice about which
            // pixels are visible, so neither reads the pivot at all: a clip carrying
            // only those and a pivot has a field that does nothing. The kernel would
            // render exactly the same picture, which is SPEC's silent-no-op class —
            // `Motion.x` connected to nothing is in that list — so it is an error
            // rather than a no-op nobody is told about.
            if clip.pivot.is_some() && !has_scale_or_rotation(clip) {
                issues.push(
                    Issue::error(
                        "E039",
                        &loc,
                        "this clip names a `pivot`, and has no scale and no rotation for \
                         it to be the centre of"
                            .to_string(),
                        "A pivot is read by `scale` and `rotate` only. Add one — a \
                         `rotate` filter, a `scale` filter, or `motion.scale` / \
                         `motion.rotate` — or drop the pivot.",
                    )
                    .at_field(format!("{field_base}.pivot")),
                );
            }

            // -- animated transform
            let motion = clip.filters.iter().enumerate().find_map(|(i, f)| match f {
                crate::model::Filter::Motion(m) => Some((i, m)),
                _ => None,
            });
            if let Some((motion_index, m)) = motion {
                if m.is_empty() {
                    issues.push(
                        Issue::error(
                            "E031",
                            &loc,
                            "`motion` is present but animates nothing".to_string(),
                            "Give it at least one property, or drop the filter. An empty \
                             motion is a no-op that reads as if something would happen."
                                .to_string(),
                        )
                        .at_field(format!("{field_base}.filters[{motion_index}]")),
                    );
                }
                for (name, curve) in m.curves() {
                    check_curve(
                        &mut issues,
                        &loc,
                        &format!("{field_base}.filters[{motion_index}].motion.{name}"),
                        curve,
                        &["at", "value"],
                    );
                }
                // Motion and the static transform filters both place the
                // picture. Composing them has no defined order, so it is
                // rejected rather than silently resolved one way.
                let statics: Vec<(usize, &str)> = clip
                    .filters
                    .iter()
                    .enumerate()
                    .filter_map(|(i, f)| match f {
                        crate::model::Filter::Crop { .. } => Some((i, "crop")),
                        crate::model::Filter::Scale { .. } => Some((i, "scale")),
                        crate::model::Filter::Rotate { .. } => Some((i, "rotate")),
                        _ => None,
                    })
                    .collect();
                if !statics.is_empty() {
                    issues.push(
                        Issue::error(
                            "E032",
                            &loc,
                            format!(
                                "clip carries both `motion` and the static transform filter(s) \
                                 {}",
                                statics
                                    .iter()
                                    .map(|(_, n)| *n)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                            "An animated transform already moves the picture. Fold the static \
                             value in as a key on the matching curve.",
                        )
                        .at_field(format!("{field_base}.filters[{}]", statics[0].0)),
                    );
                }
            }

            // -- audit trail (SPEC 4.3)
            if clip.intent.is_none() {
                issues.push(Issue::warn(
                    "W001",
                    &loc,
                    "no `intent` recorded".to_string(),
                    "Say why this cut exists: `film-lang clip set-intent --clip ID --text \"...\"`. \
                     Without it the cut cannot be audited later."
                        .to_string(),
                ));
            }
        }

        // ---- how consecutive clips meet
        for pair in ordered.windows(2) {
            let (a, b) = (pair[0].1, pair[1].1);
            let b_index = pair[1].0;
            let Some(a_len) = clip_len(film, a) else {
                continue;
            };
            let a_end = a.at.0 + a_len.0;
            let overlap = a_end - b.at.0;

            // The transition *is* the overlap. A d-frame dissolve means the
            // incoming clip starts exactly d frames before the outgoing one
            // ends, so requiring clips not to overlap would be requiring the
            // transition not to exist.
            let d = b
                .transition_in
                .as_ref()
                .map(|t| t.frames().0)
                .filter(|n| *n > 0)
                .unwrap_or(0);

            if overlap > 0 && d == 0 {
                issues.push(
                    Issue::error(
                        "E023",
                        format!("track {} / clip {}", track.id, b.id),
                        format!(
                            "overlaps `{}` by {overlap} frames with no transition to blend it \
                             ({} ends at frame {}, {} starts at {})",
                            a.id, a.id, a_end, b.id, b.at.0
                        ),
                        "Move it after the previous clip, shorten it, or put it on another \
                         track.",
                    )
                    .suggest(format!(
                        "tracks[{track_index}].clips[{b_index}].at = {a_end}"
                    ))
                    .at_field(format!("tracks[{track_index}].clips[{b_index}].at")),
                );
            } else if d > 0 && overlap != d {
                let want = a_end - d;
                issues.push(
                    Issue::error(
                        "E025",
                        format!("track {} / clip {}", track.id, b.id),
                        format!(
                            "declares a {d}-frame transition but the clips overlap by {overlap} \
                             frames ({} ends at {}, {} starts at {})",
                            a.id, a_end, b.id, b.at.0
                        ),
                        "The blend region is exactly the transition: the incoming clip has to \
                         begin `transition` frames before the outgoing one ends.",
                    )
                    .suggest(format!(
                        "tracks[{track_index}].clips[{b_index}].at = {want}"
                    ))
                    .at_field(format!("tracks[{track_index}].clips[{b_index}].at")),
                );
            } else if overlap < 0 {
                issues.push(
                    Issue::warn(
                        "W003",
                        format!("track {} / clip {}", track.id, b.id),
                        format!(
                            "starts {} frame(s) after `{}` ends, leaving a gap",
                            -overlap, a.id
                        ),
                        "Intentional gaps are fine, but the renderer will hold the last frame \
                         across them. Check that is what you want.",
                    )
                    .suggest(format!(
                        "tracks[{track_index}].clips[{b_index}].at = {a_end}"
                    ))
                    .at_field(format!("tracks[{track_index}].clips[{b_index}].at")),
                );
            }
        }
    }

    // ---- rights ledger: a warning, because it is a legal risk not a crash
    for a in &film.assets {
        if a.rights.is_none() {
            issues.push(Issue::warn(
                "W002",
                format!("asset {}", a.id),
                "no rights/source information recorded".to_string(),
                "Record provenance so the cut stays defensible: \
                 `film-lang asset set-rights --id ID --source ... --license ...`."
                    .to_string(),
            ));
        }
    }

    // ---- frame sequences: a hole in the numbering is an error, not a shorter shot
    //
    // ffmpeg's image2 demuxer stops at the first missing index and exits 0.
    // Measured on a directory holding indices 1-10 and 12-20 — nineteen files —
    // it produced ten frames and reported success. A cut that silently loses
    // half a shot is worse than one that refuses to load, so the declared frame
    // count is checked against what the demuxer would actually find.
    for (asset_index, asset) in film.assets.iter().enumerate() {
        if asset.media.kind != crate::model::MediaKind::FrameSequence {
            continue;
        }
        let declared = asset
            .media
            .fps
            .seconds_to_frames(asset.media.duration)
            .max(0) as u32;
        // `declared` is a `u32`, so `<= 0` could only ever mean `== 0`; spelled
        // that way because the `as u32` above is where the negativity would have
        // come from, and saying it twice would hide that.
        if declared == 0 {
            continue;
        }
        // The renderer stops at the first hole, so a sequence is only sound when
        // its indices are contiguous from the start. This is checkable from the
        // declared count alone: `frames` records what the scan found, and a
        // mismatch means the files on disk and the IR disagree.
        if let Some(found) = asset.frames {
            if found != declared {
                issues.push(
                    Issue::error(
                        "E033",
                        format!("asset {}", asset.id),
                        format!(
                            "frame sequence declares {declared} frames but {found} are on disk",
                        ),
                        "A hole in the numbering makes ffmpeg stop early and render a short \
                         shot without any error. Re-render the sequence, or point the asset \
                         at the contiguous run.",
                    )
                    .at_field(format!("assets[{asset_index}].media.duration")),
                );
            }
        }
    }

    let error_count = issues.iter().filter(|i| i.is_error()).count();
    let warning_count = issues.len() - error_count;
    // Sort errors first, then by code, so output is stable across runs (C3).
    issues.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.code.cmp(&b.code))
            .then_with(|| a.location.cmp(&b.location))
    });

    Report {
        issues,
        error_count,
        warning_count,
    }
}

/// Levenshtein distance, used only to suggest the asset id someone probably
/// meant. Small inputs, called rarely, so the quadratic table is fine.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use crate::time::Fps;

    const FPS: Fps = Fps { num: 24, den: 1 };

    fn asset(id: &str, secs: f64) -> Asset {
        Asset {
            id: id.into(),
            path: "a.mp4".into(),
            media: MediaInfo {
                duration: secs,
                kind: MediaKind::Video,
                width: Some(1920),
                height: Some(1080),
                fps: FPS,
                video_codec: Some("h264".into()),
                pix_fmt: None,
                has_audio: Some(true),
                audio_codec: Some("aac".into()),
                audio_channels: Some(2),
                sample_rate: Some(48_000),
                size_bytes: None,
                colour: None,
            },
            rights: Some(Rights::default()),
            shots: vec![],
            frames: None,
        }
    }

    fn clip(id: &str, asset: &str, at: i64, len: i64) -> Clip {
        Clip {
            id: id.into(),
            asset: asset.into(),
            src_in: Frame(0),
            src_out: Frame(len),
            at: Frame(at),
            speed: 1.0,
            speed_curve: None,
            opacity: 1.0,
            blend: crate::model::BlendMode::Normal,
            grade: None,
            pivot: None,
            transition_in: None,
            filters: vec![],
            caption: None,
            intent: Some("test".into()),
            evidence: None,
        }
    }

    // ---- animated curve validation

    fn key(at: i64, value: f64) -> crate::anim::KeyValue {
        crate::anim::KeyValue {
            at: Frame(at),
            value,
        }
    }

    fn curve_of(
        interp: crate::anim::Interp,
        keys: Vec<crate::anim::KeyValue>,
    ) -> crate::anim::Curve {
        crate::anim::Curve::new(crate::anim::Timebase::Timeline, interp, keys)
    }

    fn with_speed_curve(f: &mut Film, c: crate::anim::Curve) {
        f.clip_mut("c1").unwrap().speed_curve = Some(crate::model::Speed { curve: c });
    }

    #[test]
    fn a_valid_speed_curve_passes() {
        let mut f = base();
        with_speed_curve(
            &mut f,
            curve_of(crate::anim::Interp::Linear, vec![key(0, 1.0), key(48, 2.0)]),
        );
        let r = validate(&f);
        let c = codes(&r);
        assert!(!c.contains(&"E026"), "got {c:?}");
        assert!(!c.contains(&"E027"), "got {c:?}");
        assert!(!c.contains(&"E028"), "got {c:?}");
        assert!(!c.contains(&"E029"), "got {c:?}");
    }

    #[test]
    fn an_empty_curve_is_rejected() {
        let mut f = base();
        with_speed_curve(&mut f, curve_of(crate::anim::Interp::Linear, vec![]));
        assert!(codes(&validate(&f)).contains(&"E026"));
    }

    #[test]
    fn keys_out_of_order_are_rejected() {
        let mut f = base();
        with_speed_curve(
            &mut f,
            curve_of(
                crate::anim::Interp::Linear,
                vec![key(0, 1.0), key(48, 2.0), key(24, 3.0)],
            ),
        );
        assert!(codes(&validate(&f)).contains(&"E028"));
    }

    #[test]
    fn two_keys_at_the_same_frame_are_rejected() {
        let mut f = base();
        with_speed_curve(
            &mut f,
            curve_of(
                crate::anim::Interp::Linear,
                vec![key(10, 1.0), key(10, 2.0)],
            ),
        );
        let r = validate(&f);
        let c = codes(&r);
        assert!(c.contains(&"E028"), "got {c:?}");
    }

    #[test]
    fn a_non_positive_speed_is_rejected() {
        // Zero is not "very slow", it is a clip that never finishes, and it
        // divides by zero downstream.
        for bad in [0.0, -1.0] {
            let mut f = base();
            with_speed_curve(
                &mut f,
                curve_of(crate::anim::Interp::Linear, vec![key(0, 1.0), key(48, bad)]),
            );
            let r = validate(&f);
            let c = codes(&r);
            assert!(c.contains(&"E029"), "speed {bad}: got {c:?}");
        }
    }

    #[test]
    fn setting_both_speed_forms_is_rejected() {
        let mut f = base();
        let cl = f.clip_mut("c1").unwrap();
        cl.speed = 2.0;
        cl.speed_curve = Some(crate::model::Speed {
            curve: curve_of(crate::anim::Interp::Linear, vec![key(0, 1.0), key(48, 2.0)]),
        });
        assert!(codes(&validate(&f)).contains(&"E030"));
    }

    #[test]
    fn speed_equals_one_alongside_a_curve_is_fine() {
        // `speed: 1.0` is skipped on serialization, so an agent that writes it
        // explicitly alongside a curve has not contradicted itself.
        let mut f = base();
        let cl = f.clip_mut("c1").unwrap();
        cl.speed = 1.0;
        cl.speed_curve = Some(crate::model::Speed {
            curve: curve_of(crate::anim::Interp::Linear, vec![key(0, 1.0), key(48, 2.0)]),
        });
        assert!(!codes(&validate(&f)).contains(&"E030"));
    }

    #[test]
    fn an_empty_motion_is_rejected() {
        // It reads as "something animates" while doing nothing, which is the
        // kind of thing an agent writes when it guesses at the schema.
        let mut f = base();
        f.clip_mut("c1")
            .unwrap()
            .filters
            .push(Filter::Motion(Motion::default()));
        assert!(codes(&validate(&f)).contains(&"E031"));
    }

    #[test]
    fn motion_alongside_a_static_transform_is_rejected() {
        let mut f = base();
        let cl = f.clip_mut("c1").unwrap();
        cl.filters.push(Filter::Crop {
            w: 100,
            h: 100,
            x: 0,
            y: 0,
        });
        cl.filters.push(Filter::Motion(Motion {
            x: Some(curve_of(
                crate::anim::Interp::Linear,
                vec![key(0, 0.0), key(48, 50.0)],
            )),
            ..Motion::default()
        }));
        assert!(codes(&validate(&f)).contains(&"E032"));
    }

    #[test]
    fn a_bad_curve_inside_motion_is_still_caught() {
        // Proves the per-curve walk reaches nested properties, so a future
        // animated field cannot slip through unvalidated.
        let mut f = base();
        f.clip_mut("c1")
            .unwrap()
            .filters
            .push(Filter::Motion(Motion {
                crop: Some(CropCurve {
                    w: curve_of(
                        crate::anim::Interp::Linear,
                        vec![key(5, 100.0), key(5, 200.0)],
                    ),
                    h: curve_of(
                        crate::anim::Interp::Linear,
                        vec![key(0, 100.0), key(48, 200.0)],
                    ),
                    x: None,
                    y: None,
                }),
                ..Motion::default()
            }));
        assert!(codes(&validate(&f)).contains(&"E028"));
    }

    #[test]
    fn a_frame_sequence_with_a_hole_is_rejected() {
        // The failure this prevents is silent and expensive: ffmpeg's image2
        // demuxer stops at the first missing index and exits 0. Measured on
        // indices 1-10 plus 12-20 — nineteen files — it produced ten frames.
        let mut f = base();
        let a = f.assets[0].id.clone();
        let asset = f.asset_mut(&a).expect("asset");
        asset.media.kind = crate::model::MediaKind::FrameSequence;
        asset.media.duration = 19.0 / 24.0;
        asset.frames = Some(19);
        f.clip_mut("c1").unwrap().src_out = Frame(19);
        let r = validate(&f);
        assert!(!codes(&r).contains(&"E033"), "a matching count is fine");

        // Now the honest case: the IR claims 19 but only 10 are on disk.
        let mut g = base();
        let a = g.assets[0].id.clone();
        let asset = g.asset_mut(&a).expect("asset");
        asset.media.kind = crate::model::MediaKind::FrameSequence;
        asset.media.duration = 19.0 / 24.0;
        asset.frames = Some(10);
        g.clip_mut("c1").unwrap().src_out = Frame(19);
        let r = validate(&g);
        let i = r.issues.iter().find(|i| i.code == "E033").expect("E033");
        assert!(
            i.message.contains("19") && i.message.contains("10"),
            "{}",
            i.message
        );
    }

    #[test]
    fn a_plain_video_asset_is_not_treated_as_a_sequence() {
        // The new rule must not fire on ordinary files, which have no `frames`.
        let f = base();
        let r = validate(&f);
        assert!(!r.issues.iter().any(|i| i.code == "E033"));
    }

    #[test]
    fn discrete_curves_with_uneven_keys_are_accepted() {
        // The uneven spacing is the feature, not a defect, and must not trip
        // the ordering rule.
        let mut f = base();
        with_speed_curve(
            &mut f,
            curve_of(
                crate::anim::Interp::Discrete,
                vec![key(0, 1.0), key(3, 2.0), key(40, 4.0)],
            ),
        );
        let r = validate(&f);
        let c = codes(&r);
        assert!(!c.contains(&"E028"), "got {c:?}");
    }

    fn base() -> Film {
        let mut f = Film::new("t", FPS, 1920, 1080);
        f.assets.push(asset("a", 60.0));
        f.tracks.push(Track {
            id: "V1".into(),
            kind: TrackKind::Video,
            order: 0,
            muted: false,
            clips: vec![clip("c1", "a", 0, 240), clip("c2", "a", 240, 240)],
        });
        f
    }

    fn codes(r: &Report) -> Vec<&str> {
        r.issues.iter().map(|i| i.code.as_str()).collect()
    }

    #[test]
    fn a_well_formed_film_passes() {
        let r = validate(&base());
        assert!(r.ok(), "unexpected issues:\n{}", r.render());
    }

    #[test]
    fn catches_out_of_range_out_point() {
        let mut f = base();
        f.tracks[0].clips[1].src_out = Frame(999_999);
        let r = validate(&f);
        assert!(!r.ok());
        assert!(codes(&r).contains(&"E017"), "got {:?}", codes(&r));
    }

    #[test]
    fn catches_overlap() {
        let mut f = base();
        f.tracks[0].clips[1].at = Frame(120);
        let r = validate(&f);
        assert!(codes(&r).contains(&"E023"), "got {:?}", codes(&r));
    }

    #[test]
    fn touching_clips_do_not_overlap() {
        let mut f = base();
        f.tracks[0].clips[1].at = Frame(240); // exactly abuts
        assert!(validate(&f).ok());
    }

    /// The blend region *is* the transition. A d-frame dissolve means the
    /// incoming clip starts d frames early, so that placement must be legal.
    #[test]
    fn a_dissolve_whose_overlap_matches_its_length_is_legal() {
        let mut f = base();
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(12) });
        f.tracks[0].clips[1].at = Frame(228); // 240 - 12
        let r = validate(&f);
        assert!(r.ok(), "a correct dissolve must validate:\n{}", r.render());
    }

    #[test]
    fn a_transition_whose_overlap_disagrees_with_it_is_an_error() {
        let mut f = base();
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(12) });
        f.tracks[0].clips[1].at = Frame(234); // overlaps by 6, not 12
        let r = validate(&f);
        let i = r.issues.iter().find(|i| i.code == "E025").expect("E025");
        assert_eq!(i.suggestion.as_deref(), Some("tracks[0].clips[1].at = 228"));
    }

    #[test]
    fn a_gap_is_reported_but_does_not_block() {
        let mut f = base();
        f.tracks[0].clips[1].at = Frame(300); // 60 frames of gap
        let r = validate(&f);
        assert!(r.ok(), "a deliberate gap is legal:\n{}", r.render());
        assert!(r.issues.iter().any(|i| i.code == "W003"));
    }

    #[test]
    fn catches_unknown_asset() {
        let mut f = base();
        f.tracks[0].clips[0].asset = "ghost".into();
        assert!(codes(&validate(&f)).contains(&"E016"));
    }

    #[test]
    fn catches_reversed_range() {
        let mut f = base();
        f.tracks[0].clips[0].src_out = Frame(0);
        assert!(codes(&validate(&f)).contains(&"E014"));
    }

    #[test]
    fn catches_duplicate_ids() {
        let mut f = base();
        f.assets.push(asset("a", 60.0));
        f.tracks[0].clips[1].id = "c1".into();
        let r = validate(&f);
        let c = codes(&r);
        assert!(c.contains(&"E007") && c.contains(&"E008"), "got {c:?}");
    }

    /// SPEC 4.4: an unimplemented transition must be an error, not a hard cut.
    #[test]
    fn rejects_unimplemented_transition() {
        let mut f = base();
        f.tracks[0].clips[1].transition_in = Some(Transition::Wipe { frames: Frame(12) });
        let r = validate(&f);
        assert!(codes(&r).contains(&"E019"), "got {:?}", codes(&r));
    }

    #[test]
    fn catches_transition_longer_than_adjacent_clip() {
        let mut f = base();
        // clips are 240f; a 300f dissolve cannot fit.
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(300) });
        let r = validate(&f);
        assert!(codes(&r).contains(&"E021"), "got {:?}", codes(&r));
    }

    #[test]
    fn accepts_transition_that_exactly_fits() {
        let mut f = base();
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve { frames: Frame(240) });
        let r = validate(&f);
        assert!(!codes(&r).contains(&"E021"), "got {:?}", codes(&r));
    }

    #[test]
    fn warns_when_intent_is_missing_but_does_not_block() {
        let mut f = base();
        f.tracks[0].clips[0].intent = None;
        let r = validate(&f);
        assert!(r.ok(), "a missing intent must not block a render");
        assert!(codes(&r).contains(&"W001"));
    }

    #[test]
    fn requires_a_video_track() {
        let mut f = base();
        // Audio-only film: there are tracks, but no picture. That is E004,
        // distinct from having no tracks at all (E003).
        f.tracks[0].kind = TrackKind::Audio;
        f.tracks[0].clips.clear();
        let r = validate(&f);
        assert!(codes(&r).contains(&"E004"), "got {:?}", codes(&r));
        assert!(!codes(&r).contains(&"E003"));
    }

    #[test]
    fn requires_at_least_one_track() {
        let mut f = base();
        f.tracks.clear();
        assert!(codes(&validate(&f)).contains(&"E003"));
    }

    #[test]
    fn caption_must_sit_on_a_caption_track() {
        let mut f = base();
        f.tracks[0].clips[0].caption = Some(CaptionBody {
            text: "hello".into(),
            style: None,
        });
        assert!(codes(&validate(&f)).contains(&"E010"));
    }

    #[test]
    fn issue_output_is_stable_across_runs() {
        let mut f = base();
        f.tracks[0].clips[1].at = Frame(120);
        f.tracks[0].clips[0].src_out = Frame(999_999);
        let a = validate(&f);
        let b = validate(&f);
        assert_eq!(a, b);
    }

    /// A hand-authored IR is only workable if the error names the field and
    /// offers a value that would satisfy it.
    #[test]
    fn an_out_of_range_out_point_offers_the_exact_frame_to_use() {
        let mut f = base();
        f.tracks[0].clips[0].src_out = Frame(999_999);
        let r = validate(&f);
        let i = r.issues.iter().find(|i| i.code == "E017").expect("E017");
        assert_eq!(i.field.as_deref(), Some("tracks[0].clips[0].src_out"));
        assert!(
            i.suggestion.as_deref().unwrap_or("").contains("1440"),
            "expected the asset's real length in the suggestion, got {:?}",
            i.suggestion
        );
    }

    #[test]
    fn a_misspelled_asset_id_suggests_the_right_one() {
        let mut f = base();
        f.tracks[0].clips[0].asset = "asst".into();
        let r = validate(&f);
        let i = r.issues.iter().find(|i| i.code == "E016").expect("E016");
        assert!(
            i.suggestion.as_deref().unwrap_or("").contains("asset `a`"),
            "got {:?}",
            i.suggestion
        );
    }

    #[test]
    fn an_overlap_suggests_the_first_free_frame() {
        let mut f = base();
        f.tracks[0].clips[1].at = Frame(120);
        let r = validate(&f);
        let i = r.issues.iter().find(|i| i.code == "E023").expect("E023");
        assert!(
            i.suggestion.as_deref().unwrap_or("").contains("at = 240"),
            "got {:?}",
            i.suggestion
        );
    }

    #[test]
    fn an_overlong_transition_suggests_the_maximum() {
        let mut f = base();
        f.tracks[0].clips[1].transition_in = Some(Transition::Dissolve {
            frames: Frame(9999),
        });
        let r = validate(&f);
        let i = r.issues.iter().find(|i| i.code == "E021").expect("E021");
        assert_eq!(i.suggestion.as_deref(), Some("240 frames"));
    }

    #[test]
    fn levenshtein_ranks_near_misses_first() {
        assert_eq!(levenshtein("a1", "a1"), 0);
        assert_eq!(levenshtein("a1", "a2"), 1);
        assert_eq!(levenshtein("", "abc"), 3);
        assert!(levenshtein("shot1", "shot2") < levenshtein("shot1", "audio"));
    }
}
