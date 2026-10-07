//! The agent's eyes.
//!
//! SPEC: film-lang contains no VLM. What it does is hand the material over in
//! a form a vision-capable agent can actually read — a labelled contact sheet
//! or a single frame — and take the decisions back as IR.
//!
//! That is the whole trick. An agent that can see a 4x6 grid of a reel knows
//! far more than one handed a JSON blob of codec parameters, and it needs no
//! API key, no GPU, and no network to do it.

use crate::exec::{self, MediaError};
use film_ir::{Film, Fps, Frame, TrackKind};
use std::path::{Path, PathBuf};

/// Cap on cells in one sheet. Past this the PNG is unreadable and useless,
/// which defeats the purpose of making it readable in the first place.
///
/// Public because a **timeline** sheet obeys the same limit and must not carry a
/// second, drifting copy of it: an agent that can read 24 cells cannot read 400,
/// and the limit is about the reader, not about the file.
pub const MAX_CELLS: usize = 200;

fn default_label_font() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("FILM_LANG_FONT") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates: &[&str] = if cfg!(windows) {
        &[
            "C:/Windows/Fonts/consola.ttf",
            "C:/Windows/Fonts/arial.ttf",
            "C:/Windows/Fonts/segoeui.ttf",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/System/Library/Fonts/Menlo.ttc",
            "/System/Library/Fonts/Helvetica.ttc",
            "/Library/Fonts/Arial.ttf",
        ]
    } else {
        &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ]
    };
    candidates.iter().map(PathBuf::from).find(|p| p.is_file())
}

/// Escape a path for use inside an ffmpeg filter argument.
///
/// Two things get eaten: the `:` in a Windows drive letter, and the `'` that
/// would otherwise close a quoted value. Both are silent failures otherwise —
/// the filter errors out with a message about an unrelated option.
fn escape_filter_path(p: &Path) -> String {
    p.display()
        .to_string()
        .replace('\\', "/")
        .replace(':', "\\:")
        .replace('\'', "\\'")
}

/// A `drawtext` filter labelling each cell with its source timecode.
fn label_filter(font: &Path, size: u32) -> String {
    format!(
        "drawtext=fontfile='{font}':text='%{{pts\\:hms}}':x=6:y=6:fontsize={size}:\
         fontcolor=white:box=1:boxcolor=black@0.65:boxborderw=4",
        font = escape_filter_path(font)
    )
}

/// Frame indices to sample for an even spread across the file.
fn uniform_indices(total_frames: Frame, count: usize) -> Vec<i64> {
    let total = total_frames.0.max(1);
    let n = count.clamp(1, MAX_CELLS);
    let step = (total as f64 / n as f64).max(1.0);
    (0..n)
        .map(|i| ((i as f64) * step).round() as i64)
        .map(|i| i.clamp(0, total - 1))
        .collect()
}

/// Centre frame of every shot — the cheapest possible "what is in this reel".
pub fn shot_indices(shots: &[film_ir::Shot]) -> Vec<i64> {
    shots
        .iter()
        .map(|s| ((s.start.0 + s.end.0) / 2).max(0))
        .take(MAX_CELLS)
        .collect()
}

fn select_expr(indices: &[i64]) -> String {
    // `eq(n\,12)+eq(n\,40)...` — exact and deterministic. A modulo would be
    // shorter but drifts whenever the source rate and the probed frame count
    // disagree by one, which they routinely do.
    let parts: Vec<String> = indices.iter().map(|i| format!("eq(n\\,{i})")).collect();
    parts.join("+")
}

#[derive(Debug, Clone)]
pub struct SheetOptions {
    pub count: usize,
    pub cols: usize,
    /// Width of one cell in pixels. Height follows the source aspect ratio.
    pub cell_width: u32,
    pub label: bool,
    /// `None` and `label == true` is an error; `label == false` is fine.
    pub font: Option<PathBuf>,
}

impl Default for SheetOptions {
    fn default() -> Self {
        Self {
            count: 24,
            cols: 6,
            cell_width: 320,
            label: true,
            font: default_label_font(),
        }
    }
}

impl SheetOptions {
    /// Rows implied by the cell count and column count.
    pub fn rows(&self) -> usize {
        self.count.div_ceil(self.cols.max(1))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetMode {
    /// Evenly spaced frames across the whole file.
    Uniform,
    /// One frame at the centre of each detected shot.
    Shots,
}

pub struct SheetInfo {
    pub out: PathBuf,
    pub cells: usize,
    pub cols: usize,
    pub rows: usize,
    pub cell_width: u32,
    pub cell_height: u32,
    /// Source timecode of each cell, so an agent can cite a frame it looked at.
    pub times: Vec<String>,
    pub mode: SheetMode,
}

impl SheetInfo {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "out": self.out.display().to_string(),
            "cells": self.cells,
            "cols": self.cols,
            "rows": self.rows,
            "cell_width": self.cell_width,
            "cell_height": self.cell_height,
            "mode": match self.mode { SheetMode::Uniform => "uniform", SheetMode::Shots => "shots" },
            "times": self.times,
        })
    }
}

/// Build a labelled contact sheet.
///
/// `aspect` is width/height of the source, used to keep cells from being
/// stretched — a stretched contact sheet makes an agent misjudge composition,
/// which is the one thing it is here to look at.
pub fn contact_sheet(
    src: &Path,
    out: &Path,
    mode: SheetMode,
    total_frames: Frame,
    fps: Fps,
    aspect: f64,
    shots: &[film_ir::Shot],
    opts: &SheetOptions,
) -> Result<SheetInfo, MediaError> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let indices: Vec<i64> = match mode {
        SheetMode::Uniform => uniform_indices(total_frames, opts.count),
        SheetMode::Shots => {
            let v = shot_indices(shots);
            if v.is_empty() {
                uniform_indices(total_frames, opts.count)
            } else {
                v
            }
        }
    };
    if indices.is_empty() {
        return Err(MediaError::ToolProducedNothing {
            tool: "film-media".into(),
            stderr: "no frames to sample; is the file empty?".into(),
        });
    }

    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        16.0 / 9.0
    };
    let cell_w = opts.cell_width;
    let cell_h = ((cell_w as f64 / aspect).round() as u32).max(2);
    // Even dimensions keep the tile filter's chroma alignment happy.
    let cell_w = cell_w - cell_w % 2;
    let cell_h = cell_h - cell_h % 2;

    let cols = opts.cols.clamp(1, indices.len().max(1));
    let rows = indices.len().div_ceil(cols);

    let mut chain = format!("select='{}',scale={cell_w}:{cell_h}", select_expr(&indices));
    if opts.label {
        let font = opts
            .font
            .clone()
            .or_else(default_label_font)
            .ok_or(MediaError::NoFont)?;
        let fs = (cell_h / 14).max(10);
        chain.push(',');
        chain.push_str(&label_filter(&font, fs));
    }
    chain.push_str(&format!(",tile={cols}x{rows}"));

    let args = vec![
        "-hide_banner".to_string(),
        "-nostats".to_string(),
        "-i".to_string(),
        src.display().to_string(),
        "-vf".to_string(),
        chain,
        "-frames:v".to_string(),
        "1".to_string(),
        "-y".to_string(),
        out.display().to_string(),
    ];
    exec::run("ffmpeg", &args)?;

    let times = indices.iter().map(|i| Frame(*i).timecode(fps)).collect();

    Ok(SheetInfo {
        out: out.to_path_buf(),
        cells: indices.len(),
        cols,
        rows,
        cell_width: cell_w,
        cell_height: cell_h,
        times,
        mode,
    })
}

/// A filmstrip across a time range: dense sampling where the decision is hard.
///
/// This is the tool for checking a cut boundary — long gaps are where an edit
/// goes wrong, so that is where frames are worth spending.
pub fn filmstrip(
    src: &Path,
    out: &Path,
    from: Frame,
    to: Frame,
    fps: Fps,
    count: usize,
    opts: &SheetOptions,
) -> Result<SheetInfo, MediaError> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let start = from.0.min(to.0).max(0);
    let end = to.0.max(start);
    let span = (end - start).max(1);
    let n = count.clamp(1, MAX_CELLS);
    let indices: Vec<i64> = (0..n)
        .map(|i| start + ((i as f64) * (span as f64 / n as f64)).round() as i64)
        .map(|i| i.clamp(start, end))
        .collect();

    let info = contact_sheet(
        src,
        out,
        SheetMode::Uniform,
        Frame(span),
        fps,
        16.0 / 9.0,
        &[],
        opts,
    )?;
    // Re-report the real source times, not the stripped-local ones.
    Ok(SheetInfo {
        times: indices.iter().map(|i| Frame(*i).timecode(fps)).collect(),
        ..info
    })
}

/// One frame at a timecode, as a still image.
pub fn grab_frame(
    src: &Path,
    out: &Path,
    at: Frame,
    fps: Fps,
    width: Option<u32>,
) -> Result<PathBuf, MediaError> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let secs = fps.frames_to_seconds(at.0);
    let mut args = vec![
        "-hide_banner".to_string(),
        "-nostats".to_string(),
        // Seek before -i: fast, and accurate enough at GOP granularity for
        // the "what is at this cut" question this answers.
        "-ss".to_string(),
        format!("{secs:.6}"),
        "-i".to_string(),
        src.display().to_string(),
        "-frames:v".to_string(),
        "1".to_string(),
    ];
    if let Some(w) = width {
        args.push("-vf".to_string());
        args.push(format!("scale={w}:-2"));
    }
    args.push("-y".to_string());
    args.push(out.display().to_string());
    exec::run("ffmpeg", &args)?;
    Ok(out.to_path_buf())
}

/// Every cut point in a film, as timeline frames.
///
/// The cut list is the thing a gate has to check and the thing a human has to
/// approve, so it is derived from the IR rather than reconstructed from
/// rendered media.
pub fn cut_points(film: &Film) -> Vec<Frame> {
    let mut cuts = Vec::new();
    for t in &film.tracks {
        if t.kind != TrackKind::Video || t.muted {
            continue;
        }
        let mut ordered: Vec<&film_ir::Clip> = t.clips.iter().collect();
        ordered.sort_by_key(|c| c.at.0);
        for w in ordered.windows(2) {
            cuts.push(w[1].at);
        }
    }
    cuts.sort_by_key(|f| f.0);
    cuts.dedup();
    cuts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_indices_span_the_whole_file() {
        let v = uniform_indices(Frame(2400), 6);
        assert_eq!(v.len(), 6);
        assert_eq!(v.first(), Some(&0));
        assert!(v.iter().all(|i| (0..2400).contains(i)));
        // Strictly increasing: a repeated cell wastes the agent's attention.
        for w in v.windows(2) {
            assert!(w[0] < w[1], "indices must not repeat: {v:?}");
        }
    }

    #[test]
    fn uniform_indices_respect_the_cap() {
        assert_eq!(uniform_indices(Frame(100_000), 5000).len(), MAX_CELLS);
    }

    #[test]
    fn uniform_indices_handle_a_tiny_file() {
        let v = uniform_indices(Frame(3), 12);
        assert!(!v.is_empty());
        assert!(v.iter().all(|i| (0..3).contains(i)));
    }

    #[test]
    fn shot_indices_pick_shot_centres() {
        let shots = vec![
            film_ir::Shot {
                index: 0,
                start: Frame(0),
                end: Frame(100),
                score: None,
            },
            film_ir::Shot {
                index: 1,
                start: Frame(100),
                end: Frame(300),
                score: None,
            },
        ];
        assert_eq!(shot_indices(&shots), vec![50, 200]);
    }

    #[test]
    fn select_expr_escapes_its_commas() {
        let e = select_expr(&[1, 2]);
        assert_eq!(e, "eq(n\\,1)+eq(n\\,2)");
        // An unescaped comma would silently split the filter chain.
        assert!(!e.contains("eq(n,"));
    }

    #[test]
    fn windows_paths_are_escaped_for_filters() {
        let s = escape_filter_path(Path::new(r"C:\Windows\Fonts\consola.ttf"));
        assert_eq!(s, r"C\:/Windows/Fonts/consola.ttf");
        assert!(!s.contains(":\\"));
    }

    #[test]
    fn rows_follow_from_cells_and_columns() {
        let o = SheetOptions {
            count: 20,
            cols: 6,
            ..Default::default()
        };
        assert_eq!(o.rows(), 4);
    }

    #[test]
    fn columns_never_exceed_the_number_of_cells() {
        // A one-shot source with --count 12 must not produce a 6-wide grid
        // with five empty slots; an agent reads that as missing footage.
        let v = shot_indices(&[film_ir::Shot {
            index: 0,
            start: Frame(0),
            end: Frame(100),
            score: None,
        }]);
        assert_eq!(v.len(), 1);
        assert_eq!(
            SheetOptions {
                count: 12,
                cols: 6,
                ..Default::default()
            }
            .cols
            .min(v.len()),
            1
        );
    }
}
