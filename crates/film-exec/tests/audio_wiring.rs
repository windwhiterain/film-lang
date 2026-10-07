//! Audio wiring: a [`Plan`]'s beds, resolved into a window of samples.
//!
//! The test that matters here is
//! [`a_range_mixdown_aligns_to_the_windows_origin_not_to_timeline_zero`].
//! It is the bug the old quality gates had, in the other direction: a range
//! render that counts from zero puts everything at a plausible-looking and
//! entirely wrong instant, and nothing reports it because every number in the
//! pipeline is individually real.
//!
//! The rest pin the two properties the mix depends on. **A bed's gain must not
//! depend on how many other beds are active** — the old `amix` divided by the
//! number of inputs currently carrying signal and produced a measured +37.9 dB
//! level ramp across a 258 s film — and **a mixdown is exactly its window**,
//! because a mix shorter than its picture drifts away from it by exactly the
//! difference.

mod support;

use std::path::Path;

use film_exec::audio::{AudioFormat, mixdown, samples_for_frames};
use film_exec::{ExecError, Plan, View};
use film_ir::{Clip, Filter, Fps, Frame, TrackKind};
use support::{clip, expect_error, fps, scratch, track};

fn fps24() -> Fps {
    fps("24")
}

const RATE: u32 = 48_000;

fn format() -> AudioFormat {
    AudioFormat::new(RATE, 2)
}

/// A film with a solid-colour video track and `clips` on an audio track.
fn film_with_audio(dir: &Path, clips: Vec<Clip>) -> Plan {
    let mut film = support::film_one_asset(
        "audio",
        fps24(),
        64,
        64,
        &dir.join("src.mkv").display().to_string(),
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("v1", "a", 0, 48, 0)],
        )],
    );
    film.assets[0].media.has_audio = Some(true);
    film.tracks.push(track("A1", TrackKind::Audio, clips));
    Plan::compile(&film).expect("a film with an audio track compiles")
}

// ------------------------------------------------------- the plan's beds

#[test]
fn an_audio_track_becomes_beds_rather_than_a_note_saying_it_was_ignored() {
    let dir = scratch("bed-plan");
    let plan = film_with_audio(
        &dir,
        vec![clip("a1", "a", 0, 24, 0), clip("a2", "a", 0, 24, 24)],
    );

    assert_eq!(plan.beds.len(), 2, "every audio clip contributes a bed");
    assert_eq!(plan.beds[0].clip_id, "a1");
    assert_eq!(plan.beds[1].at, Frame(24));
    assert_eq!(plan.beds[0].len, Frame(24));
    assert!(
        !plan.notes.iter().any(|n| n.contains("is not mixed")),
        "the old refusal is gone: {notes:?}",
        notes = plan.notes
    );
}

#[test]
fn a_muted_audio_track_contributes_no_bed_and_says_so_by_omission() {
    // A muted track is dropped at the top of the compiler, for every kind, and
    // the plan is a *value*: a bed that is not in `beds` cannot be mixed. That
    // is stronger than a note, because a note can be ignored and a missing
    // element cannot be read as present.
    let dir = scratch("bed-muted");
    let mut film = support::film_one_asset(
        "muted",
        fps24(),
        64,
        64,
        &dir.join("src.mkv").display().to_string(),
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("v1", "a", 0, 48, 0)],
        )],
    );
    film.assets[0].media.has_audio = Some(true);
    let mut a = track("A1", TrackKind::Audio, vec![clip("a1", "a", 0, 24, 0)]);
    a.muted = true;
    film.tracks.push(a);

    let plan = Plan::compile(&film).expect("compiles");
    assert!(
        plan.beds.is_empty(),
        "a muted track is not mixed: {:?}",
        plan.beds
    );
}

#[test]
fn a_volume_filter_becomes_the_beds_gain_in_decibels() {
    // The IR's `Volume` is a constant, so the bed's curve is a one-key curve at
    // that constant. It is held in decibels and converted on read, which is what
    // makes a *fade* expressible in the same field later.
    let dir = scratch("bed-volume");
    let mut c = clip("a1", "a", 0, 24, 0);
    c.filters.push(Filter::Volume { gain_db: -6.0 });
    let plan = film_with_audio(&dir, vec![c]);

    let bed = &plan.beds[0];
    assert_eq!(bed.gain_db.keys.len(), 1, "a constant is one key");
    assert_eq!(bed.gain_db.keys[0].value, -6.0);
    let mut gain = film_exec::audio::GainCurve::from_decibels(bed.gain_db.clone());
    assert!(
        (gain.at(Frame(0)) - 10f64.powf(-6.0 / 20.0)).abs() < 1e-12,
        "-6 dB is 0.501 amplitude, not 0.501 dB"
    );
}

#[test]
fn a_fade_and_a_volume_are_one_curve_rather_than_two_filters() {
    // The thing the old renderer could not express at all: `volume` took a
    // constant and `afade` took a pair of durations, so a clip could be faded
    // *or* attenuated but never both. Here they are one curve, and the fade's
    // endpoints are exact.
    let dir = scratch("bed-fade");
    let mut c = clip("a1", "a", 0, 48, 0);
    c.filters.push(Filter::Volume { gain_db: -6.0 });
    c.filters.push(Filter::AudioFade {
        in_secs: Some(0.5),
        out_secs: Some(0.5),
    });
    let plan = film_with_audio(&dir, vec![c]);
    let bed = &plan.beds[0];

    // 48 frames at 24 fps, half a second is 12 frames: silence at 0, the clip's
    // own level from 12 to 36, silence again at 48.
    let pairs: Vec<(i64, f64)> = bed.gain_db.keys.iter().map(|k| (k.at.0, k.value)).collect();
    assert_eq!(
        pairs,
        vec![(0, -200.0), (12, -6.0), (36, -6.0), (48, -200.0)],
        "a fade's endpoints are silence and the clip's own level, in that order"
    );

    // And the interpolation between them really is in decibels: halfway through
    // the fade-in the gain is between 1e-10 and 0.501, not between 0.0 and 0.501
    // on a linear amplitude scale.
    let mut gain = film_exec::audio::GainCurve::from_decibels(bed.gain_db.clone());
    let half = gain.at(Frame(6));
    assert!(
        half > 0.0 && half < 0.501,
        "halfway up a -6 dB fade is between silence and full level, got {half}"
    );
}

#[test]
fn a_fade_longer_than_its_clip_is_clamped_rather_than_running_past_the_programme() {
    // ffmpeg's `afade` simply never completed when it was longer than the clip.
    // Clamping reproduces that without handing ffmpeg a filter — and the curve's
    // last key is the clip's last frame, never a frame past it, because a key
    // past the end is a value the mix would place outside the window.
    let dir = scratch("bed-fade-long");
    let mut c = clip("a1", "a", 0, 24, 0);
    c.filters.push(Filter::AudioFade {
        in_secs: Some(10.0),
        out_secs: None,
    });
    let plan = film_with_audio(&dir, vec![c]);
    let last = plan.beds[0].gain_db.keys.last().expect("a last key");
    assert!(
        last.at.0 <= 24,
        "no key past the clip's last frame: {:?}",
        plan.beds[0].gain_db.keys
    );
}

#[test]
fn an_audio_filter_on_a_video_clip_is_refused_rather_than_dropped() {
    // The filter is implemented, on every clip that has audio. A video-track
    // clip has no bed for it to act on, and compiling anyway would produce a
    // file whose audio ignores what the document asked for — the silent
    // degradation SPEC lists among the old renderer's defects.
    let dir = scratch("filter-without-audio");
    let mut v = clip("v1", "a", 0, 48, 0);
    v.filters.push(Filter::Volume { gain_db: -6.0 });
    let mut film = support::film_one_asset(
        "noaudio",
        fps24(),
        64,
        64,
        &dir.join("src.mkv").display().to_string(),
        fps24(),
        vec![track("V1", TrackKind::Video, vec![v])],
    );
    film.assets[0].media.has_audio = Some(true);

    let err = expect_error(Plan::compile(&film));
    match &err {
        ExecError::AudioFilterWithoutAudio { clip, track, .. } => {
            assert_eq!(clip, "v1");
            assert_eq!(track, "V1");
        }
        other => panic!("expected AudioFilterWithoutAudio, got {other:?}"),
    }
    assert!(
        !err.to_string().contains("not implemented"),
        "the filter IS implemented; the document is wrong: {err}"
    );
}

// ------------------------------------------------ the origin, with teeth

#[test]
fn a_range_mixdown_aligns_to_the_windows_origin_not_to_timeline_zero() {
    // **The bug the old gates had.** A bed at timeline frame 100, in a render of
    // [50, 150), belongs at the window's frame 0 — sample `samples_for_frames(0)`
    // — and not at `samples_for_frames(100)`, which would put it 50 frames late.
    //
    // The measurement is on *energy placement*, not on a report field: the bed's
    // audio is a click at a known frame, and the test reads the sample index the
    // click actually lands on.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = scratch("mixdown-origin");
    // A click every 12 frames, so the position of the first click is a fact
    // about the placement rather than about the content.
    make_click_track(&dir, 120, 12);

    let plan = film_with_audio(&dir, vec![clip("a1", "a", 0, 120, 0)]);
    assert_eq!(plan.total, Frame(120));

    // The whole film: the click at timeline frame 60 is at sample 60/24 s.
    let whole = mixdown::mixdown(&plan, Frame(0)..Frame(120), format(), &dir, None)
        .expect("a full mixdown");
    let full_clicks = click_frames(&whole.samples);
    assert_eq!(
        full_clicks,
        vec![0, 12, 24, 36, 48, 60, 72, 84, 96, 108],
        "sanity: the clicks are where the clip put them"
    );

    // The same film, windowed to [50, 120).
    let window = mixdown::mixdown(&plan, Frame(50)..Frame(120), format(), &dir, None)
        .expect("a windowed mixdown");
    assert_eq!(
        window.origin,
        Frame(50),
        "the origin is published, not inferred"
    );
    let window_clicks = click_frames(&window.samples);
    assert_eq!(
        window_clicks,
        vec![10, 22, 34, 46, 58],
        "timeline frame 60 is window frame 10. Reading it as timeline 60 would \
         put it at 60, ten frames late -- exactly the old gate's error"
    );
}

#[test]
fn a_range_mixdown_is_exactly_its_window_and_not_the_whole_film() {
    // A mix shorter than its picture drifts away from it by exactly the
    // difference, and a mix longer than its picture runs on under a frozen last
    // frame. Both are silent, so both are pinned here.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = scratch("mixdown-length");
    make_click_track(&dir, 120, 120);

    let plan = film_with_audio(&dir, vec![clip("a1", "a", 0, 120, 0)]);
    let window = mixdown::mixdown(&plan, Frame(37)..Frame(100), format(), &dir, None)
        .expect("a windowed mixdown");

    let wanted = samples_for_frames(63, fps24(), RATE) as usize;
    assert_eq!(
        window.samples.frames(),
        wanted,
        "63 frames at 24 fps / 48 kHz is 63 * 2000 samples"
    );
    assert_eq!(window.origin, Frame(37));
}

#[test]
fn a_bed_outside_the_window_is_not_decoded_at_all() {
    // The pull-based promise, on the audio side: a preview of `[a, b)` costs the
    // audio of `[a, b)`. A bed that misses the window contributes nothing, so
    // `beds` in the report counts only what was heard.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = scratch("mixdown-outside");
    make_click_track(&dir, 120, 120);

    // Two beds: one early, one late, with a window that reaches only the second.
    let plan = film_with_audio(
        &dir,
        vec![clip("a1", "a", 0, 40, 0), clip("a2", "a", 0, 40, 80)],
    );
    let window = mixdown::mixdown(&plan, Frame(60)..Frame(120), format(), &dir, None)
        .expect("a windowed mixdown");
    assert_eq!(
        window.report.beds, 1,
        "the bed at frame 0 is outside [60, 120) and must not be mixed"
    );
}

#[test]
fn two_beds_at_the_same_instant_are_summed_and_not_averaged() {
    // **The +37.9 dB ramp's own mechanism.** `amix normalize=1` divides by the
    // number of inputs currently carrying signal; summing does not. Two
    // identical beds must come out at twice the amplitude of one, which is the
    // only way "adding a third bed cannot change what the first two sound like"
    // is a fact rather than a hope.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = scratch("mixdown-sum");
    make_click_track(&dir, 24, 24);

    let one = film_with_audio(&dir, vec![clip("a1", "a", 0, 24, 0)]);
    let two = film_with_audio(
        &dir,
        vec![clip("a1", "a", 0, 24, 0), clip("a2", "a", 0, 24, 0)],
    );
    let one_mix =
        mixdown::mixdown(&one, Frame(0)..Frame(24), format(), &dir, None).expect("one bed");
    let two_mix =
        mixdown::mixdown(&two, Frame(0)..Frame(24), format(), &dir, None).expect("two beds");

    let ratio = two_mix.samples.peak() / one_mix.samples.peak();
    assert!(
        (ratio - 2.0).abs() < 0.05,
        "two identical beds sum to twice the amplitude, got {ratio:.3} -- an \
         average would give 1.0 and a normalising mix a ratio that moves with \
         how many beds are active"
    );
}

#[test]
fn a_gain_on_a_bed_scales_the_mix_and_not_the_report() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = scratch("mixdown-gain");
    make_click_track(&dir, 24, 24);

    let mut loud = clip("a1", "a", 0, 24, 0);
    loud.filters.push(Filter::Volume { gain_db: -20.0 });
    let plain = film_with_audio(&dir, vec![clip("a1", "a", 0, 24, 0)]);
    let quiet = film_with_audio(&dir, vec![loud]);

    let a = mixdown::mixdown(&plain, Frame(0)..Frame(24), format(), &dir, None).expect("plain");
    let b = mixdown::mixdown(&quiet, Frame(0)..Frame(24), format(), &dir, None).expect("quiet");
    let ratio = b.samples.peak() / a.samples.peak();
    assert!(
        (ratio - 0.1).abs() < 0.01,
        "-20 dB is a tenth of the amplitude, got {ratio:.4}"
    );
}

#[test]
fn a_silent_film_normalises_to_nothing_rather_than_to_nan() {
    // `loudnorm` on a wholly silent film computes `10*log10(0/0)`, emits NaN, and
    // the encoder then refuses the stream with `Input contains (near) NaN`.
    let dir = scratch("mixdown-silence");
    make_silent_track(&dir, 24);

    let plan = film_with_audio(&dir, vec![clip("a1", "a", 0, 24, 0)]);
    let mix = mixdown::mixdown(&plan, Frame(0)..Frame(24), format(), &dir, Some(-14.0))
        .expect("silence is a value, not a failure");
    assert!(
        mix.samples.data().iter().all(|v| v.is_finite()),
        "no NaN may reach the encoder"
    );
    assert_eq!(
        mix.loudness, None,
        "silence measures as no loudness, not -inf"
    );
}

#[test]
fn a_speed_curved_bed_is_refused_rather_than_played_unchanged() {
    // The one thing the mixer does not do. `stretch` takes a single rate, and a
    // speed curve is a rate that moves per frame. Substituting 1.0 would put the
    // clip's *original* audio under a time-compressed picture: the whole bed is
    // the wrong length and the film drifts for the rest of its length, with
    // nothing reporting it. `SpeedSpec::from_clip` folds a constant curve to a
    // constant first, so the refusal is narrow.
    //
    // The source is a **real file**. The first version of this test pointed at a
    // path that did not exist, so `expect_error` was satisfied by the decode
    // failure and the assertion on the message passed for the wrong reason --
    // turning the refusal into a silent 1.0 did not make the test fail. Assert
    // on the *variant*, not on the presence of an error.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = scratch("mixdown-speed-curve");
    make_click_track(&dir, 24, 120);

    let mut c = clip("a1", "a", 0, 24, 0);
    c.speed_curve = Some(film_ir::Speed {
        curve: film_ir::Curve {
            timebase: film_ir::Timebase::Timeline,
            interp: film_ir::Interp::Linear,
            keys: vec![
                film_ir::KeyValue {
                    at: Frame(0),
                    value: 1.0,
                },
                film_ir::KeyValue {
                    at: Frame(23),
                    value: 2.0,
                },
            ],
        },
    });
    let ramped = film_with_audio(&dir, vec![c]);
    assert!(
        matches!(ramped.beds[0].speed, film_exec::plan::SpeedSpec::Curve(_)),
        "a genuinely varying curve is not folded to a constant"
    );

    // A constant clip off the same source mixes fine, so the file is readable and
    // the decode is not what refuses.
    let plain = film_with_audio(&dir, vec![clip("a1", "a", 0, 24, 0)]);
    mixdown::mixdown(&plain, Frame(0)..Frame(24), format(), &dir, None)
        .expect("the same source mixes when the speed is constant");

    let err = expect_error(mixdown::mixdown(
        &ramped,
        Frame(0)..Frame(24),
        format(),
        &dir,
        None,
    ));
    match &err {
        ExecError::Unimplemented { what, detail, .. } => {
            assert!(
                what.contains("speed varies"),
                "the refusal must name the thing it cannot do: {what}"
            );
            assert!(detail.contains("a1"), "and the clip: {detail}");
        }
        other => panic!(
            "expected the speed-curve refusal, got {other:?} -- a decode or mix \
             failure here means the test is passing for the wrong reason"
        ),
    }
}

#[test]
fn a_mixdown_reaches_the_output_file_and_the_report_agrees_with_it() {
    // The wiring, end to end: a file with a real audio stream, whose duration is
    // the window's and not the film's.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = scratch("mixdown-file");
    make_source_with_audio(&dir, 120);
    make_click_track(&dir, 120, 12);

    let mut film = support::film_one_asset(
        "withsound",
        fps24(),
        64,
        64,
        &dir.join("src.mkv").display().to_string(),
        fps24(),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("v1", "a", 0, 120, 0)],
        )],
    );
    film.assets[0].media.has_audio = Some(true);
    film.tracks.push(track(
        "A1",
        TrackKind::Audio,
        vec![clip("a1", "a", 0, 120, 0)],
    ));
    let plan = Plan::compile(&film).expect("compiles");

    let out = dir.join("out.mkv");
    let mut spec = film_exec::encode::EncodeSpec::new(64, 64, fps24());
    spec.video_codec = "ffv1".into();
    spec.container = "mkv".into();
    spec.crf = 0;

    let report = film_exec::render::render_to_file(
        &plan,
        &dir,
        View::delivery((64, 64)),
        Frame(0)..Frame(120),
        &out,
        &spec,
        film_exec::DecodeConfig::default(),
    )
    .expect("a film with audio renders");

    let audio = report.audio.expect("the report must carry the mixdown");
    assert_eq!(audio.origin, 0);
    assert_eq!(audio.beds, 1);
    assert_eq!(
        audio.samples as i64,
        samples_for_frames(120, fps24(), RATE),
        "120 frames of samples, not 120 frames of pictures"
    );
    assert_eq!(has_audio_stream(&out), true, "the file carries audio");
}

// ------------------------------------------------------------- fixtures

/// A video track with a short tone, so a film with audio can be rendered.
fn make_source_with_audio(dir: &Path, frames: u32) {
    support::run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=blue:s=64x64:r=24:d={}", frames as f64 / 24.0),
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency=440:r=48000:d={}", frames as f64 / 24.0),
        "-frames:v",
        &frames.to_string(),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "pcm_s16le",
        "-shortest",
        &dir.join("src.mkv").display().to_string(),
    ]);
}

/// A 48 kHz stereo track with a click every `period` frames, so the position of
/// a click in a mixdown is a fact about placement and not about content.
fn make_click_track(dir: &Path, frames: u32, period: u32) {
    let path = dir.join("click.wav");
    // `aevalsrc` gates a short tone on the frame number, so each click is a
    // distinct burst at a known sample index.
    let expr = format!(
        "if(lt(mod(t\\,{})\\,0.01)\\,0.9\\*sin(2*PI*1000*t)\\,0)",
        period as f64 / 24.0
    );
    support::run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("aevalsrc=exprs={expr}:s=48000:d={}", frames as f64 / 24.0),
        "-ac",
        "2",
        "-c:a",
        "pcm_s16le",
        &path.display().to_string(),
    ]);
    // The plan reads `src.mkv`, so the click lives there.
    support::run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=black:s=64x64:r=24:d={}", frames as f64 / 24.0),
        "-i",
        &path.display().to_string(),
        "-frames:v",
        &frames.to_string(),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "pcm_s16le",
        "-shortest",
        &dir.join("src.mkv").display().to_string(),
    ]);
}

fn make_silent_track(dir: &Path, frames: u32) {
    support::run_ffmpeg(&[
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=black:s=64x64:r=24:d={}", frames as f64 / 24.0),
        "-f",
        "lavfi",
        "-i",
        &format!("anullsrc=r=48000:cl=stereo:d={}", frames as f64 / 24.0),
        "-frames:v",
        &frames.to_string(),
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "pcm_s16le",
        "-shortest",
        &dir.join("src.mkv").display().to_string(),
    ]);
}

/// Every frame index that carries a click, as a frame number from the start of
/// `samples`.
///
/// A click is a run of loud samples surrounded by silence, so the test is on the
/// *onset* of a run rather than on the loudest sample: a mixdown that shifted a
/// whole bed by ten frames would keep every peak exactly as loud and every peak
/// exactly where the content was, and only the onsets would move. Reading the
/// peaks is the weaker assertion, and the wrong one for this bug.
fn click_frames(samples: &film_exec::audio::Samples) -> Vec<usize> {
    let per_frame = RATE as usize / 24;
    let threshold = samples.peak() * 0.4;
    let mut out = Vec::new();
    let mut in_click = false;
    for frame in 0..samples.frames() / per_frame {
        let loud =
            (0..per_frame).any(|n| samples.sample(frame * per_frame + n, 0).abs() >= threshold);
        if loud && !in_click {
            out.push(frame);
        }
        in_click = loud;
    }
    out
}

/// Does the file carry an audio stream?
fn has_audio_stream(path: &Path) -> bool {
    let out = std::process::Command::new(support::ffprobe_path())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe is on PATH");
    String::from_utf8_lossy(&out.stdout).trim() == "audio"
}

/// Keeps the `Clip` import honest: every fixture here builds one through the
/// shared helper, and the mutable ones push a filter onto it.
#[allow(dead_code)]
fn a_clip() -> Clip {
    clip("c", "a", 0, 1, 0)
}
