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
use film_exec::decode::{DecodeConfig, Decoder, RawFrame, to_working};
use film_exec::encode::{EncodeSpec, Encoder, to_yuv444p16};
use film_exec::geom::{Placed, Transform};
use film_exec::grade::Grade;
use film_exec::plan::{Layer, Plan, SourceColour};
use film_exec::{Canvas, Renderer, Scale, View, Working};
use film_ir::{
    Asset, Clip, Film, Fps, Frame, MediaInfo, MediaKind, Track, TrackKind,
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
    match film_exec::tool_path("ffmpeg") {
        Ok(p) if p.is_file() => {}
        _ => {
            eprintln!("ffmpeg is not usable here; nothing to measure");
            std::process::exit(1);
        }
    }
    let dir = bench_dir();
    println!("bench dir: {}", dir.display());
    println!("{} threads, release profile", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0));

    stage_table(&dir);
    area_sweep(&dir);
    frames_sweep(&dir);
    layers_sweep(&dir);
    decoder_open_cost(&dir);
    peak_working_set(&dir);
}

// ===========================================================================
// The stage table
// ===========================================================================

fn stage_table(dir: &Path) {
    let frames = 240u64;
    let (w, h) = CANVAS;
    println!("\n================ stages, {} frames at {w}x{h} ================", frames);
    let root = dir.join("stages");
    let _ = std::fs::create_dir_all(&root);
    make_source(&root, &format!("src_{w}x{h}.mkv"), frames as u32, w, h);
    let film = film_for(&format!("src_{w}x{h}.mkv"), w, h, frames as i64, 1);
    let plan = Plan::compile(&film).expect("a valid plan");
    let layer = &plan.layers[0];
    let pixels = (w as u64) * (h as u64);

    let decode = time(|| {
        decode_once(&root, layer, frames, w, h)
    });

    // One decoded frame, held. This is what the pull loop already keeps.
    let raw = decode_frame(&root, layer, w, h);

    let parts = composite_parts(&raw, w, h, frames);
    let composite = parts.total;

    let (convert, write) = encode_parts(&root, &film, frames, w, h);

    let render = time(|| {
        render_once(&root, &film, frames, w, h)
    });

    let delivery = time(|| {
        delivery_once(&root, &film, frames, w, h, "delivery.mp4")
    });

    let mpix = (pixels * frames) as f64 / 1.0e6;
    println!("\n{:<44} {:>10} {:>10} {:>12}", "stage", "total ms", "ms/frame", "Mpix/s");
    println!("{}", "-".repeat(80));
    row("decode only (subprocess + pipe + split)", decode, frames, pixels);
    println!();
    row("composite total (no subprocess)", composite, frames, pixels);
    println!("  --- composite broken down ---");
    row("  to_working (yuv -> working RGB)", parts.to_working, frames, pixels);
    row("  geom::draw (resample)", parts.draw, frames, pixels);
    row("  grade::apply_covered", parts.grade, frames, pixels);
    row("  blend::paint_into", parts.blend, frames, pixels);
    println!();
    row("encode convert only (RGB -> yuv444p16)", convert, frames, pixels);
    row("encode write only (convert + pipe)", write, frames, pixels);
    println!();
    row("render loop (decode + composite)", render, frames, pixels);
    row("delivery (render + encode)", delivery, frames, pixels);
    println!("{}", "-".repeat(80));
    println!("delivery moved {mpix:.1} Mpix in {:.2} s", delivery.as_secs_f64());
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
fn composite_parts(raw: &RawFrame, w: u32, h: u32, iterations: u64) -> CompositeParts {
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
        step(raw, &mut scratch, &mut placed, &mut canvas, &transform, &setting, paint, picture);
    }

    let total = time(|| {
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
    let to_working_time = time(|| {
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
    let draw = time(|| {
        for _ in 0..iterations {
            transform.draw(
                std::hint::black_box(&mut placed),
                std::hint::black_box(&scratch),
                picture,
            );
        }
    });

    let grade_time = time(|| {
        for _ in 0..iterations {
            setting.apply_covered(
                std::hint::black_box(&mut placed.rgb),
                std::hint::black_box(&placed.covered),
            );
        }
    });

    let blend_time = time(|| {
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
        let frame = decoder
            .frame_at(Frame(i as i64))
            .expect("a decoded frame");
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

fn render_once(root: &Path, film: &Film, frames: u64, w: u32, h: u32) {
    let plan = Plan::compile(film).expect("a valid plan");
    let view = View::scaled((w, h), Scale::FULL, plan.working);
    let mut renderer = Renderer::new(plan, root, view, DecodeConfig::default());
    for frame in renderer
        .frames(Frame(0)..Frame(frames as i64))
        .expect("a window")
    {
        let canvas = frame.expect("a frame");
        std::hint::black_box(canvas.checksum());
    }
}

fn delivery_once(root: &Path, film: &Film, frames: u64, w: u32, h: u32, name: &str) {
    let fps: Fps = RATE.parse().expect("a rate");
    let plan = Plan::compile(film).expect("a valid plan");
    let view = View::scaled((w, h), Scale::FULL, plan.working);
    let spec = EncodeSpec::new(w, h, fps);
    let mut renderer = Renderer::new(plan, root, view, DecodeConfig::default());
    let out = root.join(name);
    let mut encoder = Encoder::open(&out, &spec).expect("an encoder");
    for frame in renderer
        .frames(Frame(0)..Frame(frames as i64))
        .expect("a window")
    {
        let canvas = frame.expect("a frame");
        encoder.write(&canvas).expect("a written frame");
    }
    encoder.finish().expect("a finished encode");
}

fn encode_parts(root: &Path, _film: &Film, frames: u64, w: u32, h: u32) -> (Duration, Duration) {
    let fps: Fps = RATE.parse().expect("a rate");
    let mut canvas = Canvas::sized(w, h, Working::Linear, Frame(0));
    for (i, v) in canvas.rgb.iter_mut().enumerate() {
        *v = ((i % 251) as f32) / 251.0;
    }
    let spec = EncodeSpec::new(w, h, fps);

    let convert = time(|| {
        for _ in 0..frames {
            let bytes = to_yuv444p16(std::hint::black_box(&canvas), &spec);
            std::hint::black_box(&bytes);
        }
    });

    let write = time(|| {
        let out = root.join("encode_parts.mp4");
        let mut encoder = Encoder::open(&out, &spec).expect("an encoder");
        for _ in 0..frames {
            encoder
                .write(std::hint::black_box(&canvas))
                .expect("a written frame");
        }
        encoder.finish().expect("a finished encode");
    });

    (convert, write)
}

// ===========================================================================
// Sweeps: what is the cost a function of?
// ===========================================================================

fn area_sweep(dir: &Path) {
    println!("\n================ cost vs canvas area (composite only, no subprocess) ================");
    println!("{:<12} {:>10} {:>8} {:>12} {:>12}", "canvas", "pixels", "x area", "ms/frame", "Mpix/s");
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
        let parts = composite_parts(&raw, w, h, frames);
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
    println!("(a linear cost would make ms/frame grow with area; a fixed per-frame cost would not move)");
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
        let parts = composite_parts(&raw, w, h, frames);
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
    println!("{:<8} {:>12} {:>12} {:>14}", "layers", "ms/frame", "vs 1 layer", "Mpix/s");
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
        let per_frame = time(|| render_once(&root, &film, frames, w, h))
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
        .args(["child", &root.display().to_string(), &source.display().to_string(), &frames.to_string()])
        .output()
        .expect("the example can re-run itself");
    let text = String::from_utf8_lossy(&output.stdout);
    match text.lines().find_map(|l| l.find("PEAK_BYTES=").map(|at| &l[at + "PEAK_BYTES=".len()..])) {
        Some(line) => {
            let bytes: u64 = line.split_whitespace().next().unwrap_or(line).parse().unwrap_or(0);
            println!("{frames} frames at {w}x{h}: {:.1} MB peak working set", bytes as f64 / 1048576.0);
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
    let name = source.file_name().expect("a file name").to_string_lossy().into_owned();
    let film = film_for(&name, w, h, frames, 1);
    delivery_once(&root, &film, frames as u64, w, h, "peak.mp4");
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
            return rest.trim().trim_end_matches("kB").trim().parse::<u64>().expect("kB") * 1024;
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
    dir.canonicalize().expect("the bench dir exists once created")
}

fn time<T>(mut body: impl FnMut() -> T) -> Duration {
    let start = Instant::now();
    let out = body();
    let elapsed = start.elapsed();
    std::hint::black_box(out);
    elapsed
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
            "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", &lavfi,
            "-frames:v", &frames.to_string(), "-c:v", "ffv1", "-pix_fmt", "yuv420p",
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
        .map(|i| {
            Track {
                id: format!("V{i}"),
                kind: TrackKind::Video,
                muted: false,
                clips: vec![Clip {
                    id: format!("c{i}"),
                    asset: "a".to_string(),
                    src_in: Frame(0),
                    src_out: Frame(frames),
                    at: Frame(0),
                    speed: 1.0,
                    speed_curve: None,
                    transition_in: None,
                    filters: Vec::new(),
                    caption: None,
                    intent: None,
                    evidence: None,
                }],
            }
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
        },
        rights: None,
        shots: Vec::new(),
        frames: None,
    }
}
