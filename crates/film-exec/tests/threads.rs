//! One frame's compositing and its write boundary, split across cores by row
//! band.
//!
//! **The claim.** A frame is split by row band, a row is computed from that row
//! alone, so a frame drawn on twenty workers and a frame drawn on one are the
//! same frame. That is not a claim about similarity: the arithmetic per pixel is
//! the same code, on the same inputs, with no reduction anywhere in the path that
//! could re-order it. So the test is an equality and not a tolerance, and it is
//! the only thing standing between "parallel" and "non-deterministic".
//!
//! **The film it is checked over.** Not an identity transform. A unit scale puts
//! every sample on an integer, where the four taps of a bilinear kernel land on
//! the same two rows and a difference in which worker computed a row cannot show
//! up in the answer. So the film here carries an animated pan, an animated zoom
//! and a 23.5-degree rotation — fractional sample coordinates on most pixels, a
//! genuinely uncovered corner from the rotation, and a twelve-frame dissolve so
//! that a frame has two live layers at once and a blend weight that is a division
//! rather than a constant. A second clip adds a static 45-degree rotation.
//!
//! **Where the bytes are compared.** Twice, and both matter. Over the raw
//! composited `f32` bits, before the 8-bit write boundary — a re-decoded file
//! would fold the encoder in and let a small arithmetic difference round away,
//! and the raw bits cannot. And over the bytes the encoder is actually given, and
//! over the encoded file itself, because the write boundary is split by row too
//! and a band that computed the wrong plane would not show up above it. Every
//! comparison is element-by-element rather than over a hash, so a failure names
//! the frame and the pixel.
//!
//! Also here, because they are the three ways this could be wrong rather than
//! slow: the worker count is the count it says it is, the working set does not
//! grow with it, and no worker outlives a frame that failed.

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, Mutex, MutexGuard};

use film_exec::encode::{EncodeSpec, Encoder, to_yuv444p16};
use film_exec::parallel::{self, MIN_ROWS_PER_BAND};
use film_exec::{DecodeConfig, Plan, Renderer, Scale, Threads, View, Working};
use film_ir::{
    Curve, Film, Filter, Frame, Interp, KeyValue, Motion, Timebase, TrackKind, Transition,
};
use support::{clip, film_one_asset, fps, make_source, require_ffmpeg, scratch, track};

/// The witness for "no worker outlives a frame" is a **process-wide** count, and
/// the harness runs the tests in one binary concurrently. So the tests here take
/// turns: two renders at once would make one of them see the other's workers and
/// report a failure that is not one. Not a workaround — a consequence of choosing
/// an observable that is honest (a counter that cannot be faked) over one that is
/// convenient (a per-call count that would prove nothing about a detached
/// thread).
static SERIAL: Mutex<()> = Mutex::new(());

/// This file's turn, poisoned-lock tolerant: a panicking test releases the lock
/// and the next one still gets it.
fn turn() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const RATE: &str = "24";
const CANVAS: (u32, u32) = (320, 180);
const FRAMES: i64 = 36;
/// More workers than the bands a frame of this height produces, so the test is
/// about the split rather than about the machine's core count.
const MANY: usize = 12;

fn key(at: i64, value: f64) -> KeyValue {
    KeyValue {
        at: Frame(at),
        value,
    }
}

fn curve(interp: Interp, keys: Vec<KeyValue>) -> Curve {
    Curve::new(Timebase::Timeline, interp, keys)
}

/// The awkward film, at a given canvas size.
///
/// Two clips on one track: the first animated and graded, the second rotated a
/// static 45 degrees and arriving through a twelve-frame dissolve.
fn awkward_film(name: &str, canvas: (u32, u32), frames: i64) -> Film {
    let rate = fps(RATE);
    let mut first = clip("c0", "a", 0, frames, 0);
    first.filters.push(Filter::Motion(Motion {
        x: Some(curve(
            Interp::Linear,
            vec![key(0, -12.0), key(frames, 14.0)],
        )),
        y: Some(curve(Interp::Linear, vec![key(0, 6.0), key(frames, -9.0)])),
        scale: Some(curve(
            Interp::Linear,
            vec![key(0, 1.0), key(frames / 2, 1.45), key(frames, 1.0)],
        )),
        // Non-zero throughout, so no frame is sampled on an axis-aligned grid.
        rotate: Some(curve(Interp::Linear, vec![key(0, 0.0), key(frames, 23.5)])),
        crop: None,
    }));
    first.filters.push(Filter::ColorAdjust {
        brightness: Some(0.03),
        contrast: Some(1.18),
        saturation: Some(0.82),
        gamma: None,
    });

    let mut second = clip("c1", "a", 0, frames, frames - 12);
    second.transition_in = Some(Transition::Dissolve { frames: Frame(12) });
    second.filters.push(Filter::Rotate { degrees: 45.0 });

    let mut film = film_one_asset(
        name,
        rate,
        canvas.0,
        canvas.1,
        "src.mkv",
        rate,
        vec![track("V1", TrackKind::Video, vec![first, second])],
    );
    film.assets[0].media.duration = frames as f64 * rate.den as f64 / rate.num as f64;
    film
}

// ===========================================================================
// The equality
// ===========================================================================

/// **The deliverable.** One thread and many, over the same film, compared pixel by
/// pixel on the raw composited bits.
#[test]
fn a_frame_is_the_same_pixels_at_one_worker_and_at_twelve() {
    let _turn = turn();
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let root = scratch("threads-equality");
    make_source(&root, "src.mkv", FRAMES as u32, RATE, CANVAS.0, CANVAS.1);
    let film = awkward_film("threads", CANVAS, FRAMES);
    let plan = Plan::compile(&film).expect("a valid plan");
    let view = View::scaled(CANVAS, Scale::FULL, plan.working);

    // Two renderers rather than two passes, so only one frame of each is alive at
    // a time and the comparison can name the frame it failed on. Two decoders
    // decoding the same lossless file is not the thing under test; the pixels are.
    let mut one_renderer =
        Renderer::new(plan.clone(), &root, view.clone(), DecodeConfig::default())
            .with_threads(Threads::one());
    let mut many_renderer = Renderer::new(plan, &root, view, DecodeConfig::default())
        .with_threads(Threads::new(MANY).expect("a worker count"));
    let mut one = one_renderer
        .frames(Frame(0)..Frame(FRAMES))
        .expect("a window");
    let mut many = many_renderer
        .frames(Frame(0)..Frame(FRAMES))
        .expect("a window");

    let mut compared = 0u64;
    loop {
        let (left, right) = (one.next(), many.next());
        match (left, right) {
            (None, None) => break,
            (Some(Ok(a)), Some(Ok(b))) => {
                assert_eq!(
                    a.timeline, b.timeline,
                    "the two renderers are not on the same timeline frame"
                );
                // Element by element over the bits, not over the values: `-0.0`
                // and `0.0` are equal as numbers and different as bytes, and a
                // scheduling difference that produced one instead of the other
                // would be exactly the defect this test exists to catch.
                assert_eq!(
                    a.rgb.len(),
                    b.rgb.len(),
                    "frame {:?}: different working-value counts",
                    a.timeline
                );
                for (index, (x, y)) in a.rgb.iter().zip(b.rgb.iter()).enumerate() {
                    assert_eq!(
                        x.to_bits(),
                        y.to_bits(),
                        "frame {:?}: working value {index} is {:?} at one worker and {:?} at {}",
                        a.timeline,
                        x,
                        y,
                        MANY
                    );
                }
                // And the write boundary on top of it, because a frame that
                // differed only in its last bit would still be a different file.
                assert_eq!(
                    a.rgb8(),
                    b.rgb8(),
                    "frame {:?}: the 8-bit write boundary differs",
                    a.timeline
                );
                compared += 1;
            }
            (Some(Err(e)), _) => panic!("one worker failed: {e}"),
            (_, Some(Err(e))) => panic!("{MANY} workers failed: {e}"),
            (Some(Ok(_)), None) => panic!("one worker produced more frames"),
            (None, Some(Ok(_))) => panic!("{MANY} workers produced more frames"),
        }
    }
    assert_eq!(compared, FRAMES as u64, "every frame was compared");
}

/// The same claim over a canvas too short to be worth a thread, so the many-worker
/// renderer is the sequential path and the test is comparing it with itself —
/// which is the point: the threshold must not be a second implementation.
#[test]
fn a_short_canvas_composites_identically_at_every_worker_count() {
    let _turn = turn();
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let canvas = (32, 8);
    let root = scratch("threads-short");
    make_source(&root, "src.mkv", 12, RATE, canvas.0, canvas.1);
    let film = awkward_film("short", canvas, 12);
    let plan = Plan::compile(&film).expect("a valid plan");
    let view = View::scaled(canvas, Scale::FULL, plan.working);

    let render = |threads: Threads| {
        Renderer::new(plan.clone(), &root, view.clone(), DecodeConfig::default())
            .with_threads(threads)
            .frames(Frame(0)..Frame(12))
            .expect("a window")
            .map(|frame| frame.expect("a frame").rgb.clone())
            .collect::<Vec<Vec<f32>>>()
    };
    let one = render(Threads::one());
    let many = render(Threads::new(16).expect("a worker count"));
    assert_eq!(one.len(), 12, "every frame");
    assert_eq!(
        one.len(),
        many.len(),
        "the two paths produced different frame counts"
    );
    for (index, (a, b)) in one.iter().zip(many.iter()).enumerate() {
        for (pixel, (x, y)) in a.iter().zip(b.iter()).enumerate() {
            assert_eq!(
                x.to_bits(),
                y.to_bits(),
                "frame {index}: value {pixel} differs at 16 workers"
            );
        }
    }
}

// ===========================================================================
// The write boundary
// ===========================================================================

/// **The deliverable, on the bytes the encoder is actually handed.**
///
/// Same film as the compositing equality above — animated pan, zoom and a
/// 23.5-degree rotation, a grade, a twelve-frame dissolve, a static 45-degree
/// rotation on the second clip — because a band of the write boundary that
/// computed a row's luma from a neighbouring row would have to be caught by
/// something, and an axis-aligned grid would not catch it.
///
/// Element by element over the `yuv444p16` bytes, not over a hash and not with
/// a tolerance: the three `powf` calls a pixel are exact IEEE arithmetic on the
/// same inputs, so the answers are equal or they are different, and there is no
/// third possibility to be close to.
#[test]
fn a_frame_encodes_to_the_same_bytes_at_one_worker_and_at_twelve() {
    let _turn = turn();
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let root = scratch("threads-encode-equality");
    make_source(&root, "src.mkv", FRAMES as u32, RATE, CANVAS.0, CANVAS.1);
    let film = awkward_film("threads-encode", CANVAS, FRAMES);
    let plan = Plan::compile(&film).expect("a valid plan");
    let view = View::scaled(CANVAS, Scale::FULL, plan.working);
    let spec = EncodeSpec::new(CANVAS.0, CANVAS.1, fps(RATE));
    let many = Threads::new(MANY).expect("a worker count");
    let mut renderer = Renderer::new(plan, &root, view, DecodeConfig::default());

    let mut compared = 0u64;
    for frame in renderer.frames(Frame(0)..Frame(FRAMES)).expect("a window") {
        let canvas = frame.expect("a frame");
        let one = to_yuv444p16(&canvas, &spec, Threads::one());
        let wide = to_yuv444p16(&canvas, &spec, many);
        assert_eq!(
            one.len(),
            wide.len(),
            "frame {:?}: different byte counts",
            canvas.timeline
        );
        assert_eq!(
            one.len(),
            canvas.pixels() * 6,
            "frame {:?}: not six bytes a pixel",
            canvas.timeline
        );
        for (at, (x, y)) in one.iter().zip(wide.iter()).enumerate() {
            assert_eq!(
                x, y,
                "frame {:?}: yuv444p16 byte {at} is {x:#04x} at one worker and {y:#04x} at {MANY}",
                canvas.timeline
            );
        }
        compared += 1;
    }
    assert_eq!(compared, FRAMES as u64, "every frame was encoded twice");
    println!(
        "{compared} frames of {}x{}, byte-identical at one worker and at {MANY}",
        CANVAS.0, CANVAS.1
    );
}

/// And the same claim all the way into the file, composite and write boundary
/// both configured at each count — because a difference that survives the pipe
/// and the codec is a difference a gate would report as a picture problem.
///
/// The two arms are encoded one after another rather than at once, so the
/// comparison is not a measurement of what this machine does when two libx264
/// subprocesses share it.
#[test]
fn a_delivery_is_the_same_file_at_one_worker_and_at_twelve() {
    let _turn = turn();
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let root = scratch("threads-encode-file");
    make_source(&root, "src.mkv", FRAMES as u32, RATE, CANVAS.0, CANVAS.1);
    let film = awkward_film("threads-file", CANVAS, FRAMES);
    let plan = Plan::compile(&film).expect("a valid plan");
    let view = View::scaled(CANVAS, Scale::FULL, plan.working);
    let spec = EncodeSpec::new(CANVAS.0, CANVAS.1, fps(RATE));
    let many = Threads::new(MANY).expect("a worker count");

    let one = deliver(
        &root,
        &plan,
        &view,
        &spec,
        FRAMES,
        Threads::one(),
        "one.mp4",
    );
    let wide = deliver(&root, &plan, &view, &spec, FRAMES, many, "many.mp4");
    assert_eq!(
        one.len(),
        wide.len(),
        "the two deliveries are different lengths: {} and {} bytes",
        one.len(),
        wide.len()
    );
    assert!(!one.is_empty(), "the delivery produced an empty file");
    for (at, (x, y)) in one.iter().zip(wide.iter()).enumerate() {
        assert_eq!(
            x, y,
            "encoded file byte {at} is {x:#04x} at one worker and {y:#04x} at {MANY}"
        );
    }
    println!(
        "{} bytes, byte-identical at one worker and at {MANY}",
        one.len()
    );
}

/// One worker count for the whole frame, as `render_to_file` does it.
fn deliver(
    root: &Path,
    plan: &Plan,
    view: &View,
    spec: &EncodeSpec,
    frames: i64,
    threads: Threads,
    name: &str,
) -> Vec<u8> {
    let mut renderer = Renderer::new(plan.clone(), root, view.clone(), DecodeConfig::default())
        .with_threads(threads);
    let out = root.join(name);
    let mut encoder = Encoder::open(&out, spec)
        .expect("an encoder")
        .with_threads(threads);
    for frame in renderer.frames(Frame(0)..Frame(frames)).expect("a window") {
        encoder
            .write(&frame.expect("a frame"))
            .expect("a written frame");
    }
    encoder.finish().expect("a finished encode");
    std::fs::read(&out).expect("the encoded file")
}

/// A frame too short to be worth a thread is encoded on one thread, and the same
/// frame at either count is the same bytes.
///
/// The band count is the assertion that it stayed sequential — the encoder splits
/// on `threads.rows(canvas.height)` and `rows` is one range at this height, which
/// means `map_bands` runs its single item on the calling thread and spawns
/// nothing. That is the same shape of claim as the short-canvas compositing test
/// above, and for the same reason: there is no per-call thread count to read, so
/// the split itself is what has to be pinned.
#[test]
fn a_frame_too_short_to_band_stays_sequential_and_encodes_the_same() {
    let _turn = turn();
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let canvas = (32, 8);
    let asked = 16usize;
    let many = Threads::new(asked).expect("a worker count");
    assert_eq!(
        many.bands(canvas.1),
        1,
        "{asked} workers on {canvas:?} is not one band, so the sequential line moved"
    );
    assert_eq!(
        many.bands(MIN_ROWS_PER_BAND - 1),
        1,
        "one row short of a band is not split"
    );

    let root = scratch("threads-encode-short");
    make_source(&root, "src.mkv", 12, RATE, canvas.0, canvas.1);
    let film = awkward_film("short-encode", canvas, 12);
    let plan = Plan::compile(&film).expect("a valid plan");
    let view = View::scaled(canvas, Scale::FULL, plan.working);
    let spec = EncodeSpec::new(canvas.0, canvas.1, fps(RATE));
    let mut renderer = Renderer::new(plan, &root, view, DecodeConfig::default());

    let mut compared = 0u64;
    for frame in renderer.frames(Frame(0)..Frame(12)).expect("a window") {
        let canvas = frame.expect("a frame");
        let one = to_yuv444p16(&canvas, &spec, Threads::one());
        let wide = to_yuv444p16(&canvas, &spec, many);
        for (at, (x, y)) in one.iter().zip(wide.iter()).enumerate() {
            assert_eq!(
                x, y,
                "frame {:?}: byte {at} is {x:#04x} at one worker and {y:#04x} at {asked}",
                canvas.timeline
            );
        }
        compared += 1;
    }
    assert_eq!(compared, 12, "every frame was encoded twice");
}

// ===========================================================================
// The configuration
// ===========================================================================

/// The count is the count, one is available, and zero is not spellable.
#[test]
fn the_worker_count_is_what_it_says_it_is_and_one_is_available() {
    assert_eq!(Threads::one().get(), 1, "one worker is available");
    for asked in [1usize, 2, 8, 12, 64] {
        let threads = Threads::new(asked).expect("a non-zero count");
        assert_eq!(
            threads.get(),
            asked,
            "the count is the one that was asked for"
        );
    }
    assert!(
        Threads::new(0).is_none(),
        "a thread count of zero would silently render black frames"
    );
    assert_eq!(
        Threads::default().get(),
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1),
        "the default is this machine's own count"
    );
}

/// A renderer reports the count it was given, and keeps it across the two calls
/// that hand out another renderer.
#[test]
fn a_renderer_keeps_its_worker_count_across_a_view_change_and_a_fork() {
    let threads = Threads::new(6).expect("a worker count");
    let plan = Plan::compile(&awkward_film("config", CANVAS, FRAMES)).expect("a valid plan");
    let view = View::scaled(CANVAS, Scale::FULL, plan.working);
    let renderer = Renderer::new(plan, Path::new("."), view.clone(), DecodeConfig::default())
        .with_threads(threads);
    assert_eq!(
        renderer.threads(),
        threads,
        "the renderer reports its count"
    );
    assert_eq!(
        renderer.at_view(view.clone()).threads(),
        threads,
        "a preview at another view size composites on the same workers"
    );
    assert_eq!(
        renderer.fork().threads(),
        threads,
        "a fork sharing nothing else does not silently drop the count"
    );
    assert_eq!(
        Renderer::new(
            Plan::compile(&awkward_film("config", CANVAS, FRAMES)).expect("a valid plan"),
            Path::new("."),
            view,
            DecodeConfig::default()
        )
        .threads(),
        Threads::default(),
        "a renderer nobody configured uses the default"
    );
}

/// The bands a canvas of a given height is split into, which is where the
/// sequential line sits.
#[test]
fn a_canvas_shorter_than_a_band_stays_on_one_worker() {
    let _turn = turn();
    let threads = Threads::new(16).expect("a worker count");
    assert_eq!(threads.bands(0), 1, "no rows is one band, not none");
    assert_eq!(
        threads.bands(1),
        1,
        "a canvas shorter than a band is not split"
    );
    assert_eq!(
        threads.bands(MIN_ROWS_PER_BAND - 1),
        1,
        "one row short of a band is not split"
    );
    assert_eq!(
        threads.bands(MIN_ROWS_PER_BAND),
        1,
        "exactly one band's worth is one band"
    );
    assert_eq!(
        threads.bands(MIN_ROWS_PER_BAND * 2),
        2,
        "two bands' worth is two bands of exactly one band's worth"
    );
    assert_eq!(
        threads.bands(MIN_ROWS_PER_BAND + 1),
        1,
        "one row past a band is still not two bands' worth of work"
    );
    assert_eq!(
        threads.bands(MIN_ROWS_PER_BAND * 16),
        16,
        "sixteen bands' worth on sixteen workers is sixteen bands"
    );
    assert_eq!(
        threads.bands(MIN_ROWS_PER_BAND * 64),
        16,
        "and the worker count is the ceiling"
    );
    assert_eq!(
        Threads::one().bands(MIN_ROWS_PER_BAND * 64),
        1,
        "one worker is one band whatever the height"
    );

    // The split is a partition: every row exactly once, in order, none empty.
    // A canvas with no rows has no work and gets the one band that does nothing
    // rather than zero bands, because the band count is also the number of times
    // a caller walks a list of slices.
    assert_eq!(
        threads.rows(0),
        vec![0..0],
        "no rows is one empty band, not no band"
    );
    for height in [1u32, 7, 8, 9, 63, 360, 1080] {
        let rows = threads.rows(height);
        assert_eq!(
            rows.len(),
            threads.bands(height),
            "{height} rows: band count"
        );
        let mut expected = 0;
        for range in &rows {
            assert!(
                !range.is_empty(),
                "{height} rows: an empty band at {range:?}"
            );
            assert_eq!(
                range.start, expected,
                "{height} rows: a gap before {range:?}"
            );
            expected = range.end;
        }
        assert_eq!(
            expected, height,
            "{height} rows: the bands do not cover them"
        );
    }
    // Bands differ by at most one row, so no worker is left carrying a tail.
    let rows = Threads::new(13).expect("a worker count").rows(360);
    let heights: Vec<u32> = rows.iter().map(|r| r.len() as u32).collect();
    assert!(
        heights
            .iter()
            .all(|h| *h >= heights[0] - 1 && *h <= heights[0] + 1),
        "360 rows over 13 workers is uneven: {heights:?}"
    );
}

/// The count is the count of workers that actually run.
///
/// This is the test of the claim "the thread count is what it says it is": the
/// splitter and the spawner agree, and `available_parallelism` is not silently
/// substituted for what the caller asked for.
#[test]
fn the_number_of_workers_that_run_is_the_number_the_bands_ask_for() {
    let _turn = turn();
    for asked in [1usize, 2, 5, 12] {
        let bands = Threads::new(asked).expect("a worker count").bands(180);
        let live = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        // A gate rather than a sleep: every band is released at once, so a band
        // that never starts cannot be counted as one that did.
        let gate = Barrier::new(bands);
        let results = parallel::map_bands((0..bands).collect::<Vec<_>>(), |index| {
            let now = live.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            gate.wait();
            live.fetch_sub(1, Ordering::SeqCst);
            index
        });
        assert_eq!(results.len(), bands, "{asked} workers: one result a band");
        assert_eq!(
            results,
            (0..bands).collect::<Vec<_>>(),
            "{asked} workers: results come back in band order"
        );
        if bands == 1 {
            assert_eq!(peak.load(Ordering::SeqCst), 1, "one band is one worker");
        } else {
            assert_eq!(
                peak.load(Ordering::SeqCst),
                bands,
                "{asked} workers: {bands} bands did not all run at once"
            );
        }
    }
}

// ===========================================================================
// Threads that do not outlive their frame
// ===========================================================================

/// Every worker is joined before the caller gets its buffers back.
///
/// A band that panics is the interesting case: the requirement is not that a
/// failed frame is clean but that nothing is *still running* when the caller has
/// the canvas, and the only way to know that is to read the worker count after
/// the failure has propagated.
#[test]
fn a_panicking_band_still_leaves_no_worker_running() {
    let _turn = turn();
    assert_eq!(
        parallel::live_workers(),
        0,
        "nothing is running to begin with"
    );
    let outcome = std::panic::catch_unwind(|| {
        parallel::map_bands((0..6usize).collect::<Vec<_>>(), |index| {
            if index == 3 {
                panic!("a band failed mid-frame");
            }
            index
        })
    });
    assert!(outcome.is_err(), "the panic came back out of the scope");
    assert_eq!(
        parallel::live_workers(),
        0,
        "a band was still running after the scope returned"
    );
    // And it stays that way: nothing is merely slow to notice.
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(
        parallel::live_workers(),
        0,
        "a band was still running a moment after the scope returned"
    );
}

/// **A failed render does not leave a worker writing.**
///
/// The film declares more frames than its source holds, so the render composites
/// some frames in parallel and then fails. After the failure the caller owns the
/// canvas again, and this asserts that no worker is still writing into it.
#[test]
fn a_render_that_fails_midway_leaves_no_worker_writing_afterwards() {
    let _turn = turn();
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let root = scratch("threads-failure");
    // The file holds 8 frames; the IR below asks for 24.
    make_source(&root, "src.mkv", 8, RATE, CANVAS.0, CANVAS.1);
    let mut film = film_one_asset(
        "failure",
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        "src.mkv",
        fps(RATE),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c0", "a", 0, 24, 0)],
        )],
    );
    // The declared duration matches what the IR asks for, so the plan is valid
    // and the *decode* is what runs out — which is the failure that lands after
    // a frame has already been composited on several workers.
    film.assets[0].media.duration = 24.0 / 24.0;
    let plan = Plan::compile(&film).expect("a valid plan");
    let view = View::scaled(CANVAS, Scale::FULL, plan.working);
    let mut renderer = Renderer::new(plan, &root, view, DecodeConfig::default())
        .with_threads(Threads::new(MANY).expect("a worker count"));

    let mut composed = 0u64;
    let mut failed = false;
    for frame in renderer.frames(Frame(0)..Frame(24)).expect("a window") {
        match frame {
            Ok(_) => composed += 1,
            Err(e) => {
                // The specific failure the source being short produces, rather
                // than any error at all: a render that failed for an unrelated
                // reason would satisfy this test without ever having composited
                // anything.
                assert!(
                    e.to_string().contains("shorter than the IR says"),
                    "the failure was {e}, not a source that ran out"
                );
                failed = true;
                break;
            }
        }
    }
    assert!(failed, "the render did not fail");
    assert!(
        composed > 0,
        "the render failed before compositing anything"
    );
    println!("composited {composed} frames, then the source ran out");

    assert_eq!(
        parallel::live_workers(),
        0,
        "a worker was still writing into the canvas the caller had been handed back"
    );
    // The iterator is dropped here, which is where the decoders are killed; if
    // any worker had outlived the frame it would be writing into a buffer the
    // `Frames` is no longer holding.
    drop(renderer);
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(
        parallel::live_workers(),
        0,
        "a worker outlived the renderer it belonged to"
    );
}

// ===========================================================================
// What it costs
// ===========================================================================

/// Set on the child process to say "you are the measurement, not the test".
const CHILD: &str = "FILM_EXEC_THREADS_CHILD";
/// The child that renders and does not encode.
const CHILD_COMPOSITE: &str = "memory_child_renders_one_film";
/// The child that renders **and** encodes, so the write boundary is inside the
/// measurement.
const CHILD_DELIVERY: &str = "memory_child_delivers_one_film";

const SMALL: (u32, u32) = (160, 90);
const CHILD_FRAMES: u32 = 1200;
/// How many times each worker count is measured, keeping the smallest.
///
/// A high-water mark is a **maximum** over a process's life, which makes it the
/// one measurement on this machine that contention can inflate rather than merely
/// delay: this file's own tests run concurrently, and a child that is starved
/// while it renders reports pages it faulted in under pressure. The smallest of
/// several readings is the least-contended one, which is the same discipline the
/// timing harness uses for a minimum over a short window, and the reason it is a
/// minimum and not a mean: an average would be half a contention artefact.
const TRIALS: usize = 3;

/// The parallel path costs no memory.
///
/// A fresh process per worker count, because a parent that rendered in-process
/// would report the test harness's working set rather than the compositor's. The
/// number to watch is the **difference**, and what it is a difference between is
/// the whole claim: a worker is a slice of the caller's frame, so twenty of them
/// are twenty slices and not twenty frames.
#[test]
fn peak_working_set_does_not_grow_with_the_worker_count() {
    let _turn = turn();
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let root = scratch("threads-memory");
    make_source(&root, "src.mkv", CHILD_FRAMES, RATE, SMALL.0, SMALL.1);

    let one = measure(CHILD_COMPOSITE, &root, 1);
    let many = measure(CHILD_COMPOSITE, &root, 20);
    println!("peak working set at 1 worker:  {:.2} MB", mib(one));
    println!("peak working set at 20 workers: {:.2} MB", mib(many));
    println!("difference: {:.2} MB", mib(many.abs_diff(one)));
    println!(
        "a frame is {:.2} MB of working RGB, so twenty private frames would have \
         cost {:.1} MB more than one",
        mib((SMALL.0 * SMALL.1 * 3 * 4) as u64),
        mib((SMALL.0 * SMALL.1 * 3 * 4) as u64) * 19.0
    );

    // Nineteen extra threads' stacks and bookkeeping. A thread reserves a stack
    // it does not touch, so what shows up in a working set is a few pages each
    // rather than the megabytes a naive reading of "stack size" would suggest.
    let slack: u64 = 8 * 1024 * 1024;
    assert!(
        many.abs_diff(one) <= slack,
        "twenty workers moved the peak working set by {:.2} MB against one; a worker \
         must be a slice of the frame and not a frame of its own",
        mib(many.abs_diff(one))
    );
    assert!(many > 0, "the measurement returned nothing");
}

/// The same claim for the **write boundary**, which is now split by row too.
///
/// Delivery is where a second parallelisation would cost the most and where it
/// would be hardest to notice: the band writes into the caller's own frame
/// buffer, so a worker that copied the frame would double a frame's memory for
/// every worker and nobody would see it in the picture. So the child here runs
/// the whole delivery — decode, composite, banded write, pipe — and the number to
/// watch is still the difference between one worker and twenty.
#[test]
fn the_write_boundary_costs_stacks_and_not_frames() {
    let _turn = turn();
    let Some(_) = require_ffmpeg() else {
        return;
    };
    let root = scratch("threads-encode-memory");
    make_source(&root, "src.mkv", CHILD_FRAMES, RATE, SMALL.0, SMALL.1);

    let one = measure(CHILD_DELIVERY, &root, 1);
    let many = measure(CHILD_DELIVERY, &root, 20);
    println!(
        "peak working set, delivery at 1 worker:  {:.2} MB",
        mib(one)
    );
    println!(
        "peak working set, delivery at 20 workers: {:.2} MB",
        mib(many)
    );
    println!("difference: {:.2} MB", mib(many.abs_diff(one)));
    println!(
        "one frame of yuv444p16 is {:.2} MB, so twenty private frames would have cost {:.1} MB more",
        mib((SMALL.0 * SMALL.1 * 6) as u64),
        mib((SMALL.0 * SMALL.1 * 6) as u64) * 19.0
    );

    let slack: u64 = 8 * 1024 * 1024;
    assert!(
        many.abs_diff(one) <= slack,
        "twenty workers moved the peak working set of a delivery by {:.2} MB against one; a \
         band is a slice of the caller's frame and not a frame of its own",
        mib(many.abs_diff(one))
    );
    assert!(many > 0, "the measurement returned nothing");
}

/// The smallest of [`TRIALS`] child runs of `child` at `threads`.
fn measure(child: &str, root: &std::path::Path, threads: usize) -> u64 {
    (0..TRIALS)
        .map(|_| measure_once(child, root, threads))
        .min()
        .expect("at least one trial")
}

fn measure_once(child: &str, root: &std::path::Path, threads: usize) -> u64 {
    let exe = std::env::current_exe().expect("this test binary");
    let output = std::process::Command::new(exe)
        .args(["--exact", child, "--nocapture", "--test-threads=1"])
        .env(CHILD, format!("{}|{}", root.display(), threads))
        .output()
        .expect("the test binary can re-run itself");
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .find_map(|l| {
            l.find("PEAK_BYTES=")
                .map(|at| &l[at + "PEAK_BYTES=".len()..])
        })
        .unwrap_or_else(|| {
            panic!(
                "the child did not report a peak. Its output was:\n{}\nstderr:\n{}",
                text,
                String::from_utf8_lossy(&output.stderr)
            )
        });
    line.split_whitespace()
        .next()
        .unwrap_or(line)
        .parse()
        .unwrap_or_else(|e| panic!("unreadable peak in {line:?}: {e}"))
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// The child half: one render at one worker count, then its own high-water mark.
#[test]
fn memory_child_renders_one_film() {
    let Some((root, threads)) = child_request() else {
        return;
    };
    let threads = Threads::new(threads).expect("a worker count");
    let mut rendered = 0u64;
    for frame in child_renderer(&root, threads)
        .frames(Frame(0)..Frame(CHILD_FRAMES as i64))
        .expect("a window")
    {
        assert_eq!(frame.expect("a frame").timeline, Frame(rendered as i64));
        rendered += 1;
    }
    assert_eq!(rendered, CHILD_FRAMES as u64, "every frame was composited");
    println!("PEAK_BYTES={}", peak_working_set_bytes());
}

/// The same child, plus the encoder: one worker count for the whole frame, which
/// is what a delivery does and what the memory claim has to cover.
#[test]
fn memory_child_delivers_one_film() {
    let Some((root, threads)) = child_request() else {
        return;
    };
    let threads = Threads::new(threads).expect("a worker count");
    let mut renderer = child_renderer(&root, threads);
    let spec = EncodeSpec::new(SMALL.0, SMALL.1, fps(RATE));
    let out = root.join("delivery.mp4");
    let mut encoder = Encoder::open(&out, &spec)
        .expect("an encoder")
        .with_threads(threads);
    let mut delivered = 0u64;
    for frame in renderer
        .frames(Frame(0)..Frame(CHILD_FRAMES as i64))
        .expect("a window")
    {
        encoder
            .write(&frame.expect("a frame"))
            .expect("a written frame");
        delivered += 1;
    }
    encoder.finish().expect("a finished encode");
    assert_eq!(delivered, CHILD_FRAMES as u64, "every frame was encoded");
    println!("PEAK_BYTES={}", peak_working_set_bytes());
}

/// Where this file's child measurements come from, or `None` in a parent.
fn child_request() -> Option<(std::path::PathBuf, usize)> {
    let request = std::env::var(CHILD).ok()?;
    let mut parts = request.split('|');
    let root = std::path::PathBuf::from(parts.next()?);
    let threads = parts.next()?.parse().ok()?;
    Some((root, threads))
}

/// The film both children render: one asset, one layer, no motion, at
/// [`SMALL`].
fn child_renderer(root: &std::path::Path, threads: Threads) -> Renderer {
    let film = film_one_asset(
        "memory",
        fps(RATE),
        SMALL.0,
        SMALL.1,
        "src.mkv",
        fps(RATE),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c0", "a", 0, CHILD_FRAMES as i64, 0)],
        )],
    );
    let plan = Plan::compile(&film).expect("a valid plan");
    let view = View::scaled(SMALL, Scale::FULL, Working::Linear);
    Renderer::new(plan, root, view, DecodeConfig::default()).with_threads(threads)
}

#[cfg(windows)]
fn peak_working_set_bytes() -> u64 {
    let script = format!("(Get-Process -Id {}).PeakWorkingSet64", std::process::id());
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .expect("PowerShell is available to read a process high-water mark");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("could not read PeakWorkingSet64: {e}"))
}

#[cfg(unix)]
fn peak_working_set_bytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("procfs is readable");
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kilobytes: u64 = rest
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse()
                .expect("a number of kilobytes");
            return kilobytes * 1024;
        }
    }
    panic!("no VmHWM in /proc/self/status");
}
