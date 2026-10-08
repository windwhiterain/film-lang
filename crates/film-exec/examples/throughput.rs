//! Where delivery render time actually goes.
//!
//! The measurement that prompted this separates the loop into four stages and
//! times each one on its own, because "render is slow" does not say which of
//! them is:
//!
//! | stage | what is in it |
//! |---|---|
//! | decode | an ffmpeg subprocess, a pipe, and the planar-to-`Vec` split |
//! | composite | the arithmetic only: colour, geometry, grade, blend — no subprocess |
//! | encode | working-space RGB to `yuv444p16`, and separately the pipe to the encoder |
//! | whole | the pull loop as delivery runs it |
//!
//! Composite is deliberately measured **given one already-decoded frame** rather
//! than over a buffer of them: reusing a single held frame is the same memory as
//! the pull loop's own `held` slot, so the number is honest about the O(1)
//! contract and is not quietly bought with a frame cache.
//!
//! Then the sweeps, because the interesting question is what the cost is a
//! function *of*. A cost that moves with canvas area is arithmetic; a cost that
//! moves with neither area nor frame count is a fixed per-frame overhead.
//!
//! ```text
//! cargo run --release -p film-exec --example throughput
//! ```
//!
//! Fixtures and output files land in `target/throughput/`, inside the project.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use film_exec::blend::{BlendMode, Paint, paint_into};
use film_exec::colour::bilinear_sample;
use film_exec::decode::{DecodeConfig, Decoder, RawFrame, to_working};
use film_exec::encode::{EncodeSpec, Encoder, to_yuv444p16};
use film_exec::geom::{Placed, Transform};
use film_exec::grade::Grade;
use film_exec::plan::{Layer, Plan, SourceColour};
use film_exec::{Canvas, Renderer, Scale, Threads, View, Working};
use film_ir::{
    Asset, Clip, Curve, Film, Filter, Fps, Frame, Interp, KeyValue, MediaInfo, MediaKind, Motion,
    Timebase, Track, TrackKind, Transition,
};

const RATE: &str = "24";
/// The canvas the reported 136 ms/frame was measured at.
const CANVAS: (u32, u32) = (640, 360);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("child") {
        child(&args[1..]);
        return;
    }
    if args.first().map(String::as_str) == Some("verify") {
        verify(PathBuf::from(&args[1]));
        return;
    }
    if args.first().map(String::as_str) == Some("stages") {
        // The stage table alone, over more trials. This machine has intermittent
        // contention from whatever else is on the desktop, so a short window
        // with many samples is more trustworthy than a long one with few.
        let trials: u64 = args.get(1).and_then(|t| t.parse().ok()).unwrap_or(7);
        stage_table(&bench_dir(), trials);
        return;
    }
    if args.first().map(String::as_str) == Some("threads") {
        let trials: u64 = args.get(1).and_then(|t| t.parse().ok()).unwrap_or(5);
        threads_sweep(&bench_dir(), trials);
        return;
    }
    if args.first().map(String::as_str) == Some("threshold") {
        let trials: u64 = args.get(1).and_then(|t| t.parse().ok()).unwrap_or(5);
        threshold_sweep(&bench_dir(), trials);
        return;
    }
    match film_exec::tool_path("ffmpeg") {
        Ok(p) if p.is_file() => {}
        _ => {
            eprintln!("ffmpeg is not usable here; nothing to measure");
            std::process::exit(1);
        }
    }
    let dir = bench_dir();
    println!("bench dir: {}", dir.display());
    println!(
        "{} threads, release profile",
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0)
    );

    stage_table(&dir, 3);
    transfer_function_cost(&dir);
    draw_ablation(&dir);
    area_sweep(&dir);
    frames_sweep(&dir);
    layers_sweep(&dir);
    decoder_open_cost(&dir);
    peak_working_set(&dir);
}

// ===========================================================================
// The stage table
// ===========================================================================

fn stage_table(dir: &Path, trials: u64) {
    let frames = 240u64;
    let (w, h) = CANVAS;
    println!(
        "\n================ stages, {} frames at {w}x{h} ================",
        frames
    );
    let root = dir.join("stages");
    let _ = std::fs::create_dir_all(&root);
    make_source(&root, &format!("src_{w}x{h}.mkv"), frames as u32, w, h);
    let film = film_for(&format!("src_{w}x{h}.mkv"), w, h, frames as i64, 1);
    let plan = Plan::compile(&film).expect("a valid plan");
    let layer = &plan.layers[0];
    let pixels = (w as u64) * (h as u64);

    let decode = best_of(trials, || time(|| decode_once(&root, layer, frames, w, h)));

    // One decoded frame, held. This is what the pull loop already keeps.
    let raw = decode_frame(&root, layer, w, h);

    let parts = composite_parts(&raw, w, h, frames, trials);
    let composite = parts.total;

    let (convert, convert_many, write) = encode_parts(&root, &film, frames, w, h);

    let render = best_of(trials, || {
        time(|| render_once(&root, &film, frames, w, h, Threads::default()))
    });

    let delivery = best_of(trials, || {
        time(|| {
            delivery_once(
                &root,
                &film,
                frames,
                w,
                h,
                "delivery.mp4",
                Threads::default(),
            )
        })
    });

    let mpix = (pixels * frames) as f64 / 1.0e6;
    println!(
        "\n{:<44} {:>10} {:>10} {:>12}",
        "stage", "total ms", "ms/frame", "Mpix/s"
    );
    println!("{}", "-".repeat(80));
    row(
        "decode only (subprocess + pipe + split)",
        decode,
        frames,
        pixels,
    );
    println!();
    row("composite total (no subprocess)", composite, frames, pixels);
    println!("  --- composite broken down ---");
    row(
        "  to_working (yuv -> working RGB)",
        parts.to_working,
        frames,
        pixels,
    );
    row("  geom::draw (resample)", parts.draw, frames, pixels);
    row("  grade::apply_covered", parts.grade, frames, pixels);
    row("  blend::paint_into", parts.blend, frames, pixels);
    println!();
    row("encode convert only, 1 worker", convert, frames, pixels);
    row(
        "encode convert only, all workers",
        convert_many,
        frames,
        pixels,
    );
    row("encode write only (convert + pipe)", write, frames, pixels);
    println!();
    row("render loop (decode + composite)", render, frames, pixels);
    row("delivery (render + encode)", delivery, frames, pixels);
    println!("{}", "-".repeat(80));
    println!(
        "delivery moved {mpix:.1} Mpix in {:.2} s",
        delivery.as_secs_f64()
    );
    println!(
        "sum of parts {:.0} ms vs delivery {:.0} ms (decode+composite+encode-write)",
        (decode + composite + write).as_secs_f64() * 1000.0,
        delivery.as_secs_f64() * 1000.0
    );
}

fn row(name: &str, total: Duration, frames: u64, pixels: u64) {
    let ms = total.as_secs_f64() * 1000.0;
    println!(
        "{name:<44} {ms:>10.1} {:>10.2} {:>12.2}",
        ms / frames as f64,
        (pixels * frames) as f64 / 1.0e6 / total.as_secs_f64().max(1e-9)
    );
}

// ===========================================================================
// The sRGB transfer function
// ===========================================================================

/// How much of the remaining time is the working-space transfer function.
///
/// The same pixels, timed through the same two functions, with the working
/// space set to `linear` and then to `gamma_srgb`. Nothing else about the two
/// runs differs: same decoded frame, same canvas, same iteration count, same
/// destination. The only change is whether `WorkingSpace::decode` and
/// `WorkingSpace::encode` evaluate `srgb_to_linear` / `linear_to_srgb` — which
/// are a `powf` each — or return their argument.
///
/// So the difference between the two columns *is* the cost of six `powf` calls a
/// pixel: three on the way in, three on the way out. It is worth measuring
/// because it is the part of the pipeline no amount of buffer or index work can
/// reach, and because the number decides whether more optimisation is worth
/// attempting at all.
fn transfer_function_cost(dir: &Path) {
    println!("\n================ cost of the sRGB transfer function ================");
    let (w, h) = CANVAS;
    let frames = 90u64;
    let root = dir.join("transfer");
    let _ = std::fs::create_dir_all(&root);
    let name = format!("src_{w}x{h}.mkv");
    make_source(&root, &name, 30, w, h);
    let film = film_for(&name, w, h, 30, 1);
    let plan = Plan::compile(&film).expect("a valid plan");
    let raw = decode_frame(&root, &plan.layers[0], w, h);
    let pixels = (w as usize) * (h as usize);
    let fps: Fps = RATE.parse().expect("a rate");
    let spec = EncodeSpec::new(w, h, fps);

    let mut scratch = vec![0.0f32; pixels * 3];
    // Two canvases holding the same numbers, differing only in the working
    // space they declare, because that is what `to_yuv444p16` reads.
    let mut canvas_linear = Canvas::sized(w, h, Working::Linear, Frame(0));
    let mut canvas_gamma = Canvas::sized(w, h, Working::GammaSrgb, Frame(0));
    for (i, v) in canvas_linear.rgb.iter_mut().enumerate() {
        *v = ((i % 251) as f32) / 251.0;
    }
    canvas_gamma.rgb.copy_from_slice(&canvas_linear.rgb);

    let per_frame = |d: Duration| d.as_secs_f64() * 1000.0 / frames as f64;
    let mut read = |working: Working| {
        timed(3, || {
            for _ in 0..frames {
                to_working(
                    std::hint::black_box(&raw),
                    SourceColour::default(),
                    working,
                    std::hint::black_box(&mut scratch),
                );
            }
        })
    };
    let write = |canvas: &Canvas| {
        timed(3, || {
            for _ in 0..frames {
                // One worker, because what is being compared here is the cost of
                // the transfer function and not the cost of the split; the split's
                // own numbers are the two `encode convert` rows of the stage table.
                let bytes = to_yuv444p16(std::hint::black_box(canvas), &spec, Threads::one());
                std::hint::black_box(&bytes);
            }
        })
    };

    let (read_linear, read_gamma) = (read(Working::Linear), read(Working::GammaSrgb));
    let (write_linear, write_gamma) = (write(&canvas_linear), write(&canvas_gamma));

    println!(
        "{:<34} {:>11} {:>13} {:>10}",
        "one pass over one frame", "linear", "gamma_srgb", "transfer"
    );
    println!("{}", "-".repeat(72));
    println!(
        "{:<34} {:>9.2}ms {:>11.2}ms {:>9.2}ms",
        "to_working (read boundary)",
        per_frame(read_linear),
        per_frame(read_gamma),
        per_frame(read_linear) - per_frame(read_gamma)
    );
    println!(
        "{:<34} {:>9.2}ms {:>11.2}ms {:>9.2}ms",
        "to_yuv444p16 (write boundary)",
        per_frame(write_linear),
        per_frame(write_gamma),
        per_frame(write_linear) - per_frame(write_gamma)
    );
    let transfer = (per_frame(read_linear) - per_frame(read_gamma))
        + (per_frame(write_linear) - per_frame(write_gamma));
    println!("{}", "-".repeat(72));
    println!("both boundaries together: {transfer:.2} ms/frame of transfer function");
    println!("that is six powf calls a pixel, and it is not reachable by buffer or");
    println!("index work: only the declared working space removes it, and doing so");
    println!("changes the pixels, which is why it is reported rather than taken.");
}

// ===========================================================================
// Pixel proof
// ===========================================================================

/// Render one deliberately awkward film and print hashes of its pixels.
///
/// The point is that "no pixels changed" has to be checked over something that
/// exercises the code being optimised, not over an identity transform. This
/// film has an animated pan, zoom and rotation (so the per-pixel geometry is
/// doing real work and the rotated corner is genuinely uncovered), a grade, a
/// twelve-frame dissolve (so a frame has two live layers and a partial blend
/// weight), and a static rotation on the second clip.
///
/// Two hashes, because they fail differently:
/// * `CANVAS_HASH` is over the raw `f32` bits of every composited canvas, so it
///   pins the arithmetic and is sensitive to one bit changing anywhere.
/// * `FILE_HASH` is over the encoded bytes, so it also pins the write boundary.
fn verify(dir: PathBuf) {
    let (w, h) = (320u32, 180u32);
    let fps: Fps = RATE.parse().expect("a rate");
    let root = dir.join("verify");
    let _ = std::fs::create_dir_all(&root);
    let name = format!("src_{w}x{h}.mkv");
    make_source(&root, &name, 72, w, h);

    let key = |at: i64, value: f64| KeyValue {
        at: Frame(at),
        value,
    };
    let curve = |interp: Interp, keys: Vec<KeyValue>| Curve::new(Timebase::Timeline, interp, keys);

    let mut first = clip_on(0, 72, 0);
    first.filters.push(Filter::Motion(Motion {
        x: Some(curve(Interp::Linear, vec![key(0, -12.0), key(72, 14.0)])),
        y: Some(curve(Interp::Linear, vec![key(0, 6.0), key(72, -9.0)])),
        scale: Some(curve(
            Interp::Linear,
            vec![key(0, 1.0), key(36, 1.45), key(72, 1.0)],
        )),
        rotate: Some(curve(Interp::Linear, vec![key(0, 0.0), key(72, 23.5)])),
        crop: None,
    }));
    first.filters.push(Filter::ColorAdjust {
        brightness: Some(0.03),
        contrast: Some(1.18),
        saturation: Some(0.82),
        gamma: None,
    });

    let mut second = clip_on(0, 72, 60);
    second.transition_in = Some(Transition::Dissolve { frames: Frame(12) });
    second.filters.push(Filter::Rotate { degrees: 45.0 });

    let mut film = Film::new("verify", fps, w, h);
    film.assets.push(asset(&name, fps, w, h, 72));
    film.tracks.push(Track {
        id: "V1".to_string(),
        kind: TrackKind::Video,
        order: 0,
        muted: false,
        clips: vec![first, second],
    });
    let frames = 132u64;

    let plan = Plan::compile(&film).expect("a valid plan");
    let view = View::scaled((w, h), Scale::FULL, plan.working);
    let mut renderer = Renderer::new(plan.clone(), &root, view.clone(), DecodeConfig::default());

    let mut canvas_hash = 0xcbf2_9ce4_8422_2325u64;
    let mut count = 0u64;
    for frame in renderer
        .frames(Frame(0)..Frame(frames as i64))
        .expect("a window")
    {
        let canvas = frame.expect("a frame");
        for value in &canvas.rgb {
            for byte in value.to_bits().to_le_bytes() {
                canvas_hash ^= byte as u64;
                canvas_hash = canvas_hash.wrapping_mul(0x100_0000_01b3);
            }
        }
        count += 1;
    }
    let mut renderer = Renderer::new(plan, &root, view.clone(), DecodeConfig::default());
    let out = root.join("verify.mp4");
    let spec = EncodeSpec::new(w, h, fps);
    let mut encoder = Encoder::open(&out, &spec).expect("an encoder");
    for frame in renderer
        .frames(Frame(0)..Frame(frames as i64))
        .expect("a window")
    {
        encoder
            .write(&frame.expect("a frame"))
            .expect("a written frame");
    }
    encoder.finish().expect("a finished encode");
    let bytes = std::fs::read(&out).expect("the encoded file");

    println!("FRAMES={count}");
    println!("CANVAS_HASH={canvas_hash}");
    println!("FILE_HASH={:x}", fnv1a(&bytes));
    println!("FILE_BYTES={}", bytes.len());
}

fn clip_on(src_in: i64, src_out: i64, at: i64) -> Clip {
    Clip {
        id: format!("c{at}"),
        asset: "a".to_string(),
        src_in: Frame(src_in),
        src_out: Frame(src_out),
        at: Frame(at),
        speed: 1.0,
        speed_curve: None,
        opacity: 1.0,
        blend: film_ir::BlendMode::Normal,
        grade: None,
        pivot: None,
        transition_in: None,
        filters: Vec::new(),
        caption: None,
        intent: None,
        evidence: None,
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

// ===========================================================================
// Composite, and its four parts
// ===========================================================================

struct CompositeParts {
    total: Duration,
    to_working: Duration,
    draw: Duration,
    grade: Duration,
    blend: Duration,
}

/// Time the pull loop's per-layer arithmetic with no subprocess anywhere in it.
///
/// The four steps are the four `Frames::compose` does between `frame_at` and the
/// end of the layer loop, in the same order, on one held frame.
fn composite_parts(raw: &RawFrame, w: u32, h: u32, iterations: u64, trials: u64) -> CompositeParts {
    let picture = (w, h);
    let pixels = (w as usize) * (h as usize);
    let mut scratch = vec![0.0f32; pixels * 3];
    let mut placed = Placed::new(picture);
    let mut canvas = Canvas::sized(w, h, Working::Linear, Frame(0));
    let transform = Transform::identity(picture);
    let mut grade = Grade::default();
    let setting = grade.at(Frame(0));
    let paint = Paint::new(BlendMode::Normal, 1.0);

    // Warm the caches and the branch predictors; the first pass pays for pages
    // that are not the code under test.
    for _ in 0..4 {
        step(
            raw,
            &mut scratch,
            &mut placed,
            &mut canvas,
            &transform,
            &setting,
            paint,
            picture,
        );
    }

    let total = timed(trials, || {
        for _ in 0..iterations {
            step(
                std::hint::black_box(raw),
                &mut scratch,
                &mut placed,
                &mut canvas,
                &transform,
                &setting,
                paint,
                picture,
            );
        }
    });

    // Each part on its own, so a slow step cannot hide behind a fast one.
    let to_working_time = timed(trials, || {
        for _ in 0..iterations {
            to_working(
                std::hint::black_box(raw),
                SourceColour::default(),
                Working::Linear,
                std::hint::black_box(&mut scratch),
            );
        }
    });

    // Draw reads `scratch`, so it needs a real picture in hand.
    to_working(raw, SourceColour::default(), Working::Linear, &mut scratch);
    let draw = timed(trials, || {
        for _ in 0..iterations {
            transform.draw(
                std::hint::black_box(&mut placed),
                std::hint::black_box(&scratch),
                picture,
            );
        }
    });

    let grade_time = timed(trials, || {
        for _ in 0..iterations {
            setting.apply_covered(
                std::hint::black_box(&mut placed.rgb),
                std::hint::black_box(&placed.covered),
            );
        }
    });

    let blend_time = timed(trials, || {
        for _ in 0..iterations {
            paint_into(
                std::hint::black_box(&mut canvas.rgb),
                std::hint::black_box(&placed.rgb),
                Working::Linear,
                paint,
            );
        }
    });

    CompositeParts {
        total,
        to_working: to_working_time,
        draw,
        grade: grade_time,
        blend: blend_time,
    }
}

#[allow(clippy::too_many_arguments)]
fn step(
    raw: &RawFrame,
    scratch: &mut [f32],
    placed: &mut Placed,
    canvas: &mut Canvas,
    transform: &Transform,
    setting: &film_exec::grade::Setting,
    paint: Paint,
    picture: (u32, u32),
) {
    to_working(raw, SourceColour::default(), Working::Linear, scratch);
    let drawn = transform.draw(placed, scratch, picture);
    if drawn.covered == 0 {
        return;
    }
    setting.apply_covered(&mut placed.rgb, &placed.covered);
    if placed.is_fully_covered() {
        paint_into(&mut canvas.rgb, &placed.rgb, Working::Linear, paint);
    } else {
        for run in placed.runs() {
            let start = run.offset(picture.0);
            let end = start + run.floats();
            paint_into(
                &mut canvas.rgb[start..end],
                &placed.rgb[start..end],
                Working::Linear,
                paint,
            );
        }
    }
}

// ===========================================================================
// Worker count
// ===========================================================================

/// How much of a frame's cost the worker count removes.
///
/// Every row is the same pull loop the delivery path runs, over the same fixture
/// at the same size: the only thing that differs between two rows is the worker
/// count. **The decode subprocess is in both arms**, which dilutes the speedup
/// rather than inventing it — this is what a frame costs end to end, not what
/// the parallelisable part of it costs, and the composite-only figure is the
/// stage table's. The serial part is what the efficiency column shows: it is the
/// fraction of the one-worker frame the workers did *not* remove, and it is the
/// ceiling no number of workers gets past.
///
/// The one-worker arm is re-measured beside every row rather than once at the top
/// of the sweep. This machine has intermittent desktop contention, and a baseline
/// taken a minute before the row it is compared against is a measurement of a
/// different machine; interleaving the two arms is what makes a ratio mean
/// anything. `best_of` then keeps the *minimum* of each arm, because on a noisy
/// machine the fastest honest sample is the one least distorted by the noise.
fn threads_sweep(dir: &Path, trials: u64) {
    let frames = 120u64;
    let (w, h) = CANVAS;
    println!("\n================ worker count, {w}x{h}, {frames} frames ================");
    let root = dir.join("threads");
    let _ = std::fs::create_dir_all(&root);
    let name = format!("src_{w}x{h}.mkv");
    make_source(&root, &name, 30, w, h);
    let film = film_for(&name, w, h, 30, 1);
    let logical = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    println!(
        "{logical} logical processors; minimum of {trials} trials; the one-worker arm is \
         re-measured on every row"
    );
    println!(
        "\n{:<9} {:>10} {:>10} {:>12} {:>18}",
        "workers", "ms/frame", "speedup", "efficiency", "not parallelised"
    );
    println!("{}", "-".repeat(64));
    for workers in [1usize, 2, 3, 4, 6, 8, 10, 12, 14, 16, 20] {
        let threads = Threads::new(workers).expect("a worker count");
        let single = best_of(trials, || {
            time(|| render_once(&root, &film, frames, w, h, Threads::one()))
        });
        let many = if workers == 1 {
            single
        } else {
            best_of(trials, || {
                time(|| render_once(&root, &film, frames, w, h, threads))
            })
        };
        let speedup = single.as_secs_f64() / many.as_secs_f64().max(1e-9);
        println!(
            "{workers:<9} {:>10.2} {:>9.2}x {:>11.0}% {:>17.0}%",
            many.as_secs_f64() * 1000.0 / frames as f64,
            speedup,
            100.0 * speedup / workers as f64,
            100.0 * (1.0 - 1.0 / speedup)
        );
    }
    println!("{}", "-".repeat(64));
    println!("'not parallelised' is the fraction of the one-worker frame still there at the");
    println!("end: the decode subprocess, and the frame loop itself. This table is the pull");
    println!("loop, which never encodes, so the write boundary is not in it -- the delivery");
    println!("arms below are where that shows up. It is why no row reaches 100% efficiency");
    println!("and why adding workers past the point where the composite is a small share of");
    println!("a frame buys nothing.");

    // Delivery end to end, the two arms only, because that is the number a caller
    // waits on and it is the one the composite's share of it is smallest in. The
    // write boundary is three more `powf` a pixel on the way out and it is split
    // by row on the same workers as the composite, so delivery now moves with the
    // pull loop rather than less than it. What is left sequential in delivery is
    // the decode subprocess, the pipe to ffmpeg, and the frame loop itself.
    let mut delivery: Vec<(usize, f64)> = Vec::new();
    for workers in [1usize, Threads::available().get()] {
        let threads = Threads::new(workers).expect("a worker count");
        let elapsed = best_of(trials, || {
            time(|| delivery_once(&root, &film, frames, w, h, "sweep.mp4", threads))
        });
        delivery.push((workers, elapsed.as_secs_f64() * 1000.0 / frames as f64));
    }
    println!("\ndelivery, render plus encode, {frames} frames:");
    for (workers, ms) in &delivery {
        println!("  {workers:>3} workers: {ms:>8.2} ms/frame");
    }
    let speedup = delivery[0].1 / delivery[delivery.len() - 1].1;
    println!(
        "  speedup {speedup:.2}x on {} workers",
        delivery[delivery.len() - 1].0
    );
}

/// Where the parallel path stops paying for its threads.
///
/// The same two arms — one worker and twenty — over the same film at each height.
/// The decode subprocess is in both, so what the ratio shows is the composite, and
/// the height at which the many-worker arm stops winning is the height at which a
/// band of rows is worth less than the thread carrying it.
///
/// That height is what `parallel::MIN_ROWS_PER_BAND` encodes, so it is measured
/// rather than chosen: the constant should be the smallest band the parallel path
/// still wins on, and if the table disagrees with the constant, the constant is
/// what is wrong.
fn threshold_sweep(dir: &Path, trials: u64) {
    let w = 640u32;
    let frames = 60u64;
    let many = Threads::new(20).expect("a worker count");
    println!(
        "\n================ where the workers stop paying, {w} wide, {frames} frames ================"
    );
    let root = dir.join("threshold");
    let _ = std::fs::create_dir_all(&root);
    println!(
        "{:<8} {:>7} {:>12} {:>13} {:>10} {:>13}",
        "height", "bands", "1 worker", "20 workers", "speedup", "verdict"
    );
    println!("{}", "-".repeat(70));
    for height in [4u32, 8, 12, 16, 24, 32, 48, 64, 96, 128, 180, 240, 360] {
        let name = format!("src_{w}x{height}.mkv");
        make_source(&root, &name, 30, w, height);
        let film = film_for(&name, w, height, 30, 1);
        let single = best_of(trials, || {
            time(|| render_once(&root, &film, frames, w, height, Threads::one()))
        });
        let wide = best_of(trials, || {
            time(|| render_once(&root, &film, frames, w, height, many))
        });
        let speedup = single.as_secs_f64() / wide.as_secs_f64().max(1e-9);
        println!(
            "{height:<8} {:>7} {:>10.2}ms {:>11.2}ms {:>9.2}x {:>13}",
            many.bands(height),
            single.as_secs_f64() * 1000.0 / frames as f64,
            wide.as_secs_f64() * 1000.0 / frames as f64,
            speedup,
            if speedup > 1.02 {
                "parallel"
            } else {
                "sequential"
            }
        );
    }
    println!("{}", "-".repeat(70));
    println!("'bands' is what Threads::new(20) makes of that height. A height that gets one");
    println!("band is one worker whatever was asked for, and that is the sequential line.");
}

// ===========================================================================
// The stages
// ===========================================================================

fn decode_once(root: &Path, layer: &Layer, frames: u64, w: u32, h: u32) {
    let mut decoder = Decoder::open(
        layer,
        root,
        Frame(0),
        w,
        h,
        &DecodeConfig::default(),
        &layer.clip_id,
        None,
    )
    .expect("a decoder");
    for i in 0..frames {
        let frame = decoder.frame_at(Frame(i as i64)).expect("a decoded frame");
        std::hint::black_box(&frame.y_at(0));
    }
    let _ = decoder.finish();
}

fn decode_frame(root: &Path, layer: &Layer, w: u32, h: u32) -> RawFrame {
    let mut decoder = Decoder::open(
        layer,
        root,
        Frame(0),
        w,
        h,
        &DecodeConfig::default(),
        &layer.clip_id,
        None,
    )
    .expect("a decoder");
    let raw = decoder.frame_at(Frame(0)).expect("a frame").clone();
    drop(decoder);
    raw
}

fn render_once(root: &Path, film: &Film, frames: u64, w: u32, h: u32, threads: Threads) {
    let plan = Plan::compile(film).expect("a valid plan");
    let view = View::scaled((w, h), Scale::FULL, plan.working);
    let mut renderer =
        Renderer::new(plan, root, view, DecodeConfig::default()).with_threads(threads);
    for frame in renderer
        .frames(Frame(0)..Frame(frames as i64))
        .expect("a window")
    {
        let canvas = frame.expect("a frame");
        std::hint::black_box(canvas.checksum());
    }
}

fn delivery_once(
    root: &Path,
    film: &Film,
    frames: u64,
    w: u32,
    h: u32,
    name: &str,
    threads: Threads,
) {
    let fps: Fps = RATE.parse().expect("a rate");
    let plan = Plan::compile(film).expect("a valid plan");
    let view = View::scaled((w, h), Scale::FULL, plan.working);
    let spec = EncodeSpec::new(w, h, fps);
    let mut renderer =
        Renderer::new(plan, root, view, DecodeConfig::default()).with_threads(threads);
    let out = root.join(name);
    // The same worker count for the pull loop and for the write boundary, which
    // is what `render_to_file` does: one `Threads` for the whole frame.
    let mut encoder = Encoder::open(&out, &spec)
        .expect("an encoder")
        .with_threads(threads);
    for frame in renderer
        .frames(Frame(0)..Frame(frames as i64))
        .expect("a window")
    {
        let canvas = frame.expect("a frame");
        encoder.write(&canvas).expect("a written frame");
    }
    encoder.finish().expect("a finished encode");
}

fn encode_parts(
    root: &Path,
    _film: &Film,
    frames: u64,
    w: u32,
    h: u32,
) -> (Duration, Duration, Duration) {
    let fps: Fps = RATE.parse().expect("a rate");
    let mut canvas = Canvas::sized(w, h, Working::Linear, Frame(0));
    for (i, v) in canvas.rgb.iter_mut().enumerate() {
        *v = ((i % 251) as f32) / 251.0;
    }
    let spec = EncodeSpec::new(w, h, fps);

    // The write boundary at one worker and at every worker, side by side in one
    // row each, measured in the same table and interleaved by `best_of` so the
    // ratio means something on a machine with desktop contention.
    let convert = best_of(3, || {
        time(|| {
            for _ in 0..frames {
                let bytes = to_yuv444p16(std::hint::black_box(&canvas), &spec, Threads::one());
                std::hint::black_box(&bytes);
            }
        })
    });
    let convert_many = best_of(3, || {
        time(|| {
            for _ in 0..frames {
                let bytes = to_yuv444p16(std::hint::black_box(&canvas), &spec, Threads::default());
                std::hint::black_box(&bytes);
            }
        })
    });

    let write = best_of(3, || {
        time(|| {
            let out = root.join("encode_parts.mp4");
            let mut encoder = Encoder::open(&out, &spec).expect("an encoder");
            for _ in 0..frames {
                encoder
                    .write(std::hint::black_box(&canvas))
                    .expect("a written frame");
            }
            encoder.finish().expect("a finished encode");
        })
    });

    (convert, convert_many, write)
}

// ===========================================================================
// Ablation: what inside geom::draw is the time?
// ===========================================================================

/// Take `geom::draw`'s per-pixel loop apart by switching parts of it off.
///
/// `draw` is 69% of composite and 43% of a delivery frame, so it is worth
/// knowing *which* of its two jobs is slow: the per-pixel geometry (an affine
/// preimage, a footprint that does not depend on the pixel at all, and an edge
/// test) or the resampling (three bilinear taps, one per channel plane).
///
/// This replicates the loop rather than editing `geom.rs`, because a shipped
/// change would hide the number being asked for. It uses only the public
/// methods `draw` itself calls, and the sampling replication is exactly
/// `Sampler::sample`'s bilinear branch, which is the branch an identity
/// transform on a same-size canvas takes.
fn draw_ablation(dir: &Path) {
    println!("\n================ ablation of geom::draw's per-pixel loop ================");
    let (w, h) = CANVAS;
    let frames = 120u64;
    let root = dir.join("ablate");
    let _ = std::fs::create_dir_all(&root);
    let name = format!("src_{w}x{h}.mkv");
    make_source(&root, &name, 30, w, h);
    let film = film_for(&name, w, h, 30, 1);
    let plan = Plan::compile(&film).expect("a valid plan");
    let raw = decode_frame(&root, &plan.layers[0], w, h);

    let picture = (w, h);
    let (width, height) = (w as usize, h as usize);
    let pixels = width * height;
    let mut interleaved = vec![0.0f32; pixels * 3];
    to_working(
        &raw,
        SourceColour::default(),
        Working::Linear,
        &mut interleaved,
    );
    // `Placed::split_into_planes` de-interleaves once into three planes; the
    // planes are private, so this makes its own copies of the same layout.
    let mut planes = [
        vec![0.0f32; pixels],
        vec![0.0f32; pixels],
        vec![0.0f32; pixels],
    ];
    for (i, triple) in interleaved.chunks_exact(3).enumerate() {
        planes[0][i] = triple[0];
        planes[1][i] = triple[1];
        planes[2][i] = triple[2];
    }
    let placement = Transform::identity(picture)
        .place(picture, picture)
        .expect("an identity placement covers the canvas");

    // `Sampler::sample`'s bilinear branch, verbatim in arithmetic.
    let sample = |plane: &[f32], ix: f32, iy: f32| -> f32 {
        let last_y = height as f32 - 1.0;
        let floor = iy.floor();
        let fraction = iy - floor;
        let low = floor.clamp(0.0, last_y) as usize;
        let high = (floor + 1.0).clamp(0.0, last_y) as usize;
        let low_row = &plane[low * width..(low + 1) * width];
        let high_row = &plane[high * width..(high + 1) * width];
        let low_sample = bilinear_sample(low_row, ix);
        low_sample + (bilinear_sample(high_row, ix) - low_sample) * fraction
    };

    let run = |geometry: bool, channels: usize| {
        let mut out = vec![0.0f32; pixels * 3];
        let mut covered = 0usize;
        for _ in 0..frames {
            for y in 0..height {
                for x in 0..width {
                    let (cx, cy) = (x as f32, y as f32);
                    let (sx, sy) = placement.preimage(cx + 0.5, cy + 0.5);
                    let (hx, hy) = placement.footprint();
                    if geometry && !placement.touches_source(sx, sy, hx, hy) {
                        continue;
                    }
                    let (ix, iy) = (sx - 0.5, sy - 0.5);
                    let at = (width * y + x) * 3;
                    for channel in 0..channels {
                        out[at + channel] = sample(&planes[channel], ix, iy);
                    }
                    covered += 1;
                }
            }
        }
        std::hint::black_box(covered);
        std::hint::black_box(&out);
    };

    println!(
        "{:<40} {:>10} {:>12}",
        "loop body", "ms/frame", "share of full"
    );
    println!("{}", "-".repeat(66));
    let a = time(|| run(true, 0)).as_secs_f64() * 1000.0 / frames as f64;
    let b = time(|| run(true, 1)).as_secs_f64() * 1000.0 / frames as f64;
    let c = time(|| run(true, 3)).as_secs_f64() * 1000.0 / frames as f64;
    println!(
        "{:<40} {a:>10.2} {:>11.1}%",
        "geometry only (no sampling)",
        a / c * 100.0
    );
    println!(
        "{:<40} {b:>10.2} {:>11.1}%",
        "geometry + 1 channel tap",
        b / c * 100.0
    );
    println!(
        "{:<40} {c:>10.2} {:>11.1}%",
        "geometry + 3 channel taps (full)", 100.0
    );
    println!("{}", "-".repeat(66));
    println!(
        "geometry math          {:>8.2} ms/frame ({:>5.1}% of the full loop)",
        a,
        a / c * 100.0
    );
    println!(
        "3 taps of sampling     {:>8.2} ms/frame ({:>5.1}%)",
        c - a,
        (c - a) / c * 100.0
    );
    println!(
        "first channel tap      {:>8.2} ms/frame ({:>5.1}%)",
        b - a,
        (b - a) / c * 100.0
    );
    println!(
        "second and third taps  {:>8.2} ms/frame ({:>5.1}%)",
        c - b,
        (c - b) / c * 100.0
    );

    // What `draw` spends before its pixel loop: `Placed::split_into_planes`
    // de-interleaves the layer into three planes, and `Placed::clear` refills
    // the coverage map. Measured against the real `draw` so the two halves can
    // be added up rather than guessed at.
    let mut placed = Placed::new(picture);
    let split = time(|| {
        for _ in 0..frames {
            for (i, triple) in interleaved.chunks_exact(3).enumerate() {
                planes[0][i] = triple[0];
                planes[1][i] = triple[1];
                planes[2][i] = triple[2];
            }
        }
        std::hint::black_box(&planes);
    })
    .as_secs_f64()
        * 1000.0
        / frames as f64;
    let transform = Transform::identity(picture);
    let real = time(|| {
        for _ in 0..frames {
            transform.draw(
                std::hint::black_box(&mut placed),
                std::hint::black_box(&interleaved),
                picture,
            );
        }
    })
    .as_secs_f64()
        * 1000.0
        / frames as f64;
    println!("{}", "-".repeat(66));
    println!("the real geom::draw             {real:>8.2} ms/frame");
    println!(
        "  its pixel loop (ablation)     {c:>8.2} ms/frame ({:>5.1}%)",
        c / real * 100.0
    );
    println!(
        "  de-interleave into 3 planes   {split:>8.2} ms/frame ({:>5.1}%)",
        split / real * 100.0
    );
    println!(
        "  the rest (clear + place)      {:>8.2} ms/frame ({:>5.1}%)",
        real - c - split,
        (real - c - split) / real * 100.0
    );
    println!();
    println!("footprint() and preimage() are both per-pixel here, and both are");
    println!("invariant-or-affine in the pixel: the 'geometry only' row is the");
    println!("upper bound on what hoisting them could possibly buy.");
}

// ===========================================================================
// Sweeps: what is the cost a function of?
// ===========================================================================

fn area_sweep(dir: &Path) {
    println!(
        "\n================ cost vs canvas area (composite only, no subprocess) ================"
    );
    println!(
        "{:<12} {:>10} {:>8} {:>12} {:>12}",
        "canvas", "pixels", "x area", "ms/frame", "Mpix/s"
    );
    let frames = 90u64;
    let mut base: Option<f64> = None;
    for (w, h) in [(160u32, 90u32), (320, 180), (640, 360), (1280, 720)] {
        let root = dir.join("area");
        let _ = std::fs::create_dir_all(&root);
        let name = format!("src_{w}x{h}.mkv");
        make_source(&root, &name, frames as u32, w, h);
        let film = film_for(&name, w, h, frames as i64, 1);
        let plan = Plan::compile(&film).expect("a valid plan");
        let raw = decode_frame(&root, &plan.layers[0], w, h);
        let parts = composite_parts(&raw, w, h, frames, 1);
        let per_frame = parts.total.as_secs_f64() * 1000.0 / frames as f64;
        let pixels = (w as u64) * (h as u64);
        let first = *base.get_or_insert(per_frame);
        let size = format!("{w}x{h}");
        let mpix = (pixels * frames) as f64 / 1.0e6 / parts.total.as_secs_f64();
        println!(
            "{size:<12} {pixels:>10} {:>7.1}x {per_frame:>12.2} {mpix:>12.2}",
            per_frame / first
        );
    }
    println!(
        "(a linear cost would make ms/frame grow with area; a fixed per-frame cost would not move)"
    );
}

fn frames_sweep(dir: &Path) {
    println!("\n================ cost vs frame count (640x360, composite only) ================");
    println!("{:<10} {:>12} {:>12}", "frames", "ms/frame", "Mpix/s");
    let (w, h) = CANVAS;
    let pixels = (w as u64) * (h as u64);
    let root = dir.join("frames");
    let _ = std::fs::create_dir_all(&root);
    let longest = 270u64;
    let name = format!("src_{w}x{h}.mkv");
    make_source(&root, &name, longest as u32, w, h);
    let film = film_for(&name, w, h, longest as i64, 1);
    let plan = Plan::compile(&film).expect("a valid plan");
    let raw = decode_frame(&root, &plan.layers[0], w, h);
    for frames in [30u64, 90, 270] {
        let parts = composite_parts(&raw, w, h, frames, 1);
        let per_frame = parts.total.as_secs_f64() * 1000.0 / frames as f64;
        println!(
            "{frames:<10} {per_frame:>12.2} {:>12.2}",
            (pixels * frames) as f64 / 1.0e6 / parts.total.as_secs_f64()
        );
    }
    println!("(composite has no per-frame state to grow, so this is a control)");
}

fn layers_sweep(dir: &Path) {
    println!("\n================ cost vs layer count (640x360, 90 frames) ================");
    println!(
        "{:<8} {:>12} {:>12} {:>14}",
        "layers", "ms/frame", "vs 1 layer", "Mpix/s"
    );
    let (w, h) = CANVAS;
    let pixels = (w as u64) * (h as u64);
    let frames = 90u64;
    let root = dir.join("layers");
    let _ = std::fs::create_dir_all(&root);
    let name = format!("src_{w}x{h}.mkv");
    make_source(&root, &name, frames as u32, w, h);
    let mut base: Option<f64> = None;
    for layers in 1..=3usize {
        let film = film_for(&name, w, h, frames as i64, layers);
        let per_frame = time(|| render_once(&root, &film, frames, w, h, Threads::default()))
            .as_secs_f64()
            * 1000.0
            / frames as f64;
        let first = *base.get_or_insert(per_frame);
        let total_mpix = (pixels * frames * layers as u64) as f64 / 1.0e6;
        println!(
            "{layers:<8} {per_frame:>12.2} {:>11.2}x {:>14.2}",
            per_frame / first,
            total_mpix / (per_frame / 1000.0 * frames as f64)
        );
    }
    println!("(decode + composite together; each live layer is one more decoder)");
}

fn decoder_open_cost(dir: &Path) {
    println!("\n================ cost of opening one decoder ================");
    let (w, h) = CANVAS;
    let root = dir.join("layers");
    let _ = std::fs::create_dir_all(&root);
    let name = format!("src_{w}x{h}.mkv");
    make_source(&root, &name, 30, w, h);
    let film = film_for(&name, w, h, 30, 1);
    let plan = Plan::compile(&film).expect("a valid plan");
    let layer = &plan.layers[0];
    let openings = 20;
    let elapsed = time(|| {
        for _ in 0..openings {
            let decoder = Decoder::open(
                layer,
                &root,
                Frame(0),
                w,
                h,
                &DecodeConfig::default(),
                &layer.clip_id,
                None,
            )
            .expect("a decoder");
            let _ = decoder.finish();
        }
    });
    println!(
        "opening and closing a decoder: {:.1} ms each ({openings} of them)",
        elapsed.as_secs_f64() * 1000.0 / openings as f64
    );
    println!("(a film is one of these per layer activation, not one per frame)");
}

// ===========================================================================
// Peak working set
// ===========================================================================

fn peak_working_set(dir: &Path) {
    println!("\n================ peak working set of a delivery render ================");
    let (w, h) = CANVAS;
    let frames = 90u64;
    let root = dir.join("peak");
    let _ = std::fs::create_dir_all(&root);
    let name = format!("src_{w}x{h}.mkv");
    let source = make_source(&root, &name, frames as u32, w, h);
    let exe = std::env::current_exe().expect("this example binary");
    let output = Command::new(exe)
        .args([
            "child",
            &root.display().to_string(),
            &source.display().to_string(),
            &frames.to_string(),
        ])
        .output()
        .expect("the example can re-run itself");
    let text = String::from_utf8_lossy(&output.stdout);
    match text.lines().find_map(|l| {
        l.find("PEAK_BYTES=")
            .map(|at| &l[at + "PEAK_BYTES=".len()..])
    }) {
        Some(line) => {
            let bytes: u64 = line
                .split_whitespace()
                .next()
                .unwrap_or(line)
                .parse()
                .unwrap_or(0);
            println!(
                "{frames} frames at {w}x{h}: {:.1} MB peak working set",
                bytes as f64 / 1048576.0
            );
        }
        None => {
            println!("child reported no peak; its output was:\n{text}");
            println!("stderr:\n{}", String::from_utf8_lossy(&output.stderr));
        }
    }
}

/// The child half: render and encode one film, then report this process's own
/// high-water mark. A parent that measured in-process would report the harness.
fn child(args: &[String]) {
    let root = PathBuf::from(&args[0]);
    let source = PathBuf::from(&args[1]);
    let frames: i64 = args[2].parse().expect("a frame count");
    let (w, h) = CANVAS;
    let name = source
        .file_name()
        .expect("a file name")
        .to_string_lossy()
        .into_owned();
    let film = film_for(&name, w, h, frames, 1);
    delivery_once(
        &root,
        &film,
        frames as u64,
        w,
        h,
        "peak.mp4",
        Threads::default(),
    );
    println!("PEAK_BYTES={}", peak_working_set_bytes());
}

#[cfg(windows)]
fn peak_working_set_bytes() -> u64 {
    let script = format!("(Get-Process -Id {}).PeakWorkingSet64", std::process::id());
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .expect("PowerShell can read a process high-water mark");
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
            return rest
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<u64>()
                .expect("kB")
                * 1024;
        }
    }
    panic!("no VmHWM in /proc/self/status");
}

// ===========================================================================
// Fixtures
// ===========================================================================

fn bench_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/throughput");
    std::fs::create_dir_all(&dir).expect("bench dir is creatable inside the project");
    dir.canonicalize()
        .expect("the bench dir exists once created")
}

fn time<T>(mut body: impl FnMut() -> T) -> Duration {
    let start = Instant::now();
    let out = body();
    let elapsed = start.elapsed();
    std::hint::black_box(out);
    elapsed
}

/// The fastest of `runs` trials.
///
/// A single sample on this machine is not a measurement: a stray ffmpeg or a
/// background build moves a stage by 3x while leaving the others alone, which
/// is how a real improvement looks like a regression. The minimum is the sample
/// least contaminated by whatever else the machine was doing, and it is the
/// same convention every other benchmark in the ecosystem uses.
fn best_of(runs: u64, mut body: impl FnMut() -> Duration) -> Duration {
    let mut best = Duration::MAX;
    for _ in 0..runs {
        best = best.min(body());
    }
    best
}

/// The fastest elapsed time over `runs` executions of `body`.
fn timed(runs: u64, mut body: impl FnMut()) -> Duration {
    let mut best = Duration::MAX;
    for _ in 0..runs {
        let start = Instant::now();
        body();
        best = best.min(start.elapsed());
    }
    best
}

/// A lossless clip whose every frame differs, so a reused frame cannot hide a
/// missing one.
fn make_source(dir: &Path, name: &str, frames: u32, w: u32, h: u32) -> PathBuf {
    let path = dir.join(name);
    if path.exists() {
        return path;
    }
    let fps: Fps = RATE.parse().expect("a rate");
    let seconds = frames as f64 * fps.den as f64 / fps.num as f64;
    let lavfi = format!("testsrc2=size={w}x{h}:rate={RATE}:duration={seconds:.6}");
    let status = Command::new(film_exec::tool_path("ffmpeg").expect("ffmpeg"))
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            &lavfi,
            "-frames:v",
            &frames.to_string(),
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "yuv420p",
            &path.display().to_string(),
        ])
        .status()
        .expect("ffmpeg runs");
    assert!(status.success(), "making {name} failed");
    path
}

/// A film with `layers` video tracks, all showing the same asset over the whole
/// range. One track is the ordinary case; three is what a layered composite costs.
fn film_for(name: &str, w: u32, h: u32, frames: i64, layers: usize) -> Film {
    let fps: Fps = RATE.parse().expect("a rate");
    let mut film = Film::new("throughput", fps, w, h);
    film.assets.push(asset(name, fps, w, h, frames));
    film.tracks = (0..layers)
        .map(|i| Track {
            id: format!("V{i}"),
            kind: TrackKind::Video,
            // Each layer a distinct order: two video tracks sharing one is E034,
            // and a benchmark that refused to compile would not measure anything.
            order: i,
            muted: false,
            clips: vec![Clip {
                id: format!("c{i}"),
                asset: "a".to_string(),
                src_in: Frame(0),
                src_out: Frame(frames),
                at: Frame(0),
                speed: 1.0,
                speed_curve: None,
                opacity: 1.0,
                blend: film_ir::BlendMode::Normal,
                grade: None,
                pivot: None,
                transition_in: None,
                filters: Vec::new(),
                caption: None,
                intent: None,
                evidence: None,
            }],
        })
        .collect();
    film
}

fn asset(path: &str, rate: Fps, w: u32, h: u32, frames: i64) -> Asset {
    let f: Fps = RATE.parse().expect("a rate");
    Asset {
        id: "a".to_string(),
        path: path.to_string(),
        media: MediaInfo {
            duration: frames as f64 * rate.den as f64 / rate.num as f64,
            kind: MediaKind::Video,
            width: Some(w),
            height: Some(h),
            fps: f,
            video_codec: Some("ffv1".into()),
            pix_fmt: Some("yuv420p".into()),
            has_audio: Some(false),
            audio_codec: None,
            audio_channels: None,
            sample_rate: None,
            size_bytes: None,
            colour: None,
        },
        rights: None,
        shots: Vec::new(),
        frames: None,
    }
}
