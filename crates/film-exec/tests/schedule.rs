//! The scheduler: exactly the layers alive at each frame, and a cursor that only
//! moves forward.

mod support;

use film_exec::{Plan, Schedule};
use film_ir::{Frame, TrackKind};
use support::{clip, film_one_asset, fps, track_ordered};

fn plan_with(spans: &[(&str, i64, i64)], extra: &[(&str, i64, i64)]) -> Plan {
    // Two video tracks, so z-order is exercised as well as membership.
    let mut lower: Vec<film_ir::Clip> = spans
        .iter()
        .map(|(id, at, len)| {
            let mut c = clip(id, "a", 0, *len, *at);
            c.src_out = Frame(*len);
            c
        })
        .collect();
    let mut upper: Vec<film_ir::Clip> = extra
        .iter()
        .map(|(id, at, len)| {
            let mut c = clip(id, "a", 0, *len, *at);
            c.src_out = Frame(*len);
            c
        })
        .collect();
    lower.sort_by_key(|c| c.at.0);
    upper.sort_by_key(|c| c.at.0);

    let film = film_one_asset(
        "schedule",
        fps("24"),
        64,
        64,
        "src.mkv",
        fps("24"),
        vec![
            track_ordered("V1", TrackKind::Video, 0, lower),
            track_ordered("V2", TrackKind::Video, 1, upper),
        ],
    );
    Plan::compile(&film).expect("a valid film")
}

#[test]
fn the_cursor_returns_exactly_the_layers_alive_at_each_frame() {
    // c1 spans 0..6, c2 spans 4..10, c3 spans 5..9 (a second track), c4 spans 20..24.
    let plan = plan_with(
        &[("c1", 0, 6), ("c2", 4, 6), ("c4", 20, 4)],
        &[("c3", 5, 4)],
    );
    let schedule = Schedule::new(&plan);
    let expected: Vec<Vec<&str>> = vec![
        vec!["c1"],
        vec!["c1"],
        vec!["c1"],
        vec!["c1"],
        vec!["c1", "c2"],
        vec!["c1", "c2", "c3"],
        vec!["c2", "c3"],
        vec!["c2", "c3"],
        vec!["c2", "c3"],
        vec!["c2"],
    ];

    let mut cursor = schedule.active();
    for (frame, want) in expected.iter().enumerate() {
        let frame = Frame(frame as i64);
        let live = cursor.advance_to(&schedule, frame);
        let got: Vec<&str> = live
            .iter()
            .map(|l| plan.layers[*l].clip_id.as_str())
            .collect();
        assert_eq!(got, *want, "frame {frame}");
    }

    // A gap between clips: nothing alive, and the film is not over.
    assert_eq!(cursor.advance_to(&schedule, Frame(15)), &[] as &[usize]);
    let last = cursor.advance_to(&schedule, Frame(21));
    assert_eq!(
        last.iter()
            .map(|l| plan.layers[*l].clip_id.as_str())
            .collect::<Vec<_>>(),
        vec!["c4"],
        "the last clip is alive at frame 21"
    );
    assert_eq!(plan.total_frames(), Frame(24), "c4 ends the film at 24");
}

#[test]
fn the_cursor_agrees_with_a_brute_force_scan_on_every_frame_of_the_film() {
    let plan = plan_with(
        &[("c1", 0, 5), ("c2", 3, 7), ("c3", 11, 3), ("c4", 0, 12)],
        &[("c5", 2, 2), ("c6", 9, 6), ("c7", 12, 4)],
    );
    let schedule = Schedule::new(&plan);
    let mut cursor = schedule.active();
    for frame in 0..plan.total_frames().0 {
        let frame = Frame(frame);
        let by_cursor = cursor.advance_to(&schedule, frame).to_vec();
        let by_scan = schedule.layers_at(frame);
        assert_eq!(by_cursor, by_scan, "frame {frame}");
    }
}

#[test]
fn the_cursor_never_rewinds() {
    let plan = plan_with(&[("c1", 0, 6), ("c2", 4, 6)], &[]);
    let schedule = Schedule::new(&plan);
    let mut cursor = schedule.active();
    assert_eq!(
        cursor.events_fired(),
        0,
        "nothing has fired before the first frame"
    );
    cursor.advance_to(&schedule, Frame(0));
    assert_eq!(cursor.events_fired(), 1, "only c1 has started");
    cursor.advance_to(&schedule, Frame(9));
    assert_eq!(
        cursor.events_fired(),
        2,
        "both start events are now behind us"
    );
    let fired = cursor.events_fired();
    // A backwards frame is refused rather than quietly re-derived: a scheduler that
    // can be asked in any order and gives different answers is not a scheduler.
    assert_eq!(cursor.advance_to(&schedule, Frame(2)), &[] as &[usize]);
    assert_eq!(
        cursor.frame(),
        Frame(9),
        "the cursor did not move backwards"
    );
    assert_eq!(
        cursor.events_fired(),
        fired,
        "and it did not rescan the table"
    );
}

#[test]
fn the_live_set_is_in_z_order_so_index_zero_is_painted_first() {
    let plan = plan_with(&[("lower", 0, 8)], &[("upper", 0, 8)]);
    let schedule = Schedule::new(&plan);
    let mut cursor = schedule.active();
    let live = cursor.advance_to(&schedule, Frame(0));
    let ids: Vec<&str> = live
        .iter()
        .map(|l| plan.layers[*l].clip_id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["lower", "upper"],
        "track order decides the paint order"
    );
    let zs: Vec<u32> = live.iter().map(|l| plan.layers[*l].z).collect();
    assert!(zs.windows(2).all(|w| w[0] < w[1]), "z must ascend: {zs:?}");
}

#[test]
fn a_layer_that_is_already_finished_when_it_starts_is_never_live() {
    // A zero-length clip occupies no frames, so no frame can ever see it.
    let plan = plan_with(&[("c1", 0, 4), ("zero", 2, 0)], &[]);
    let schedule = Schedule::new(&plan);
    for frame in 0..8 {
        let ids: Vec<&str> = schedule
            .layers_at(Frame(frame))
            .iter()
            .map(|l| plan.layers[*l].clip_id.as_str())
            .collect();
        assert!(
            !ids.contains(&"zero"),
            "frame {frame} saw a zero-length layer: {ids:?}"
        );
    }
}
