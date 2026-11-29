use super::{compare_continue_watching, sanitize_watch_progress, with_progress_annotations};
use crate::commands::now_unix_millis;
use crate::commands::WatchProgress;
use crate::test_helpers::test_progress;

fn sample_progress() -> WatchProgress {
    WatchProgress {
        position: 60.0,
        duration: 600.0,
        last_watched: 1,
        title: "Title".to_string(),
        last_stream_lookup_id: Some("tt123".to_string()),
        ..test_progress()
    }
}

#[test]
fn live_progress_requires_explicit_completion_for_unknown_runtime() {
    let progress = WatchProgress {
        type_: "series".to_string(),
        season: Some(1),
        episode: Some(2),
        position: 120.0,
        duration: 0.0,
        ..sample_progress()
    };
    let ordinary = super::prepare_live_watch_progress(progress.clone(), false)
        .unwrap()
        .unwrap();
    let annotated = with_progress_annotations(ordinary.clone());
    assert!(!annotated.is_watched);
    assert_eq!(annotated.resume_start_time, Some(120.0));
    assert!(
        super::choose_up_next_source(std::iter::once(&ordinary), &Default::default()).is_none()
    );

    let completed = super::prepare_live_watch_progress(progress, true)
        .unwrap()
        .unwrap();
    let annotated = with_progress_annotations(completed.clone());
    assert!(annotated.is_watched);
    assert_eq!(annotated.resume_start_time, None);
    let mut alias = ordinary;
    alias.season = Some(2);
    alias.absolute_season = completed.season;
    alias.absolute_episode = completed.episode;
    alias.last_watched = completed.last_watched;
    let rows = [completed.clone(), alias.clone()];
    assert!(super::continue_watching_candidates(rows.iter())
        .next()
        .is_none());
    alias.last_watched += 1;
    let rows = [completed.clone(), alias];
    assert_eq!(super::continue_watching_candidates(rows.iter()).count(), 1);
    assert!(
        super::choose_up_next_source(std::iter::once(&completed), &Default::default()).is_some()
    );

    for position in [0.0, 2.0, 120.0] {
        let completed = super::prepare_live_watch_progress(
            WatchProgress {
                position,
                duration: 0.0,
                ..sample_progress()
            },
            true,
        )
        .unwrap()
        .unwrap();
        assert!(with_progress_annotations(completed).is_watched);
    }
}

#[test]
fn live_progress_suppresses_startup_zeros_and_validates_completion() {
    for position in [0.0, 1.0, 4.9] {
        let progress = WatchProgress {
            position,
            ..sample_progress()
        };
        assert!(super::prepare_live_watch_progress(progress, false)
            .unwrap()
            .is_none());
    }
    let observed = super::prepare_live_watch_progress(sample_progress(), false)
        .unwrap()
        .unwrap();
    assert_eq!(observed.position, 60.0);
    assert!(super::prepare_live_watch_progress(
        WatchProgress {
            id: String::new(),
            ..sample_progress()
        },
        true
    )
    .is_err());
}

#[test]
fn sanitize_drops_empty_media_id_and_defaults_empty_title() {
    let mut progress = sample_progress();
    progress.id = "   ".to_string();
    assert!(sanitize_watch_progress(progress).is_none());

    let mut progress = sample_progress();
    progress.title = "  ".to_string();
    let sanitized = sanitize_watch_progress(progress).expect("valid progress");
    assert_eq!(sanitized.title, "Untitled");
}

#[test]
fn sanitize_drops_out_of_range_episode_coordinates() {
    let mut progress = sample_progress();
    progress.type_ = "series".to_string();
    progress.season = Some(2);
    progress.episode = Some(u32::MAX);
    progress.absolute_episode = Some(u32::MAX);
    progress.stream_episode = Some(12);

    let sanitized = sanitize_watch_progress(progress).expect("valid progress");
    assert_eq!(sanitized.season, Some(2));
    assert_eq!(sanitized.episode, None);
    assert_eq!(sanitized.absolute_episode, None);
    assert_eq!(sanitized.stream_episode, Some(12));
}

#[test]
fn sanitize_clamps_far_future_timestamps_but_keeps_small_skew() {
    let before = now_unix_millis();
    let mut progress = sample_progress();
    progress.last_watched = before.saturating_add(365 * 24 * 60 * 60 * 1000);
    let sanitized = sanitize_watch_progress(progress).expect("valid progress");
    assert!(sanitized.last_watched >= before);
    assert!(sanitized.last_watched <= now_unix_millis());

    let mut progress = sample_progress();
    let near_future = now_unix_millis().saturating_add(60_000);
    progress.last_watched = near_future;
    let sanitized = sanitize_watch_progress(progress).expect("valid progress");
    assert_eq!(sanitized.last_watched, near_future);
}

#[test]
fn progress_annotations_share_the_backend_thresholds_and_never_persist() {
    let annotate = |position: f64, duration: f64| {
        with_progress_annotations(WatchProgress {
            position,
            duration,
            ..sample_progress()
        })
    };

    for (position, resume) in [
        (4.0, None),
        (5.0, Some(5.0)),
        (940.0, Some(940.0)),
        (950.0, None),
    ] {
        assert_eq!(annotate(position, 1_000.0).resume_start_time, resume);
    }

    let fresh = annotate(20.0, 600.0);
    assert!(!fresh.has_started_watching && !fresh.is_watched);
    assert_eq!(fresh.resume_start_time, Some(20.0));

    let started = annotate(60.0, 600.0);
    assert!(started.has_started_watching && !started.is_watched);

    let watched = annotate(570.0, 600.0);
    assert!(watched.has_started_watching && watched.is_watched);
    assert_eq!(watched.resume_start_time, None);

    let unknown_runtime = annotate(60.0, 0.0);
    assert!(!unknown_runtime.has_started_watching && !unknown_runtime.is_watched);

    let sanitized = sanitize_watch_progress(watched).expect("valid progress");
    assert!(!sanitized.is_watched && !sanitized.has_started_watching);
}

#[test]
fn progress_annotations_hydrate_coordinates_independently() {
    for (season, episode, absolute_season, absolute_episode, expected) in [
        (Some(2), Some(7), None, None, (Some(2), Some(7))),
        (Some(0), Some(0), None, None, (Some(0), Some(0))),
        (Some(2), Some(7), Some(0), Some(12), (Some(0), Some(12))),
        (Some(2), Some(7), Some(3), None, (Some(3), Some(7))),
        (Some(2), Some(7), None, Some(8), (Some(2), Some(8))),
        (Some(0), None, None, None, (Some(0), None)),
        (None, Some(7), None, None, (None, Some(7))),
        (None, None, None, None, (None, None)),
    ] {
        let stored = WatchProgress {
            season,
            episode,
            absolute_season,
            absolute_episode,
            ..sample_progress()
        };
        let annotated = with_progress_annotations(stored.clone());
        assert_eq!(
            (annotated.absolute_season, annotated.absolute_episode),
            expected
        );
        assert_eq!((annotated.season, annotated.episode), (season, episode));
        assert_eq!(
            (stored.absolute_season, stored.absolute_episode),
            (absolute_season, absolute_episode)
        );
    }
}

#[test]
fn compare_continue_watching_sorts_recent_meaningful_before_older_deeper() {
    let mut recent = test_progress();
    recent.position = 600.0;
    recent.duration = 2_400.0;
    recent.last_watched = 500;

    let mut older_deeper = test_progress();
    older_deeper.position = 2_000.0;
    older_deeper.duration = 2_400.0;
    older_deeper.last_watched = 100;

    assert_eq!(
        compare_continue_watching(&recent, &older_deeper),
        std::cmp::Ordering::Less
    );
}

#[test]
fn compare_continue_watching_demotes_low_confidence_resume_positions() {
    let mut low_confidence = test_progress();
    low_confidence.position = 30.0;
    low_confidence.duration = 600.0;
    low_confidence.last_watched = 500;

    let mut meaningful = test_progress();
    meaningful.position = 300.0;
    meaningful.duration = 600.0;
    meaningful.last_watched = 100;

    assert_eq!(
        compare_continue_watching(&low_confidence, &meaningful),
        std::cmp::Ordering::Greater
    );
    low_confidence.id = "stub".to_string();
    meaningful.id = "resume".to_string();
    let up_next = crate::commands::up_next_commands::UpNextCandidate {
        row: WatchProgress {
            id: "up-next".to_string(),
            position: 0.0,
            last_watched: 50,
            ..sample_progress()
        },
        is_new_episode: false,
    };
    let rail = crate::commands::up_next_commands::build_resume_rail(
        vec![meaningful, low_confidence],
        vec![up_next],
    );
    assert_eq!(
        rail.iter()
            .map(|entry| entry.row.id.as_str())
            .collect::<Vec<_>>(),
        ["resume", "up-next", "stub"]
    );
}

#[test]
fn resume_hydration_preserves_valid_opaque_series_lookup_ids() {
    for lookup in ["kitsu:12", "mal:21", "tvdb:1234", "12345", "tt0417299"] {
        let mut row = WatchProgress {
            type_: "series".into(),
            id: "tt0417299".into(),
            last_stream_lookup_id: Some(lookup.into()),
            ..sample_progress()
        };
        assert!(super::has_usable_resume_lookup_id(&row), "{lookup}");
        super::hydrate_watch_progress_lookup_id(&mut row);
        assert_eq!(row.last_stream_lookup_id.as_deref(), Some(lookup));
        row.id = lookup.into();
        row.last_stream_lookup_id = None;
        super::hydrate_watch_progress_lookup_id(&mut row);
        assert_eq!(row.last_stream_lookup_id.as_deref(), Some(lookup));
    }
    for lookup in [
        "".to_string(),
        "  ".into(),
        "x".repeat(crate::commands::MEDIA_ID_MAX_CHARS + 1),
    ] {
        let mut row = WatchProgress {
            type_: "series".into(),
            id: "kitsu:12".into(),
            last_stream_lookup_id: Some(lookup),
            ..sample_progress()
        };
        assert!(!super::has_usable_resume_lookup_id(&row));
        super::hydrate_watch_progress_lookup_id(&mut row);
        assert_eq!(row.last_stream_lookup_id.as_deref(), Some("kitsu:12"));
        row.id = " ".into();
        row.last_stream_lookup_id = None;
        super::hydrate_watch_progress_lookup_id(&mut row);
        assert!(row.last_stream_lookup_id.is_none());
    }
}
