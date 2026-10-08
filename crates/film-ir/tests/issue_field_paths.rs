//! Every `Issue` names the field it is about, in one spelling.
//!
//! `Issue.field` is the machine-readable half of a diagnostic: `suggestion`
//! carries a usable value in prose, and an agent or a gate that wants to patch
//! the document branches on `field`. Two codes in this crate did not honour
//! that, and both failure modes are invisible to a test that only counts keys:
//!
//! * **W003** set no `field` at all. A consumer switching on `field` saw
//!   `None` and had to scrape the path back out of `suggestion`'s text.
//! * **E033** spelled its path `assets.<id>.media.duration` where every other
//!   code spells `assets[<index>].media.duration`. An index-keyed lookup found
//!   nothing, and an id-keyed one could not be written at all.
//!
//! So the pinned property is not "these two codes have a field" but "every
//! issue that carries a `field` uses the same bracket-index grammar".

use film_ir::{BlendMode, Clip, Film, Fps, Frame, MediaInfo, MediaKind, Rights, Track, TrackKind};

const FPS: Fps = Fps { num: 24, den: 1 };

fn clip(id: &str, at: i64, len: i64) -> Clip {
    Clip {
        id: id.into(),
        asset: "a".into(),
        src_in: Frame(0),
        src_out: Frame(len),
        at: Frame(at),
        speed: 1.0,
        speed_curve: None,
        opacity: 1.0,
        blend: BlendMode::Normal,
        grade: None,
        pivot: None,
        transition_in: None,
        filters: vec![],
        caption: None,
        intent: Some("test".into()),
        evidence: None,
    }
}

/// One asset, one video track, two clips — the smallest film that validates.
fn base() -> Film {
    let mut f = Film::new("t", FPS, 1920, 1080);
    f.assets.push(film_ir::Asset {
        id: "a".into(),
        path: "a.mp4".into(),
        media: MediaInfo {
            duration: 60.0,
            kind: MediaKind::Video,
            width: Some(1920),
            height: Some(1080),
            fps: FPS,
            video_codec: Some("h264".into()),
            pix_fmt: None,
            has_audio: Some(true),
            audio_codec: Some("aac".into()),
            audio_channels: Some(2),
            sample_rate: Some(48_000),
            size_bytes: None,
            colour: None,
        },
        rights: Some(Rights::default()),
        shots: vec![],
        frames: None,
    });
    f.tracks.push(Track {
        id: "V1".into(),
        kind: TrackKind::Video,
        order: 0,
        muted: false,
        clips: vec![clip("c1", 0, 240), clip("c2", 240, 240)],
    });
    f
}

/// A 60-frame gap between the two clips, which is what W003 reports.
fn gapped() -> Film {
    let mut f = base();
    f.tracks[0].clips[1].at = Frame(300);
    f
}

/// A frame sequence that claims 19 frames while 10 are on disk.
fn holed_sequence() -> Film {
    let mut f = base();
    f.assets[0].media.kind = MediaKind::FrameSequence;
    f.assets[0].media.duration = 19.0 / 24.0;
    f.assets[0].frames = Some(10);
    f
}

/// True for a `field` path segment: a field or container name, optionally
/// bracket-indexed, and **never an identifier taken from the document**.
///
/// The second half is the one that matters. A path is a route through the
/// document's *shape*, and `assets[0].media.duration` and `assets.a.media.duration`
/// describe the same value — but only the first can be resolved without reading
/// the ids out of the document first, so only the first is a `field`. Keying a
/// path by id is what E033 did, and a consumer that switched on `field` got a
/// string it could not use.
fn segment_ok(segment: &str, ids: &[&str]) -> bool {
    let name = match segment.split_once('[') {
        None => segment,
        Some((name, rest)) => {
            let Some(digits) = rest.strip_suffix(']') else {
                return false;
            };
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            name
        }
    };
    !name.is_empty() && !ids.contains(&name)
}

#[test]
fn w003_names_the_field_it_suggests_changing() {
    let r = film_ir::validate(&gapped());
    let issue = r.issues.iter().find(|i| i.code == "W003").expect("W003");
    assert_eq!(
        issue.field.as_deref(),
        Some("tracks[0].clips[1].at"),
        "W003 must name the field it is asking the agent to move"
    );
}

#[test]
fn w003_suggests_the_same_field_it_names() {
    let r = film_ir::validate(&gapped());
    let issue = r.issues.iter().find(|i| i.code == "W003").expect("W003");
    let field = issue.field.as_deref().expect("W003 names a field");
    let suggestion = issue.suggestion.as_deref().expect("W003 suggests a value");
    assert!(
        suggestion.starts_with(field),
        "the suggested path and the named field disagree: field={field:?} suggestion={suggestion:?}"
    );
}

#[test]
fn e033_indexes_the_asset_by_position_like_every_other_code() {
    let r = film_ir::validate(&holed_sequence());
    let issue = r.issues.iter().find(|i| i.code == "E033").expect("E033");
    assert_eq!(
        issue.field.as_deref(),
        Some("assets[0].media.duration"),
        "E033 must bracket-index its path; the id-keyed spelling no consumer can look up"
    );
}

#[test]
fn e033_points_at_the_position_of_the_offending_asset() {
    // Two assets, the second one broken: the index has to follow the asset, not
    // stay at zero, or the path names a different asset than the message does.
    let mut f = holed_sequence();
    f.assets.push(film_ir::Asset {
        id: "b".into(),
        path: "b.mp4".into(),
        media: MediaInfo {
            duration: 19.0 / 24.0,
            kind: MediaKind::FrameSequence,
            width: Some(1920),
            height: Some(1080),
            fps: FPS,
            video_codec: Some("h264".into()),
            pix_fmt: None,
            has_audio: Some(false),
            audio_codec: None,
            audio_channels: None,
            sample_rate: None,
            size_bytes: None,
            colour: None,
        },
        rights: Some(Rights::default()),
        shots: vec![],
        frames: Some(3),
    });
    let r = film_ir::validate(&f);
    let issues: Vec<_> = r.issues.iter().filter(|i| i.code == "E033").collect();
    assert_eq!(issues.len(), 2, "both sequences have a hole");
    let paths: Vec<&str> = issues.iter().filter_map(|i| i.field.as_deref()).collect();
    assert_eq!(
        paths,
        vec!["assets[0].media.duration", "assets[1].media.duration"],
        "each E033 must point at its own asset by position"
    );
}

#[test]
fn no_issue_names_a_path_in_a_second_spelling() {
    // Every `field` any code can produce, across a spread of films that between
    // them trip several different rules.
    let mut films = vec![gapped(), holed_sequence()];
    films.push({
        let mut f = base();
        f.tracks[0].clips[1].at = Frame(120); // E023 overlap
        f.tracks[0].clips[0].src_out = Frame(999_999); // E017
        f
    });
    films.push({
        let mut f = base();
        f.clip_mut("c1").unwrap().asset = "ghost".into(); // E016
        f
    });

    let mut checked = 0usize;
    for f in &films {
        let ids: Vec<&str> = f.assets.iter().map(|a| a.id.as_str()).collect();
        for issue in film_ir::validate(f).issues {
            let Some(field) = issue.field.as_deref() else {
                continue;
            };
            for segment in field.split('.') {
                assert!(
                    segment_ok(segment, &ids),
                    "[{}] field `{field}` is not a bracket-indexed path: \
                     `{segment}` is not a field name",
                    issue.code
                );
            }
            checked += 1;
        }
    }
    assert!(
        checked >= 5,
        "the sample films must actually produce fields to check, got {checked}"
    );
}
