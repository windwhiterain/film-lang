//! The decode and encode boundaries: the command lines themselves.
//!
//! These are pure functions, and they are where the "state every colour decision,
//! never infer it" rule is either honoured or quietly broken. The filters are
//! asserted by their *content*, not by the fact that they exist, because the
//! failure mode this project has already suffered three times is a flag that is
//! present, correct-looking, and defaulted to a guess.

mod support;

use std::path::Path;

use film_exec::decode::{decode_args, scale_filter, seek_seconds};
use film_exec::encode::{encode_args, output_filter, to_yuv444p16};
use film_exec::{Canvas, DecodeConfig, EncodeSpec, ExecError, Plan, Scale, Threads, View, Working};
use film_ir::{Frame, TrackKind};
use support::{clip, film_one_asset, fps, track};

fn one_layer_plan(canvas: (u32, u32), asset_rate: &str) -> Plan {
    let film = film_one_asset(
        "args",
        fps("24"),
        canvas.0,
        canvas.1,
        "src.mkv",
        fps(asset_rate),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 48, 0)],
        )],
    );
    Plan::compile(&film).expect("a valid film")
}

#[test]
fn the_decode_filter_states_every_colour_decision_and_never_says_auto() {
    let plan = one_layer_plan((320, 240), "24");
    let filter = scale_filter(&plan.layers[0], 320, 240, &DecodeConfig::default());
    for option in [
        "in_range=",
        "out_range=",
        "in_color_matrix=",
        "out_color_matrix=",
        "in_h_chr_pos=",
        "in_v_chr_pos=",
        "flags=",
    ] {
        assert!(
            filter.contains(option),
            "the scale filter must state {option}: {filter}"
        );
    }
    assert!(
        !filter.contains("auto"),
        "no colour option may be left to ffmpeg's guess: {filter}"
    );
    assert!(
        filter.contains("yuv444p16le"),
        "the compositor never sees subsampled chroma (SPEC C15): {filter}"
    );
    assert!(
        filter.contains("in_range=tv"),
        "limited range is named: {filter}"
    );
    assert!(filter.contains("in_color_matrix=bt709"), "{filter}");
    assert!(
        filter.contains("in_h_chr_pos=128"),
        "centred chroma: {filter}"
    );
}

#[test]
fn the_range_option_reaches_swscale_rather_than_being_decor() {
    // What `in_range` does is control whether a *conversion* happens, so it is
    // only observable when the two ends differ. The decode boundary asks for the
    // same range on both ends — the range arithmetic is done in Rust, from the
    // codes, where it can be tested — and that is not free: naming both ends is
    // what stops ffmpeg inserting a range conversion of its own choosing. This
    // test shows the option is honoured at all by asking for the conversion the
    // decode boundary does *not* want, and checking the bytes move.
    let Some(_) = support::require_ffmpeg() else {
        return;
    };
    let dir = support::scratch("decode-args");
    let source = support::make_source(&dir, "src.mkv", 4, "24", 320, 240);
    let film = film_one_asset(
        "range",
        fps("24"),
        320,
        240,
        "src.mkv",
        fps("24"),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 48, 0)],
        )],
    );

    let decode = |in_range: &str, out_range: &str| -> u64 {
        let mut args = decode_args(
            &Plan::compile(&film).expect("a valid film").layers[0],
            Frame(0),
            160,
            120,
            &DecodeConfig::default(),
            None,
        );
        let at = args
            .iter()
            .position(|a| a == "-i")
            .expect("an input option");
        args[at + 1] = source.display().to_string();
        let filter = args
            .iter_mut()
            .find(|a| a.starts_with("scale="))
            .expect("a filter");
        *filter = filter.replace(
            "in_range=tv:out_range=tv",
            &format!("in_range={in_range}:out_range={out_range}"),
        );
        let bytes = support::run_ffmpeg_bytes(&args.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        assert!(!bytes.is_empty(), "the decode produced no bytes");
        // A checksum rather than the bytes themselves: a 230KB diff in a failure
        // message is unreadable, and the claim is only ever "they differ".
        support::fnv1a(&bytes)
    };

    let untouched = decode("tv", "tv");
    let converted = decode("pc", "tv");
    assert_ne!(
        untouched, converted,
        "in_range is honoured by swscale, so a wrong range really would move the picture"
    );
    assert_eq!(
        untouched,
        decode("tv", "tv"),
        "and the same command twice gives the same bytes (SPEC C3)"
    );
}

#[test]
fn the_matrix_choice_is_named_in_the_spelling_ffmpeg_accepts() {
    let film = film_one_asset(
        "matrix",
        fps("24"),
        64,
        64,
        "src.mkv",
        fps("24"),
        vec![track(
            "V1",
            TrackKind::Video,
            vec![clip("c1", "a", 0, 24, 0)],
        )],
    );
    let bt601 = Plan::compile_with(
        &film,
        film_exec::plan::SourceColour {
            matrix: film_exec::plan::ColourMatrix::Bt601,
            ..film_exec::plan::SourceColour::DEFAULT
        },
        Working::Linear,
    )
    .expect("a valid film");
    let filter = scale_filter(&bt601.layers[0], 64, 64, &DecodeConfig::default());
    assert!(
        filter.contains("smpte170m"),
        "ffmpeg calls BT.601 smpte170m: {filter}"
    );
}

#[test]
fn a_downscale_names_area_and_an_upscale_names_bicubic() {
    let plan = one_layer_plan((640, 480), "24");
    let layer = &plan.layers[0];
    let config = DecodeConfig::default();
    let down = scale_filter(layer, 160, 120, &config);
    assert!(
        down.contains("flags=area"),
        "a 4x reduction aliases under bicubic: {down}"
    );
    let up = scale_filter(layer, 1280, 960, &config);
    assert!(up.contains("flags=bicubic"), "{up}");
}

#[test]
fn a_seek_position_is_derived_from_the_exact_rational_rate() {
    assert_eq!(seek_seconds(Frame(24), fps("24")), "1.000000");
    assert_eq!(seek_seconds(Frame(25), fps("25")), "1.000000");
    assert_eq!(seek_seconds(Frame(0), fps("24")), "0.000000");
    // 23.976: one frame is 1001/24000s, which a float seconds count would only
    // reach approximately.
    assert_eq!(
        seek_seconds(Frame(1), fps("24000/1001")),
        "0.041708",
        "a NTSC frame is 1001/24000s"
    );
}

#[test]
fn a_decode_of_frame_zero_asks_for_no_seek_at_all() {
    let plan = one_layer_plan((64, 64), "24");
    let args = decode_args(
        &plan.layers[0],
        Frame(0),
        64,
        64,
        &DecodeConfig::default(),
        None,
    );
    assert!(
        !args.iter().any(|a| a == "-ss"),
        "a decode that starts at the head must not seek: {args:?}"
    );
    assert!(
        args.iter().any(|a| a == "-an"),
        "audio is not decoded in this phase: {args:?}"
    );
    assert!(
        args.iter().any(|a| a == "-nostdin"),
        "the compositor owns this process's stdin: {args:?}"
    );
}

#[test]
fn a_late_seek_is_asked_for_at_the_first_frame_the_window_needs() {
    // The pull design's other half: a preview of [a, b) must not decode 0..a.
    let plan = one_layer_plan((64, 64), "24");
    let args = decode_args(
        &plan.layers[0],
        Frame(37),
        64,
        64,
        &DecodeConfig::default(),
        None,
    );
    let at = args.iter().position(|a| a == "-ss").expect("a seek");
    assert_eq!(args[at + 1], "1.541667", "37 frames at 24fps");
    let input = args.iter().position(|a| a == "-i").expect("an input");
    assert!(
        at < input,
        "an input seek, so ffmpeg discards to the exact frame"
    );
}

#[test]
fn the_encode_arguments_carry_the_bitexact_flags() {
    let spec = EncodeSpec::new(320, 240, fps("24"));
    let joined = encode_args(Path::new("out.mkv"), &spec).join(" ");
    assert!(joined.contains("-fflags +bitexact"), "{joined}");
    assert!(joined.contains("-flags:v +bitexact"), "{joined}");
    assert!(joined.contains("-map_metadata -1"), "{joined}");
    assert!(
        joined.contains("-pix_fmt yuv444p16le"),
        "the encoder is fed full chroma: {joined}"
    );
    assert!(
        joined.contains("-an"),
        "no audio stream in this phase: {joined}"
    );
    let filter = output_filter(&spec);
    assert!(!filter.contains("auto"), "{filter}");
    assert!(filter.contains("in_color_matrix=bt709"), "{filter}");
    assert!(
        filter.contains("flags=area"),
        "4:4:4 to 4:2:0 is a box average: {filter}"
    );
}

#[test]
fn the_write_boundary_encodes_the_working_space_before_the_matrix() {
    // A canvas in linear light holding 18% grey must produce different output
    // bytes than a gamma-encoded canvas holding the same number, because `encode`
    // happens before the matrix. If it did not, SPEC §3 would be a comment.
    let spec = EncodeSpec::new(2, 2, fps("24"));
    let flat = |working: Working| {
        let mut canvas = Canvas::sized(2, 2, working, Frame(0));
        for value in canvas.rgb.iter_mut() {
            *value = 0.18;
        }
        canvas
    };
    assert_ne!(
        to_yuv444p16(&flat(Working::Linear), &spec, Threads::one()),
        to_yuv444p16(&flat(Working::GammaSrgb), &spec, Threads::one()),
        "the working space must be observable at the write boundary"
    );
}

#[test]
fn the_write_boundary_lands_on_the_range_it_was_told_to_use() {
    // Studio swing and full swing disagree about what black and white are, by 16
    // codes and by 20. That difference is the whole reason the range is a named
    // decision: writing a full-range file as limited loses a sixteenth of the
    // shadow range, and nothing complains.
    for (range, black, white) in [
        (film_exec::plan::ColourRange::Limited, 16u8, 235u8),
        (film_exec::plan::ColourRange::Full, 0u8, 255u8),
    ] {
        let mut spec = EncodeSpec::new(2, 2, fps("24"));
        spec.range = range;
        let flat = |value: f32| {
            let mut canvas = Canvas::sized(2, 2, Working::Linear, Frame(0));
            for sample in canvas.rgb.iter_mut() {
                *sample = value;
            }
            canvas
        };
        let luma = |canvas: &Canvas| -> u16 {
            let bytes = to_yuv444p16(canvas, &spec, Threads::one());
            u16::from(bytes[0]) | (u16::from(bytes[1]) << 8)
        };
        assert_eq!(
            luma(&flat(0.0)),
            u16::from(black) * 257,
            "black in {range:?} is code {black}"
        );
        assert_eq!(
            luma(&flat(1.0)),
            u16::from(white) * 257,
            "white in {range:?} is code {white}"
        );
    }
}

#[test]
fn the_write_boundary_conforms_the_delivery_to_4_2_0() {
    // Ported from the filtergraph renderer's
    // `the_delivered_streams_are_conformed_to_4_2_0_and_48k`.
    //
    // The compositor holds 4:4:4 and hands the encoder `-pix_fmt yuv444p16le`,
    // which is SPEC C15: chroma subsampling never enters the compositor. The
    // reduction therefore has to happen here, at the write boundary, and nothing
    // downstream of it will do it for us.
    //
    // The flag above (`flags=area`, asserted by
    // `the_encode_arguments_carry_the_bitexact_flags`) says *how* to average; it
    // does not say the result is 4:2:0. Dropping `format=yuv420p` leaves the
    // encoder to pick, it picks 4:4:4 because that is what it was handed, and the
    // delivered file is twice the chroma resolution of every platform that will
    // play it — silently, with the test suite still green.
    let spec = EncodeSpec::new(320, 240, fps("24"));
    let filter = output_filter(&spec);
    assert!(
        filter.contains("format=yuv420p"),
        "the delivery is conformed to 4:2:0 here and nowhere else: {filter}"
    );
    // Named, not defaulted to `auto`: the same rule the matrix and the range obey.
    assert!(!filter.contains("auto"), "{filter}");

    // The reduction has to be the *last* thing in the chain, after the matrix and
    // the range, or the encoder re-negotiates the format it was just handed.
    let at = filter.rfind("format=yuv420p").expect("the format is named");
    let matrix = filter
        .rfind("in_color_matrix=")
        .expect("the matrix is named");
    let range = filter.rfind("range=").expect("the range is named");
    assert!(
        matrix < at && range < at,
        "colour first, subsample last: {filter}"
    );

    // And the delivered arguments agree: full chroma in, 4:2:0 out. The `-vf` is
    // what the delivery actually runs, so it has to be the filter above.
    let joined = encode_args(Path::new("out.mkv"), &spec).join(" ");
    assert!(
        joined.contains(&format!("-vf {}", filter)),
        "the conforming filter is the one the delivery runs: {joined}"
    );
}

#[test]
fn a_scale_is_a_rational_so_a_view_size_is_the_same_on_every_machine() {
    assert_eq!(
        Scale::new(1, 4).expect("legal").size((1920, 1080)),
        (480, 270),
        "a quarter of 1080p"
    );
    assert_eq!(
        Scale::new(1, 2).expect("legal").size((1921, 1081)),
        (960, 540),
        "an odd canvas truncates, then even-izes"
    );
    assert_eq!(Scale::FULL.size((64, 48)), (64, 48));
    assert!(
        matches!(Scale::new(0, 4), Err(ExecError::BadScale { .. })),
        "a zero scale is a mistake, not a zero-sized picture"
    );
    let view = View::scaled(
        (3840, 2160),
        Scale::new(1, 4).expect("legal"),
        Working::Linear,
    );
    assert_eq!((view.width, view.height), (960, 540));
    assert_eq!(view.describe().working, "linear");
    assert_eq!(view.describe().scale, "1/4");
    assert_eq!(
        View::delivery((3840, 2160)).describe().scale,
        "1/1",
        "delivery is its own call, not a special case"
    );
}

#[test]
fn a_plan_dump_names_the_working_space_with_specs_spelling() {
    let gamma = Plan::compile_with(
        &film_one_asset(
            "g",
            fps("24"),
            64,
            64,
            "src.mkv",
            fps("24"),
            vec![track(
                "V1",
                TrackKind::Video,
                vec![clip("c", "a", 0, 24, 0)],
            )],
        ),
        film_exec::plan::SourceColour::DEFAULT,
        Working::GammaSrgb,
    )
    .expect("a valid film");
    assert_eq!(gamma.working.name(), "gamma_srgb");
    let json = serde_json::to_string(&gamma).expect("serialisable");
    assert!(json.contains("\"working\":\"gamma_srgb\""), "{json}");
}

#[test]
fn the_default_decode_backlog_is_small_enough_to_be_a_memory_bound() {
    // If this number grows, the memory claim in the crate docs is a fiction, so it
    // is pinned rather than left as a default.
    assert_eq!(DecodeConfig::default().backlog, 2);
}
