//! `film-lang` — the agent-facing command line.
//!
//! Design constraints that shape every command here (SPEC C7):
//!
//! * **Every command takes `--json`.** An agent reading prose has to guess.
//! * **Errors are actionable.** A message that says what to do next is worth
//!   ten that say what went wrong.
//! * **Nothing here watches video for the agent.** `sheet`, `frame` and `strip`
//!   exist so a vision-capable agent can look; the decisions it makes come back
//!   as IR and nothing else.

mod cmd;
mod out;
mod project;

use clap::{Parser, Subcommand};
use out::{CliError, Out, exit};

#[derive(Parser)]
#[command(
    name = "film-lang",
    version,
    // Audio work is full of negative numbers: -14 LUFS, -6 dB, -23 LU. Without
    // this, `--lufs -14` is parsed as a flag named `-14` and fails in a way
    // that looks like a clap bug rather than a missing option.
    allow_negative_numbers = true,
    allow_hyphen_values = true,
    about = "A frame-exact, deterministically verified cutting engine for agents",
    long_about = "film-lang compiles a validated, frame-exact IR into a deterministic \
                  ffmpeg render, and checks the result with measurable gates.\n\n\
                  An agent decides what to cut; film-lang decides whether the cut is \
                  correct, reproducible, and safe to ship."
)]
struct Cli {
    /// Emit machine-readable JSON on stdout instead of prose.
    #[arg(long, global = true)]
    json: bool,

    /// The film document. Defaults to `project.film` in the working directory.
    #[arg(long, global = true, default_value = "project.film")]
    path: std::path::PathBuf,

    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the IR JSON Schema an agent should read before writing a film.
    Schema(cmd::SchemaArgs),

    // ---- the primary loop: author a file, check it, run it.
    // Everything else is a convenience around these three.

    /// Emit a minimal, already-valid IR to fill in. Probing a source file
    /// makes the result pass `check` before a single field is edited.
    Skeleton(cmd::SkeletonArgs),
    /// Validate a film and report what it will produce. Never writes.
    Check(cmd::CheckArgs),
    /// Apply a JSON patch (add/change/remove by id) atomically.
    Patch(cmd::PatchArgs),
    /// check -> plan -> render -> gate, in one shot.
    Run(cmd::RunArgs),

    /// Print the whole film document.
    Show(cmd::PlainArgs),
    /// Check the film against every structural rule. Exit 1 if it fails.
    Validate(cmd::PlainArgs),
    /// Compare two films: clips added, removed, or changed.
    Diff(cmd::DiffArgs),

    /// Work with source media.
    #[command(subcommand)]
    Asset(cmd::AssetCmd),
    /// Work with timeline tracks.
    #[command(subcommand)]
    Track(cmd::TrackCmd),
    /// Work with timeline clips.
    #[command(subcommand)]
    Clip(cmd::ClipCmd),
    /// Work with subtitle clips.
    #[command(subcommand)]
    Caption(cmd::CaptionCmd),
    /// Delivery audio settings.
    #[command(subcommand)]
    Audio(cmd::AudioCmd),
    /// What film-lang can measure and show.
    #[command(subcommand)]
    Look(cmd::LookCmd),

    /// Compile the IR to ffmpeg arguments without running anything.
    Plan(cmd::OutputArgs),
    /// Render the film.
    Render(cmd::OutputArgs),
    /// Run the quality gates over a rendered file.
    Gate(cmd::GateArgs),
    /// Check the local environment: ffmpeg, ffprobe, fonts, encoders.
    Doctor(cmd::PlainArgs),
}

fn main() {
    let cli = Cli::parse();
    let out = Out::new(cli.json);
    let root = project::root_of(&cli.path);

    let result: Result<(), CliError> = match &cli.command {
        Cmd::Schema(a) => cmd::schema(a, &out),
        Cmd::Skeleton(a) => cmd::skeleton(a, &out),
        Cmd::Check(a) => cmd::check(a, &cli.path, &out),
        Cmd::Patch(a) => cmd::patch(a, &cli.path, &out),
        Cmd::Run(a) => cmd::run(a, &cli.path, &out),
        Cmd::Show(_) => cmd::show(&cli.path, &out),
        Cmd::Validate(_) => cmd::validate(&cli.path, &out),
        Cmd::Diff(a) => cmd::diff(a, &out),
        Cmd::Asset(a) => cmd::asset(a, &cli.path, &root, &out),
        Cmd::Track(a) => cmd::track(a, &cli.path, &out),
        Cmd::Clip(a) => cmd::clip(a, &cli.path, &out),
        Cmd::Caption(a) => cmd::caption(a, &cli.path, &out),
        Cmd::Audio(a) => cmd::audio(a, &cli.path, &out),
        Cmd::Look(a) => cmd::look(a, &cli.path, &root, &out),
        Cmd::Plan(a) => cmd::plan(a, &cli.path, &root, &out),
        Cmd::Render(a) => cmd::render(a, &cli.path, &root, &out),
        Cmd::Gate(a) => cmd::gate(a, &cli.path, &out),
        Cmd::Doctor(_) => cmd::doctor(&out),
    };

    match result {
        Ok(()) => {}
        Err(e) => {
            if e.already_reported() {
                // The command already printed a detailed, structured report.
                std::process::exit(e.code());
            }
            let ctx = serde_json::json!({
                "command": std::env::args().skip(1).collect::<Vec<_>>().join(" "),
            });
            std::process::exit(out.fail(&e, ctx));
        }
    }
    let _ = exit::OK;
}
