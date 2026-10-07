//! The colour reference frames, pinned.
//!
//! SPEC C14 made film-lang responsible for resampling quality, which removed the
//! safety net: until now every colour and resampling decision was delegated to
//! swscale and never checked, so a mistake was invisible. Now that the compositor
//! does the work itself there is nothing left to compare against — not ffmpeg,
//! not a second implementation, not a golden file written by the code under test.
//!
//! So every expectation below is a **closed-form value derived on paper**:
//!
//! * a literal that can be checked against the published matrix tables (the code
//!   values for the five greys and primaries are the published ones for
//!   BT.709 full and limited), or
//! * an expression written out from the published constants, spelled here rather
//!   than read back out of the implementation.
//!
//! Never a number produced by running the code and copying it. A test that
//! pins a value this module computed is a change detector, not an oracle, and a
//! change detector for a module with no other oracle is worth nothing.
//!
//! The suite is grouped by the claim each group defends, and the teeth
//! verification that proved the claims observable is reported in the handsoff:
//! a broken scale factor, matrix, siting offset, bilinear weight or area divisor
//! each turns at least one of these red.

use film_render::colour::{
    ChromaSiting, Kernel, Range, Rgb, WorkingSpace, Yuv, YuvMatrix, area_sample, kernel_for,
    linear_to_srgb, quantize_code, resample_plane, resample_row, source_coordinate, srgb_to_linear,
    upconvert_chroma_row,
};

/// The tolerance for anything derived from the published six-decimal matrix
/// tables.
///
/// The tables are rounded at the sixth decimal, so a round trip through them is
/// exact only to about `1e-6`. That is the floor on what these tests can claim,
/// and it is about 260 times finer than one 8-bit code — so a coefficient that
/// was wrong by even half a code could not hide inside it.
const TABLE: f32 = 1e-5;

/// The tolerance for the grey anchor, which claims more than the tables do.
///
/// Grey is a fixed point for a structural reason rather than an arithmetic
/// accident: the luma row sums to `1` and both colour-difference rows sum to
/// `0`, so nothing survives the round trip but the original value. The residual
/// is only the `f32` rounding of those sums.
const ANCHOR: f32 = 1e-6;

/// An 8-bit YUV triple, in the declared range.
///
/// The matrix is not an argument because it is not involved: `Range` maps codes
/// to samples and samples to codes, and the matrix maps samples to colours. The
/// two being independent is what makes a range error separable from a matrix
/// error, so the helper refuses to blur them.
fn codes(range: Range, yuv: Yuv) -> [u8; 3] {
    [
        range.encode_luma(yuv.y),
        range.encode_chroma(yuv.cb),
        range.encode_chroma(yuv.cr),
    ]
}

/// RGB as an array, for a tolerance check.
fn channels(rgb: Rgb) -> [f32; 3] {
    [rgb.r, rgb.g, rgb.b]
}

#[track_caller]
fn assert_rgb(actual: Rgb, expected: [f32; 3], tolerance: f32, label: &str) {
    for ((got, want), channel) in channels(actual)
        .into_iter()
        .zip(expected)
        .zip("rgb".chars())
    {
        assert!(
            (got - want).abs() <= tolerance,
            "{label}: {channel} is {got}, expected {want} (tolerance {tolerance})"
        );
    }
}

#[track_caller]
fn assert_close(actual: f32, expected: f32, tolerance: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{label}: got {actual}, expected {expected} (tolerance {tolerance})"
    );
}

// ===========================================================================
// YUV round trip at known values
// ===========================================================================

/// The five greys and primaries, which between them are every RGB corner, every
/// axis, and the interior.
const CONTAINERS: [(&str, [f32; 3]); 5] = [
    ("black", [0.0, 0.0, 0.0]),
    ("white", [1.0, 1.0, 1.0]),
    ("red", [1.0, 0.0, 0.0]),
    ("green", [0.0, 1.0, 0.0]),
    ("blue", [0.0, 0.0, 1.0]),
];

fn container(name: &str) -> Rgb {
    let corner = CONTAINERS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .expect("a known corner")
        .1;
    Rgb {
        r: corner[0],
        g: corner[1],
        b: corner[2],
    }
}

#[test]
fn full_range_round_trip_returns_the_primaries() {
    // On paper, for R = (1, 0, 0) under BT.709:
    //   Y  = 0.2126, Cb = -0.114572, Cr = 0.5
    //   R' = 0.2126 + 1.5748 * 0.5 = 0.2126 + 0.7874 = 1      exactly
    //   G' = 0.2126 + 0.187324 * 0.114572 - 0.468124 * 0.5
    //      = 0.2126 + 0.021462 - 0.234062 = 0.000000        exactly
    //   B' = 0.2126 - 1.8556 * 0.114572 = 0.2126 - 0.212600  = 0
    // and symmetrically for the other two primaries. Black and white have zero
    // colour differences, so the matrix is the identity on them.
    //
    // The whole answer therefore comes from the identity 1.5748 = 2 * (1 - 0.2126)
    // and 1.8556 = 2 * (1 - 0.0722): the round trip of a primary is exact in
    // decimal arithmetic, and the residual the test sees is only the published
    // tables' six-decimal rounding. Hence `TABLE` and not `assert_eq`.
    for (name, expected) in CONTAINERS {
        let rgb = Rgb {
            r: expected[0],
            g: expected[1],
            b: expected[2],
        };
        let round_tripped = YuvMatrix::Bt709.yuv_to_rgb(YuvMatrix::Bt709.rgb_to_yuv(rgb));
        assert_rgb(
            round_tripped,
            expected,
            TABLE,
            &format!("BT.709 full {name}"),
        );
    }
}

#[test]
fn full_range_primaries_land_on_their_code_values() {
    // The published BT.709 full-range table, 8-bit, Y Cb Cr:
    //   black (0, 128, 128), white (255, 128, 128), red (54, 99, 255),
    //   green (182, 30, 12), blue (18, 255, 116)
    //
    // On paper for red: Y = 0.2126 * 255 = 54.213 -> 54;
    // Cb = -0.114572 * 255 + 128 = 98.784 -> 99;
    // Cr = 0.5 * 255 + 128 = 255.5 -> saturates to 255.
    //
    // That saturation is not a rounding accident and is pinned on purpose. The
    // nominal full-range chroma span is `0..=255` centred on 128, so it is half a
    // code too narrow to hold the `+0.5` that BT.709 blue and red actually reach:
    // the exact most-positive colour difference has no representable code. Every
    // implementation inherits this, and an 8-bit full-range BT.709 blue is
    // `(... , 255, ...)` rather than `(... , 256, ...)`. Making the quantiser
    // wrap or scale here instead would be a second, private convention that no
    // decoder agrees with.
    let expected: [(&str, [u8; 3]); 5] = [
        ("black", [0, 128, 128]),
        ("white", [255, 128, 128]),
        ("red", [54, 99, 255]),
        ("green", [182, 30, 12]),
        ("blue", [18, 255, 116]),
    ];
    for (name, want) in expected {
        let yuv = YuvMatrix::Bt709.rgb_to_yuv(container(name));
        assert_eq!(codes(Range::Full, yuv), want, "BT.709 full {name}");
    }
}

#[test]
fn limited_range_primaries_land_on_their_code_values() {
    // The published BT.709 limited-range (studio swing) table, 8-bit, Y Cb Cr:
    //   black (16, 128, 128), white (235, 128, 128), red (63, 102, 240),
    //   green (173, 42, 26), blue (32, 240, 118)
    //
    // On paper for red: Y  = 0.2126 * 219 + 16 = 62.5594 -> 63;
    //                   Cb = -0.114572 * 224 + 128 = 102.336 -> 102;
    //                   Cr = 0.5 * 224 + 128 = 240 exactly.
    //
    // Note that red's Cr lands on exactly 240: limited range *has* room for the
    // `+0.5` chroma difference that full range does not, because chroma's
    // nominal span there is 224 codes wide while luma's is only 219. That is the
    // asymmetry in `Range` and it is why this table is not the full-range table
    // scaled by 219/255.
    let expected: [(&str, [u8; 3]); 5] = [
        ("black", [16, 128, 128]),
        ("white", [235, 128, 128]),
        ("red", [63, 102, 240]),
        ("green", [173, 42, 26]),
        ("blue", [32, 240, 118]),
    ];
    for (name, want) in expected {
        let yuv = YuvMatrix::Bt709.rgb_to_yuv(container(name));
        assert_eq!(codes(Range::Limited, yuv), want, "BT.709 limited {name}");
    }
}

// ===========================================================================
// Range errors are observable
// ===========================================================================

#[test]
fn the_range_flag_moves_luma_by_two_codes_at_the_middle() {
    // The same 8-bit word read under the two ranges:
    //   full    128 / 255          = 0.50196078
    //   limited (128 - 16) / 219   = 112 / 219 = 0.51141553
    //
    // The difference is exactly (112 * 255 - 128 * 219) / (219 * 255) =
    // (28560 - 28032) / 55845 = 528 / 55845 = 0.0094547, which is 2.411 codes
    // of full-range luma or 2.071 codes of limited luma.
    //
    // If `Range` were accepted and ignored these two numbers would be equal, so
    // this is the assertion that the flag reaches real arithmetic.
    let full = Range::Full.decode_luma(128);
    let limited = Range::Limited.decode_luma(128);
    assert_close(full, 128.0 / 255.0, ANCHOR, "full luma 128");
    assert_close(limited, 112.0 / 219.0, ANCHOR, "limited luma 128");
    assert_close(
        limited - full,
        528.0 / (219.0 * 255.0),
        ANCHOR,
        "luma range gap",
    );
    assert_close(
        (limited - full) * 255.0,
        2.410_96,
        1e-4,
        "gap in full codes",
    );

    // At black the gap is far larger, because the two ranges disagree about where
    // black *is* and not merely by how much they stretch between the endpoints.
    // Limited range reads code 0 as -16/219 = -0.0731, i.e. below black; full
    // range reads it as exactly 0.
    assert_close(Range::Full.decode_luma(0), 0.0, ANCHOR, "full black");
    assert_close(
        Range::Limited.decode_luma(0),
        -16.0 / 219.0,
        ANCHOR,
        "limited code 0 is below black",
    );
}

#[test]
fn the_range_flag_moves_chroma_by_two_and_a_half_percent() {
    // The chroma denominators differ (224 against 255) because limited range
    // gives chroma a wider nominal span than luma, so the same word is read at a
    // different gain:
    //   full    (255 - 128) / 255 = 127/255 = 0.49803922
    //   limited (255 - 128) / 224 = 127/224 = 0.56696429
    //
    // The difference is 127 * (255 - 224) / (224 * 255) = 3937 / 57120 =
    // 0.06892507.
    //
    // This is the case a scale factor gets wrong: 219/255 on chroma would still
    // be within a couple of percent, whereas 255/224 versus 255/255 is a 12%
    // error that is glaring on every saturated pixel.
    let full = Range::Full.decode_chroma(255);
    let limited = Range::Limited.decode_chroma(255);
    assert_close(full, 127.0 / 255.0, ANCHOR, "full chroma 255");
    assert_close(limited, 127.0 / 224.0, ANCHOR, "limited chroma 255");
    assert_close(
        limited - full,
        127.0 * 31.0 / (224.0 * 255.0),
        ANCHOR,
        "chroma range gap",
    );

    // And the low end, where full range can hold a colour difference the limited
    // span cannot: code 0 is -0.50196 full and -0.57143 limited.
    assert_close(
        Range::Full.decode_chroma(0),
        -128.0 / 255.0,
        ANCHOR,
        "full chroma 0",
    );
    assert_close(
        Range::Limited.decode_chroma(0),
        -128.0 / 224.0,
        ANCHOR,
        "limited chroma 0",
    );
}

#[test]
fn every_code_survives_its_own_range() {
    // The round trip through one range is the identity by algebra —
    // `code * span / span + offset` — so this is a claim about the *span table*
    // and not about the arithmetic being clever. It is worth sweeping all 256
    // codes rather than sampling a few, because a pair of transposed spans
    // (219 and 224 swapped between luma and chroma) is exactly the bug that a
    // hand-picked sample would miss: it is invisible on mid-grey and glaring on
    // saturated colour.
    for range in [Range::Limited, Range::Full] {
        for code in 0u8..=255 {
            assert_eq!(
                range.encode_luma(range.decode_luma(code)),
                code,
                "luma {code} under {range:?}"
            );
            assert_eq!(
                range.encode_chroma(range.decode_chroma(code)),
                code,
                "chroma {code} under {range:?}"
            );
        }
    }
}

#[test]
fn re_encoding_a_full_range_code_as_limited_costs_exactly_two_codes() {
    // Taking a full-range luma and writing it through the limited scale:
    //   128 -> 128/255 = 0.50196078
    //       -> 0.50196078 * 219 + 16 = 125.92941 -> 126
    //
    // so the code moves by exactly two. Read back as full range it is now
    // 126/255, which is 2/255 = 0.00784314 below the value it started as. This
    // is the smallest statement of "the range flag is wired to behaviour" that
    // survives a reviewer asking what would break if it were not.
    let full = Range::Full;
    let limited = Range::Limited;
    let value = full.decode_luma(128);
    assert_eq!(limited.encode_luma(value), 126, "128 re-encoded as limited");
    assert_close(
        full.decode_luma(126) - value,
        -2.0 / 255.0,
        ANCHOR,
        "two codes of full-range luma",
    );

    // The same code read as limited rather than re-encoded is a different
    // statement: 112/219 against 128/255, the 528/55845 of the test above. Both
    // are errors the flag can make; they are not the same error, so both are
    // pinned.

    // And reading it back as *limited* — a round trip through one range — is an
    // identity to within one quantisation step, because the quantisation
    // happened at 125.92941 and we only have the integer 126:
    //   (126 - 16)/219 = 110/219 = 0.50228311, against 128/255 = 0.50196078.
    // The residual is 18/55845 = 0.00032232, and the ideal limited code was
    // 0.0706 of a code above 126.
    assert_close(
        limited.decode_luma(126) - value,
        18.0 / (219.0 * 255.0),
        1e-6,
        "quantisation residue of a limited round trip",
    );
}

// ===========================================================================
// Matrix errors are observable
// ===========================================================================

#[test]
fn the_matrix_choice_moves_luma_by_the_kr_difference() {
    // The luma coefficients satisfy Kg = 1 - Kr - Kb, so
    //
    //   Y = Kr R + (1 - Kr - Kb) G + Kb B = G + Kr (R - G) + Kb (B - G)
    //
    // and the difference between the two matrices is *closed form*:
    //
    //   Y709 - Y601 = (0.299 - 0.2126)(R - G) + (0.114 - 0.0722)(B - G)
    //               = 0.0864 (R - G) + 0.0418 (B - G)
    //
    // Written from the published Kr and Kb alone, so it does not depend on
    // anything the implementation does — including whether its luma row sums to
    // one. A palette error of the two constants shows up here as a difference
    // from this identity rather than as a diff against a stored answer.
    //
    // Grey is excluded on purpose: at R = G = B the identity gives exactly zero,
    // which is why no grey pixel can distinguish the two matrices.
    let cases: [(&str, [f32; 3]); 6] = [
        ("red", [1.0, 0.0, 0.0]),
        ("green", [0.0, 1.0, 0.0]),
        ("blue", [0.0, 0.0, 1.0]),
        ("quarter-three-quarter", [0.25, 0.5, 0.75]),
        ("warm", [0.9, 0.2, 0.4]),
        ("cool", [0.1, 0.1, 0.9]),
    ];
    for (name, corner) in cases {
        let rgb = Rgb {
            r: corner[0],
            g: corner[1],
            b: corner[2],
        };
        let luma_709 = YuvMatrix::Bt709.rgb_to_yuv(rgb).y;
        let luma_601 = YuvMatrix::Bt601.rgb_to_yuv(rgb).y;
        let expected = 0.086_4 * (corner[1] - corner[0]) + 0.041_8 * (corner[1] - corner[2]);
        assert_close(
            luma_709 - luma_601,
            expected,
            TABLE,
            &format!("BT.709 minus BT.601 luma at {name}"),
        );
    }

    // And two of those closed out by hand, so the identity above is itself
    // checked against arithmetic rather than being the only evidence:
    //   red   0.2126 - 0.299   = -0.0864
    //   blue  0.0722 - 0.114   = -0.0418
    let red = Rgb {
        r: 1.0,
        g: 0.0,
        b: 0.0,
    };
    assert_close(
        YuvMatrix::Bt709.rgb_to_yuv(red).y,
        0.212_6,
        ANCHOR,
        "709 red luma",
    );
    assert_close(
        YuvMatrix::Bt601.rgb_to_yuv(red).y,
        0.299_0,
        ANCHOR,
        "601 red luma",
    );
    let blue = Rgb {
        r: 0.0,
        g: 0.0,
        b: 1.0,
    };
    assert_close(
        YuvMatrix::Bt709.rgb_to_yuv(blue).y,
        0.072_2,
        ANCHOR,
        "709 blue luma",
    );
    assert_close(
        YuvMatrix::Bt601.rgb_to_yuv(blue).y,
        0.114_0,
        ANCHOR,
        "601 blue luma",
    );
}

#[test]
fn the_two_matrices_reconstruct_the_same_sample_differently() {
    // Encode a colour under BT.709 and decode it under BT.601. On paper, for
    // RGB = (0.25, 0.5, 0.75):
    //
    //   Y  = 0.2126*0.25 + 0.7152*0.5 + 0.0722*0.75
    //      = 0.05315 + 0.35760 + 0.05415 = 0.46490
    //   Cb = (0.75 - 0.46490) / 1.8556 = 0.28510 / 1.8556
    //   Cr = (0.25 - 0.46490) / 1.5748 = -0.21490 / 1.5748
    //
    // and then, in BT.601,
    //
    //   R' = Y + 1.402000 * Cr
    //   G' = Y - 0.344136 * Cb - 0.714136 * Cr
    //   B' = Y + 1.772000 * Cb
    //
    // which lands near (0.273581, 0.509478, 0.737155) — about 0.024 too red,
    // 0.009 too green and 0.013 too little blue. The expected values are
    // written out from the published constants rather than copied from a run, so
    // the assertion cannot be satisfied by a wrong coefficient that happens to be
    // self-consistent.
    let source = Rgb {
        r: 0.25,
        g: 0.5,
        b: 0.75,
    };
    let encoded = YuvMatrix::Bt709.rgb_to_yuv(source);

    let y = 0.464_90_f32;
    let cb = (0.75 - y) / 1.8556;
    let cr = (0.25 - y) / 1.5748;
    let expected = [
        y + 1.402 * cr,
        y - 0.344136 * cb - 0.714136 * cr,
        y + 1.772 * cb,
    ];
    let wrong = YuvMatrix::Bt601.yuv_to_rgb(encoded);
    assert_rgb(wrong, expected, 1e-4, "BT.709 sample decoded as BT.601");

    // And the same sample decoded by the matrix that encoded it, which must
    // come back unchanged — otherwise the disagreement above could be a broken
    // encode rather than a broken decode.
    assert_rgb(
        YuvMatrix::Bt709.yuv_to_rgb(encoded),
        [0.25, 0.5, 0.75],
        TABLE,
        "BT.709 sample decoded as BT.709",
    );
}

// ===========================================================================
// Siting errors are observable
// ===========================================================================

#[test]
fn siting_places_a_chroma_edge_at_different_columns() {
    // One row of 4:2:2 chroma with a single horizontal edge: two samples of 0 on
    // the left, two of 1 on the right. Widened to 8 full-chroma columns.
    //
    // Chroma sample j has its centre at luma position j * 2 + offset + 0.5, and
    // full-chroma column x at x + 0.5, so the source coordinate is
    // (x - offset) / 2 and the two conventions differ by a quarter of a
    // chroma sample:
    //
    //   MPEG-2 (offset 0.5):  x=0 -> -0.25 clamped to 0, x=1 -> 0.25, x=2 -> 0.75,
    //                        x=3 -> 1.25, x=4 -> 1.75, x=5 -> 2.25,
    //                        x=6 -> 2.75, x=7 -> 3.25 clamped to 3
    //   JPEG   (offset 0.0):  x=0 -> 0, x=1 -> 0.5, x=2 -> 1, x=3 -> 1.5,
    //                        x=4 -> 2, x=5 -> 2.5, x=6 -> 3, x=7 -> 3.5 clamped
    //
    // Against samples [0, 0, 1, 1] that gives, exactly:
    //
    //   MPEG-2  [0, 0, 0, 0.25, 0.75, 1, 1, 1]
    //   JPEG    [0, 0, 0, 0.50, 1.00, 1, 1, 1]
    //
    // Every value is a multiple of a quarter, so these are exact `assert_eq`
    // rather than tolerance checks. The two conventions disagree on columns 3 and
    // 4 by exactly 0.25 each: MPEG-2 smears the edge across three columns
    // because its samples sit between the luma columns, and JPEG snaps it
    // because its samples sit on them.
    //
    // Under nearest-neighbour replication the two would be *identical* — that is
    // the trap. The conventions only part company once the chroma plane is
    // interpolated, so a siting test that replicated instead of interpolating
    // would prove nothing.
    let chroma = [0.0f32, 0.0, 1.0, 1.0];
    assert_eq!(
        upconvert_chroma_row(&chroma, 2, 8, ChromaSiting::Mpeg2),
        vec![0.0, 0.0, 0.0, 0.25, 0.75, 1.0, 1.0, 1.0],
        "MPEG-2 siting straddles the edge"
    );
    assert_eq!(
        upconvert_chroma_row(&chroma, 2, 8, ChromaSiting::Jpeg),
        vec![0.0, 0.0, 0.0, 0.50, 1.00, 1.0, 1.0, 1.0],
        "JPEG siting snaps the edge"
    );

    // The offsets themselves, so a sign error cannot hide behind a symmetric
    // case: MPEG-2 is half a luma sample to the right of the left column it
    // covers, JPEG is exactly on it.
    assert_eq!(ChromaSiting::Mpeg2.offset(), 0.5);
    assert_eq!(ChromaSiting::Jpeg.offset(), 0.0);
}

// ===========================================================================
// Grey is a fixed point
// ===========================================================================

#[test]
fn grey_is_a_fixed_point_in_both_ranges_and_both_matrices() {
    // The anchor. If this fails the conversion is wrong in a way nothing else in
    // this file would notice, because every other case here is a non-grey colour
    // and a matrix error moves those while leaving this one alone.
    //
    // Swept exhaustively over every stored luma code in every range under both
    // matrices, and asserted at three levels:
    //
    //   1. a grey decodes to three equal channels — the matrix adds nothing
    //      because Cr = R - Y = 0 and Cb = B - Y = 0 for R = G = B;
    //   2. the colour differences of a re-encoded grey are zero to `ANCHOR`,
    //      which is the *mechanism* of the fixed point and not a consequence of
    //      it: the luma row sums to 1 and both chroma rows sum to 0, so the only
    //      residual is the f32 rounding of those sums;
    //   3. the code comes back unchanged.
    for matrix in [YuvMatrix::Bt601, YuvMatrix::Bt709] {
        for range in [Range::Limited, Range::Full] {
            for code in 0u8..=255 {
                let luma = range.decode_luma(code);
                let grey = matrix.yuv_to_rgb(Yuv {
                    y: luma,
                    cb: 0.0,
                    cr: 0.0,
                });
                assert_rgb(
                    grey,
                    [luma, luma, luma],
                    ANCHOR,
                    &format!("{matrix:?} {range:?} grey at code {code}"),
                );

                let back = matrix.rgb_to_yuv(grey);
                assert_close(
                    back.cb,
                    0.0,
                    ANCHOR,
                    &format!("{matrix:?} grey at {code}: Cb must be zero"),
                );
                assert_close(
                    back.cr,
                    0.0,
                    ANCHOR,
                    &format!("{matrix:?} grey at {code}: Cr must be zero"),
                );
                assert_eq!(
                    range.encode_luma(back.y),
                    code,
                    "{matrix:?} {range:?} luma round trip at {code}"
                );
            }

            // Neutral chroma code is zero under both ranges, which is what makes
            // the code value for grey chroma 128 rather than 127.5.
            assert_close(
                range.decode_chroma(128),
                0.0,
                ANCHOR,
                &format!("{range:?} neutral chroma"),
            );
        }
    }
}

// ===========================================================================
// Linear versus gamma blending
// ===========================================================================

#[test]
fn the_working_space_changes_the_midpoint_of_a_dissolve() {
    // A half-and-half mix of stored black and stored white, which is the whole
    // reason the working space is declared in the IR (SPEC §3) rather than
    // assumed. Two closed forms, both from the published constants:
    //
    //   gamma_srgb: the mix happens on the stored values, so it is
    //     0.5 * 0 + 0.5 * 1 = 0.5 exactly, which quantises to 127.5 -> 128.
    //
    //   linear: the mix happens on linear light, where the endpoints are still 0
    //     and 1, so the midpoint is still 0.5 *linear*; the difference is the
    //     write boundary:
    //       encode(0.5) = 1.055 * 0.5^(1/2.4) - 0.055
    //                   = 1.055 * 0.74915354 - 0.055
    //                   = 0.79035705 - 0.055 = 0.73535705
    //     which is 187.52 codes and rounds to 188.
    //
    // So the two modes differ by 60 code values on the same two pixels, and the
    // gamma-space dissolve is the darker of the two — the structural defect SPEC
    // §3 names and keeps on purpose.
    let black = 0.0f32;
    let white = 1.0f32;

    let linear = WorkingSpace::Linear.mix(black, white, 0.5);
    assert_close(
        linear,
        0.735_357,
        1e-6,
        "linear-light midpoint of black and white",
    );
    // `quantize_code` takes the code scale, so the normalised working value is
    // scaled first: 0.735357 * 255 = 187.516, and 187.516 rounds to 188.
    assert_eq!(
        quantize_code(linear * 255.0),
        188,
        "linear midpoint in codes"
    );

    let gamma = WorkingSpace::GammaSrgb.mix(black, white, 0.5);
    assert_eq!(gamma, 0.5, "gamma-space midpoint is the stored midpoint");
    assert_eq!(quantize_code(gamma * 255.0), 128, "gamma midpoint in codes");

    // The tie rule, pinned at ties the two plausible rules *disagree* on.
    // Mutation testing found this gap: `127.5` above is a tie, but it is a tie
    // that both round-half-away-from-zero and round-half-to-even resolve to
    // `128`, because 128 is even. Asserting only that one tie left the whole
    // rounding mode unpinned. `126.5` and `128.5` are the discriminating cases —
    // half to even sends them to `126` and `128`.
    assert_eq!(
        quantize_code(127.5),
        128,
        "127.5 rounds up, to the even too"
    );
    assert_eq!(
        quantize_code(126.5),
        127,
        "126.5 rounds up, against the even"
    );
    assert_eq!(
        quantize_code(128.5),
        129,
        "128.5 rounds up, against the even"
    );
    assert_eq!(
        quantize_code(255.5),
        255,
        "255.5 saturates rather than wrapping"
    );
    assert_eq!(
        quantize_code(-0.5),
        0,
        "-0.5 saturates rather than wrapping"
    );

    // The two are not accidentally the same. A guard rather than a proof: the
    // numbers above are the proof, this fails first if they converge.
    assert!(
        (linear - gamma).abs() > 0.2,
        "the working space made no difference: both gave {linear}"
    );

    // Black and white are fixed points of both, which is *why* the difference
    // above is interior-only and cannot be found at the endpoints.
    for space in [WorkingSpace::Linear, WorkingSpace::GammaSrgb] {
        assert_close(space.decode(black), 0.0, ANCHOR, "decode black");
        assert_close(space.encode(black), 0.0, ANCHOR, "encode black");
        assert_close(space.decode(white), 1.0, ANCHOR, "decode white");
        assert_close(space.encode(white), 1.0, ANCHOR, "encode white");
    }

    // And the mix itself is space-independent, which is the claim that lets the
    // geometry and layout code stay ignorant of the working space: the same two
    // working values blend the same way either way, so the modes can only differ
    // at the two boundaries.
    assert_eq!(
        WorkingSpace::Linear.blend(black, white, 0.5),
        WorkingSpace::GammaSrgb.blend(black, white, 0.5)
    );
}

#[test]
fn the_transfer_functions_are_inverses_and_agree_at_their_knot() {
    // The sRGB transfer function is piecewise with a linear toe, because a pure
    // power law cannot reach zero without a discontinuity. Two published constants
    // have to be consistent for the piecewise function to be continuous:
    //
    //   encoded 0.04045 <-> linear 0.0031308
    //
    // and on paper the power branch maps the linear knot to
    //   1.055 * 0.0031308^(1/2.4) - 0.055 = 1.055 * 0.090474 - 0.055 = 0.040450
    // which agrees with the encoded knot 0.04045 to within the six digits the
    // standard publishes them to. The linear branch maps it to
    //   12.92 * 0.0031308 = 0.040449936.
    //
    // A transfer function written as a single power law would pass every other
    // test in this file and fail here.
    assert_close(
        srgb_to_linear(0.040_45),
        0.003_130_8,
        1e-6,
        "encoded knot decodes to the linear knot",
    );
    assert_close(
        linear_to_srgb(0.003_130_8),
        0.040_45,
        1e-6,
        "linear knot encodes to the encoded knot",
    );

    // Round trips across the whole stored domain, including the join. f32 has
    // about seven digits, so 1e-5 is the floor for a `powf` pair and is still
    // three hundred times finer than a code step.
    for code in 0u8..=255 {
        let encoded = code as f32 / 255.0;
        assert_close(
            linear_to_srgb(srgb_to_linear(encoded)),
            encoded,
            1e-5,
            &format!("decode then encode code {code}"),
        );
        assert_close(
            srgb_to_linear(linear_to_srgb(encoded)),
            encoded,
            1e-5,
            &format!("encode then decode code {code}"),
        );
    }
}

// ===========================================================================
// Resampling: kernel choice and coordinate mapping
// ===========================================================================

#[test]
fn the_kernel_follows_the_scale_ratio() {
    // Magnifying interpolates, minifying averages. There is no third case:
    // equal lengths are the identity under bilinear, so identity needs no special
    // branch and cannot drift into one.
    assert_eq!(kernel_for(8, 16), Kernel::Bilinear, "magnify");
    assert_eq!(kernel_for(16, 8), Kernel::Area, "minify");
    assert_eq!(kernel_for(8, 8), Kernel::Bilinear, "identity");
    assert_eq!(kernel_for(1, 4), Kernel::Bilinear, "one pixel up");
    assert_eq!(kernel_for(4, 1), Kernel::Area, "one pixel down");
    assert_eq!(kernel_for(1, 1), Kernel::Bilinear, "one pixel in place");
    // One pixel either side of the boundary, because the comparison is `<` and a
    // `<=` would silently turn a minify into an interpolate.
    assert_eq!(kernel_for(8, 9), Kernel::Bilinear);
    assert_eq!(kernel_for(9, 8), Kernel::Area);
}

#[test]
fn the_coordinate_mapping_is_pixel_centres() {
    // Destination index i covers source interval [i, i + 1) whose centre is
    // i + 0.5, so the source coordinate is (i + 0.5) * src / dst - 0.5. Pinning
    // the coordinate sequence directly pins the one mapping both kernels share.
    //
    // 4 -> 8 gives i/2 - 0.25 exactly. Mapping corners instead would give
    // i/2 with no offset and would shift the whole image half a pixel, and would
    // make a unit scale land on i + 0.5 — i.e. resample a "no-op" scale by one
    // sample.
    assert_eq!(
        (0..8)
            .map(|i| source_coordinate(i, 4, 8))
            .collect::<Vec<_>>(),
        vec![-0.25, 0.25, 0.75, 1.25, 1.75, 2.25, 2.75, 3.25],
        "4 -> 8"
    );
    assert_eq!(
        (0..4)
            .map(|i| source_coordinate(i, 4, 4))
            .collect::<Vec<_>>(),
        vec![0.0, 1.0, 2.0, 3.0],
        "identity is exact integers"
    );
    assert_close(
        source_coordinate(0, 8, 4),
        0.5,
        ANCHOR,
        "8 -> 4, first coordinate",
    );
}

// ===========================================================================
// Resampling: a known slope, and its edges
// ===========================================================================

#[test]
fn magnifying_a_ramp_by_two_has_known_values_and_known_edges() {
    // A ramp of four samples [0, 1, 2, 3] doubled. Against source coordinates
    // [-0.25, 0.25, 0.75, 1.25, 1.75, 2.25, 2.75, 3.25] and a ramp that is linear
    // on paper:
    //
    //   x=0  coordinate -0.25  outside the source, clamped to 0   -> 0
    //   x=1  0.25   0.25 of the way from 0 to 1                   -> 0.25
    //   x=2  0.75   0.75 of the way from 0 to 1                   -> 0.75
    //   x=3  1.25   0.25 of the way from 1 to 2                   -> 1.25
    //   x=4  1.75   0.75 of the way from 1 to 2                   -> 1.75
    //   x=5  2.25   0.25 of the way from 2 to 3                   -> 2.25
    //   x=6  2.75   0.75 of the way from 2 to 3                   -> 2.75
    //   x=7  3.25   outside the source, clamped to 3              -> 3
    //
    // The interior advances by exactly the slope times the step, 0.5 per column.
    // The two ends do not: they are held at the endpoint values rather than
    // extrapolated, which is the edge claim. An off-by-one in the clamp gives
    // -0.25 and 3.25 here — a bright or black line along one border of every
    // magnified frame — and nothing else in the file would see it, because the
    // interior is unaffected.
    let ramp = [0.0f32, 1.0, 2.0, 3.0];
    assert_eq!(
        resample_row(&ramp, 8),
        vec![0.0, 0.25, 0.75, 1.25, 1.75, 2.25, 2.75, 3.0]
    );
}

#[test]
fn a_magnified_ramp_is_the_same_on_every_row() {
    // The same ramp on exactly two rows, so the expected values can be written
    // out once and both the row pass and the plane pass are covered: the second
    // axis is at unit scale, which must also be exact.
    let ramp = [0.0f32, 1.0, 2.0, 3.0];
    let plane = vec![
        ramp[0], ramp[1], ramp[2], ramp[3], ramp[0], ramp[1], ramp[2], ramp[3],
    ];
    let magnified = resample_plane(&plane, 4, 2, 8, 2);
    let expected = vec![0.0f32, 0.25, 0.75, 1.25, 1.75, 2.25, 2.75, 3.0];
    assert_eq!(magnified.len(), 16, "8 wide by 2 high");
    assert_eq!(&magnified[0..8], expected.as_slice(), "first row");
    assert_eq!(&magnified[8..16], expected.as_slice(), "second row");
}

// ===========================================================================
// Resampling: minification removes aliasing
// ===========================================================================

#[test]
fn minifying_an_alternating_pattern_averages_it_to_the_middle() {
    // Eight alternating single pixels at full amplitude, halved to four. Each
    // destination pixel covers exactly two source samples of equal and opposite
    // value, so the area mean is (0 + 1) / 2 = 0.5 exactly.
    //
    // Honest warning about this case, because it is the one a reader would point
    // at as proof that area scaling is not accidentally bilinear: at exactly two
    // times it is not a proof at all. The coordinate for destination pixel x is
    // (x + 0.5) * 2 - 0.5 = 2x + 0.5, which straddles two adjacent alternating
    // samples, and bilinear therefore also answers 0.5. The next test is the one
    // with teeth.
    let checker = [0.0f32, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0];
    assert_eq!(kernel_for(8, 4), Kernel::Area, "this is a minify");
    assert_eq!(resample_row(&checker, 4), vec![0.5, 0.5, 0.5, 0.5]);
}

#[test]
fn an_odd_minify_ratio_separates_area_from_bilinear() {
    // The same alternating pattern at *three* times instead of two. Destination
    // pixel x covers source samples 3x .. 3x+3, i.e. two of one value and one of
    // the other, so the area mean is 1/3 or 2/3 and nothing else:
    //
    //   dst 0  samples 0,1,2 = 0,1,0  -> 1/3
    //   dst 1  samples 3,4,5 = 1,0,1  -> 2/3
    //   dst 2  samples 6,7,8 = 0,1,0  -> 1/3
    //
    // Bilinear could not produce these. Its coordinate is (x + 0.5) * 3 - 0.5 =
    // 3x + 1, an exact integer, so it samples one pixel and answers exactly
    // [1, 0, 1] — the checkerboard itself, completely unfiltered. That is the
    // failure this test exists to catch: minifying with an interpolating kernel
    // leaves the aliasing in, and the difference between the two answers here is
    // the whole amplitude of the signal.
    let checker = [0.0f32, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0];
    let out = resample_row(&checker, 3);
    assert_close(out[0], 1.0 / 3.0, ANCHOR, "dst 0 is two zeros over one");
    assert_close(out[1], 2.0 / 3.0, ANCHOR, "dst 1 is two ones over one");
    assert_close(out[2], 1.0 / 3.0, ANCHOR, "dst 2 is two zeros over one");
}

#[test]
fn a_non_integer_minify_weightes_the_samples_it_actually_covers() {
    // Three samples to two is a ratio of one and a half, so no destination pixel
    // covers a whole number of samples and the area filter has to weight by
    // partial overlap. Destination pixel 0 covers source [0, 1.5): sample 0 whole
    // and half of sample 1 -> (0 * 1.0 + 1 * 0.5) / 1.5 = 1/3. Destination pixel 1
    // covers [1.5, 3): half of sample 1 and all of sample 2 -> (1 * 0.5 + 1 * 1.0)
    // / 1.5 = 1.
    //
    // A divisor that ignored the partial overlaps — one of the two ways to get
    // this wrong — would return (0 + 1) / 2 = 0.5 and (1 + 1) / 2 = 1 here, so
    // the first element is the one that carries the assertion.
    assert_eq!(resample_row(&[0.0f32, 1.0, 1.0], 2), vec![1.0 / 3.0, 1.0]);

    // And the edges: an interval reaching past the source is averaged over what
    // exists rather than folded against a phantom zero.
    assert_eq!(
        area_sample(&[1.0, 1.0], -0.5, 0.5),
        1.0,
        "before the first sample"
    );
    assert_eq!(area_sample(&[1.0], 0.5, 2.0), 1.0, "past the last sample");
    assert_eq!(area_sample(&[1.0], 0.5, 0.5), 0.0, "an empty interval");
}

// ===========================================================================
// Resampling: identity
// ===========================================================================

#[test]
fn a_unit_scale_is_bit_for_bit_the_identity() {
    // Compared on bit patterns, not on values: a kernel that "almost" preserves
    // would pass an equality check on 0.5 and 1/3 and would still resample every
    // frame of every render.
    //
    // The two things that could break it are a weighted-sum lerp (which returns
    // `low * (1 - 0) + high * 0`, i.e. `low + NaN` for an infinite neighbour, and
    // loses the sign of a zero) and a coordinate that is not exactly the index.
    let cases: [&[f32]; 5] = [
        &[0.0, 1.0, 0.0, 1.0],
        &[0.0, 1.0 / 3.0, 0.5, 0.75, 1.0],
        &[-0.25, 0.0, 0.25],
        &[1e-8, 1.0, 1.0 - 1e-8],
        &[255.0, 0.0, 128.0, 7.0, 91.0, 3.0, 44.0, 12.0],
    ];
    for case in cases {
        let out = resample_row(case, case.len() as u32);
        assert_eq!(out.len(), case.len(), "a unit scale changes no length");
        for (index, (got, want)) in out.iter().zip(case.iter()).enumerate() {
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "unit scale at index {index} of {case:?}"
            );
        }
    }

    // Odd and prime lengths, where a ratio of 1.0 might not be exact and an
    // accumulating reciprocal would not be either.
    for length in [1u32, 2, 3, 5, 7, 11, 13, 17, 31, 64, 100] {
        let source: Vec<f32> = (0..length).map(|i| (i as f32 * 0.37).sin()).collect();
        let out = resample_row(&source, length);
        for (index, (got, want)) in out.iter().zip(source.iter()).enumerate() {
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "unit scale at index {index} of length {length}"
            );
        }
    }
}

#[test]
fn the_area_filter_is_an_identity_at_unit_scale_too() {
    // Unit scale resolves to bilinear, so the area path's identity is pinned
    // directly rather than through the kernel choice: the interval [i, i + 1)
    // overlaps sample i by exactly 1.0 out of a span of 1.0, so the weighted sum
    // is `1.0 * v` divided by `1.0` — the sample, bit for bit.
    //
    // This matters because the area filter is the one that will be reached by an
    // affine transform whose determinant rounds just below 1.0, and a filter
    // that darkened a no-op by even a rounding step would tint every frame that
    // passed through it.
    //
    // No `-0.0` in the source, deliberately: the weighted sum starts from `+0.0`,
    // so both kernels return `+0.0` for a zero result whatever the sign of the
    // sample. Signed zero compares equal to zero and both kernels drop it the
    // same way, so pinning it here would pin a bit pattern no colour can reach.
    let source = [0.0f32, 1.0 / 3.0, 0.25, 0.75, 1.0, 12.0];
    for (index, want) in source.iter().enumerate() {
        let got = area_sample(&source, index as f32, (index + 1) as f32);
        assert_eq!(
            got.to_bits(),
            want.to_bits(),
            "area identity at index {index}"
        );
    }
}

#[test]
fn a_plane_scales_on_both_axes_with_exact_values() {
    // Two rows of two, each doubled, so the vertical pass does real work rather
    // than confirming the identity.
    //
    // Both axes double, so both see the same source coordinates:
    // (i + 0.5) * 2 / 4 - 0.5 = 0.5i - 0.25, i.e. [-0.25, 0.25, 0.75, 1.25] —
    // the first clamps to the first sample and the last clamps to the last.
    //
    // Horizontally, [0, 1] and [2, 3]:
    //   [0, 1] -> [0, 0.25, 0.75, 1]      [2, 3] -> [2, 2.25, 2.75, 3]
    //
    // Vertically, each column is a pair [v0, v1] and y = 0 and y = 1 clamp to v0,
    // y = 2 is three quarters of the way down and y = 3 clamps to v1. Each
    // column here has a spread of 2, so:
    //   [0,    2]    -> [0,    0.5,  1.5,  2   ]
    //   [0.25, 2.25] -> [0.25, 0.75, 1.75, 2.25]
    //   [0.75, 2.75] -> [0.75, 1.25, 2.25, 2.75]
    //   [1,    3]    -> [1,    1.5,  2.5,  3   ]
    //
    // Every value is a multiple of a quarter. The row-major result is:
    let plane = [0.0f32, 1.0, 2.0, 3.0];
    let scaled = resample_plane(&plane, 2, 2, 4, 4);
    assert_eq!(
        scaled,
        vec![
            0.0, 0.25, 0.75, 1.0, // row 0: clamped, so the top row held
            0.5, 0.75, 1.25, 1.5, // row 1: a quarter of the way down
            1.5, 1.75, 2.25, 2.5, // row 2: three quarters of the way down
            2.0, 2.25, 2.75, 3.0, // row 3: clamped, so the bottom row held
        ]
    );
}
