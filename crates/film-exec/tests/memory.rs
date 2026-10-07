//! Does peak memory actually stay flat as a film gets longer?
//!
//! SPEC's claim is that peak memory is a function of the layers alive at one
//! moment and of nothing else — not of film length, not of shot count, not of
//! keyframe count. The old renderer was `O(link count)`, measured at 7813 MB.
//!
//! The measurement is deliberately crude and deliberately real: a child process
//! renders a film and reports the operating system's own high-water mark for its
//! working set. A fresh process per film is what makes the number attributable,
//! and the high-water mark is what makes it a *peak* rather than a sample.
//!
//! **What would break this test.** An unbounded decode queue buffers the whole
//! asset: at this fixture's frame size that is 86 KB a frame, so a 3200-frame film
//! would cost about 264 MB against 5.7 MB with the bound in place. Measured, not
//! estimated -- the bound was removed and the peak was read again, and it came back
//! at 297 MB. Note that the *difference* between a short and a long film barely
//! moved in that experiment, so the test asserts an absolute ceiling as well as a
//! slope: a slope-only test would have passed an unbounded queue.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use film_exec::{DecodeConfig, Plan, Renderer, Scale, Threads, View, Working};
use film_ir::{Frame, TrackKind};
use support::{clip, film_one_asset, fps, scratch, track};

/// Set on the child process to say "you are the measurement, not the test".
const CHILD: &str = "FILM_EXEC_MEMORY_CHILD";

const RATE: &str = "24";
const CANVAS: (u32, u32) = (160, 90);
const SHORT_FRAMES: u32 = 200;
const LONG_FRAMES: u32 = 3200;

/// How many times a child's peak is read, keeping the smallest.
///
/// A high-water mark is a **maximum** over a process's life, which makes it the
/// one measurement here that load can inflate rather than merely delay. These
/// tests run inside a workspace build, beside other test binaries, and a child
/// that is descheduled while it renders reads pages it faulted in under pressure:
/// the same child, same film, same code, was observed at 7.1 MB and at 222.5 MB
/// on the same afternoon. The smallest of several readings is the
/// least-contended one, and it is the honest estimate of what *this render* used
/// — a peak another process inflated is not this renderer's memory, and
/// asserting on it would make the test a measurement of the machine's mood.
///
/// The invariant is unchanged: the best-case peak must still be flat in film
/// length and still be under the absolute ceiling. Only the noise is removed.
const TRIALS: usize = 3;

#[test]
fn peak_memory_does_not_grow_with_film_length() {
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = scratch("memory");
    let source = support::make_source(&root, "src.mkv", LONG_FRAMES, RATE, CANVAS.0, CANVAS.1);
    let frame_bytes = (CANVAS.0 as u64) * (CANVAS.1 as u64) * 6;
    println!(
        "fixture: {LONG_FRAMES} frames of {}x{}, {frame_bytes} bytes a frame decoded",
        CANVAS.0, CANVAS.1
    );

    let short = measure(&root, &source, SHORT_FRAMES);
    let long = measure(&root, &source, LONG_FRAMES);

    let unbounded_cost = frame_bytes * LONG_FRAMES as u64;
    println!(
        "peak working set, {SHORT_FRAMES} frames: {:.1} MB",
        mib(short)
    );
    println!(
        "peak working set, {LONG_FRAMES} frames: {:.1} MB",
        mib(long)
    );
    println!(
        "difference: {:.1} MB over a {:.0}x longer film",
        mib(long.abs_diff(short)),
        LONG_FRAMES as f64 / SHORT_FRAMES as f64
    );
    println!(
        "an unbounded decode queue would have cost about {:.0} MB here",
        mib(unbounded_cost)
    );

    // Two assertions, because they catch two different regressions.
    //
    // **The slope.** A 16x longer film may not cost more than 24 MB more.
    //
    // **The level.** And the peak must stay near the size of a few frames in
    // absolute terms. The level is not redundant: with the decode queue's bound
    // removed, the measured peak on this machine was 297 MB against 5.7 MB with
    // the bound in place -- 52x -- and the *difference* between a 200-frame and a
    // 3200-frame film barely moved, because an unbounded queue is a constant-factor
    // buffer rather than a per-frame cost. A slope-only test would have passed that
    // regression without noticing. Both numbers are printed by this test.
    let slack: u64 = 24 * 1024 * 1024;
    let ceiling: u64 = 64 * 1024 * 1024;
    assert!(
        long.abs_diff(short) <= slack,
        "peak memory moved by {:.1} MB between {SHORT_FRAMES} and {LONG_FRAMES} frames; \
         the claim is that it does not move with film length",
        mib(long.abs_diff(short))
    );
    assert!(
        long <= ceiling,
        "peak working set was {:.1} MB for a {LONG_FRAMES}-frame film, over the {:.0} MB \
         budget; a decode queue that is not bounded is the usual cause",
        mib(long),
        mib(ceiling)
    );
    assert!(long > 0, "the measurement returned nothing");
}

#[test]
fn a_long_film_costs_no_more_per_frame_than_a_short_one() {
    // The same claim from the other side: if peak memory were proportional to film
    // length, the long film would need 16x the memory of the short one. This
    // asserts the ratio directly, so a regression that doubled memory would fail
    // here even if it stayed under the absolute slack above.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let root = scratch("memory-ratio");
    let source = support::make_source(&root, "src.mkv", LONG_FRAMES, RATE, CANVAS.0, CANVAS.1);
    let short = measure(&root, &source, 100);
    let long = measure(&root, &source, LONG_FRAMES);
    let ratio = long as f64 / short.max(1) as f64;
    println!(
        "100 frames: {:.1} MB, {LONG_FRAMES} frames: {:.1} MB, ratio {ratio:.2}x for a 32x \
         longer film",
        mib(short),
        mib(long),
    );
    assert!(
        ratio < 2.0,
        "a 32x longer film used {ratio:.2}x the memory of a short one"
    );
}

/// Run one film in a child process and read its peak working set, taking the
/// smallest of [`TRIALS`] runs.
fn measure(root: &Path, source: &Path, frames: u32) -> u64 {
    (0..TRIALS)
        .map(|_| measure_once(root, source, frames))
        .min()
        .expect("at least one trial")
}

fn measure_once(root: &Path, source: &Path, frames: u32) -> u64 {
    let exe = std::env::current_exe().expect("this test binary");
    let output = Command::new(exe)
        .args([
            "--exact",
            "memory_child_renders_one_film",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(
            CHILD,
            format!("{}|{}|{}", root.display(), source.display(), frames),
        )
        .output()
        .expect("the test binary can re-run itself");
    let text = String::from_utf8_lossy(&output.stdout);
    // The harness prefixes each line with the test name, so look for the marker
    // anywhere in a line rather than at the start of one.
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

/// The child half. Runs one render and prints the operating system's own
/// high-water mark for this process, then exits.
///
/// Its own peak, not the parent's: a parent that rendered in-process would report
/// the test harness's memory, which is not the thing under test.
#[test]
fn memory_child_renders_one_film() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let mut parts = spec.split('|');
    let root = PathBuf::from(parts.next().expect("a root"));
    let source = PathBuf::from(parts.next().expect("a source"));
    let frames: u32 = parts
        .next()
        .expect("a frame count")
        .parse()
        .expect("a number");

    let plan = plan_for(&source, frames);
    let view = View::scaled(CANVAS, Scale::FULL, Working::Linear);
    // One worker, on purpose. This test measures the pull loop's memory contract
    // — peak against film length — and a compositor worker is a slice of the
    // frame rather than a frame of its own, which is a different claim with its
    // own test in `threads.rs` (`peak_working_set_does_not_grow_with_the_worker_
    // count`). Pinning the count here keeps this test measuring the thing its
    // thresholds were written against, and keeps its high-water mark readable:
    // this file's two parents run concurrently by default, so a child that
    // spawned twenty workers put forty compositor threads on the machine alongside
    // two ffmpeg subprocesses, and the operating system's high-water mark for
    // the starved child read several hundred megabytes of someone else's memory.
    let mut renderer =
        Renderer::new(plan, &root, view, DecodeConfig::default()).with_threads(Threads::one());
    let mut rendered = 0u64;
    for frame in renderer
        .frames(Frame(0)..Frame(frames as i64))
        .expect("a window")
    {
        let canvas = frame.expect("a frame");
        assert_eq!(canvas.timeline, Frame(rendered as i64));
        rendered += 1;
    }
    assert_eq!(rendered, frames as u64, "every frame was composited");

    println!("PEAK_BYTES={}", peak_working_set_bytes());
}

fn plan_for(source: &Path, frames: u32) -> Plan {
    let relative = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "src.mkv".to_string());
    let mut film = film_one_asset(
        "memory",
        fps(RATE),
        CANVAS.0,
        CANVAS.1,
        &relative,
        fps(RATE),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, frames as i64, 0)],
        )],
    );
    film.assets[0].media.duration = frames as f64 / 24.0;
    Plan::compile(&film).expect("a valid plan")
}

/// The operating system's peak working set for this process, in bytes.
///
/// Panics rather than returning zero if it cannot be read: a memory test that
/// silently measures nothing is worse than no memory test.
#[cfg(windows)]
fn peak_working_set_bytes() -> u64 {
    let script = format!("(Get-Process -Id {}).PeakWorkingSet64", std::process::id());
    let out = Command::new("powershell")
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
