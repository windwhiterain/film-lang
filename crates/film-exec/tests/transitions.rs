//! Blending and transitions, and the one number that must never be wrong.
//!
//! # What is pinned here, and why each value is written out
//!
//! Every expected value in this file is derived on paper — from the published
//! blend-mode definitions, from the published sRGB constants, or from integer
//! frame arithmetic — and never read back out of the implementation. Where a
//! value needs more than a couple of lines to justify, the derivation is in the
//! comment beside it. The tolerances that appear (`TOL`, `1e-6`) are for `f32`
//! rounding inside the arithmetic, not slack in the formula: every expected value
//! is a literal, so a wrong formula cannot be satisfied by a wrong formula that
//! happens to be self-consistent.
//!
//! # The order this file cares about most
//!
//! | # | claim |
//! |---|---|
//! | 1 | 240 + 240 with a 24-frame dissolve is **456** frames, and the file holds 456 |
//! | 2 | 43 shots of 240 with 24-frame dissolves is `43*240 - 42*24` = **9312** |
//! | 3 | the weight is exactly 0, exactly 1, and a closed-form rational in between |
//! | 4 | a fade reaches **absolute** zero, which is what `black_frame` at `pix_th=0.001` asks |
//! | 5 | the compositor and the validator agree about the overlap, rather than each having their own idea |
//! | 6 | the working space is observable **through a transition**, in the pixels of a file |
//! | 7 | every blend mode matches its closed form at `a=0`, `a=1` and a middle alpha |
//!
//! # The silent failure this phase is closing
//!
//! The old renderer computed a dissolve's cost correctly in one process and
//! wrongly the moment it split a film into several, because each pass rendered its
//! own copy of the overlap: the 43-clip contest film came out **534 frames long**,
//! exit code 0, playable file, nothing said. One shape of that bug is arithmetic
//! and is pinned below; the other is structural — there is no seam to double
//! count — and it is pinned by asserting the *schedule*: the number of timeline
//! frames on which two layers are alive at once is exactly the declared overlap,
//! and the total is the sum of the clip lengths minus those frames.

mod support;

use std::path::{Path, PathBuf};

use film_exec::blend::{self, BlendMode, Join, JoinKind, Paint, Role};
use film_exec::plan::Working;
use film_exec::{EncodeSpec, ExecError, FrameLedger, Plan, Schedule, View};
use film_ir::{Clip, Film, Frame, TrackKind, Transition};
use film_render::colour::quantize_code;
use support::{
    clip, expect_error, film_one_asset, fps, make_solid, probe_frame_count, require_ffmpeg,
    run_ffmpeg_bytes, scratch, track,
};

/// For `f32` rounding inside an arithmetic step. Every expected value is a
/// literal; this is not permission for a formula to be approximately right.
const TOL: f32 = 1e-6;

fn fps24() -> film_ir::Fps {
    fps("24")
}

fn close(got: f32, want: f32, what: &str) {
    assert!(
        (got - want).abs() <= TOL,
        "{what}: got {got}, want {want} (difference {})",
        (got - want).abs()
    );
}

// ===========================================================================
// Fixtures
// ===========================================================================

/// Two clips of `len` frames joined by a `d`-frame transition.
///
/// The incoming clip starts `len - d` frames after the first, which is what E025
/// requires: a `d`-frame transition means the clips overlap by exactly `d`. Both
/// clips read their own stretch of one asset, so a source range that is wrong
/// shows up as the wrong picture rather than as a plausible blend.
///
/// The asset's declared length is set to cover both clips, because the IR states
/// it (E017 reads it) and a fixture whose clips read past it would be a film the
/// validator rejects for a reason that has nothing to do with transitions.
fn joined_pair(name: &str, len: i64, d: i64, kind: fn(i64) -> Transition) -> Film {
    let mut second = clip("c2", "a", len, 2 * len, len - d);
    second.transition_in = Some(kind(d));
    let mut film = film_one_asset(
        name,
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, len, 0), second],
        )],
    );
    film.assets[0].media.duration = 2.0 * len as f64 / 24.0;
    film
}

fn dissolve(d: i64) -> Transition {
    Transition::Dissolve { frames: Frame(d) }
}

fn fade_to_black(d: i64) -> Transition {
    Transition::FadeToBlack { frames: Frame(d) }
}

fn fade_from_black(d: i64) -> Transition {
    Transition::FadeFromBlack { frames: Frame(d) }
}

/// `shots` clips of `shot` frames, every join a `d`-frame dissolve.
///
/// Each clip advances the timeline by `shot - d` rather than by `shot`, so the
/// total comes out as `shots * shot - (shots - 1) * d` from the placement alone —
/// which is C8 as a statement about positions rather than about a subtraction
/// applied afterwards.
fn dissolve_chain(name: &str, shots: i64, shot: i64, d: i64) -> Film {
    let mut clips: Vec<Clip> = Vec::new();
    let mut at = 0;
    for i in 0..shots {
        let mut c = clip(&format!("c{i}"), "a", 0, shot, at);
        if i > 0 {
            c.transition_in = Some(dissolve(d));
        }
        clips.push(c);
        at += shot - d;
    }
    let mut film = film_one_asset(
        name,
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track("V1", TrackKind::Video, clips)],
    );
    film.assets[0].media.duration = shot as f64 / 24.0;
    film
}

/// A film whose two shots are solid black and solid white, joined by a `d`-frame
/// dissolve. The two endpoints are the only pair a working space can be caught
/// on, because `0` and `1` are the values both spaces fix and only the interior
/// can differ.
fn black_to_white(name: &str, len: i64, d: i64) -> (Film, PathBuf) {
    let dir = scratch(name);
    make_solid(&dir, "black.mkv", 2 * len as u32, "24", "black");
    make_solid(&dir, "white.mkv", 2 * len as u32, "24", "white");
    let mut film = joined_pair(name, len, d, dissolve);
    film.assets[0].path = "black.mkv".to_string();
    film.assets
        .push(support::asset("b", "white.mkv", fps24(), 64, 64));
    film.tracks[0].clips[1].asset = "b".to_string();
    (film, dir)
}

fn plan_of(film: &Film, working: Working) -> Plan {
    Plan::compile_with(film, film_exec::plan::SourceColour::default(), working)
        .expect("a film the validator accepts")
}

/// A lossless CPU output. The point of the read-back assertions is to measure
/// what the compositor produced, and a lossy codec would measure the codec.
fn lossless() -> EncodeSpec {
    let mut spec = EncodeSpec::new(64, 64, fps24());
    spec.video_codec = "ffv1".to_string();
    spec.container = "mkv".to_string();
    spec.crf = 0;
    spec
}

/// Render a film to a file and hand back the path and the report.
fn render_file(film: &Film, working: Working, dir: &Path, name: &str) -> (PathBuf, u64) {
    let plan = plan_of(film, working);
    let out = dir.join(name);
    let report = film_exec::render::render_to_file(
        &plan,
        dir,
        View::for_plan(&plan),
        plan.delivery_range(),
        &out,
        &lossless(),
        film_exec::DecodeConfig::default(),
    )
    .expect("the render completes");
    (out, report.frames)
}

/// The luma plane of every frame of a rendered file, as 8-bit codes.
///
/// The luma plane rather than RGB, and the reason is measured rather than
/// preferred. A `rgb24` read-back goes through ffmpeg's YUV->RGB converter,
/// which rounds by up to one code per channel: the same file that holds an exact
/// black and an exact white reads back as `[1, 0, 0]` and `[255, 254, 255]`.
/// Asserting against that would be asserting that a codec's rounding agrees with
/// this test. The Y plane has no matrix in it, so what it holds is what was
/// written, and the first `width * height` bytes of each frame are exactly the
/// luma of a `yuv420p` file upsampled to `yuv444p`.
///
/// The codes are in whatever swing the delivered file uses, and this crate's
/// default delivery is studio swing — so the file's black is 16 and its white is
/// 235, and 16 is exactly `0.0` in the full-range terms `blackdetect` measures
/// (SPEC: `pix_th = 0.001`). The assertions below are written against the film's
/// own darkest and brightest frames rather than against those constants, so they
/// state the claim — *the fade reaches the bottom of the range* — without taking
/// a position on which range is delivered.
fn file_luma(path: &Path, width: u32, height: u32) -> Vec<u8> {
    let raw = run_ffmpeg_bytes(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        &path.display().to_string(),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "yuv444p",
        "-",
    ]);
    let plane = width as usize * height as usize;
    let stride = plane * 3;
    assert_eq!(
        raw.len() % stride,
        0,
        "the dump is not a whole number of frames"
    );
    raw.chunks_exact(stride).map(|f| f[0]).collect()
}

/// The darkest luma code anywhere in the file.
fn darkest(luma: &[u8]) -> u8 {
    *luma.iter().min().expect("a file with frames")
}

/// The brightest.
fn brightest(luma: &[u8]) -> u8 {
    *luma.iter().max().expect("a file with frames")
}

// ===========================================================================
// 1. SPEC C8: a transition consumes time
// ===========================================================================

#[test]
fn a_twenty_four_frame_dissolve_between_two_240_frame_clips_is_456_frames() {
    // 240 + 240 - 24 = 456. Not 480. The 480 is the number you get by treating a
    // transition as costing no time, which is the miscount this whole module
    // exists to make impossible.
    let film = joined_pair("c8_pair", 240, 24, dissolve);
    let plan = plan_of(&film, Working::Linear);

    assert_eq!(
        plan.total_frames(),
        Frame(456),
        "the two clips overlap by exactly 24 frames"
    );
    assert_eq!(
        film.total_frames(),
        Frame(456),
        "and the IR's own length agrees, because the overlap is in the placement"
    );
    assert_eq!(
        plan.consumed_by_joins(),
        Frame(24),
        "sum of clip lengths minus the total is the overlap, counted once"
    );
    assert_eq!(
        FrameLedger::new(&plan, plan.delivery_range())
            .expect("the ledger")
            .count(),
        456,
        "and the render window is 456 frames wide"
    );

    // The overlap is in the placement, on both sides, and both sides say so.
    let c1 = plan.layer("c1").expect("c1");
    let c2 = plan.layer("c2").expect("c2");
    assert_eq!(
        (c1.at, c1.len, c1.end()),
        (Frame(0), Frame(240), Frame(240))
    );
    assert_eq!(
        (c2.at, c2.len, c2.end()),
        (Frame(216), Frame(240), Frame(456)),
        "c2 starts 24 frames before c1 ends, which is what a 24-frame dissolve means"
    );
    assert_eq!(
        c1.end().0 - c2.at.0,
        24,
        "overlap, computed from the two placements"
    );
    assert_eq!(
        c1.join_out,
        Some(Join::new(JoinKind::Dissolve, Frame(216), Frame(24)))
    );
    assert_eq!(
        c2.join_in,
        Some(Join::new(JoinKind::Dissolve, Frame(216), Frame(24)))
    );
    assert_eq!(
        plan.joins().len(),
        1,
        "one interval, not two: the two stored copies are the same join"
    );
}

#[test]
fn exactly_24_frames_of_the_film_carry_two_live_layers() {
    // The structural form of C8, and the one with more teeth than the arithmetic:
    // it is a statement about the *schedule*, so it fails if the compositor ever
    // stacks a transition (two layers alive for 48 frames), if it places the
    // incoming clip at the outgoing one's end (two layers alive for 0 frames), or
    // if it ever composites a layer that is not alive.
    let film = joined_pair("c8_live", 240, 24, dissolve);
    let plan = plan_of(&film, Working::Linear);
    let schedule = Schedule::new(&plan);

    let mut doubled: Vec<Frame> = Vec::new();
    for f in 0..plan.total.0 {
        let live = schedule.layers_at(Frame(f));
        assert!(
            live.len() <= 2,
            "frame {f} has {} live layers: {live:?}",
            live.len()
        );
        if live.len() == 2 {
            doubled.push(Frame(f));
        }
    }
    assert_eq!(
        doubled.first().copied(),
        Some(Frame(216)),
        "the two layers are both alive from the incoming clip's first frame"
    );
    assert_eq!(
        doubled.last().copied(),
        Some(Frame(239)),
        "and stop being so at the outgoing clip's last, 24 frames later"
    );
    assert_eq!(doubled.len(), 24, "the overlap, counted once");
    assert_ne!(
        plan.total_frames(),
        Frame(480),
        "480 is the number a stacked transition produces"
    );
}

#[test]
fn the_rendered_file_holds_456_frames_and_not_480() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    let dir = scratch("c8_render");
    make_solid(&dir, "src.mkv", 480, "24", "white");
    let film = joined_pair("c8_file", 240, 24, dissolve);
    let (out, frames) = render_file(&film, Working::Linear, &dir, "out.mkv");
    assert_eq!(frames, 456, "the render loop produced 456 frames");
    assert_eq!(
        probe_frame_count(&out),
        456,
        "and the file holds 456, so the count is not only in the report"
    );
}

// ===========================================================================
// 2. A chain of dissolves
// ===========================================================================

#[test]
fn a_chain_of_43_dissolves_is_43_times_240_minus_42_times_24() {
    // 43 * 240 = 10320. 42 joins * 24 = 1008. 10320 - 1008 = 9312.
    //
    // 10320 is the number the old renderer produced, and that is the whole shape
    // of the defect: it came out exactly as long as a film in which no transition
    // costs anything. Its arithmetic is `truth + sum(d over the seams it split)`,
    // because each pass rendered its own copy of the overlap — 534 frames of it on
    // the 43-clip contest film, one seam at a time, exit code 0, valid file.
    let film = dissolve_chain("chain43", 43, 240, 24);
    let plan = plan_of(&film, Working::Linear);

    assert_eq!(plan.layers.len(), 43);
    assert_eq!(plan.total_frames(), Frame(9312), "43*240 - 42*24");
    assert_ne!(
        plan.total_frames(),
        Frame(10320),
        "10320 is what a stacked transition gives, and what the old split renderer gave"
    );
    assert_eq!(
        plan.joins().len(),
        42,
        "43 clips have 42 joins between them"
    );
    assert_eq!(
        plan.consumed_by_joins(),
        Frame(42 * 24),
        "the overlap, summed once per join and not once per side"
    );
    assert_eq!(
        FrameLedger::new(&plan, plan.delivery_range())
            .expect("the ledger")
            .count(),
        9312
    );

    // The same number read off the placements rather than off a subtraction:
    // shot 42 starts at 42 * 216 and ends 240 frames later.
    let last = plan.layers.last().expect("the last shot");
    assert_eq!(last.at, Frame(42 * 216));
    assert_eq!(last.end(), Frame(42 * 216 + 240));
    assert_eq!(last.end(), Frame(9312));
}

#[test]
fn a_chain_paints_two_layers_at_once_on_exactly_1008_frames() {
    let film = dissolve_chain("chain_live", 43, 240, 24);
    let plan = plan_of(&film, Working::Linear);
    let schedule = Schedule::new(&plan);

    let mut doubled = 0usize;
    let mut trippled = 0usize;
    for f in 0..plan.total.0 {
        match schedule.layers_at(Frame(f)).len() {
            2 => doubled += 1,
            3 => trippled += 1,
            _ => {}
        }
    }
    assert_eq!(doubled, 42 * 24, "42 seams of 24 frames each");
    assert_eq!(
        trippled, 0,
        "no frame carries three live layers: the joins do not pile up"
    );
}

#[test]
fn a_three_shot_chain_renders_the_frame_count_the_arithmetic_claims() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    // 3 * 24 - 2 * 8 = 56. Small enough to render for real, and the chain shape is
    // where a per-seam error would show up twice.
    let dir = scratch("chain3");
    make_solid(&dir, "src.mkv", 24, "24", "white");
    let film = dissolve_chain("chain3", 3, 24, 8);
    let (out, frames) = render_file(&film, Working::Linear, &dir, "out.mkv");
    assert_eq!(frames, 56);
    assert_eq!(probe_frame_count(&out), 56);
    assert_ne!(frames, 72, "72 is three shots with the transitions stacked");
}

// ===========================================================================
// 3. The weight, at exact values
// ===========================================================================

#[test]
fn the_weight_spans_zero_to_one_across_the_overlap_and_is_uniform() {
    let join = Join::new(JoinKind::Dissolve, Frame(216), Frame(24));
    assert_eq!(
        join.weight(Frame(216)),
        0.0,
        "the first overlap frame is pure A"
    );
    assert_eq!(
        join.weight(Frame(239)),
        1.0,
        "the last overlap frame is pure B, so the join is continuous at both ends"
    );
    // 24 frames, 23 steps: the step is 1/23 and it is the same every time.
    for i in 0..23i64 {
        close(
            join.weight(Frame(216 + i)) - join.weight(Frame(216 + i + 1)),
            -1.0 / 23.0,
            &format!("step {i} to {}", i + 1),
        );
    }
    // and the whole progression, against the closed form i / (frames - 1)
    for i in 0..24i64 {
        close(
            join.weight(Frame(216 + i)),
            i as f32 / 23.0,
            &format!("weight at i={i}"),
        );
    }
    assert!(
        !join.covers(Frame(215)),
        "the frame before the join is not in it"
    );
    assert!(!join.covers(Frame(240)), "nor the frame after");
}

#[test]
fn an_odd_dissolve_has_a_midpoint_of_exactly_one_half() {
    // 25 frames, 24 steps, so frame 12 sits on 12/24 = 1/2 exactly. An even
    // dissolve cannot: 24 frames is 23 steps and neither of the two middle frames
    // is on 1/2. Both are pinned, because "the midpoint" is only a clean number
    // for one of them and a test that quietly picked only the clean one would be
    // hiding the other's answer.
    let odd = Join::new(JoinKind::Dissolve, Frame(25), Frame(25));
    assert_eq!(odd.weight(Frame(25 + 12)), 0.5, "12/24 is 1/2 exactly");

    let even = Join::new(JoinKind::Dissolve, Frame(216), Frame(24));
    assert_eq!(even.weight(Frame(216)), 0.0);
    assert_eq!(even.weight(Frame(239)), 1.0);
    // The two middle frames of a 24-frame dissolve: 11/23 and 12/23.
    close(even.weight(Frame(227)), 11.0 / 23.0, "frame 227");
    close(even.weight(Frame(228)), 12.0 / 23.0, "frame 228");
    assert_ne!(
        even.weight(Frame(228)),
        0.5,
        "which is the point: 24 is even, so there is no frame on 1/2"
    );
}

#[test]
fn a_one_frame_join_is_the_incoming_clip_and_a_zero_frame_join_is_a_cut() {
    let one = Join::new(JoinKind::Dissolve, Frame(10), Frame(1));
    assert_eq!(
        one.weight(Frame(10)),
        1.0,
        "one frame cannot be a ramp, and 0 would be a cut the IR did not ask for"
    );
    let none = Join::new(JoinKind::Dissolve, Frame(10), Frame(0));
    assert!(none.is_cut());
    assert_eq!(none.weight(Frame(10)), 1.0, "a cut is a hard join");
    assert!(!none.covers(Frame(10)), "and it occupies no frames at all");
}

#[test]
fn the_midpoint_of_a_black_to_white_dissolve_is_188_or_128_by_working_space() {
    // The working space, made observable. The two endpoints are 0 and 1, which
    // both spaces fix, so the *canvas* holds 0.5 either way. What differs is the
    // write boundary, and the two answers are 60 code values apart:
    //
    //   gamma_srgb: blending happens on the stored values, so the midpoint is
    //     0.5 * 0 + 0.5 * 1 = 0.5 exactly, which is 127.5 codes. `quantize_code`
    //     rounds half away from zero and 128 is the answer.
    //
    //   linear: blending happens on linear light, where the midpoint is still
    //     0.5 *linear*, and the difference is the write boundary:
    //       encode(0.5) = 1.055 * 0.5^(1/2.4) - 0.055
    //                   = 1.055 * 0.74915354 - 0.055
    //                   = 0.79035705 - 0.055 = 0.73535705
    //     which is 187.516 codes and rounds to 188.
    //
    // SPEC §3 names the darker one a structural defect and keeps it because
    // someone wants it. It is 60 codes darker in the middle of every dissolve.
    let half = Paint::new(BlendMode::Normal, 0.5);
    let black = 0.0f32;
    let white = 1.0f32;

    let gamma = blend::mix(Working::GammaSrgb, black, white, half);
    assert_eq!(
        gamma, 0.5,
        "the gamma-space midpoint is the stored midpoint"
    );
    assert_eq!(quantize_code(gamma * 255.0), 128);

    let linear = blend::mix(Working::Linear, black, white, half);
    close(
        linear,
        0.735_357,
        "linear-light midpoint of black and white",
    );
    assert_eq!(quantize_code(linear * 255.0), 188);

    assert_eq!(
        quantize_code(linear * 255.0) as i32 - quantize_code(gamma * 255.0) as i32,
        60,
        "the two modes disagree by 60 code values on the same two pixels"
    );
}

#[test]
fn a_dissolve_at_its_own_weight_is_the_stored_mix_of_the_two_sides() {
    // `blend::mix` is `WorkingSpace::mix` at Normal, asserted rather than assumed.
    // If it were a second notion of mixing, SPEC §3's claim that the two working
    // spaces differ only at the boundaries would stop being testable.
    for working in [Working::Linear, Working::GammaSrgb] {
        for alpha in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            for (under, over) in [(0.0, 1.0), (0.2, 0.9), (1.0, 0.0), (0.5, 0.5)] {
                let mine = blend::mix(working, under, over, Paint::new(BlendMode::Normal, alpha));
                let theirs = working.as_colour().mix(under, over, alpha);
                close(
                    mine,
                    theirs,
                    &format!("{working:?} mix({under}, {over}) at {alpha}"),
                );
            }
        }
    }
}

// ===========================================================================
// 4. A fade reaches absolute zero
// ===========================================================================

#[test]
fn a_fade_to_black_reaches_absolute_zero_and_not_merely_a_dark_frame() {
    // The `black_frame` gate asks whether the picture reached **zero**, at
    // `pix_th = 0.001` — a frame lifted by a single 8-bit code (1/255 = 0.0039)
    // already escapes it, and a fade that bottomed out at 0.4 would look fine and
    // fail. So the value has to be 0.0 and not "small".
    let d = 8i64;
    let len = 24i64;
    let film = joined_pair("fade_to", len, d, fade_to_black);
    let plan = plan_of(&film, Working::Linear);
    let c1 = plan.layer("c1").expect("c1");
    let c2 = plan.layer("c2").expect("c2");
    let at = c2.at;

    // The outgoing clip fades out over the overlap and the incoming one is not
    // shown until it is over, so the two ends of the overlap are the two halves
    // of a dip rather than a cross-dissolve through grey.
    let alphas: Vec<f32> = (0..d)
        .map(|i| blend::paint_at(c1, Frame(at.0 + i)).alpha)
        .collect();
    let want: Vec<f32> = (0..d).map(|i| 1.0 - i as f32 / (d - 1) as f32).collect();
    for (got, expect) in alphas.iter().zip(want.iter()) {
        close(*got, *expect, "outgoing alpha across the fade");
    }
    assert_eq!(
        *alphas.last().expect("the fade has frames"),
        0.0,
        "the last overlap frame is absolute zero, exactly"
    );
    for i in 0..d {
        assert!(
            blend::paint_at(c2, Frame(at.0 + i)).is_nothing(),
            "the incoming clip is not shown inside a fade to black (frame {i})"
        );
    }
    // And the frame after the overlap the incoming clip is fully there, which is
    // what makes the zero a *bottom* rather than a dead end.
    assert_eq!(blend::paint_at(c2, at).alpha, 0.0);
    assert_eq!(
        blend::paint_at(c2, c2.at.checked_add(Frame(d)).expect("no overflow")).alpha,
        1.0
    );
}

#[test]
fn a_fade_from_black_starts_at_absolute_zero() {
    let d = 8i64;
    let len = 24i64;
    let film = joined_pair("fade_from", len, d, fade_from_black);
    let plan = plan_of(&film, Working::Linear);
    let c1 = plan.layer("c1").expect("c1");
    let c2 = plan.layer("c2").expect("c2");
    let at = c2.at;

    assert_eq!(
        blend::paint_at(c2, at).alpha,
        0.0,
        "the first overlap frame is absolute zero, exactly"
    );
    for i in 0..d {
        close(
            blend::paint_at(c2, Frame(at.0 + i)).alpha,
            i as f32 / (d - 1) as f32,
            "incoming alpha across the fade",
        );
        assert!(
            blend::paint_at(c1, Frame(at.0 + i)).is_nothing(),
            "the outgoing clip is given up (frame {i})"
        );
    }
    assert_eq!(
        blend::paint_at(c2, c2.at.checked_add(Frame(d)).expect("no overflow")).alpha,
        1.0
    );
}

#[test]
fn an_alpha_of_zero_never_moves_the_canvas() {
    // The property the two fades above stand on. Bit-exact, for every mode and for
    // source values that are not in range: a fade that bottomed out at 0.4 rather
    // than 0.0 would pass every check except this one.
    for mode in all_modes() {
        for over in [Rgb(0.0, 0.0, 0.0), Rgb(1.0, 1.0, 1.0), Rgb(1.5, -0.5, 0.0)] {
            let got = blend::composite(
                Working::Linear,
                Rgb(0.25, 0.5, 0.75).into(),
                over.into(),
                Paint::new(mode, 0.0),
            );
            assert_eq!(
                got.r.to_bits(),
                0.25f32.to_bits(),
                "{mode:?} at alpha 0 must not move the canvas"
            );
            assert_eq!(got.g.to_bits(), 0.5f32.to_bits());
            assert_eq!(got.b.to_bits(), 0.75f32.to_bits());
        }
    }
}

#[test]
fn a_fade_to_black_renders_a_frame_that_is_the_bottom_of_the_range() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    // The end-to-end form: two white shots joined by an 8-frame fade to black.
    // Both shots are white, so the only thing that can make the last overlap
    // frame dark is the fade, and the file is lossless, so what the gate would
    // see is what is asserted here.
    let dir = scratch("fade_file");
    make_solid(&dir, "src.mkv", 48, "24", "white");
    let film = joined_pair("fade_file", 24, 8, fade_to_black);
    let (out, frames) = render_file(&film, Working::Linear, &dir, "out.mkv");
    assert_eq!(frames, 40, "24 + 24 - 8");
    let luma = file_luma(&out, 64, 64);
    assert_eq!(luma.len(), 40, "one luma code per frame");

    // c2 starts at 16, so the overlap is [16, 24) and frame 23 is its last frame.
    //
    // The claim is that the fade's bottom is the *bottom of the range*, not merely
    // a dark frame. A fade that stopped at 0.4 would still look like a fade and
    // would still be 40% of the swing above the floor, which is 88 codes here —
    // and `black_frame` asks for the floor. So the assertions are stated against
    // the film's own darkest and brightest frames:
    let black = darkest(&luma);
    let white = brightest(&luma);
    assert_eq!(
        luma[23], black,
        "the last frame of a fade to black is the darkest frame in the file"
    );
    assert_eq!(
        white as i32 - black as i32,
        219,
        "and the file uses the whole 219-code studio swing, so that bottom is the \
         bottom of the range rather than 40% of the way down it"
    );
    // The frame before the join is the top, so the fade traverses the whole range
    // and the bottom is the fade's doing rather than an empty film.
    assert_eq!(luma[15], white, "before the join");
    assert_eq!(luma[24], white, "the incoming clip cuts in at full");
    // Monotone, and never rising: a join whose two sides were both attenuated
    // would be a different shape, and the shape is what says "dip" rather than
    // "cross-fade".
    for i in 1..8 {
        assert!(
            luma[16 + i] < luma[15 + i],
            "the fade must darken: frame {} is not below frame {}",
            16 + i,
            15 + i
        );
    }
}

#[test]
fn a_fade_from_black_starts_at_the_bottom_of_the_range_too() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    // The same claim mirrored: the incoming clip ramps up from the floor, so the
    // *first* overlap frame is the dark one. Same ramp, read the other way.
    let dir = scratch("fade_from_file");
    make_solid(&dir, "src.mkv", 48, "24", "white");
    let film = joined_pair("fade_from_file", 24, 8, fade_from_black);
    let (out, frames) = render_file(&film, Working::Linear, &dir, "out.mkv");
    assert_eq!(frames, 40, "24 + 24 - 8");
    let luma = file_luma(&out, 64, 64);

    let black = darkest(&luma);
    let white = brightest(&luma);
    assert_eq!(
        luma[16], black,
        "the first overlap frame of a fade from black is the darkest frame in the file"
    );
    assert_eq!(luma[15], white, "before the join, the outgoing clip alone");
    assert_eq!(
        luma[23], white,
        "the last overlap frame is the incoming clip alone"
    );
    for i in 1..8 {
        assert!(
            luma[16 + i] > luma[15 + i],
            "the fade must brighten: frame {} is not above frame {}",
            16 + i,
            15 + i
        );
    }
}

// ===========================================================================
// 5. The compositor and the validator agree about the overlap
// ===========================================================================

#[test]
fn an_overlap_that_disagrees_with_the_declared_transition_is_refused() {
    // Three wrong placements and one right one. The rule behind E025 is stated
    // once, in film_ir, and `Plan::compile` asks for it rather than keeping its
    // own copy — so these are the validator's refusals, passed through, and the
    // compositor is not a second opinion that could be a different one.
    for (label, second_at) in [
        ("no overlap at all", 24i64),          // overlap 0, declared 24
        ("overlap shorter than declared", 18), // overlap 6, declared 24
        ("overlap longer than declared", 6),   // overlap 18, declared 24
    ] {
        let mut second = clip("c2", "a", 24, 48, second_at);
        second.transition_in = Some(dissolve(24));
        let film = film_one_asset(
            "e025",
            fps24(),
            64,
            64,
            "src.mkv",
            fps24(),
            vec![track(
                "V1",
                TrackKind::Video,
                vec![clip("c1", "a", 0, 24, 0), second],
            )],
        );
        let error = expect_error(Plan::compile(&film));
        assert!(
            matches!(error, ExecError::InvalidJoin { .. }),
            "{label}: got {error:?}"
        );
        let text = error.to_string();
        assert!(
            text.contains("E025"),
            "{label}: the refusal names the rule it shares with the validator: {text}"
        );
    }
}

#[test]
fn the_exact_overlap_compiles_and_the_two_sides_name_one_interval() {
    // The positive half of the previous test. The two copies of the join are
    // stored on two different layers, and they are the same interval — which is
    // the invariant that a frame's weight cannot depend on which side of it the
    // compositor happens to be reading.
    for d in [1i64, 2, 7, 24] {
        let len = 48i64;
        let film = joined_pair("agree", len, d, dissolve);
        let plan = plan_of(&film, Working::Linear);
        let c1 = plan.layer("c1").expect("c1");
        let c2 = plan.layer("c2").expect("c2");
        assert_eq!(
            c2.at,
            Frame(c1.end().0 - d),
            "the incoming clip starts d frames early"
        );
        assert_eq!(c1.join_out, c2.join_in, "one interval, stored twice, d={d}");
        assert_eq!(plan.joins().len(), 1);
        // The overlap region is the incoming clip's first d frames and the
        // outgoing clip's last d frames — the same frames, which is what lets a
        // frame's weight be answered by either side.
        for i in 0..d {
            let f = Frame(c2.at.0 + i);
            assert!(c1.join_out.expect("outgoing").covers(f), "d={d} frame {f}");
            assert!(c2.join_in.expect("incoming").covers(f), "d={d} frame {f}");
        }
    }
}

#[test]
fn a_transition_with_nothing_to_transition_from_is_refused() {
    // The case the validator does not check, because it pairs clips two at a time
    // and there is no previous clip to pair with: a transition on the *first* clip
    // of a track. Rendering it would dissolve a clip into the black behind it,
    // which is a film nobody asked for and nothing would say.
    let mut first = clip("c1", "a", 0, 48, 0);
    first.transition_in = Some(dissolve(24));
    let film = film_one_asset(
        "orphan",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track("V1", TrackKind::Video, vec![first])],
    );
    // The validator has nothing to complain about, which is the point: the
    // compositor's own check is what catches this one.
    assert!(
        film_ir::validate(&film).ok(),
        "E025 needs a pair and there is none"
    );
    let error = expect_error(Plan::compile(&film));
    assert!(
        matches!(error, ExecError::JoinWithoutPartner { .. }),
        "got {error:?}"
    );
    let text = error.to_string();
    assert!(text.contains("E025"), "{text}");
}

#[test]
fn the_films_in_this_file_are_films_the_validator_accepts() {
    // The other direction, and the reason the refusal above can be trusted: every
    // fixture here is accepted by `film_ir::validate`, so `Plan::compile`'s
    // consult of the validator is not refusing these films for some unrelated
    // reason that happens to have the same shape.
    for (name, film) in [
        ("c8_pair", joined_pair("c8_pair", 240, 24, dissolve)),
        ("chain43", dissolve_chain("chain43", 43, 240, 24)),
        ("fade_to", joined_pair("fade_to", 24, 8, fade_to_black)),
        (
            "fade_from",
            joined_pair("fade_from", 24, 8, fade_from_black),
        ),
        ("chain3", dissolve_chain("chain3", 3, 24, 8)),
    ] {
        let report = film_ir::validate(&film);
        assert!(
            report.ok(),
            "{name} should validate: {:?}",
            report
                .errors()
                .map(|i| format!("{}: {}", i.code, i.message))
                .collect::<Vec<_>>()
        );
    }
}

// ===========================================================================
// 6. The working space, through an actual transition
// ===========================================================================

#[test]
fn the_same_dissolve_renders_a_different_midpoint_in_each_working_space() {
    let Some(_ffmpeg) = require_ffmpeg() else {
        return;
    };
    // Black to white, 50 frames each, 25-frame dissolve: the overlap is
    // [25, 50) and its middle frame is 25 + 12, where the weight is 12/24 = 1/2
    // exactly. Total 50 + 50 - 25 = 75.
    let mut seen: Vec<(u8, u8, u8)> = Vec::new();

    for working in [Working::Linear, Working::GammaSrgb] {
        let (film, dir) = black_to_white(&format!("space_{}", working.name()), 50, 25);
        let (out, frames) = render_file(&film, working, &dir, "out.mkv");
        assert_eq!(frames, 75, "50 + 50 - 25");
        let luma = file_luma(&out, 64, 64);
        assert_eq!(luma.len(), 75);

        // The endpoints are fixed by both spaces, so they cannot tell them apart.
        // Both files are black to white, so each is its own floor and ceiling and
        // the two midpoints below are compared on the same scale.
        let black = darkest(&luma);
        let white = brightest(&luma);
        assert_eq!(
            luma[24], black,
            "frame 24 is before the join: the black shot"
        );
        assert_eq!(
            luma[49], white,
            "frame 49 is the last overlap: the white shot"
        );
        seen.push((black, white, luma[37]));
    }

    let (black_a, white_a, mid_a) = seen[0];
    let (black_b, white_b, mid_b) = seen[1];
    assert_eq!(
        (black_a, white_a),
        (black_b, white_b),
        "both files must span the same range, or the midpoints are not comparable"
    );
    assert!(
        mid_a > mid_b,
        "the linear dissolve's midpoint is the brighter of the two: {mid_a} against \
         {mid_b}. SPEC §3 names the gamma-space dissolve a structural defect and keeps \
         it because someone wants it, and this is what that costs in the delivered file."
    );
    assert!(
        mid_a as i32 - mid_b as i32 > 30,
        "and the difference has to be visible, not one code of rounding: {mid_a} vs {mid_b}"
    );

    // The exact codes, on film-exec's own write boundary rather than through the
    // encoder. The delivered file's codes are these re-ranged by the encoder's
    // 4:4:4 -> 4:2:0 step, which is ffmpeg's arithmetic and rounds by up to a code
    // either way, so the exact expectation belongs here and the observation above.
    let half = Paint::new(BlendMode::Normal, 0.5);
    let black_srgb = 0.0f32;
    let white_srgb = 1.0f32;
    assert_eq!(
        quantize_code(blend::mix(Working::Linear, black_srgb, white_srgb, half) * 255.0),
        188,
        "linear: encode(0.5) = 0.735357, which is 187.516 codes"
    );
    assert_eq!(
        quantize_code(blend::mix(Working::GammaSrgb, black_srgb, white_srgb, half) * 255.0),
        128,
        "gamma: 0.5 stored is 0.5, and 127.5 rounds away from zero"
    );
}

// ===========================================================================
// 7. Blend modes, against their closed forms
// ===========================================================================

/// Every mode, so a mode added later cannot be skipped by a table.
fn all_modes() -> [BlendMode; 15] {
    [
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
    ]
}

/// A 3-channel working-space colour, so the mode can be checked through the same
/// entry point the compositor uses rather than through a scalar alone.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rgb(f32, f32, f32);

impl From<Rgb> for film_render::colour::Rgb {
    fn from(v: Rgb) -> Self {
        film_render::colour::Rgb {
            r: v.0,
            g: v.1,
            b: v.2,
        }
    }
}

#[test]
fn every_blend_mode_matches_its_definition_at_two_sample_pairs() {
    // The published separable blend definitions, evaluated on paper at
    // (cb, cs) = (0.25, 0.75) and (0.6, 0.2). The derivations, so a reviewer can
    // check the literal without running anything:
    //
    //   (cb, cs) = (0.25, 0.75)
    //     normal      cs                              = 0.75
    //     multiply    cb*cs       0.25*0.75           = 0.1875
    //     screen      cb+cs-cb*cs 1 - 0.1875          = 0.8125
    //     overlay     hard_light(cs, cb) = hard_light(0.75, 0.25): its source is
    //                0.25, at or below 0.5, so the branch is multiply:
    //                  0.75 * (2 * 0.25)                = 0.375
    //     darken      min                             = 0.25
    //     lighten     max                             = 0.75
    //     color_dodge cb/(1-cs)   0.25/0.25           = 1.0
    //     color_burn  1 - min(1, (1-cb)/cs)
    //                                  1 - min(1, 1)   = 0
    //     hard_light  cs=0.75 > 0.5, so screen(cb, 2*cs-1)
    //                            screen(0.25, 0.5)     = 0.625
    //     soft_light  cs > 0.5, cb <= 0.25, so
    //                  d = ((16*cb - 12)*cb + 4)*cb
    //                      = ((4 - 12)*0.25 + 4)*0.25 = ((-2) + 4)*0.25 = 0.5
    //                  B = cb + (2*cs - 1)*(d - cb)
    //                      = 0.25 + 0.5*0.25        = 0.375
    //     difference  |cb - cs|                       = 0.5
    //     exclusion   cb+cs-2*cb*cs  1 - 0.375        = 0.625
    //     add         min(1, cb+cs)                   = 1.0
    //     subtract    max(0, cb+cs-1)                 = 0
    //     divide      min(1, cb/cs)   0.25/0.75       = 1/3
    //
    //   (cb, cs) = (0.6, 0.2)
    //     normal 0.2 | multiply 0.12 | screen 0.68 | darken 0.2 | lighten 0.6
    //     color_dodge 0.6/0.8 = 0.75 | color_burn 1 - min(1, 0.4/0.2) = 0
    //     hard_light  its source 0.2 <= 0.5, so cb*(2*cs) = 0.6*0.4 = 0.24
    //     overlay     hard_light(0.2, 0.6): its source is 0.6, above 0.5, so
    //                  screen(0.2, 2*0.6 - 1) = screen(0.2, 0.2) = 0.36
    //     soft_light  cs <= 0.5, so cb - (1-2cs)*cb*(1-cb)
    //                            = 0.6 - 0.6*0.6*0.4 = 0.6 - 0.144 = 0.456
    //     difference 0.4 | exclusion 0.8 - 0.24 = 0.56
    //     add 0.8 | subtract max(0, -0.2) = 0 | divide min(1, 3) = 1
    //
    // The two pairs are both needed, and the reason is the swap. `overlay` is
    // `hard_light` with the operands exchanged, so the *backdrop* picks overlay's
    // branch and the *source* picks hard-light's. At (0.6, 0.2) the two land on
    // opposite branches (0.36 against 0.24) and at (0.25, 0.75) they land on
    // opposite branches the other way round (0.375 against 0.625). One pair alone
    // would leave the swap untested, and a table that got it wrong would still
    // agree with itself.
    let first: [(BlendMode, f32); 15] = [
        (BlendMode::Normal, 0.75),
        (BlendMode::Multiply, 0.1875),
        (BlendMode::Screen, 0.8125),
        (BlendMode::Overlay, 0.375),
        (BlendMode::Darken, 0.25),
        (BlendMode::Lighten, 0.75),
        (BlendMode::ColorDodge, 1.0),
        (BlendMode::ColorBurn, 0.0),
        (BlendMode::HardLight, 0.625),
        (BlendMode::SoftLight, 0.375),
        (BlendMode::Difference, 0.5),
        (BlendMode::Exclusion, 0.625),
        (BlendMode::Add, 1.0),
        (BlendMode::Subtract, 0.0),
        (BlendMode::Divide, 1.0 / 3.0),
    ];
    let second: [(BlendMode, f32); 15] = [
        (BlendMode::Normal, 0.2),
        (BlendMode::Multiply, 0.12),
        (BlendMode::Screen, 0.68),
        (BlendMode::Overlay, 0.36),
        (BlendMode::Darken, 0.2),
        (BlendMode::Lighten, 0.6),
        (BlendMode::ColorDodge, 0.75),
        (BlendMode::ColorBurn, 0.0),
        (BlendMode::HardLight, 0.24),
        (BlendMode::SoftLight, 0.456),
        (BlendMode::Difference, 0.4),
        (BlendMode::Exclusion, 0.56),
        (BlendMode::Add, 0.8),
        (BlendMode::Subtract, 0.0),
        (BlendMode::Divide, 1.0),
    ];
    assert_eq!(
        first.len(),
        all_modes().len(),
        "a mode that is not in the table would not be checked at all"
    );

    for (cb, cs, label, table) in [
        (0.25f32, 0.75f32, "quarter/three-quarter", &first[..]),
        (0.6, 0.2, "0.6/0.2", &second[..]),
    ] {
        for (mode, want) in table.iter() {
            close(
                mode.separable(cb, cs),
                *want,
                &format!("{mode:?} separable({cb}, {cs}) at {label}"),
            );
            // alpha = 1 is the mode's own function: the layer replaces the canvas.
            let one = blend::composite(
                Working::Linear,
                Rgb(cb, cb, cb).into(),
                Rgb(cs, cs, cs).into(),
                Paint::new(*mode, 1.0),
            );
            close(one.r, *want, &format!("{mode:?} at alpha 1, {label}"));
        }
    }
}

#[test]
fn a_middle_alpha_composites_to_the_mean_of_the_backdrop_and_the_blend() {
    // alpha = 0.5 over an opaque backdrop is `(cb + B(cb,cs)) / 2` — the
    // specification's compositing formula with the backdrop's own alpha at 1, and
    // it is what a dissolve at weight 0.5 does. The literals are `(0.25 + B)/2`
    // and `(0.6 + B)/2` with the `B` from the previous test written out.
    let first: [(BlendMode, f32); 15] = [
        (BlendMode::Normal, 0.5),
        (BlendMode::Multiply, 0.21875), // (0.25 + 0.1875) / 2
        (BlendMode::Screen, 0.53125),   // (0.25 + 0.8125) / 2
        (BlendMode::Overlay, 0.3125),   // (0.25 + 0.375) / 2
        (BlendMode::Darken, 0.25),
        (BlendMode::Lighten, 0.5),
        (BlendMode::ColorDodge, 0.625),  // (0.25 + 1) / 2
        (BlendMode::ColorBurn, 0.125),   // (0.25 + 0) / 2
        (BlendMode::HardLight, 0.4375),  // (0.25 + 0.625) / 2
        (BlendMode::SoftLight, 0.3125),  // (0.25 + 0.375) / 2
        (BlendMode::Difference, 0.375),  // (0.25 + 0.5) / 2
        (BlendMode::Exclusion, 0.4375),  // (0.25 + 0.625) / 2
        (BlendMode::Add, 0.625),         // (0.25 + 1) / 2
        (BlendMode::Subtract, 0.125),    // (0.25 + 0) / 2
        (BlendMode::Divide, 7.0 / 24.0), // (0.25 + 1/3) / 2
    ];
    let second: [(BlendMode, f32); 15] = [
        (BlendMode::Normal, 0.4),    // (0.6 + 0.2) / 2
        (BlendMode::Multiply, 0.36), // (0.6 + 0.12) / 2
        (BlendMode::Screen, 0.64),   // (0.6 + 0.68) / 2
        (BlendMode::Overlay, 0.48),  // (0.6 + 0.36) / 2
        (BlendMode::Darken, 0.4),
        (BlendMode::Lighten, 0.6),
        (BlendMode::ColorDodge, 0.675), // (0.6 + 0.75) / 2
        (BlendMode::ColorBurn, 0.3),    // (0.6 + 0) / 2
        (BlendMode::HardLight, 0.42),   // (0.6 + 0.24) / 2
        (BlendMode::SoftLight, 0.528),  // (0.6 + 0.456) / 2
        (BlendMode::Difference, 0.5),   // (0.6 + 0.4) / 2
        (BlendMode::Exclusion, 0.58),   // (0.6 + 0.56) / 2
        (BlendMode::Add, 0.7),          // (0.6 + 0.8) / 2
        (BlendMode::Subtract, 0.3),     // (0.6 + 0) / 2
        (BlendMode::Divide, 0.8),       // (0.6 + 1) / 2
    ];

    for (cb, cs, label, table) in [
        (0.25f32, 0.75f32, "quarter/three-quarter", &first[..]),
        (0.6, 0.2, "0.6/0.2", &second[..]),
    ] {
        for (mode, want) in table.iter() {
            let got = blend::composite(
                Working::Linear,
                Rgb(cb, cb, cb).into(),
                Rgb(cs, cs, cs).into(),
                Paint::new(*mode, 0.5),
            );
            close(got.r, *want, &format!("{mode:?} at alpha 0.5, {label}"));
        }
    }
}

#[test]
fn a_saturating_mode_saturates_and_a_dividing_by_black_is_defined() {
    // The two branches that are decisions rather than arithmetic. Both exist
    // because "what does add of white and white do" and "what does divide by
    // black do" are questions the implementation has to answer, and an
    // implementation that answers them differently from everyone else is a
    // different film.
    assert_eq!(BlendMode::Add.separable(0.8, 0.5), 1.0, "min(1, 1.3)");
    close(
        BlendMode::Add.separable(0.3, 0.4),
        0.7,
        "0.3 + 0.4 is inside the range",
    );
    assert_eq!(BlendMode::Subtract.separable(0.3, 0.4), 0.0, "max(0, -0.3)");
    assert_eq!(BlendMode::Divide.separable(0.6, 0.2), 1.0, "min(1, 3)");
    assert_eq!(
        BlendMode::Divide.separable(0.6, 0.0),
        1.0,
        "dividing by black is defined as white, not left to the machine"
    );
    assert_eq!(
        BlendMode::ColorDodge.separable(0.0, 0.5),
        0.0,
        "black stays black"
    );
    assert_eq!(
        BlendMode::ColorDodge.separable(0.5, 1.0),
        1.0,
        "dodge by white is white"
    );
    assert_eq!(
        BlendMode::ColorBurn.separable(1.0, 0.5),
        1.0,
        "white stays white"
    );
    assert_eq!(
        BlendMode::ColorBurn.separable(0.5, 0.0),
        0.0,
        "burn by black is black"
    );
}

#[test]
fn a_dissolve_is_a_normal_blend_at_its_weight_and_nothing_else() {
    // The two ways of expressing a cross-fade, in this crate and in a caller that
    // holds stored samples, must agree. If they did not, "how much of the incoming
    // clip is here" would have two answers and a transition would depend on which
    // one the render loop happened to call.
    for (under, over, alpha) in [
        (0.0f32, 1.0f32, 0.5f32),
        (0.2, 0.9, 1.0 / 3.0),
        (1.0, 0.0, 0.75),
        (0.5, 0.5, 0.125),
    ] {
        for working in [Working::Linear, Working::GammaSrgb] {
            let under_rgb: film_render::colour::Rgb = Rgb(under, under, under).into();
            let over_rgb: film_render::colour::Rgb = Rgb(over, over, over).into();
            let via_mode = blend::composite(
                working,
                under_rgb,
                over_rgb,
                Paint::new(BlendMode::Normal, alpha),
            );
            let via_join = JoinKind::Dissolve.sides(alpha).0;
            let direct = blend::composite(
                working,
                under_rgb,
                over_rgb,
                Paint::new(via_join.mode, via_join.alpha),
            );
            assert_eq!(via_mode, direct, "the join's own paint, {working:?}");
        }
    }
}

// ===========================================================================
// The join, as the render loop sees it
// ===========================================================================

#[test]
fn a_layer_answers_how_much_of_it_there_is_without_looking_for_a_partner() {
    let film = joined_pair("roles", 48, 8, dissolve);
    let plan = plan_of(&film, Working::Linear);
    let c1 = plan.layer("c1").expect("c1");
    let c2 = plan.layer("c2").expect("c2");
    assert_eq!(c2.at, Frame(40));

    // Before the join both are opaque and neither has a role.
    assert_eq!(blend::paint_at(c1, Frame(0)).alpha, 1.0);
    assert_eq!(blend::contribution(c1, Frame(0)).role, None);

    // Inside it: c1 is the outgoing side and stays opaque, c2 ramps up.
    for i in 0..8i64 {
        let f = Frame(40 + i);
        assert_eq!(
            blend::contribution(c1, f).role,
            Some(Role::Outgoing),
            "frame {f}"
        );
        assert_eq!(
            blend::contribution(c2, f).role,
            Some(Role::Incoming),
            "frame {f}"
        );
        close(
            blend::paint_at(c2, f).alpha,
            i as f32 / 7.0,
            "incoming weight",
        );
    }

    // After it: the outgoing clip is gone and the incoming one is its own layer.
    assert_eq!(blend::paint_at(c2, Frame(48)).alpha, 1.0);
    assert_eq!(blend::contribution(c2, Frame(48)).role, None);
    assert_eq!(blend::contribution(c1, Frame(48)).role, None);
}

#[test]
fn the_join_is_in_the_plan_json_because_an_agent_audits_the_plan() {
    let film = joined_pair("json", 48, 8, dissolve);
    let plan = plan_of(&film, Working::Linear);
    let json = serde_json::to_string(&plan).expect("a plan is serialisable");
    assert!(json.contains("\"kind\":\"dissolve\""), "{json}");
    assert!(json.contains("\"frames\":8"), "{json}");
    assert!(json.contains("\"opacity\":1.0"), "{json}");
    assert!(json.contains("\"blend\":\"normal\""), "{json}");

    let back: Plan = serde_json::from_str(&json).expect("and deserialisable");
    assert_eq!(back, plan);
    // And the read-back plan renders the same decision, which is the point of
    // holding the transition in a closed enum: there is no spelling of a join
    // that this compositor cannot answer.
    assert_eq!(back.joins(), plan.joins());
}

// ===========================================================================
// A hard cut, which is the absence of a join
// ===========================================================================

#[test]
fn a_hard_cut_consumes_no_frames_and_blends_nothing() {
    let film = film_one_asset(
        "cut",
        fps24(),
        64,
        64,
        "src.mkv",
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0), {
                let mut c = clip("c2", "a", 24, 48, 24);
                c.transition_in = Some(Transition::Cut);
                c
            }],
        )],
    );
    let plan = plan_of(&film, Working::Linear);
    assert_eq!(
        plan.total_frames(),
        Frame(48),
        "48 + 24 - 0: a cut costs nothing"
    );
    assert_eq!(plan.consumed_by_joins(), Frame(0));
    assert!(plan.joins().is_empty(), "a cut is the absence of a join");
    for layer in &plan.layers {
        assert!(layer.join_in.is_none() && layer.join_out.is_none());
        for f in 0..plan.total.0 {
            assert_eq!(
                blend::paint_at(layer, Frame(f)).alpha,
                1.0,
                "`transition_in: cut` must not become a one-frame blend"
            );
        }
    }
    // And no frame of it carries two live layers.
    let schedule = Schedule::new(&plan);
    assert!(
        (0..48).all(|f| schedule.layers_at(Frame(f)).len() == 1),
        "a hard cut has no overlap"
    );
}
