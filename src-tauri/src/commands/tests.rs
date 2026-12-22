use super::addon_settings::merge_classified_capabilities;
use super::backup_commands::{
    normalize_backup_path, prepare_import_lists, validate_backup_size, validate_import_capacity,
    MAX_BACKUP_PATH_LEN, MAX_IMPORT_BYTES,
};
use super::config_store::{
    normalize_addon_url, resolve_addon_configs, AddonConfig, LEGACY_INSTALL_SCHEME,
};
use super::history_helpers::{choose_entry, sanitize_watch_progress, HistoryEntryQuery};
use super::list_helpers::{UserListWithItems, MAX_LISTS, MAX_LIST_ITEMS};
use super::streaming_helpers::{
    build_stream_query_ids, merge_unique_streams, prepare_addon_streams, stream_quality_score,
    stream_resolution_priority,
};
use super::up_next_commands::{
    build_resume_rail, build_up_next_entries, ResumeRailEntry, UpNextCandidate,
};
use super::watch_history_commands::{
    build_continue_watching_entries, build_title_watch_history_rows,
    build_title_watch_progress_with_priorities, build_up_next_sources,
};
use super::*;
use crate::providers::addons::{
    detect_stream_flags, AddonStream, BehaviorHints, StreamDeliveryKind, StreamResolution,
};
use crate::test_helpers::{
    cinemeta_addon, cinemeta_manifest, classified_cinemeta_addon, test_addon, test_media_item,
    test_progress, test_store, test_stream, TempPath,
};
use std::collections::HashMap;

#[test]
fn live_progress_ipc_completion_defaults_off_and_is_not_persisted_as_a_field() {
    use super::watch_history_commands::SaveWatchProgress;
    let legacy = serde_json::to_value(test_progress()).unwrap();
    let decoded: SaveWatchProgress = serde_json::from_value(legacy.clone()).unwrap();
    assert!(!decoded.completed);
    let mut explicit = legacy;
    explicit["completed"] = serde_json::json!(true);
    let decoded: SaveWatchProgress = serde_json::from_value(explicit).unwrap();
    assert!(decoded.completed);
    let stored = serde_json::to_value(decoded.progress).unwrap();
    assert!(stored.get("completed").is_none());
}

#[test]
fn history_write_cache_distinguishes_misses_from_required_writes() {
    let service = playback_state::PlaybackStateService::new();
    let key = "movie:tt123".to_string();
    let progress = test_progress();
    assert_eq!(service.cached_history_write_decision(&key, &progress), None);
    service.mark_history_persisted(
        [(key.clone(), progress.clone())],
        false,
        service.history_generation(),
    );
    assert_eq!(
        service.cached_history_write_decision(&key, &progress),
        Some(true)
    );
    let mut incoming = progress;
    incoming.position += 30.0;
    assert_eq!(
        service.cached_history_write_decision(&key, &incoming),
        Some(false)
    );
}

#[test]
fn bulk_history_removal_validates_every_target_and_bounds_duplicates() {
    use super::watch_history_commands::{normalize_history_removals, HistoryRemovalItem};
    let item = |id: &str, media_type: &str| HistoryRemovalItem {
        id: id.into(),
        type_: media_type.into(),
    };
    assert!(normalize_history_removals(Vec::new()).unwrap().is_empty());
    let targets = normalize_history_removals(vec![
        item(" a ", "anime"),
        item("a", "series"),
        item("a", "movie"),
    ])
    .unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets["a"], 3);
    assert!(normalize_history_removals(vec![item("a", "movie"), item("", "movie")]).is_err());
    assert!(normalize_history_removals(vec![item("a", "series"), item("a", " ")]).is_err());
    let cap = super::resume_store::MAX_RESUME_TOTAL_ENTRIES as usize;
    assert!(normalize_history_removals((0..cap).map(|_| item("a", "movie")).collect()).is_ok());
    assert!(normalize_history_removals((0..=cap).map(|_| item("a", "movie")).collect()).is_err());
}

#[test]
fn bulk_history_removal_returns_exact_rows_once_and_preserves_title_types() {
    use super::watch_history_commands::{
        normalize_history_removals, select_history_removals, HistoryRemovalItem,
    };
    let row = |id: &str, media_type: &str, season, episode| {
        let progress = WatchProgress {
            id: id.into(),
            type_: media_type.into(),
            season,
            episode,
            position: 123.0,
            duration: 999.0,
            last_watched: 42,
            ..test_progress()
        };
        (
            super::history_helpers::build_history_key(media_type, id, season, episode),
            progress,
        )
    };
    let rows = vec![
        row("a", "movie", None, None),
        row("a", "series", Some(0), Some(0)),
        row("a", "series", Some(1), Some(1)),
        row("b", "series", Some(1), Some(1)),
        row("b", "series", Some(1), Some(2)),
        row("b", "movie", None, None),
        row("a:child", "movie", None, None),
    ];
    let targets = normalize_history_removals(vec![
        HistoryRemovalItem {
            id: "a".into(),
            type_: "movie".into(),
        },
        HistoryRemovalItem {
            id: "a".into(),
            type_: "movie".into(),
        },
        HistoryRemovalItem {
            id: "b".into(),
            type_: "anime".into(),
        },
    ])
    .unwrap();
    let (keys, removed) = select_history_removals(rows.clone(), &targets);
    let expected = [&rows[0], &rows[1], &rows[3], &rows[4]];
    assert_eq!(
        keys,
        expected
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        serde_json::to_value(removed).unwrap(),
        serde_json::to_value(expected.iter().map(|(_, row)| row).collect::<Vec<_>>()).unwrap()
    );
    assert!(select_history_removals(rows, &HashMap::new()).0.is_empty());
}

#[test]
fn skip_times_coordinates_preserve_composed_ipc_trimming() {
    for (media_type, expected) in [
        (
            " \t\u{feff}\u{a0}MoViE\u{2028}\u{feff}\r\n ",
            Some((None, None)),
        ),
        ("\u{feff}\u{85}movie\u{85}\u{feff}", Some((None, None))),
        ("\u{85}\u{feff}movie\u{feff}\u{85}", None),
    ] {
        assert_eq!(skip_times_coordinates(media_type, None, None), expected);
        assert_eq!(
            skip_times_coordinates(media_type, None, None),
            skip_times_coordinates(js_trim(media_type), None, None)
        );
    }
}

#[test]
fn skip_times_anchor_pairs_imdb_stream_lookup_with_stream_coordinates() {
    let anchor = |id, imdb, lookup, stream| {
        super::skip_times_anchor(id, imdb, lookup, (Some(1), Some(5)), stream)
    };
    for (label, actual, expected) in [
        (
            "kitsu episode remapped onto an IMDb season",
            anchor(
                "kitsu:42",
                Some("tt0388629"),
                Some("tt0388629"),
                (Some(3), Some(17)),
            ),
            Some(("tt0388629", Some(3), Some(17))),
        ),
        (
            "missing stream coordinates fall back to the title's own",
            anchor("tt0903747", None, Some("TT0903747"), (None, None)),
            Some(("tt0903747", Some(1), Some(5))),
        ),
        (
            "a non-IMDb lookup keeps the metadata anchor and title numbering",
            anchor(
                "kitsu:42",
                Some("tt0388629"),
                Some("kitsu:42"),
                (Some(3), Some(17)),
            ),
            Some(("tt0388629", Some(1), Some(5))),
        ),
        (
            "media id anchors when metadata has none",
            anchor("tt0903747", None, None, (Some(2), Some(1))),
            Some(("tt0903747", Some(1), Some(5))),
        ),
        (
            "no IMDb anchor at all",
            anchor("kitsu:42", None, None, (None, None)),
            None,
        ),
    ] {
        assert_eq!(
            actual,
            expected.map(|(id, season, episode)| (id.to_string(), season, episode)),
            "{label}"
        );
    }
}

#[test]
fn string_list_decode_keeps_only_owned_string_array_members() {
    for (value, expected) in [
        (serde_json::json!(null), None),
        (serde_json::json!("text"), None),
        (serde_json::json!({ "0": "text" }), None),
        (serde_json::json!([]), Some(vec![])),
        (serde_json::json!([1, false, null]), Some(vec![])),
        (
            serde_json::json!(["", "a", 1, ["b"], "a", "雪"]),
            Some(vec!["", "a", "a", "雪"]),
        ),
    ] {
        let expected = expected.map(|members| members.into_iter().map(String::from).collect());
        assert_eq!(store_helpers::decode_string_list(&value), expected);
    }
}

fn mk_watch_progress(id: &str, type_: &str, last_watched: u64) -> WatchProgress {
    WatchProgress {
        id: id.to_string(),
        type_: type_.to_string(),
        last_watched,
        title: "Example".to_string(),
        ..test_progress()
    }
}

/// Episode-history row with display coordinates only; absolute
/// `absolute_season`/`absolute_episode` stay unset unless the row overrides them.
fn episode_progress(
    id: &str,
    type_: &str,
    watched: u64,
    season: u32,
    episode: u32,
    position: f64,
    duration: f64,
) -> WatchProgress {
    let mut progress = mk_watch_progress(id, type_, watched);
    progress.season = Some(season);
    progress.episode = Some(episode);
    progress.position = position;
    progress.duration = duration;
    progress
}

/// Series-history row for `tt7654321` with both display and absolute
/// episode coordinates pinned to the same season/episode pair.
fn series_episode_progress(
    watched: u64,
    season: u32,
    episode: u32,
    position: f64,
    duration: f64,
) -> WatchProgress {
    let mut progress = episode_progress(
        "tt7654321",
        "series",
        watched,
        season,
        episode,
        position,
        duration,
    );
    progress.absolute_season = Some(season);
    progress.absolute_episode = Some(episode);
    progress
}

#[test]
fn up_next_rewatch_advances_from_furthest_canonical_episode_with_latest_metadata() {
    let mut latest = series_episode_progress(500, 1, 3, 1_200.0, 1_200.0);
    latest.title = "Updated title".to_string();
    latest.poster = Some("latest-poster".to_string());
    latest.stream_family = Some("preferred-release".to_string());
    latest.last_stream_key = Some("episode-3-key".to_string());
    let mut remapped = series_episode_progress(300, 1, 100, 1_200.0, 1_200.0);
    remapped.absolute_season = Some(2);
    remapped.absolute_episode = Some(12);

    let sources = build_up_next_sources(
        vec![&latest, &remapped],
        &HashMap::new(),
        &HashMap::new(),
        600,
    );
    assert_eq!(sources.len(), 1);
    let source = &sources[0];
    assert_eq!(
        (source.absolute_season, source.absolute_episode),
        (Some(2), Some(12))
    );
    assert_eq!(source.last_watched, 500);
    assert_eq!(source.title, "Updated title");
    assert_eq!(source.poster.as_deref(), Some("latest-poster"));
    assert_eq!(source.stream_family.as_deref(), Some("preferred-release"));
    assert_eq!(source.last_stream_key, None);
    assert_eq!(source.last_stream_lookup_id, None);

    let mut latest = series_episode_progress(500, 1, 3, 1_200.0, 1_200.0);
    latest.source_id = Some("cooling-source".to_string());
    latest.stream_family = Some("cooling-release".to_string());
    let mut donor = series_episode_progress(300, 1, 103, 1_200.0, 1_200.0);
    donor.absolute_episode = Some(3);
    donor.source_id = Some("healthy-source".to_string());
    donor.stream_family = Some("healthy-release".to_string());
    let priorities = HashMap::from([
        ("cooling-source".to_string(), 0),
        ("healthy-source".to_string(), 3),
    ]);
    let sources = build_up_next_sources(vec![&latest, &donor], &HashMap::new(), &priorities, 600);
    assert_eq!(sources[0].source_id.as_deref(), Some("healthy-source"));
    assert_eq!(sources[0].stream_family.as_deref(), Some("healthy-release"));
    assert_eq!(sources[0].last_watched, 500);
}

#[test]
fn up_next_excludes_resumable_titles_and_keeps_specials_separate() {
    let finished = series_episode_progress(500, 1, 3, 1_200.0, 1_200.0);
    let resumable = series_episode_progress(300, 2, 5, 600.0, 1_200.0);
    assert!(build_up_next_sources(
        vec![&finished, &resumable],
        &HashMap::new(),
        &HashMap::new(),
        600
    )
    .is_empty());

    for (season, episode) in [(0, 2), (1, 3)] {
        let latest = series_episode_progress(500, season, episode, 1_200.0, 1_200.0);
        let other =
            series_episode_progress(300, if season == 0 { 5 } else { 0 }, 99, 1_200.0, 1_200.0);
        let sources =
            build_up_next_sources(vec![&latest, &other], &HashMap::new(), &HashMap::new(), 600);
        assert_eq!(sources.len(), 1);
        assert_eq!(
            (sources[0].season, sources[0].episode),
            (Some(season), Some(episode))
        );
    }
}

#[test]
fn up_next_filters_before_recency_cap_and_rejects_stale_or_unfinished_sources() {
    let now = 1000 * 60 * 60 * 24 * 100;
    let mut rows: Vec<_> = (0..15)
        .map(|index| {
            let mut row = series_episode_progress(now - index, 1, 1, 1_200.0, 1_200.0);
            row.id = format!("tt{index}");
            row
        })
        .collect();
    rows[1].position = 0.0;
    rows[13].last_watched = rows[12].last_watched;
    rows.swap(2, 14);
    let mut stale = series_episode_progress(1, 1, 1, 1_200.0, 1_200.0);
    stale.id = "tt-stale".to_string();
    rows.push(stale);
    let statuses = HashMap::from([("tt0".to_string(), "dropped".to_string())]);
    let sources = build_up_next_sources(rows.iter().collect(), &statuses, &HashMap::new(), now);
    assert_eq!(sources.len(), 12);
    assert_eq!(sources[0].id, "tt2");
    assert_eq!(sources[11].id, "tt13");
}

fn up_next_schedule(episodes: &[(u32, u32, &str)]) -> media_schedule::MediaSchedule {
    media_schedule::MediaSchedule {
        id: "tt7654321".to_string(),
        type_: "series".to_string(),
        title: "Schedule title".to_string(),
        poster: None,
        release_date: None,
        episodes: episodes
            .iter()
            .enumerate()
            .map(
                |(index, &(season, episode, date))| media_schedule::MediaScheduleEpisode {
                    id: index.to_string(),
                    title: None,
                    season,
                    episode,
                    release_date: (!date.is_empty()).then(|| date.to_string()),
                },
            )
            .collect(),
    }
}

#[test]
fn up_next_returns_only_successor_and_resets_watched_episode_identity() {
    let mut source = series_episode_progress(500, 1, 100, 1_200.0, 1_200.0);
    source.absolute_season = Some(2);
    source.absolute_episode = Some(12);
    source.last_stream_key = Some("old-episode".into());
    source.last_stream_lookup_id = Some("old-lookup".into());
    source.stream_season = Some(1);
    source.stream_episode = Some(100);
    source.stream_family = Some("preferred-family".into());
    source.resume_start_time = Some(1_100.0);
    source.is_watched = true;
    source.has_started_watching = true;
    let entries = build_up_next_entries(
        vec![source],
        vec![up_next_schedule(&[
            (3, 1, "2026-01-01"),
            (0, 40, "2026-01-01"),
            (2, 13, "2026-01-03"),
            (2, 13, "2026-01-02"),
        ])],
        "2026-01-03",
        1_000_000_000,
        1_003_600_000,
    );
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    // Released at local midnight, watched earlier and still inside the week
    // window — the "New episode" badge the card used to derive per row.
    assert!(entry.is_new_episode);
    assert_eq!((entry.row.season, entry.row.episode), (Some(2), Some(13)));
    assert_eq!(
        (entry.row.absolute_season, entry.row.absolute_episode),
        (Some(2), Some(13))
    );
    assert_eq!((entry.row.position, entry.row.duration), (0.0, 0.0));
    assert!(!entry.row.is_watched);
    assert!(!entry.row.has_started_watching);
    assert_eq!(entry.row.last_stream_key, None);
    assert_eq!(entry.row.last_stream_lookup_id, None);
    assert_eq!(entry.row.stream_season, None);
    assert_eq!(entry.row.stream_episode, None);
    assert_eq!(entry.row.resume_start_time, None);
    assert_eq!(entry.row.stream_family.as_deref(), Some("preferred-family"));
    assert_eq!(entry.row.last_watched, 500);
    assert_eq!(entry.row.title, "Example");
    let wire = serde_json::to_value(ResumeRailEntry {
        row: entry.row.clone(),
        is_new_episode: Some(entry.is_new_episode),
    })
    .unwrap();
    assert!(wire.get("episodes").is_none());
    assert!(wire.get("releaseDate").is_none());
    assert_eq!(wire["isNewEpisode"], true);
    assert!(wire["row"].get("is_watched").is_none());
    assert!(wire["row"].get("has_started_watching").is_none());
}

#[test]
fn up_next_badge_drops_outside_window_or_when_watched_after_release() {
    let today_ms = 1_000_000_000_u64;
    let day_ms = 86_400_000_u64;
    let release_ms = today_ms - day_ms; // "2026-01-02" vs today "2026-01-03"

    // Past the badge window, or watched after release: neither is new.
    for (last_watched, now_ms) in [(0, today_ms + 8 * day_ms), (release_ms + 1, today_ms)] {
        let source = series_episode_progress(last_watched, 1, 1, 1_200.0, 1_200.0);
        assert!(
            !build_up_next_entries(
                vec![source],
                vec![up_next_schedule(&[(1, 2, "2026-01-02")])],
                "2026-01-03",
                today_ms,
                now_ms,
            )[0]
            .is_new_episode
        );
    }
}

#[test]
fn up_next_does_not_skip_unaired_or_invalid_successor_and_keeps_specials() {
    for next_date in ["2026-01-04", "2026-02-30", "", "2026-01-01junk"] {
        let source = series_episode_progress(500, 1, 3, 1_200.0, 1_200.0);
        assert!(build_up_next_entries(
            vec![source],
            vec![up_next_schedule(
                &[(1, 5, "2026-01-01"), (1, 4, next_date),]
            )],
            "2026-01-03",
            1_000_000_000,
            1_000_000_000,
        )
        .is_empty());
    }
    let source = series_episode_progress(500, 0, 3, 1_200.0, 1_200.0);
    let entries = build_up_next_entries(
        vec![source],
        vec![up_next_schedule(&[
            (1, 1, "2026-01-01"),
            (0, 4, "2026-01-03"),
        ])],
        "2026-01-03",
        1_000_000_000,
        1_000_000_000,
    );
    assert_eq!(
        (entries[0].row.season, entries[0].row.episode),
        (Some(0), Some(4))
    );
}

#[test]
fn resume_rail_excludes_resumable_titles_and_interleaves_by_recency() {
    let up_next = |id: &str, last_watched: u64, is_new_episode: bool| UpNextCandidate {
        row: mk_watch_progress(id, "series", last_watched),
        is_new_episode,
    };
    let rail = build_resume_rail(
        vec![
            mk_watch_progress("tt-resume", "series", 300),
            mk_watch_progress("tt-movie", "movie", 100),
        ],
        vec![
            up_next("tt-tie", 300, false),
            up_next("tt-next", 400, true),
            // Same id as a continue-watching row — excluded from the rail.
            up_next("tt-resume", 250, false),
        ],
    );
    let ids: Vec<_> = rail.iter().map(|entry| entry.row.id.as_str()).collect();
    // A recency tie keeps the resume row ahead of the Up Next row.
    assert_eq!(ids, ["tt-next", "tt-resume", "tt-tie", "tt-movie"]);
    assert_eq!(rail[0].is_new_episode, Some(true));
    assert_eq!(rail[1].is_new_episode, None);
    assert_eq!(rail[2].is_new_episode, Some(false));
    // Resume rows omit the badge key entirely on the wire.
    let wire = serde_json::to_value(&rail[1]).unwrap();
    assert!(wire.get("isNewEpisode").is_none());
    for rows in [
        Vec::new(),
        vec![
            mk_watch_progress("tt-resume", "series", 300),
            mk_watch_progress("tt-movie", "movie", 100),
        ],
    ] {
        let borrowed = serde_json::to_value(
            rows.iter()
                .map(|row| ResumeRailEntry {
                    row,
                    is_new_episode: None,
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(
            borrowed,
            serde_json::to_value(build_resume_rail(rows, Vec::new())).unwrap()
        );
    }
}

fn mk_stream(
    name: Option<&str>,
    title: Option<&str>,
    url: Option<&str>,
    content_hash: Option<&str>,
    filename: Option<&str>,
) -> AddonStream {
    AddonStream {
        name: name.map(|v| v.to_string()),
        title: title.map(|v| v.to_string()),
        content_hash: content_hash.map(|v| v.to_string()),
        url: url.map(|v| v.to_string()),
        behavior_hints: Some(BehaviorHints {
            filename: filename.map(|v| v.to_string()),
            ..Default::default()
        }),
        ..test_stream()
    }
}

fn url_stream(name: Option<&str>, title: Option<&str>, url: &str) -> AddonStream {
    mk_stream(name, title, Some(url), None, None)
}

#[test]
fn normalize_stream_media_type_promotes_kitsu_series_ids_to_anime() {
    assert_eq!(
        normalize_stream_media_type("series", Some("kitsu:42")).as_deref(),
        Some("anime")
    );
    assert_eq!(
        normalize_stream_media_type("series", Some("KITSU:42")).as_deref(),
        Some("anime")
    );
    assert_eq!(
        normalize_stream_media_type("series", Some("tt0944947")).as_deref(),
        Some("series")
    );
}

#[test]
fn normalize_media_types_passthrough_addon_catalog_types() {
    assert_eq!(
        normalize_stream_media_type(" Channel ", Some("addon:1")).as_deref(),
        Some("channel")
    );
    assert_eq!(
        normalize_watch_progress_type("Channel").as_deref(),
        Some("channel")
    );
    let overlong = "a".repeat(65);
    for invalid in ["", "   ", overlong.as_str()] {
        assert_eq!(normalize_stream_media_type(invalid, None), None);
        assert_eq!(normalize_watch_progress_type(invalid), None);
    }
}

#[test]
fn prepared_streams_keep_playable_sources_and_drop_placeholders() {
    for (url, hash, filename, kept) in [
        (Some("https://video.example/file.mkv"), None, None, true),
        (Some("magnet:?xt=urn:btih:abc"), None, None, true),
        (None, Some("deadbeef"), None, true),
        (
            Some("data:text/plain,blocked"),
            None,
            Some("no_streams_available.txt"),
            false,
        ),
        (
            Some("https://example.com/not-a-video"),
            None,
            Some("no_streams_available.txt"),
            false,
        ),
        (None, None, None, false),
    ] {
        let stream = mk_stream(None, None, url, hash, filename);
        assert_eq!(
            prepare_addon_streams(vec![stream], "Test", "addon-test").len(),
            usize::from(kept),
            "{url:?} {hash:?} {filename:?}"
        );
    }
}

#[test]
fn stream_dedup_key_prefers_hash_over_url() {
    let mut stream = mk_stream(
        Some("Example"),
        Some("1080p"),
        Some("https://example.com/video.mkv"),
        Some("abcdef123456"),
        None,
    );
    stream.file_idx = Some(7);

    assert_eq!(
        streaming_helpers::stream_dedup_key(&stream).as_deref(),
        Some("h:abcdef123456:7")
    );
}

#[test]
fn stream_dedup_key_recovers_magnet_xt_hash() {
    for (url, expected) in [
        (
            "magnet:?xt=urn:btih:ABC123&tr=udp://tracker",
            Some("h:abc123:0"),
        ),
        ("magnet:?XT=URN%3AbTmH%3AABC123", Some("h:abc123:0")),
        (
            "magnet:?xt=urn:btih:&xt=urn:sha1:ignored&xt=URN:BTIH:ABC123",
            Some("h:abc123:0"),
        ),
        ("magnet:?xt=urn:btih:%C3%84BC", Some("h:Äbc:0")),
        ("magnet:?xt=urn:sha1:ABC123", None),
        ("magnet:?dn=name-only", None),
    ] {
        let stream = mk_stream(None, None, Some(url), None, None);
        assert_eq!(
            streaming_helpers::stream_dedup_key(&stream).as_deref(),
            expected,
            "{url}"
        );
    }
}

#[test]
fn stream_dedup_key_normalizes_url_variants_and_file_index() {
    let indexed = url_stream(
        Some("Multi-file"),
        Some("1080p"),
        "https://EXAMPLE.com/video.mkv?utm_source=x&v=2",
    );
    let mut plain = url_stream(
        Some("Multi-file"),
        Some("1080p"),
        "https://example.com/video.mkv?v=2",
    );
    plain.file_idx = Some(1);

    let indexed_key = streaming_helpers::stream_dedup_key(&indexed);
    let plain_key = streaming_helpers::stream_dedup_key(&plain);
    // URL keys carry a digest, never the URL text: the key serializes to the
    // webview and persists as `last_stream_key`, and normalized URLs can
    // still hold signed query credentials.
    let indexed_key = indexed_key.as_deref().unwrap_or_default();
    let plain_key = plain_key.as_deref().unwrap_or_default();
    assert!(indexed_key.starts_with("uh:"));
    assert!(indexed_key.ends_with(":0"));
    assert!(plain_key.starts_with("uh:"));
    assert!(plain_key.ends_with(":1"));
    assert!(!indexed_key.contains("example.com"));
    assert!(!plain_key.contains("example.com"));
    // Only the file index differs: tracking-query/case variants of one file
    // still dedupe to a single row.
    assert_eq!(indexed_key.len(), plain_key.len());
    assert_eq!(
        &indexed_key[..indexed_key.len() - 1],
        &plain_key[..plain_key.len() - 1]
    );
    assert_ne!(indexed_key, plain_key);
}

#[test]
fn stream_dedup_key_preserves_distinct_signatures_in_digests() {
    let signed = url_stream(
        Some("Multi-file"),
        Some("1080p"),
        "https://EXAMPLE.com/video.mkv?utm_source=x&sig=abc",
    );
    let resigned = url_stream(
        Some("Multi-file"),
        Some("1080p"),
        "https://example.com/video.mkv?sig=def",
    );

    // Distinct signatures are distinct keys — the digest preserves exact
    // dedup semantics instead of collapsing credential-bearing variants.
    let signed_key = streaming_helpers::stream_dedup_key(&signed).unwrap_or_default();
    let resigned_key = streaming_helpers::stream_dedup_key(&resigned).unwrap_or_default();
    assert_ne!(signed_key, resigned_key);
    assert!(!signed_key.contains("sig=abc"));
    assert!(!resigned_key.contains("sig=def"));
}

#[test]
fn prepared_stream_key_keeps_persisted_identity_with_headers() {
    let mut stream = mk_stream(
        Some("Header release"),
        Some("1080p"),
        Some("https://EXAMPLE.com/file.mkv?sig=fixture"),
        Some("ABC123"),
        None,
    );
    stream.behavior_hints = Some(BehaviorHints {
        proxy_headers: Some(serde_json::json!({
            "request": {"X-Test": "quoted \"雪\"", "Authorization": "Bearer fixture"}
        })),
        ..Default::default()
    });
    let prepared = prepare_addon_streams(vec![stream], "Fixture", "addon-fixture");
    assert_eq!(
        prepared[0].stream_key,
        "s:1ffe2d6c7472852ba472313a3ea20f6e04f9fdc2ac6d0036742b478fe7232f67"
    );
}

#[test]
fn prepared_stream_key_keeps_persisted_identity_for_bare_and_tracking_only_urls() {
    for (url, prepared_key) in [
        (
            "https://example.com/file.mkv",
            "s:6c9333df9488a2e58bc4d0f713e2efb726a3728120f9e58cb500ec5f6e098ab5",
        ),
        (
            "https://example.com/file.mkv?utm_source=fixture",
            "s:e701466188e1aa5b31d18da0e4d123b9cfc088961dc41d902fb0d34f5b443f13",
        ),
    ] {
        let stream = url_stream(None, None, url);
        assert_eq!(
            streaming_helpers::stream_dedup_key(&stream).as_deref(),
            Some("uh:7e341e4b0eed037f:0"),
        );
        let prepared = prepare_addon_streams(vec![stream], "Fixture", "addon-fixture");
        assert_eq!(prepared[0].stream_key, prepared_key);
    }
}

#[test]
fn prepare_addon_streams_uses_generic_cached_label() {
    let mut stream = url_stream(
        Some("Cached Release"),
        Some("1080p"),
        "https://example.com/video.mkv",
    );
    stream.cached = true;
    let mut hash_only = mk_stream(
        Some("Release ⚡"),
        Some("1080p"),
        None,
        Some("abc123"),
        None,
    );
    hash_only.cached = true;

    let prepared = prepare_addon_streams(vec![stream, hash_only], "CaseTest", "addon-casetest");
    assert_eq!(prepared.len(), 2);
    let cached = prepared
        .iter()
        .find(|stream| stream.url.is_some())
        .expect("direct row");
    assert_eq!(cached.presentation.delivery_label, "Cached");
    assert!(cached.presentation.is_instantly_playable);
    // A cache hint without a direct URL is still P2P-only.
    let hash_only = prepared
        .iter()
        .find(|stream| stream.url.is_none())
        .expect("hash row");
    assert_eq!(hash_only.presentation.delivery_label, "P2P");
    assert!(!hash_only.presentation.is_instantly_playable);
}

#[test]
fn prepare_addon_streams_populates_stream_presentation() {
    let mut stream = mk_stream(
        Some("Show Complete Season Pack"),
        Some("2160p HDR10+ AV1 Dual Audio 1.4 GB"),
        Some("https://example.com/video.mkv"),
        None,
        Some("Show.S01E01-E12.2160p.HDR10+.mkv"),
    );
    stream.size_bytes = Some(1_503_238_554); // Hydrated 1.4 GB; preparation never reparses text.

    let prepared = prepare_addon_streams(vec![stream], "TestSource", "addon-testsource");
    assert_eq!(prepared.len(), 1);

    let presentation = &prepared[0].presentation;
    assert_eq!(presentation.source_name, "Show Complete Season Pack");
    assert_eq!(presentation.resolution, StreamResolution::P2160);
    assert_eq!(presentation.hdr_label, Some("HDR10+"));
    assert_eq!(presentation.codec_label, Some("AV1"));
    assert_eq!(presentation.multi_audio_label, Some("DUAL"));
    assert_eq!(presentation.size_label.as_deref(), Some("1.4GB"));
    assert!(presentation.is_batch);

    for (name, filename, expected) in [
        ("Show 2160p Dolby Vision HDR10", None, Some("Dolby Vision")),
        ("Show 2160p DoVi", None, Some("Dolby Vision")),
        ("Show 2160p DV", None, Some("Dolby Vision")),
        ("Show 2160p HDR10+", None, Some("HDR10+")),
        ("Show 2160p HDR HDR10", None, Some("HDR10")),
        ("Show 2160p HDR", None, Some("HDR")),
        ("Show 2160p HDRip", None, None),
        ("Show 2160p", None, None),
        ("Show 2160p", Some("Show.HDR10.mkv"), Some("HDR10")),
        ("Show 2160p SDR", Some("Show.HDR10.mkv"), None),
        ("Show 2160p HDR", Some("Show.HDR10.mkv"), Some("HDR")),
    ] {
        let stream = mk_stream(
            Some(name),
            None,
            Some("https://example.com/video.mkv"),
            None,
            filename,
        );
        let prepared = prepare_addon_streams(vec![stream], "TestSource", "addon-testsource");
        assert_eq!(prepared[0].presentation.hdr_label, expected, "{name}");
    }

    // Selector queries resolve HDR spellings against the canonical label.
    for query in ["dv", "dovi", "hdr", "dolby vision"] {
        let rows = serde_json::from_value(serde_json::json!([{
            "resolution": "4k",
            "deliveryKind": "http",
            "isPlayable": true,
            "searchFields": ["Dolby Vision"],
        }]))
        .expect("valid selector rows");
        let indices =
            tauri::async_runtime::block_on(super::stream_commands::get_stream_selector_indices(
                rows,
                Default::default(),
                query.to_string(),
            ));
        assert_eq!(indices, vec![0], "{query}");
    }

    let decorated = url_stream(Some("| ·[XY\u{26A1}]\u{2003}SourceName \u{1F1EC}\u{1F1E7} -:\n4k"), Some(":\u{1F4FA} Show\u{2003}S01E05 1080p [\u{1F4BE}]1.2 GB\u{1F464}5 \u{2699}\u{FE0F} TPB •|"), "https://example.com/video.mkv");
    let prepared = prepare_addon_streams(vec![decorated], "TestSource", "addon-testsource");
    let presentation = &prepared[0].presentation;
    assert_eq!(presentation.source_name, "[XY] SourceName");
    assert_eq!(presentation.stream_title, "Show S01E05 1080p 1.2 GB 5 TPB");

    let bracketed = url_stream(
        Some("SourceName"),
        Some("Minions [4K] \u{1F4BE}1.2GB"),
        "https://example.com/video.mkv",
    );
    let prepared = prepare_addon_streams(vec![bracketed], "TestSource", "addon-testsource");
    assert_eq!(prepared[0].presentation.stream_title, "Minions [4K] 1.2GB");
}

#[test]
fn audio_presentation_distinguishes_truehd_without_changing_quality() {
    for (title, filename, expected) in [
        ("TrueHD7.1", None, "TrueHD"),
        ("TrueHD Atmos", None, "Atmos"),
        ("Atmos", Some("Show.TrueHD.mkv"), "Atmos"),
        ("Show", Some("Show.TrueHD7.1.mkv"), "TrueHD"),
        ("TrueHD", Some("Show.Atmos.mkv"), "TrueHD"),
        ("DTS-HD", Some("Show.TrueHD.mkv"), "DTS-HD"),
        ("DTS-HD DTS", None, "DTS-HD"),
        ("DTS", None, "DTS"),
        ("AAC", Some("Show.TrueHD.mkv"), "AAC"),
    ] {
        let streams = prepare_addon_streams(
            vec![mk_stream(
                None,
                Some(title),
                Some("https://example.com/video.mkv"),
                None,
                filename,
            )],
            "Source",
            "addon-source",
        );
        assert_eq!(
            streams[0].presentation.audio_label,
            Some(expected),
            "{title}"
        );
        if matches!(expected, "TrueHD" | "Atmos") {
            assert_eq!(
                stream_quality_score(streams[0].match_texts().flags),
                15,
                "{title}"
            );
        }
    }
}

#[test]
fn stream_selector_search_preserves_unicode_lowercase_and_row_order() {
    for query in ["ΟΣ", "ος", "İSTANBUL", "i\u{307}stanbul", "hdr"] {
        let rows = serde_json::from_value(serde_json::json!([
            { "resolution": "1080p", "deliveryKind": "http",
              "isPlayable": false, "searchFields": ["ΟΣ İSTANBUL HDR"] },
            { "resolution": "1080p", "deliveryKind": "http",
              "isPlayable": true, "searchFields": ["ASCII HDR"] },
            { "resolution": "1080p", "deliveryKind": "http",
              "isPlayable": true, "searchFields": [null, "ΟΣ İSTANBUL HDR"] }
        ]))
        .unwrap();
        let indices =
            tauri::async_runtime::block_on(super::stream_commands::get_stream_selector_indices(
                rows,
                Default::default(),
                query.to_string(),
            ));
        let expected = if query == "hdr" {
            vec![1, 2, 0]
        } else {
            vec![2, 0]
        };
        assert_eq!(indices, expected, "{query}");
    }
}

#[test]
fn selector_sorts_keep_playable_rows_first_and_ranked_ties_in_order() {
    use super::config_store::{StreamSelectorPreferences, StreamSelectorSort};
    for sort in [StreamSelectorSort::Quality, StreamSelectorSort::Seeds] {
        let rows = serde_json::from_value(serde_json::json!([
            {"resolution":"4k", "deliveryKind":"p2p", "isPlayable":false, "seeders":100},
            {"resolution":"720p", "deliveryKind":"http", "isPlayable":true, "seeders":1},
            {"resolution":"1080p", "deliveryKind":"http", "isPlayable":true, "seeders":2},
            {"resolution":"1080p", "deliveryKind":"http", "isPlayable":true, "seeders":2}
        ]))
        .unwrap();
        let indices =
            tauri::async_runtime::block_on(super::stream_commands::get_stream_selector_indices(
                rows,
                StreamSelectorPreferences {
                    sort,
                    ..Default::default()
                },
                String::new(),
            ));
        assert_eq!(indices, [2, 3, 1, 0]);
    }
}

#[test]
fn stream_language_bonus_shares_marker_vocabulary_with_badge() {
    // Every spelling the badge labels DUAL/MULTI must also earn the ranker's
    // language bonus — the private literal list this replaced missed the
    // dot/dash separator forms, so a DUAL-badged stream could rank below an
    // otherwise identical single-audio release.
    for (name, badge) in [
        ("Show 1080p dual.audio", Some("DUAL")),
        ("Show 1080p multi-lang", Some("MULTI")),
        ("Show 1080p english japanese", Some("DUAL")),
        ("Show 1080p [EN] [JA]", Some("DUAL")),
        ("Show 1080p [EN] [JA] [FR]", Some("MULTI")),
        (
            "Show 1080p \u{1F1EC}\u{1F1E7} \u{1F1EE}\u{1F1F9}",
            Some("DUAL"),
        ),
        (
            "Show 1080p \u{1F1EC}\u{1F1E7}\u{1F1EE}\u{1F1F9}\u{1F1EB}\u{1F1F7}",
            Some("MULTI"),
        ),
        ("Show 1080p [IT] \u{1F1EE}\u{1F1F9}", None),
        (
            "Show 1080p \u{1F1EC}\u{1F1E7} subs \u{1F1EE}\u{1F1F9}",
            None,
        ),
        ("Show Japanese audio English subs", None),
        ("Show English audio Japanese subtitles", None),
        ("Show English subs Japanese subbed", None),
        ("Show [EN] subs [JA] audio", None),
        ("Show [EN] audio [JA] SUBTITLES [FR] subs", None),
        (
            "Show English subs English audio Japanese audio",
            Some("DUAL"),
        ),
        ("Show 1080p multi sub", None),
        ("Show 1080p multi subtitle", None),
        ("Show 1080p", None),
    ] {
        let stream = mk_stream(
            Some(name),
            None,
            Some("https://example.com/video.mkv"),
            None,
            None,
        );
        let prepared = prepare_addon_streams(vec![stream], "TestSource", "addon-testsource");
        assert_eq!(prepared.len(), 1);
        let stream = &prepared[0];
        assert_eq!(stream.presentation.multi_audio_label, badge);
        let priority = stream_resolution_priority(stream, stream.match_texts().flags);
        assert_eq!(priority.language_bonus, u8::from(badge.is_some()));
    }
}

#[test]
fn capture_quality_loses_to_clean_releases_one_resolution_tier_lower() {
    for (capture, clean) in [
        ("show 1080p hdcam", "show 720p web-dl"),
        ("show 2160p cam", "show 1080p web-dl"),
        ("show 720p hd-ts", "show 480p web-dl"),
        ("show 480p screener", "show web-dl"),
        ("show 2160p cam remux dv atmos hevc", "show 1080p"),
    ] {
        assert!(
            stream_quality_score(detect_stream_flags(capture))
                < stream_quality_score(detect_stream_flags(clean)),
            "{capture} vs {clean}"
        );
    }
}

#[tokio::test]
async fn stream_size_labels_and_ranking_share_hydrated_bytes() {
    let server = crate::test_helpers::TestHttpServer::new(vec![(
        200,
        r#"{"streams":[
            {"name":"Release 1080p","title":"2 GB","url":"https://example.com/large.mkv","behaviorHints":{"videoSize":21474836480}},
            {"name":"Release 1080p","title":"2 GB","url":"https://example.com/small.mkv","behaviorHints":{"videoSize":64}},
            {"name":"Release 1080p","title":"1,234 MB","url":"https://example.com/grouped.mkv"},
            {"title":"💾21GiB","url":"https://example.com/gib.mkv"},
            {"title":"💾1.5TiB","url":"https://example.com/tib.mkv"},
            {"title":"💾10KiB","url":"https://example.com/kib.mkv"},
            {"title":"💾 60,0 GB 👤100","url":"https://example.com/comma.mkv"},
            {"title":"1,5GB","url":"https://example.com/decimal-comma.mkv"},
            {"title":"1,234,567 MB","url":"https://example.com/invalid-groups.mkv"},
            {"title":"0 GB","url":"https://example.com/zero.mkv"},
            {"url":"https://example.com/missing.mkv"},
            {"url":"https://example.com/max.mkv","behaviorHints":{"videoSize":18446744073709551615}},
            {"name":"Release 4k","title":"2 GB","url":"https://example.com/uhd.mkv","behaviorHints":{"videoSize":21474836480}},
            {"title":"15 GB","url":"https://example.com/limit.mkv"},
            {"title":"1.5MB","url":"https://example.com/fractional-mb.mkv"},
            {"title":"0.5KB","url":"https://example.com/sub-kb.mkv"}
        ]}"#,
        None,
    )]);
    let streams = crate::providers::addons::AddonTransport::new()
        .get_streams_fresh(
            "movie",
            "tt1",
            &server.url,
            ("TestSource", "addon-testsource"),
            None,
            prepare_addon_streams,
        )
        .await
        .expect("hydrated and prepared streams");
    assert_eq!(server.finish(), ["/stream/movie/tt1.json"]);
    let expected = [
        (Some(20 * 1024_u64.pow(3)), Some("20GB"), true),
        (Some(64), Some("64B"), false),
        (Some(1234 * 1024_u64.pow(2)), Some("1.2GB"), false),
        (Some(21 * 1024_u64.pow(3)), Some("21GB"), true),
        (Some(3 * 1024_u64.pow(4) / 2), Some("1.5TB"), true),
        (Some(10 * 1024), Some("10KB"), false),
        (Some(60 * 1024_u64.pow(3)), Some("60GB"), true),
        (Some(3 * 1024_u64.pow(3) / 2), Some("1.5GB"), false),
        (None, None, false),
        (Some(0), Some("0B"), false),
        (None, None, false),
        (Some(u64::MAX), Some("16777216TB"), true),
        (Some(20 * 1024_u64.pow(3)), Some("20GB"), false),
        (Some(15 * 1024_u64.pow(3)), Some("15GB"), false),
        (Some(3 * 1024_u64.pow(2) / 2), Some("1.5MB"), false),
        (Some(512), Some("512B"), false),
    ];
    assert_eq!(streams.len(), expected.len());
    for (stream, (bytes, badge, oversize)) in streams.iter().zip(expected) {
        let priority = stream_resolution_priority(stream, stream.match_texts().flags);
        assert_eq!(
            (
                stream.size_bytes,
                stream.presentation.size_label.as_deref(),
                priority.size_bytes,
                priority.oversize,
            ),
            (bytes, badge, bytes.unwrap_or(0), oversize),
            "{:?}",
            stream.title,
        );
    }
}

#[test]
fn stream_resolution_score_and_badge_share_one_tier_classifier() {
    // The quality score and the presentation badge must read the same
    // resolution tier: the duplicated literal lists this replaced scored
    // `480p` above SD while badging it "sd", and `4k`/`2160p` had to be
    // hand-kept in step on both sides.
    for (name, title, resolution, quality, viability) in [
        ("Show 2160p", None, StreamResolution::P2160, 400, 3),
        ("Show 4k", None, StreamResolution::P2160, 400, 3),
        ("Show 1080p", None, StreamResolution::P1080, 300, 3),
        ("Show 720p", None, StreamResolution::P720, 200, 3),
        ("Show 480p", None, StreamResolution::Sd, 100, 3),
        ("Show", None, StreamResolution::Sd, 0, 3),
        (
            "Show.S01E05.2160p.Sample.mkv",
            None,
            StreamResolution::P2160,
            400,
            0,
        ),
        (
            "Show.S01E05.2160p.Trailer.mkv",
            None,
            StreamResolution::P2160,
            400,
            0,
        ),
        (
            "Show.S01E05.2160p.Teaser.mkv",
            None,
            StreamResolution::P2160,
            400,
            0,
        ),
        ("Show.Sample.mkv", None, StreamResolution::Sd, 0, 0),
        (
            "The.Sample.S01E05.2160p.mkv",
            None,
            StreamResolution::P2160,
            400,
            3,
        ),
        (
            "The.Sample.2024.2160p.mkv",
            None,
            StreamResolution::P2160,
            400,
            3,
        ),
        (
            "Trailer.Park.Boys.S01E05.2160p.mkv",
            None,
            StreamResolution::P2160,
            400,
            3,
        ),
        (
            "Show.S01E05.2160p.Sampler.mkv",
            None,
            StreamResolution::P2160,
            400,
            3,
        ),
        (
            "Release 1080p",
            Some("feature"),
            StreamResolution::P1080,
            300,
            3,
        ),
        ("release", Some("720p"), StreamResolution::P720, 200, 3),
        (
            "Release 2160p",
            Some("feature"),
            StreamResolution::P2160,
            400,
            3,
        ),
        ("release", Some("2160p"), StreamResolution::P2160, 400, 3),
    ] {
        let stream = mk_stream(
            Some(name),
            title,
            Some("https://example.com/video.mkv"),
            None,
            None,
        );
        assert_eq!(
            stream_quality_score(stream.match_texts().flags),
            quality,
            "{name}/{title:?}"
        );
        let prepared = prepare_addon_streams(vec![stream], "TestSource", "addon-testsource");
        assert_eq!(prepared.len(), 1, "{name}/{title:?}");
        let stream = &prepared[0];
        assert_eq!(
            stream.presentation.resolution, resolution,
            "{name}/{title:?}"
        );
        let priority = stream_resolution_priority(stream, stream.match_texts().flags);
        assert_eq!(priority.quality, quality, "{name}/{title:?}");
        assert_eq!(priority.viability, viability, "{name}/{title:?}");
    }
}

const ALPHA_STREAM_FAMILY_SOURCE: &str =
    "v2:b1a96dd646bccaa24cef7a3db22a6f995f05658f4f1c3272913e258c03e6fb24";

fn prepared_stream_family(stream: &AddonStream, source_id: &str) -> Option<String> {
    prepare_addon_streams(vec![stream.clone()], "Test", source_id)
        .pop()?
        .stream_family
}

#[test]
fn stream_families_scope_release_binge_and_fallback_to_source_instance() {
    let source_id = "https://user:secret@addon.example/account/manifest.json";
    let release = mk_stream(
        None,
        None,
        Some("https://cdn.example/video.mkv"),
        None,
        Some("Show.S01E01.1080p.WEB-DL"),
    );
    let mut binge = release.clone();
    binge.behavior_hints.as_mut().unwrap().binge_group = Some("Show 1080p".to_string());
    let fallback = mk_stream(None, None, release.url.as_deref(), None, None);

    for (stream, suffix) in [
        (release, "|release:show-1080p-web-dl"),
        (binge, "|binge:show-1080p"),
        (fallback, "|delivery:http"),
    ] {
        let original = prepare_addon_streams(vec![stream.clone()], "Shared", source_id);
        let other = prepare_addon_streams(vec![stream.clone()], "Shared", "addon-other");
        let renamed = prepare_addon_streams(vec![stream.clone()], "Renamed", source_id);
        let family = original[0].stream_family.as_deref().unwrap();

        assert_ne!(original[0].stream_family, other[0].stream_family);
        assert_eq!(original[0].stream_family, renamed[0].stream_family);
        assert!(streaming_helpers::is_current_stream_family(family));
        assert!(family.ends_with(suffix), "{family}");
        assert!(!family.contains("secret"));
        assert!(!family.contains("addon.example"));
        assert_eq!(renamed[0].source_name.as_deref(), Some("Renamed"));
        assert_eq!(
            prepared_stream_family(&stream, &format!(" {source_id} ")),
            original[0].stream_family
        );
        assert_ne!(
            prepared_stream_family(&stream, "Addon-A"),
            prepared_stream_family(&stream, "addon-a")
        );
        for invalid_id in ["", " ", &"a".repeat(257)] {
            assert_eq!(prepared_stream_family(&stream, invalid_id), None);
        }
    }
}

#[test]
fn long_stream_family_components_stay_within_identity_bound() {
    let mut stream = url_stream(None, None, "https://cdn.example/video.mkv");
    stream.behavior_hints.as_mut().unwrap().binge_group = Some("abcdefghijklmnopqrst ".repeat(12));
    let family = prepared_stream_family(&stream, "addon-a").unwrap();

    assert!(streaming_helpers::is_current_stream_family(&family));
    assert_eq!(
        streaming_helpers::normalize_source_key(&family).as_deref(),
        Some(family.as_str())
    );
    assert_eq!(prepared_stream_family(&stream, "addon-a"), Some(family));
}

#[test]
fn stream_family_ignores_episode_number_noise() {
    let source_id = "Alpha";
    let stream_one = mk_stream(
        Some("Alpha Group S01E01 1080p WEB-DL"),
        Some("1.4 GB"),
        Some("magnet:?xt=urn:btih:alpha-1"),
        Some("alpha-1"),
        Some("Show.S01E01.1080p.WEB-DL-GROUP.mkv"),
    );
    let expected = prepared_stream_family(&stream_one, source_id);
    // Underscore separators and multi-episode markers must share the same release family.
    for (name, title, hash, filename) in [
        (
            "Alpha Group S01E02 1080p WEB-DL",
            "1.5 GB",
            "alpha-2",
            "Show.S01E02.1080p.WEB-DL-GROUP.mkv",
        ),
        (
            "Alpha_Group_S01E01_1080p_WEB-DL",
            "1.4 GB",
            "alpha-1",
            "Show_S01E01_1080p_WEB-DL-GROUP.mkv",
        ),
        (
            "Alpha_Group_S01E02_1080p_WEB-DL",
            "1.5 GB",
            "alpha-2",
            "Show_S01E02_1080p_WEB-DL-GROUP.mkv",
        ),
        (
            "Alpha Group S01E03E04 1080p WEB-DL",
            "2.9 GB",
            "alpha-3",
            "Show.S01E03-E04.1080p.WEB-DL-GROUP.mkv",
        ),
    ] {
        let stream = mk_stream(
            Some(name),
            Some(title),
            Some(&format!("magnet:?xt=urn:btih:{hash}")),
            Some(hash),
            Some(filename),
        );
        assert_eq!(
            prepared_stream_family(&stream, source_id),
            expected,
            "{filename}"
        );
    }
    assert_eq!(
        prepared_stream_family(
            &mk_stream(
                None,
                None,
                Some("https://cdn.test/video"),
                None,
                Some("a b c d e f g h i j k l m")
            ),
            source_id,
        ),
        Some(format!(
            "{ALPHA_STREAM_FAMILY_SOURCE}|release:a-b-c-d-e-f-g-h-i-j-k-l"
        ))
    );
}

#[test]
fn stream_family_strips_spaced_episode_markers_but_preserves_years() {
    for filename in [
        "Show - 01 1080p",
        "Show - 02 1080p",
        "Show #01 1080p",
        "Show #02 1080p",
        "Show#01 1080p",
        "Show-02 1080p",
        "Show season 1 - 01 1080p",
        "Show season 1 - 02 1080p",
        "- 01 Show 1080p",
        "#02 Show 1080p",
        "Show - 01 1080p - 12 GB",
        "Show #02 1080p - 12.5 GiB",
        "Show.S01.E05.1080p",
        "Show.S01.E06.1080p",
        "Show S01 E05 1080p",
        "Show S01 E06 1080p",
        "Show_S01_E05_1080p",
        "Show_S01_E06_1080p",
    ] {
        let stream = mk_stream(
            None,
            None,
            Some("https://cdn.test/video"),
            None,
            Some(filename),
        );
        assert_eq!(
            prepared_stream_family(&stream, "Alpha"),
            Some(format!("{ALPHA_STREAM_FAMILY_SOURCE}|release:show-1080p")),
            "{filename}"
        );
    }
    for (filename, expected) in [
        ("Show - 2024 1080p", "show-2024-1080p"),
        ("Show #2024 1080p", "show-2024-1080p"),
        ("Show 2023 1080p", "show-2023-1080p"),
        ("Show/#01 1080p", "show-01-1080p"),
        ("Show/-02 1080p", "show-02-1080p"),
        ("Show - 1080p", "show-1080p"),
    ] {
        let stream = mk_stream(
            None,
            None,
            Some("https://cdn.test/video"),
            None,
            Some(filename),
        );
        assert_eq!(
            prepared_stream_family(&stream, "Alpha"),
            Some(format!("{ALPHA_STREAM_FAMILY_SOURCE}|release:{expected}")),
            "{filename}"
        );
    }
}

#[test]
fn magnet_only_stream_shares_hashed_viability() {
    // Magnet-only and content-hash-field spellings dedupe to one `h:`
    // identity, so viability must agree — otherwise which duplicate
    // survives merge order decides the rank input.
    let magnet = url_stream(
        Some("Magnet-only"),
        Some("1080p"),
        "magnet:?xt=urn:btih:abc123",
    );
    let hashed = mk_stream(
        Some("Hashed"),
        Some("1080p"),
        Some("magnet:?xt=urn:btih:abc123"),
        Some("abc123"),
        None,
    );
    let prepared = prepare_addon_streams(vec![magnet, hashed], "S", "addon-s");
    assert_eq!(prepared.len(), 2);
    let viability = |stream: &AddonStream| {
        stream_resolution_priority(stream, stream.match_texts().flags).viability
    };
    assert_eq!(viability(&prepared[0]), 2);
    assert_eq!(viability(&prepared[0]), viability(&prepared[1]));
}

#[test]
fn title_watch_history_rows_keep_every_episode_sorted_and_hydrated() {
    // Regression pin: the collapsed unique view only surfaced the latest
    // episode, so per-episode progress bars, spoiler gating, resume times,
    // the selector's exact `last_stream_key` match, and the undo snapshot's
    // per-row restore keys all lost every other episode of the title.
    let mut older = mk_watch_progress("tt123", "series", 1_000);
    older.season = Some(1);
    older.episode = Some(2);
    // Legacy row missing hydrated coordinates + lookup anchor.
    older.absolute_season = None;
    older.absolute_episode = None;
    older.last_stream_lookup_id = None;

    let mut latest = mk_watch_progress("tt123", "series", 2_000);
    latest.season = Some(1);
    latest.episode = Some(3);
    latest.absolute_season = Some(1);
    latest.absolute_episode = Some(3);
    latest.last_stream_key = Some("s:key".to_string());

    let rows = build_title_watch_history_rows(vec![older, latest]);

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].episode, Some(3));
    assert_eq!(rows[1].episode, Some(2));
    // Hydration parity with `choose_latest_entry`: coordinates + lookup id.
    assert_eq!(rows[1].absolute_season, Some(1));
    assert_eq!(rows[1].absolute_episode, Some(2));
    assert_eq!(rows[1].last_stream_lookup_id.as_deref(), Some("tt123"));
}

#[test]
fn title_watch_history_rows_hydrate_imdb_and_namespaced_lookup_ids() {
    let mut kitsu = mk_watch_progress("kitsu:42", "anime", 1_000);
    kitsu.season = Some(1);
    kitsu.episode = Some(1);

    let mut imdb = mk_watch_progress("tt999", "series", 2_000);
    imdb.season = Some(1);
    imdb.episode = Some(1);

    let rows = build_title_watch_history_rows(vec![kitsu, imdb]);

    assert_eq!(rows[0].last_stream_lookup_id.as_deref(), Some("tt999"));
    assert_eq!(rows[1].last_stream_lookup_id.as_deref(), Some("kitsu:42"));
}

#[test]
fn title_watch_progress_keeps_episode_rows_and_selects_stable_resume_rows_per_kind() {
    let mut completed = series_episode_progress(3_000, 1, 8, 2_400.0, 2_400.0);
    let mut movie = mk_watch_progress(&completed.id, "movie", 1_000);
    movie.position = 600.0;
    movie.duration = 2_400.0;
    let mut first = series_episode_progress(1_000, 1, 3, 600.0, 2_400.0);
    first.absolute_season = None;
    first.absolute_episode = None;
    first.last_stream_lookup_id = None;
    let second = series_episode_progress(1_000, 1, 7, 600.0, 2_400.0);
    completed.last_stream_key = Some("completed".to_string());
    let original_id = completed.id.as_ptr();

    let progress =
        build_title_watch_progress_with_priorities(vec![completed, movie, first, second], None);

    assert_eq!(progress.episode_progress.len(), 3);
    assert_eq!(
        progress.episode_progress["tt7654321:1:8"].id.as_ptr(),
        original_id
    );
    let completed = progress.latest_series_entry.as_ref().unwrap();
    assert_eq!(completed.episode, Some(8));
    assert!(completed.is_watched);
    assert_eq!(completed.resume_start_time, None);
    let resume = progress.series_resume_entry.as_ref().unwrap();
    assert_eq!(resume.type_, "series");
    assert_eq!(resume.episode, Some(3));
    assert_eq!(resume.absolute_season, Some(1));
    assert_eq!(resume.absolute_episode, Some(3));
    assert_eq!(
        resume.last_stream_lookup_id.as_deref(),
        Some(resume.id.as_str())
    );
    assert_eq!(resume.resume_start_time, Some(600.0));
    assert_eq!(progress.movie_resume_entry.as_ref().unwrap().type_, "movie");
    // Pre-picked heads mirror the frontend's per-kind `find` scans.
    assert_eq!(
        progress
            .latest_movie_entry
            .as_ref()
            .map(|row| row.type_.as_str()),
        Some("movie")
    );

    for (movie_recency, series_recency) in [(1_000, 2_000), (2_000, 1_000)] {
        let series = series_episode_progress(series_recency, 1, 3, 600.0, 2_400.0);
        let mut movie = mk_watch_progress(&series.id, "movie", movie_recency);
        movie.position = 600.0;
        movie.duration = 2_400.0;
        let progress =
            build_title_watch_progress_with_priorities(vec![movie.clone(), series.clone()], None);
        assert_eq!(progress.movie_resume_entry.as_ref().unwrap().type_, "movie");
        assert_eq!(
            progress.series_resume_entry.as_ref().unwrap().type_,
            "series"
        );

        movie.position = movie.duration;
        movie.last_watched = 3_000;
        let progress = build_title_watch_progress_with_priorities(vec![movie, series], None);
        assert!(progress.movie_resume_entry.is_none());
        assert!(progress.latest_movie_entry.as_ref().unwrap().is_watched);
        assert_eq!(
            progress.series_resume_entry.as_ref().unwrap().episode,
            Some(3)
        );
    }
}

#[test]
fn title_episode_progress_uses_only_canonical_coordinates_and_keeps_legacy_rows() {
    let mut remapped = series_episode_progress(3_000, 1, 4, 2_400.0, 2_400.0);
    remapped.absolute_episode = Some(14);
    remapped.last_stream_key = Some("remapped".to_string());
    let progress = build_title_watch_progress_with_priorities(vec![remapped.clone()], None);
    assert_eq!(progress.episode_progress.len(), 1);
    assert!(progress.episode_progress["tt7654321:1:14"].is_watched);
    assert!(!progress.episode_progress.contains_key("tt7654321:1:4"));

    let stored_key = "series:tt7654321:1:4".to_string();
    let (writes, deletes, _) = watch_history_commands::prepare_episode_watch_changes(
        &test_media_item("tt7654321", "series"),
        &[watch_history_commands::WatchedEpisode {
            season: 1,
            episode: 14,
        }],
        vec![(stored_key.clone(), remapped.clone())],
        false,
        4_000,
    )
    .unwrap();
    assert!(writes.is_empty());
    assert_eq!(deletes, [stored_key]);

    let mut legacy = series_episode_progress(800, 1, 7, 2_400.0, 2_400.0);
    legacy.absolute_season = None;
    legacy.absolute_episode = None;
    let unremapped = series_episode_progress(900, 1, 8, 2_400.0, 2_400.0);
    let mut movie = mk_watch_progress("tt7654321", "movie", 2_000);
    movie.season = Some(9);
    movie.episode = Some(9);

    for position in [0.0, 600.0] {
        let canonical = series_episode_progress(1_000, 1, 4, position, 2_400.0);
        let progress = build_title_watch_progress_with_priorities(
            vec![
                remapped.clone(),
                movie.clone(),
                canonical,
                legacy.clone(),
                unremapped.clone(),
            ],
            None,
        );
        let claimant = &progress.episode_progress["tt7654321:1:4"];
        assert_eq!(claimant.absolute_episode, Some(4));
        assert_eq!(claimant.last_watched, 1_000);
        assert_eq!(claimant.position, position);
        assert!(!claimant.is_watched);
        assert_eq!(claimant.last_stream_key, None);
        assert!(progress.episode_progress["tt7654321:1:14"].is_watched);
        assert!(progress.episode_progress["tt7654321:1:7"].is_watched);
        assert!(progress.episode_progress["tt7654321:1:8"].is_watched);
        assert!(!progress.episode_progress.contains_key("tt7654321:9:9"));
        assert_eq!(progress.episode_progress.len(), 4);
    }
}

#[test]
fn watched_episode_ceiling_covers_partial_progress_and_latest_seed() {
    // Latest series row has no watch time (a bare resume target): only the
    // ceiling seed can expose it for spoiler masking. Older rows pin the
    // has-started fold and the exclusion of untouched coordinates.
    let resume_target = series_episode_progress(3_000, 4, 1, 0.0, 2_400.0);
    let partial = series_episode_progress(2_000, 2, 5, 600.0, 2_400.0);
    let unwatched = series_episode_progress(1_000, 9, 9, 0.0, 2_400.0);

    let progress =
        build_title_watch_progress_with_priorities(vec![resume_target, partial, unwatched], None);

    assert_eq!(progress.watched_episode_ceiling[&4], 1);
    assert_eq!(progress.watched_episode_ceiling[&2], 5);
    assert!(!progress.watched_episode_ceiling.contains_key(&9));
}

#[test]
fn title_up_next_source_anchors_on_the_furthest_watched_episode_unless_resumable() {
    let furthest = series_episode_progress(1_000, 2, 6, 2_400.0, 2_400.0);
    let latest = series_episode_progress(3_000, 1, 2, 2_400.0, 2_400.0);
    let progress =
        build_title_watch_progress_with_priorities(vec![furthest.clone(), latest.clone()], None);
    let source = progress.up_next_source.unwrap();
    assert_eq!(
        (source.absolute_season, source.absolute_episode),
        (Some(2), Some(6))
    );
    assert!(progress.series_resume_entry.is_none());

    let partial = series_episode_progress(4_000, 1, 3, 600.0, 2_400.0);
    let progress =
        build_title_watch_progress_with_priorities(vec![furthest, latest, partial], None);
    assert!(progress.up_next_source.is_none());
    assert!(progress.series_resume_entry.is_some());
}

#[test]
fn near_completion_progress_is_not_skipped() {
    let mut existing = mk_watch_progress("tt123", "series", 1_000);
    existing.season = Some(1);
    existing.episode = Some(2);
    existing.absolute_season = Some(1);
    existing.absolute_episode = Some(2);
    existing.position = 869.0;
    existing.duration = 900.0;

    let mut incoming = existing.clone();
    incoming.last_watched = 6_000;
    incoming.position = 871.0;

    assert!(!history_helpers::should_skip_watch_progress_save(
        &existing, &incoming,
    ));
}

#[test]
fn merge_unique_streams_skips_already_seen_entries() {
    let mut merged = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let mut first = mk_stream(
        Some("First"),
        Some("720p"),
        Some("magnet:?xt=urn:btih:FIRSTHASH"),
        Some("FIRSTHASH"),
        None,
    );
    first.file_idx = Some(0);
    let second = mk_stream(
        Some("Second"),
        Some("1080p"),
        Some("magnet:?xt=urn:btih:second"),
        Some("secondhash"),
        None,
    );

    let mut dupe = first.clone();
    dupe.name = Some("Duplicate".to_string());
    dupe.content_hash = Some("firsthash".to_string());
    dupe.url = Some("magnet:?xt=urn:btih:firsthash".to_string());

    // Merge keys on the prepare-stage `stream_key`; raw streams never merge.
    let first_prepared = prepare_addon_streams(vec![first], "S", "addon-s");
    let first_key = first_prepared[0].stream_key.clone();
    merge_unique_streams(&mut merged, &mut seen, first_prepared);
    merge_unique_streams(
        &mut merged,
        &mut seen,
        prepare_addon_streams(vec![second], "S", "addon-s"),
    );
    merge_unique_streams(
        &mut merged,
        &mut seen,
        prepare_addon_streams(vec![dupe.clone()], "S", "addon-s"),
    );

    assert_eq!(merged.len(), 2);
    assert_eq!(seen.len(), 2);

    // `seen` holds identities, not positions: a reordered re-merge of a
    // duplicate neither inserts nor rewrites the kept row.
    merged.reverse();
    merge_unique_streams(
        &mut merged,
        &mut seen,
        prepare_addon_streams(vec![dupe], "S", "addon-s"),
    );
    assert_eq!(merged.len(), 2);
    let kept = merged
        .iter()
        .find(|stream| stream.stream_key == first_key)
        .expect("first stream retained");
    assert_eq!(kept.source_id.as_deref(), Some("addon-s"));
    assert_eq!(kept.source_name.as_deref(), Some("S"));
    assert_eq!(kept.content_hash.as_deref(), Some("FIRSTHASH"));
    assert_eq!(kept.file_idx, Some(0));
    assert!(kept.stream_family.is_some());
}

#[test]
fn merge_unique_streams_preserves_source_transport_variants() {
    let mut merged = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // Same content-hash identity, different serving transports: addon-a lists a
    // hash-only P2P row while addon-b serves a direct URL for the same file.
    let hash_stream = mk_stream(
        Some("Shared"),
        Some("1080p"),
        None,
        Some("sharedhash"),
        None,
    );
    let direct = mk_stream(
        Some("Shared"),
        Some("1080p"),
        Some("https://cdn.test/file.mkv"),
        Some("sharedhash"),
        None,
    );

    for (stream, source) in [(hash_stream, "addon-a"), (direct, "addon-b")] {
        merge_unique_streams(
            &mut merged,
            &mut seen,
            prepare_addon_streams(vec![stream], "Shared", source),
        );
    }

    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].source_id.as_deref(), Some("addon-a"));
    assert_eq!(merged[1].source_id.as_deref(), Some("addon-b"));
    assert_ne!(merged[0].stream_key, merged[1].stream_key);
    // The direct variant keeps its playable transport and presentation.
    assert_eq!(
        merged[1].presentation.delivery_kind,
        StreamDeliveryKind::Http
    );
    assert!(merged[1].presentation.is_instantly_playable);

    let identical = url_stream(Some("Shared"), Some("1080p"), "https://cdn.test/shared.mkv");
    let mut source_scoped = Vec::new();
    let mut source_seen = std::collections::HashSet::new();
    for source in ["addon-a", "addon-b"] {
        merge_unique_streams(
            &mut source_scoped,
            &mut source_seen,
            prepare_addon_streams(vec![identical.clone()], "Shared", source),
        );
    }
    assert_eq!(source_scoped.len(), 2);
    assert_ne!(source_scoped[0].stream_key, source_scoped[1].stream_key);
    assert_eq!(source_scoped[0].source_id.as_deref(), Some("addon-a"));
    assert_eq!(source_scoped[1].source_id.as_deref(), Some("addon-b"));

    // Same addon + same URL but different required request headers are
    // distinct transports: neither collapses into the other, and the header
    // secrets never appear in the issued keys.
    let header_variants = ["Bearer a", "Bearer b"]
        .map(|authorization| {
            let mut stream = url_stream(Some("Shared"), Some("1080p"), "https://cdn.test/file.mkv");
            stream.behavior_hints = Some(BehaviorHints {
                proxy_headers: Some(
                    serde_json::json!({"request": {"Authorization": authorization}}),
                ),
                ..Default::default()
            });
            stream
        })
        .into();

    let mut merged = Vec::new();
    let mut seen = std::collections::HashSet::new();
    merge_unique_streams(
        &mut merged,
        &mut seen,
        prepare_addon_streams(header_variants, "A", "addon-a"),
    );

    assert_eq!(merged.len(), 2);
    assert_ne!(merged[0].stream_key, merged[1].stream_key);
    for stream in &merged {
        assert!(stream.stream_key.starts_with("s:"));
        assert!(!stream.stream_key.to_ascii_lowercase().contains("bearer"));
    }
}

#[test]
fn query_ids_preserve_movie_identity_and_episode_fallbacks() {
    for (label, (media, id, season, episode, absolute), expected) in [
        (
            "movie",
            ("movie", "tt1234567", None, None, None),
            &["tt1234567"][..],
        ),
        (
            "movie coords",
            ("movie", "tt1234567", Some(2), Some(5), Some(30)),
            &["tt1234567"],
        ),
        (
            "opaque zero",
            ("movie", "catalog:42", Some(0), Some(0), Some(0)),
            &["catalog:42"],
        ),
        (
            "series",
            ("series", "tt9998887", Some(2), Some(5), None),
            &["tt9998887:2:5"],
        ),
        (
            "anime imdb",
            ("anime", "tt1111111", Some(2), Some(10), None),
            &["tt1111111:2:10", "tt1111111:1:10", "tt1111111:0:10"],
        ),
        (
            "dedup season 1",
            ("anime", "tt2222222", Some(1), Some(3), None),
            &["tt2222222:1:3", "tt2222222:0:3"],
        ),
        (
            "absolute imdb",
            ("anime", "tt0388629", Some(21), Some(5), Some(1000)),
            &[
                "tt0388629:21:5",
                "tt0388629:21:1000",
                "tt0388629:1:1000",
                "tt0388629:1:5",
                "tt0388629:0:5",
            ],
        ),
        // Namespaced anime adds flat probes; ordinary series does not.
        (
            "flat anime",
            ("anime", "kitsu:12345", Some(1), Some(7), Some(7)),
            &["kitsu:12345:1:7", "kitsu:12345:7"],
        ),
        (
            "absolute flat",
            ("anime", "kitsu:42", Some(1), Some(12), Some(30)),
            &["kitsu:42:1:12", "kitsu:42:12", "kitsu:42:30"],
        ),
        (
            "namespaced series",
            ("series", "tmdb:9", Some(1), Some(5), Some(5)),
            &["tmdb:9:1:5"],
        ),
    ] {
        assert_eq!(
            build_stream_query_ids(media, id, season, episode, absolute),
            expected,
            "{label}"
        );
    }
}

#[test]
fn resolve_addon_configs_seeds_defaults_when_uninitialized() {
    // Missing and explicitly empty registries both seed the pinned defaults.
    for stored in [None, Some(vec![])] {
        let resolved = resolve_addon_configs(stored);
        assert_eq!(resolved.len(), 2);
        for (addon, (url, name)) in resolved.iter().zip([
            ("https://v3-cinemeta.strem.io", "Cinemeta"),
            ("https://opensubtitles-v3.strem.io", "OpenSubtitles"),
        ]) {
            assert_eq!(
                (&*addon.id, &*addon.url, &*addon.name, addon.enabled),
                (
                    super::config_store::opaque_addon_id(url.to_string()).as_str(),
                    url,
                    name,
                    true
                )
            );
        }
    }
}

#[test]
fn resolve_addon_configs_does_not_reseed_after_explicit_user_changes() {
    let disabled = resolve_addon_configs(Some(vec![
        AddonConfig {
            enabled: false,
            ..cinemeta_addon()
        },
        AddonConfig {
            url: "https://opensubtitles-v3.strem.io".to_string(),
            enabled: false,
            ..test_addon("https://opensubtitles-v3.strem.io", "OpenSubtitles")
        },
    ]));
    assert_eq!(disabled.len(), 2);
    assert_eq!(disabled[0].url, "https://v3-cinemeta.strem.io");
    assert_eq!(disabled[1].url, "https://opensubtitles-v3.strem.io");
    assert!(!disabled[0].enabled && !disabled[1].enabled);

    let replaced = resolve_addon_configs(Some(vec![AddonConfig {
        url: "https://example-meta.test".to_string(),
        ..test_addon("metadata-replacement", "Replacement")
    }]));
    // A replacement metadata addon is kept, but the pinned defaults stay on top.
    assert_eq!(replaced.len(), 3);
    assert_eq!(replaced[0].url, "https://v3-cinemeta.strem.io");
    assert_eq!(replaced[1].url, "https://opensubtitles-v3.strem.io");
    assert!(replaced[0].enabled && replaced[1].enabled);
    assert_eq!(replaced[2].id, "metadata-replacement");
    assert_eq!(replaced[2].url, "https://example-meta.test");
}

#[test]
fn resolve_addon_configs_moves_stored_defaults_first_preserving_toggle() {
    let resolved = resolve_addon_configs(Some(vec![
        AddonConfig {
            url: "https://stream-addon.test".to_string(),
            ..test_addon("stream-addon", "Stream Addon")
        },
        AddonConfig {
            enabled: false,
            ..cinemeta_addon()
        },
    ]));

    assert_eq!(resolved.len(), 3);
    assert_eq!(resolved[0].url, "https://v3-cinemeta.strem.io");
    assert!(!resolved[0].enabled);
    assert_eq!(resolved[1].url, "https://opensubtitles-v3.strem.io");
    assert!(resolved[1].enabled);
    assert_eq!(resolved[2].url, "https://stream-addon.test");
}

#[test]
fn resolve_addon_configs_preserves_stored_capability_snapshot() {
    let resolved = resolve_addon_configs(Some(vec![classified_cinemeta_addon()]));

    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].capabilities, Some(cinemeta_manifest()));
}

#[test]
fn new_install_capabilities_fill_only_the_host_fallback_name() {
    let unnamed = resolve_addon_configs(Some(vec![AddonConfig {
        name: String::new(),
        ..cinemeta_addon()
    }]))
    .remove(0);
    assert_eq!(unnamed.name, "v3-cinemeta.strem.io");
    // The add flow seeds the URL host as a placeholder label; JS `URL.host` keeps a
    // non-default port, so `host:port` is the same placeholder. Custom names stay.
    for (addon, expected) in [
        (unnamed, "Cinemeta"),
        (
            AddonConfig {
                url: "https://example.com:8443".to_string(),
                name: "example.com:8443".to_string(),
                ..cinemeta_addon()
            },
            "Cinemeta",
        ),
        (
            AddonConfig {
                name: "My Addon".to_string(),
                ..cinemeta_addon()
            },
            "My Addon",
        ),
    ] {
        let classified = AddonConfig {
            capabilities: Some(cinemeta_manifest()),
            ..addon.clone()
        };
        let mut installed = vec![addon.clone()];
        assert!(merge_classified_capabilities(&mut installed, vec![classified.clone()], true).0);
        assert_eq!(installed[0].name, expected);
        assert_eq!(installed[0].capabilities, Some(cinemeta_manifest()));
        let mut refreshed = vec![addon.clone()];
        assert!(merge_classified_capabilities(&mut refreshed, vec![classified], false).0);
        assert_eq!(refreshed[0].name, addon.name);
    }
}

#[test]
fn unclassified_snapshots_leave_the_name_and_capabilities_untouched() {
    let addon = AddonConfig {
        name: "v3-cinemeta.strem.io".to_string(),
        ..cinemeta_addon()
    };
    let display_only = crate::providers::addon_manifest::AddonManifest {
        name: "Pretty Name".to_string(),
        ..Default::default()
    };
    let mut installed = vec![addon.clone()];
    assert!(
        !merge_classified_capabilities(
            &mut installed,
            vec![AddonConfig {
                capabilities: Some(display_only),
                ..addon.clone()
            }],
            true
        )
        .0
    );
    assert_eq!(installed, vec![addon]);
}

/// Table-driven `normalize_addon_url` cases: `Ok(Some(url))` expects a
/// normalized value, `Err(())` expects a rejection. Each
/// row keeps its own named `#[test]`, and the input is echoed in assert
/// messages for diagnosability.
macro_rules! addon_url_tests {
    ($($name:ident: [$($case:expr),+ $(,)?];)*) => {
        $(
            #[test]
            fn $name() {
                for (input, expected) in [$($case),+] {
                    match expected {
                        Ok::<Option<&str>, ()>(want) => assert_eq!(
                            normalize_addon_url(input)
                                .unwrap_or_else(|error| panic!("{input} must normalize: {error}"))
                                .as_deref(),
                            want,
                            "{input}"
                        ),
                        Err(()) => assert!(normalize_addon_url(input).is_err(), "{input}"),
                    }
                }
            }
        )*
    };
}

addon_url_tests! {
    normalize_addon_url_strips_manifest_suffix_and_fragment: [
        (
            "https://example-addon.test/path/manifest.json?foo=bar#fragment",
            Ok(Some("https://example-addon.test/path?foo=bar"))
        ),
        (
            "https://example-addon.test/path//manifest.json?foo=bar",
            Ok(Some("https://example-addon.test/path?foo=bar"))
        ),
        (
            "https://example-addon.test/path/manifest.json?config=abc/",
            Ok(Some("https://example-addon.test/path?config=abc/"))
        ),
        (
            "https://example-addon.test/manifest.json?config=abc/",
            Ok(Some("https://example-addon.test/?config=abc/"))
        ),
    ];
    normalize_addon_url_accepts_install_references: [
        (
            format!("{LEGACY_INSTALL_SCHEME}v3-cinemeta.strem.io/manifest.json").as_str(),
            Ok(Some("https://v3-cinemeta.strem.io"))
        ),
        (
            "Stremiro://v3-cinemeta.strem.io/manifest.json",
            Ok(Some("https://v3-cinemeta.strem.io"))
        ),
    ];
    normalize_addon_url_preserves_install_path_and_query: [
        (
            format!("{}stream-addon.test/configure/apikey=token/manifest.json?lang=en#ignored",
                LEGACY_INSTALL_SCHEME.to_ascii_uppercase()).as_str(),
            Ok(Some("https://stream-addon.test/configure/apikey=token?lang=en"))
        ),
        (
            "stream-addon.test/config/https://upstream.example/manifest.json?endpoint=https://api.example",
            Ok(Some("https://stream-addon.test/config/https://upstream.example?endpoint=https://api.example"))
        ),
        (
            "stremiro://stream-addon.test/manifest.json?endpoint=https://api.example",
            Ok(Some("https://stream-addon.test/?endpoint=https://api.example"))
        ),
        (
            &format!("{LEGACY_INSTALL_SCHEME}stream-addon.test/manifest.json?endpoint=https://api.example"),
            Ok(Some("https://stream-addon.test/?endpoint=https://api.example"))
        ),
    ];
    normalize_addon_url_rejects_unsupported_schemes: [
        ("ftp://example-addon.test/manifest.json", Err(())),
    ];
    normalize_addon_url_unwraps_nested_http_transport: [
        (
            &format!("{LEGACY_INSTALL_SCHEME}https://v3-cinemeta.strem.io/manifest.json"),
            Ok(Some("https://v3-cinemeta.strem.io"))
        ),
        (
            &format!("{LEGACY_INSTALL_SCHEME}http://127.0.0.1:11470/manifest.json"),
            Ok(Some("http://127.0.0.1:11470"))
        ),
    ];
    normalize_addon_url_strips_manifest_suffix_case_insensitively: [
        (
            "https://example-addon.test/path/Manifest.json?foo=bar",
            Ok(Some("https://example-addon.test/path?foo=bar"))
        ),
    ];
    normalize_addon_url_rejects_nested_unsupported_scheme: [
        (
            &format!("{LEGACY_INSTALL_SCHEME}ftp://example-addon.test/manifest.json"),
            Err(())
        ),
    ];
}

#[test]
fn resolve_addon_configs_normalizes_loaded_addons() {
    let resolved = resolve_addon_configs(Some(vec![AddonConfig {
        url: "stream-addon.test/manifest.json".to_string(),
        ..test_addon("   ", "   ")
    }]));

    assert_eq!(resolved.len(), 3);
    assert_eq!(resolved[0].url, "https://v3-cinemeta.strem.io");
    assert_eq!(
        resolved[2].id,
        super::config_store::opaque_addon_id("https://stream-addon.test".to_string())
    );
    assert_eq!(resolved[2].url, "https://stream-addon.test");
    assert_eq!(resolved[2].name, "stream-addon.test");
}

#[test]
fn resolve_addon_configs_dedupes_duplicate_urls() {
    let resolved = resolve_addon_configs(Some(vec![
        AddonConfig {
            url: "https://stream-addon.test/manifest.json".to_string(),
            ..test_addon("addon-primary", "Addon A")
        },
        AddonConfig {
            url: "stream-addon.test".to_string(),
            enabled: false,
            ..test_addon("addon-secondary", "Addon B")
        },
    ]));

    assert_eq!(resolved.len(), 3);
    assert_eq!(resolved[0].url, "https://v3-cinemeta.strem.io");
    assert_eq!(resolved[2].id, "addon-primary");
    assert_eq!(resolved[2].url, "https://stream-addon.test");
    assert_eq!(resolved[2].name, "Addon A");
}

#[test]
fn resolve_addon_configs_repairs_duplicate_ids_for_distinct_urls() {
    let resolved = resolve_addon_configs(Some(vec![
        AddonConfig {
            url: "https://stream-addon.test".to_string(),
            ..test_addon("shared-id", "Stream Addon")
        },
        AddonConfig {
            url: "https://example-addon.test/manifest.json".to_string(),
            ..test_addon("shared-id", "Example")
        },
    ]));

    assert_eq!(resolved.len(), 4);
    assert_eq!(resolved[0].url, "https://v3-cinemeta.strem.io");
    assert_eq!(resolved[2].id, "shared-id");
    assert_eq!(
        resolved[3].id,
        super::config_store::opaque_addon_id("https://example-addon.test".to_string())
    );
    assert_eq!(resolved[3].url, "https://example-addon.test");
}

// Rows use episode_progress(id, type_, watched, season, episode, position, duration);
// the middle slot is the optional source-priority map. Assertions get the winning row.
macro_rules! choose_entry_tests {
    ($($name:ident: [
        $( ($($args:expr),+) $({$($field:ident: $value:expr),* $(,)?})? ),+ $(,)?
    ]
    => $query:expr => $health:expr => $assertions:expr;)+) => {
        $(
            #[test]
            fn $name() {
                let rows = vec![$(WatchProgress {
                    $($($field: $value,)*)?
                    ..episode_progress($($args),+)
                }),+];
                let chosen = choose_entry(rows, $query, $health).expect("history entry");
                let assert_chosen: fn(WatchProgress) = $assertions;
                assert_chosen(chosen);
            }
        )+
    };
}

choose_entry_tests! {
    choose_watch_history_entry_prefers_playable_resume_metadata: [
        ("kitsu:42", "anime", 200, 1, 12, 0.0, 0.0),
        ("kitsu:42", "anime", 180, 1, 12, 512.0, 1_440.0) {
            last_stream_lookup_id: Some("tt1234567".to_string()),
            last_stream_format: Some("video/mp4".to_string()),
        },
    ] => HistoryEntryQuery::Latest => None => |chosen| {
        assert_eq!(chosen.last_watched, 200);
        assert_eq!((chosen.season, chosen.episode), (Some(1), Some(12)));
        assert_eq!(chosen.position, 512.0);
        assert_eq!(chosen.duration, 1_440.0);
        assert_eq!(chosen.last_stream_lookup_id.as_deref(), Some("tt1234567"));
        // Stream URLs are credential-bearing and short-lived: donor URLs merge
        // position and identity metadata only, never the URL itself.
    };
    choose_watch_history_entry_prefers_same_episode_resume_donor: [
        ("kitsu:42", "anime", 300, 1, 12, 0.0, 0.0),
        ("kitsu:42", "anime", 260, 1, 11, 420.0, 1_440.0) {
            last_stream_lookup_id: Some("tt-other-episode".to_string()),
        },
        ("kitsu:42", "anime", 240, 1, 12, 512.0, 1_440.0) {
            last_stream_lookup_id: Some("tt-correct-episode".to_string()),
        },
    ] => HistoryEntryQuery::Latest => None => |chosen| {
        assert_eq!(chosen.position, 512.0);
        assert_eq!(chosen.last_stream_lookup_id.as_deref(), Some("tt-correct-episode"));
    };
    choose_watch_history_entry_avoids_cooldown_source_backfill_for_same_episode: [
        ("tt7654321", "series", 300, 1, 4, 0.0, 0.0),
        ("tt7654321", "series", 280, 1, 4, 900.0, 2_400.0) {
            last_stream_lookup_id: Some("cooldown-lookup".to_string()),
            source_name: Some("Bad CDN".to_string()),
            source_id: Some("bad-cdn-id".to_string()),
        },
        ("tt7654321", "series", 260, 1, 4, 860.0, 2_400.0) {
            last_stream_lookup_id: Some("kitsu:12".to_string()),
            source_name: Some("Good CDN".to_string()),
            source_id: Some("good-cdn-id".to_string()),
        },
    ] => HistoryEntryQuery::Latest => Some(&HashMap::from([("bad-cdn-id".to_string(), 0_u8), ("good-cdn-id".to_string(), 3_u8)])) => |chosen| {
        assert_eq!(chosen.position, 860.0);
        assert_eq!(chosen.duration, 2_400.0);
        assert_eq!(chosen.source_name.as_deref(), Some("Good CDN"));
        // Donor merge carries the winning instance id, not just its label.
        assert_eq!(chosen.source_id.as_deref(), Some("good-cdn-id"));
        assert_eq!(chosen.last_stream_lookup_id.as_deref(), Some("kitsu:12"));
    };
    choose_watch_history_entry_keeps_donor_lookup_and_stream_coordinates_paired: [
        ("tt7654321", "series", 300, 1, 4, 900.0, 2_400.0) {
            last_stream_lookup_id: Some("tt-lookup-a".to_string()),
            source_name: Some("Bad CDN".to_string()),
            source_id: Some("bad-cdn-id".to_string()),
            stream_season: Some(1),
            stream_episode: Some(4),
        },
        ("tt7654321", "series", 260, 1, 4, 860.0, 2_400.0) {
            last_stream_lookup_id: Some("kitsu:12".to_string()),
            source_name: Some("Good CDN".to_string()),
            source_id: Some("good-cdn-id".to_string()),
            stream_season: Some(2),
            stream_episode: Some(14),
        },
    ] => HistoryEntryQuery::Latest => Some(&HashMap::from([("bad-cdn-id".to_string(), 0_u8), ("good-cdn-id".to_string(), 3_u8)])) => |chosen| {
        assert_eq!(chosen.last_stream_lookup_id.as_deref(), Some("kitsu:12"));
        assert_eq!(
            (chosen.stream_season, chosen.stream_episode),
            (Some(2), Some(14))
        );
    };
    choose_watch_history_entry_does_not_borrow_resume_time_from_other_episode: [
        ("kitsu:42", "anime", 300, 1, 12, 0.0, 0.0),
        ("kitsu:42", "anime", 260, 1, 11, 420.0, 1_440.0) {
            last_stream_lookup_id: Some("tt-other-episode".to_string()),
        },
    ] => HistoryEntryQuery::Latest => None => |chosen| {
        assert_eq!(chosen.position, 0.0);
        assert_eq!(chosen.duration, 0.0);
        assert_eq!(chosen.last_stream_lookup_id.as_deref(), Some("tt-other-episode"));
    };
    choose_watch_history_entry_requires_resume_threshold_before_treating_position_as_meaningful: [
        ("tt7654321", "series", 300, 1, 2, 4.5, 1_200.0),
        ("tt7654321", "series", 260, 1, 2, 420.0, 1_200.0) {
            last_stream_lookup_id: Some("tt7654321".to_string()),
        },
    ] => HistoryEntryQuery::Latest => None => |chosen| {
        assert_eq!(chosen.position, 420.0);
        assert_eq!(chosen.duration, 1_200.0);
    };
    choose_exact_watch_progress_entry_prefers_exact_episode_match: [
        ("kitsu:42", "anime", 300, 1, 13, 720.0, 1_440.0) {
            absolute_season: Some(1),
            absolute_episode: Some(13),
        },
        ("kitsu:42", "anime", 250, 1, 12, 512.0, 1_440.0) {
            absolute_season: Some(1),
            absolute_episode: Some(12),
        },
    ] => HistoryEntryQuery::Exact {
        media_id: "kitsu:42",
        media_type: "anime",
        season: Some(1),
        episode: Some(12),
    } => None => |chosen| {
        assert_eq!(chosen.episode, Some(12));
        assert_eq!(chosen.position, 512.0);
    };
}

#[test]
fn choose_watch_history_entry_ignores_stream_coordinates_outside_the_kept_binding() {
    let latest = |episode| WatchProgress {
        last_stream_lookup_id: Some("kitsu:12".to_string()),
        source_name: Some("Alpha".to_string()),
        source_id: Some("alpha-id".to_string()),
        ..episode_progress("tt7654321", "series", 300, 2, episode, 900.0, 2_400.0)
    };
    // Same episode, but a different source whose binding is not adopted.
    let rejected_alias = WatchProgress {
        last_stream_lookup_id: Some("tt1234567".to_string()),
        source_name: Some("Beta".to_string()),
        source_id: Some("beta-id".to_string()),
        stream_season: Some(2),
        stream_episode: Some(3),
        ..episode_progress("tt7654321", "series", 260, 2, 3, 860.0, 2_400.0)
    };
    // Same source, but another episode's stream numbering.
    let previous_episode = WatchProgress {
        stream_season: Some(1),
        stream_episode: Some(15),
        ..latest(2)
    };

    for (target, donor) in [(latest(3), rejected_alias), (latest(4), previous_episode)] {
        let chosen = choose_entry(vec![target, donor], HistoryEntryQuery::Latest, None)
            .expect("history entry");
        assert_eq!(chosen.last_stream_lookup_id.as_deref(), Some("kitsu:12"));
        assert_eq!((chosen.stream_season, chosen.stream_episode), (None, None));
    }
}

// Rows use series_episode_progress(watched, season, episode, position, duration).
macro_rules! continue_watching_winner_tests {
    ($($name:ident: $(
        [$(
            ($($args:expr),+)
            $({$($field:ident: $value:expr),* $(,)?})?
        ),+ $(,)?] => $assertions:expr
    ),+;)*) => {
        $(
            #[test]
            fn $name() {
                $(
                    let rows = [$(WatchProgress {
                        $($($field: $value,)*)?
                        ..series_episode_progress($($args),+)
                    }),+];
                    let chosen = build_continue_watching_entries(&rows)
                        .into_iter()
                        .next()
                        .expect("continue watching entry");
                    let assert_chosen: fn(WatchProgress) = $assertions;
                    assert_chosen(chosen);
                )+
            }
        )*
    };
}

continue_watching_winner_tests! {
    choose_continue_watching_entry_prefers_resumable_episode_over_newer_zero_progress_episode: [
        (400, 1, 5, 0.0, 0.0),
        (350, 1, 4, 1_020.0, 2_400.0) { last_stream_lookup_id: Some("tt7654321".to_string()) },
    ] => |chosen| {
        assert_eq!(chosen.episode, Some(4));
        assert_eq!(chosen.position, 1_020.0);
    };
    choose_continue_watching_entry_prefers_older_resume_over_newer_same_episode_startup_stub: [
        (420, 1, 4, 12.0, 2_400.0),
        (350, 1, 4, 1_020.0, 2_400.0) { last_stream_lookup_id: Some("tt7654321".to_string()) },
    ] => |chosen| {
        assert_eq!(chosen.episode, Some(4));
        assert_eq!(chosen.position, 1_020.0);
    };
    choose_continue_watching_entry_keeps_latest_episode_when_no_resumable_candidate_exists: [
        (400, 1, 5, 180.0, 2_400.0),
        (300, 1, 4, 120.0, 2_400.0),
    ] => |chosen| {
        assert_eq!(chosen.episode, Some(5));
        assert_eq!(chosen.last_watched, 400);
    };
    choose_continue_watching_entry_prefers_newest_meaningful_episode: [
        (500, 1, 7, 920.0, 2_400.0),
        (350, 1, 4, 1_020.0, 2_400.0) { last_stream_lookup_id: Some("tt7654321".to_string()) },
    ] => |chosen| {
        assert_eq!(chosen.episode, Some(7));
        assert_eq!(chosen.position, 920.0);
        assert_eq!(chosen.last_watched, 500);
    };
    choose_continue_watching_entry_prefers_newest_across_seasons_with_same_episode_number: [
        (350, 1, 5, 1_800.0, 2_400.0) { last_stream_lookup_id: Some("tt7654321".to_string()) },
        (500, 2, 5, 300.0, 2_400.0),
    ] => |chosen| {
        assert_eq!(chosen.season, Some(2));
        assert_eq!(chosen.episode, Some(5));
        assert_eq!(chosen.absolute_season, Some(2));
        assert_eq!(chosen.absolute_episode, Some(5));
        assert_eq!(chosen.last_watched, 500);
    };
    choose_continue_watching_entry_rewind_to_earlier_episode_follows_last_watched: [
        (350, 1, 9, 1_500.0, 2_400.0),
        (500, 1, 3, 600.0, 2_400.0),
    ] => |chosen| {
        assert_eq!(chosen.episode, Some(3));
        assert_eq!(chosen.last_watched, 500);
    };
    choose_continue_watching_entry_newer_untagged_row_wins_older_richly_tagged_row: [
        (350, 1, 4, 1_020.0, 2_400.0) {
            last_stream_lookup_id: Some("tt7654321".to_string()),
            last_stream_key: Some("s:abc123".to_string()),
            source_id: Some("addon-a".to_string()),
            source_name: Some("CDN A".to_string()),
            stream_family: Some("cdn|release:x".to_string()),
        },
        (500, 1, 7, 920.0, 2_400.0),
    ] => |chosen| {
        assert_eq!(chosen.episode, Some(7));
        assert_eq!(chosen.last_stream_key, None);
    };
    // Equal confidence and recency keep the first row, in either input order.
    choose_continue_watching_entry_exact_tie_keeps_first_input_row: [
        (500, 1, 3, 600.0, 2_400.0),
        (500, 1, 7, 600.0, 2_400.0),
    ] => |chosen| assert_eq!(chosen.episode, Some(3)), [
        (500, 1, 7, 600.0, 2_400.0),
        (500, 1, 3, 600.0, 2_400.0),
    ] => |chosen| assert_eq!(chosen.episode, Some(7));
}

#[test]
fn choose_exact_watch_progress_entry_ignores_newer_same_episode_startup_stub() {
    let startup_stub = series_episode_progress(420, 1, 4, 12.0, 2_400.0);
    let resumable_episode = WatchProgress {
        last_stream_lookup_id: Some("tt7654321".to_string()),
        ..series_episode_progress(350, 1, 4, 1_020.0, 2_400.0)
    };

    let chosen = choose_entry(
        vec![startup_stub, resumable_episode],
        HistoryEntryQuery::Exact {
            media_id: "tt7654321",
            media_type: "series",
            season: Some(1),
            episode: Some(4),
        },
        None,
    )
    .expect("exact watch progress entry");

    assert_eq!(chosen.episode, Some(4));
    assert_eq!(chosen.position, 1_020.0);
}

#[test]
fn continue_watching_rail_ties_use_first_history_row_for_each_title() {
    let completed = series_episode_progress(600, 1, 1, 1_200.0, 1_200.0);
    let other_title = WatchProgress {
        id: "tt1234567".to_string(),
        ..series_episode_progress(500, 1, 1, 600.0, 1_200.0)
    };
    let resumable = series_episode_progress(500, 1, 2, 600.0, 1_200.0);
    let rail = build_continue_watching_entries(&[completed, other_title, resumable]);
    let ids: Vec<_> = rail.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["tt7654321", "tt1234567"]);
}

#[test]
fn newer_rewatch_keeps_its_resume_position_across_canonical_aliases() {
    for completed_at in [100, 200] {
        let completed = series_episode_progress(completed_at, 1, 2, 600.0, 600.0);
        let rewatch = WatchProgress {
            season: Some(2),
            episode: Some(102),
            ..series_episode_progress(200, 1, 2, 30.0, 600.0)
        };
        let rows = vec![rewatch, completed];
        let expected_resume = (completed_at < 200).then_some(30.0);
        let rail = build_continue_watching_entries(&rows);
        assert_eq!(rail.first().map(|row| row.position), expected_resume);
        let chosen = choose_entry(
            rows.clone(),
            HistoryEntryQuery::Exact {
                media_id: "tt7654321",
                media_type: "series",
                season: Some(1),
                episode: Some(2),
            },
            None,
        )
        .unwrap();
        let chosen = super::history_helpers::with_progress_annotations(chosen);
        assert_eq!(chosen.resume_start_time, expected_resume);
        let snapshot = build_title_watch_progress_with_priorities(rows, None);
        let episode = &snapshot.episode_progress["tt7654321:1:2"];
        assert_eq!(episode.resume_start_time, expected_resume);
        assert_eq!(episode.is_watched, expected_resume.is_none());
    }
}

#[test]
fn choose_exact_watch_progress_entry_prefers_canonical_claim_over_newer_raw_alias() {
    for position in [12.0, 320.0] {
        let raw_alias = WatchProgress {
            absolute_season: Some(2),
            absolute_episode: Some(12),
            ..series_episode_progress(500, 1, 2, 720.0, 2_400.0)
        };
        let canonical = WatchProgress {
            absolute_episode: Some(2),
            ..series_episode_progress(350, 1, 102, position, 2_400.0)
        };
        let chosen = choose_entry(
            vec![raw_alias, canonical],
            HistoryEntryQuery::Exact {
                media_id: "tt7654321",
                media_type: "series",
                season: Some(1),
                episode: Some(2),
            },
            None,
        )
        .unwrap();
        assert_eq!(chosen.episode, Some(102));
        assert_eq!(chosen.absolute_episode, Some(2));
        assert_eq!(chosen.position, position);
    }
}

#[test]
fn choose_exact_watch_progress_entry_falls_back_to_raw_only_within_matching_scope() {
    let raw_alias = WatchProgress {
        absolute_season: Some(2),
        absolute_episode: Some(12),
        ..series_episode_progress(500, 1, 2, 720.0, 2_400.0)
    };
    for (id, media_type) in [("another-title", "series"), ("tt7654321", "movie")] {
        let other_scope = WatchProgress {
            id: id.to_string(),
            type_: media_type.to_string(),
            absolute_episode: Some(2),
            ..series_episode_progress(350, 1, 102, 320.0, 2_400.0)
        };
        let chosen = choose_entry(
            vec![raw_alias.clone(), other_scope],
            HistoryEntryQuery::Exact {
                media_id: "tt7654321",
                media_type: "series",
                season: Some(1),
                episode: Some(2),
            },
            None,
        )
        .unwrap();
        assert_eq!(chosen.absolute_season, Some(2));
        assert_eq!(chosen.absolute_episode, Some(12));
        assert_eq!(chosen.position, 720.0);
    }
}

#[test]
fn sanitize_watch_progress_normalizes_media_types() {
    for (id, media_type, expected) in [
        ("kitsu:99", "anime", Some("series")),
        ("addon:1", "Channel", Some("channel")),
        ("bad:1", " ", None),
    ] {
        let sanitized = sanitize_watch_progress(mk_watch_progress(id, media_type, 10));
        assert_eq!(sanitized.as_ref().map(|row| row.type_.as_str()), expected);
    }
}

#[test]
fn addon_catalog_types_share_the_movie_history_namespace() {
    assert_eq!(
        super::history_helpers::build_history_key("channel", "addon:1", None, None),
        "movie:addon:1"
    );
    assert_eq!(
        super::history_helpers::build_history_key("channel", "addon:1", Some(1), Some(2)),
        "movie:addon:1"
    );
}

#[test]
fn addon_catalog_types_bucket_with_movie_resume_entries() {
    let mut progress = mk_watch_progress("addon:1", "Channel", 1_000);
    progress.position = 600.0;
    progress.duration = 2_400.0;
    let progress = build_title_watch_progress_with_priorities(
        vec![sanitize_watch_progress(progress).expect("valid addon progress")],
        None,
    );

    let entry = progress
        .movie_resume_entry
        .as_ref()
        .expect("custom-type resume entry");
    assert_eq!(entry.id, "addon:1");
    assert!(progress.series_resume_entry.is_none());
    assert!(progress.episode_progress.is_empty());
    assert!(progress.watched_episode_ceiling.is_empty());
}

#[test]
fn backup_paths_must_be_absolute_json_files() {
    let absolute = std::env::temp_dir().join("stremiro-backup-test.json");
    let absolute = absolute.to_str().expect("temp path is utf-8").to_string();
    assert_eq!(
        normalize_backup_path(&absolute).as_deref(),
        Some(absolute.as_str())
    );
    // Extension check is case-insensitive and surrounding whitespace is trimmed.
    let upper = absolute.replace(".json", ".JSON");
    assert!(normalize_backup_path(&format!("  {upper}  ")).is_some());
    // Relative paths, other extensions, empty input, NUL bytes, and
    // overlong paths are rejected so direct IPC calls cannot reuse these
    // commands for arbitrary file access.
    assert!(normalize_backup_path("backup.json").is_none());
    assert!(normalize_backup_path("").is_none());
    let wrong_ext = std::env::temp_dir().join("backup.txt");
    assert!(normalize_backup_path(wrong_ext.to_str().expect("utf-8")).is_none());
    assert!(normalize_backup_path(&format!("{absolute}\0")).is_none());
    // Absolute with a `.json` suffix but beyond the length bound: only the
    // length check rejects this input.
    let overlong = std::env::temp_dir().join(format!("{}.json", "a".repeat(MAX_BACKUP_PATH_LEN)));
    assert!(normalize_backup_path(overlong.to_str().expect("utf-8")).is_none());
}

#[test]
fn backup_export_rejects_store_directory_and_descendants_after_canonicalization() {
    use super::backup_commands::validate_backup_export_path;

    let root = TempPath::dir("backup-export");
    let store_dir = root.join("app-data");
    let nested = store_dir.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let store_path = store_dir.join(SETTINGS_STORE_FILE);
    for target in [
        store_path.clone(),
        store_dir.join(LIBRARY_STORE_FILE),
        nested.join("backup.json"),
        nested.join("..").join("backup.json"),
    ] {
        assert!(validate_backup_export_path(&target, &store_path).is_err());
    }
    assert!(validate_backup_export_path(
        &std::path::PathBuf::from(store_path.to_string_lossy().to_ascii_uppercase()),
        &store_path,
    )
    .is_err());
    assert!(validate_backup_export_path(&root.join("backup.json"), &store_path).is_ok());
    assert!(validate_backup_export_path(
        &nested.join("..").join("..").join("backup.json"),
        &store_path,
    )
    .is_ok());
    assert!(validate_backup_export_path(
        &root.join("backup.json"),
        &root.join("absent-app-data").join(SETTINGS_STORE_FILE),
    )
    .is_ok());
}

#[test]
fn library_write_ignores_drifted_body_id_and_preserves_genuine_row() {
    use super::library_commands::prepare_library_write;
    use super::store_helpers::library_item_key;

    let fixture = test_store();
    let store = &fixture.store;
    let genuine = test_media_item("b", "movie");
    store.set(LIBRARY_INDEX_KEY, serde_json::json!(["a", "b"]));
    store.set(library_item_key("b"), serde_json::json!(genuine));
    for stored_id in ["b", " a "] {
        let mut stored = test_media_item(stored_id, "movie");
        stored.description = Some("Existing metadata".to_string());
        store.set(library_item_key("a"), serde_json::json!(stored));
        let mut incoming = test_media_item(" a ", "movie");
        incoming.description = None;
        let (item, index) = prepare_library_write(store, incoming).unwrap();
        assert_eq!(item.id, "a");
        assert_eq!(
            item.description.as_deref(),
            (stored_id == " a ").then_some("Existing metadata"),
        );
        assert_eq!(index, None);
        store.set(library_item_key(&item.id), serde_json::json!(item));
        assert_eq!(
            store.get(library_item_key("b")),
            Some(serde_json::json!(genuine))
        );
    }
}

#[test]
fn watch_status_boundary_accepts_canonical_values_only() {
    use super::store_helpers::normalize_watch_status;

    // Canonical values pass through unchanged; matching is case-insensitive
    // with surrounding whitespace trimmed so direct IPC stays forgiving.
    for (input, expected) in [
        ("watching", "watching"),
        ("  Watched ", "watched"),
        ("plan_to_watch", "plan_to_watch"),
        ("Plan To Watch", "plan_to_watch"),
        ("DROPPED", "dropped"),
    ] {
        assert_eq!(
            normalize_watch_status(input).as_deref(),
            Some(expected),
            "{input}"
        );
    }
    // Arbitrary strings must never persist: set/import/migration drop them.
    assert!(normalize_watch_status("").is_none());
    assert!(normalize_watch_status("watching soon").is_none());
    assert!(normalize_watch_status("plan-to-watch").is_none());
}

#[test]
fn backup_validate_import_capacity_allows_no_growth_over_limit() {
    assert!(validate_import_capacity(2, 2, 2, "library").is_ok());
    assert!(validate_import_capacity(2, 3, 2, "library").is_err());
    assert!(validate_import_capacity(3, 3, 2, "library").is_ok());
    assert!(validate_import_capacity(3, 4, 2, "library").is_err());
}

fn backup_list(id: &str, name: &str, items: Vec<crate::providers::MediaItem>) -> serde_json::Value {
    serde_json::json!(UserListWithItems {
        id: id.into(),
        name: name.into(),
        icon: String::new(),
        item_ids: vec![],
        items,
    })
}

#[test]
fn backup_prepare_import_lists_normalizes_dedupes_and_skips_existing() {
    use super::list_helpers::{list_meta_key, LISTS_ORDER_KEY};

    let fixture = test_store();
    let store = &fixture.store;
    // Padded id/name normalize; embedded duplicate item ids dedupe
    // first-on-id; the untrusted declared `item_ids` are ignored in favor of
    // the surviving items.
    let list = serde_json::json!(UserListWithItems {
        id: "  list_a  ".to_string(),
        name: "  My List  ".to_string(),
        icon: "🎬".to_string(),
        item_ids: vec!["tt999".to_string()],
        items: vec![
            test_media_item("tt1", "series"),
            test_media_item("tt1", "series"),
            test_media_item("tt2", "movie"),
        ],
    });
    let prepared = prepare_import_lists(vec![list], &[], store).expect("prepare");
    assert_eq!(prepared.len(), 1);
    let prepared = &prepared[0];
    assert_eq!(prepared.id, "list_a");
    assert_eq!(prepared.name, "My List");
    assert_eq!(
        prepared.item_ids,
        vec!["tt1".to_string(), "tt2".to_string()]
    );
    assert_eq!(prepared.items.len(), 2);

    // A repeat of the same valid backup id folds into the prepared list
    // instead of importing a second copy under a fresh uuid.
    let dup = || backup_list("list_dup", "Dup", vec![]);
    let prepared = prepare_import_lists(vec![dup(), dup()], &[], store).expect("prepare");
    assert_eq!(prepared.len(), 1);
    assert_eq!(prepared[0].id, "list_dup");

    // An existing id — padding included — keeps the local list untouched.
    let existing = vec!["list_here".to_string()];
    store.set(LISTS_ORDER_KEY, serde_json::json!(existing));
    let incoming = vec![backup_list("  list_here ", "Incoming", vec![])];
    let prepared =
        prepare_import_lists(incoming.clone(), &existing, store).expect("recover missing list");
    assert_eq!(prepared.len(), 1);
    assert_eq!(prepared[0].id, "list_here");
    assert!(store.get(list_meta_key("list_here")).is_none());

    for corrupt in [
        serde_json::json!(null),
        serde_json::json!({"id": "list_here", "name": "Broken", "icon": ""}),
        serde_json::json!({"id": "list_here", "name": "Broken", "icon": "", "item_ids": 4}),
    ] {
        store.set(list_meta_key("list_here"), corrupt.clone());
        let prepared = prepare_import_lists(
            [incoming.clone(), incoming.clone()].concat(),
            &existing,
            store,
        )
        .expect("recover corrupt list once");
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].id, "list_here");
        assert_eq!(prepared[0].name, "Incoming");
        assert_eq!(store.get(list_meta_key("list_here")), Some(corrupt));
        assert_eq!(
            store.get(LISTS_ORDER_KEY),
            Some(serde_json::json!(existing))
        );
    }

    let local = serde_json::json!({
        "id": "list_here", "name": "Local edits", "icon": "star", "item_ids": ["tt7"],
    });
    store.set(list_meta_key("list_here"), local.clone());
    assert!(prepare_import_lists(incoming, &existing, store)
        .expect("prepare")
        .is_empty());
    assert_eq!(store.get(list_meta_key("list_here")), Some(local));

    // Repeated invalid ids also fold into one list under a fresh safe id.
    let hostile = backup_list("bad id!!", "Hostile", vec![]);
    let prepared =
        prepare_import_lists(vec![hostile.clone(), hostile], &[], store).expect("prepare");
    assert_eq!(prepared.len(), 1);
    assert!(prepared[0].id.starts_with("list_"));
    assert_eq!(prepared[0].id.len(), "list_".len() + 32);
}

#[test]
fn backup_prepare_import_lists_enforces_live_limits() {
    use super::list_helpers::list_meta_key;

    let fixture = test_store();
    let store = &fixture.store;
    // More unique items than the live per-list cap rejects instead of
    // silently truncating the backup's list.
    let over_items: Vec<_> = (0..=MAX_LIST_ITEMS)
        .map(|i| test_media_item(&format!("tt{i}"), "movie"))
        .collect();
    let oversized = backup_list("list_big", "Big", over_items);
    // The same over-cap payload behind a malformed name still skips as one
    // bad record instead of aborting the whole restore.
    let mut blank_named = oversized.clone();
    blank_named["id"] = serde_json::json!("list_blank");
    blank_named["name"] = serde_json::json!("   ");
    assert!(prepare_import_lists(vec![blank_named], &[], store)
        .expect("prepare")
        .is_empty());
    assert!(prepare_import_lists(vec![oversized], &[], store).is_err());

    // A store already at the list cap accepts a same-id restore — no
    // growth, nothing imported.
    let full_order: Vec<String> = (0..MAX_LISTS).map(|i| format!("list_{i}")).collect();
    let same_id = vec![backup_list("list_0", "Existing", vec![])];
    store.set(
        list_meta_key("list_0"),
        serde_json::json!({
            "id": "list_0", "name": "Local", "icon": "", "item_ids": [],
        }),
    );
    assert!(prepare_import_lists(same_id.clone(), &full_order, store)
        .expect("prepare")
        .is_empty());
    // One new id past the cap rejects.
    let extra = vec![backup_list("list_new", "New", vec![])];
    assert!(prepare_import_lists(extra.clone(), &full_order, store).is_err());

    // Rebuilding an existing slot is no growth, including in legacy over-cap orders.
    store.delete(list_meta_key("list_0"));
    let mut over_order = full_order.clone();
    over_order.push("list_over".to_string());
    for order in [&full_order, &over_order] {
        let prepared = prepare_import_lists(same_id.clone(), order, store).expect("restore ghost");
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].id, "list_0");
        let error =
            prepare_import_lists(extra.clone(), order, store).expect_err("new list over cap");
        assert_eq!(
            error.kind,
            backup_commands::BackupErrorKind::CapacityExceeded
        );
        assert!(store.get(list_meta_key("list_0")).is_none());
    }
}

#[test]
fn backup_validate_backup_size_bounds_payloads() {
    assert!(validate_backup_size(MAX_IMPORT_BYTES).is_ok());
    let error = validate_backup_size(MAX_IMPORT_BYTES + 1).expect_err("over the cap");
    assert_eq!(error.kind, backup_commands::BackupErrorKind::TooLarge);
    assert!(error.message.contains(&MAX_IMPORT_BYTES.to_string()));
}

#[test]
fn list_read_repair_preserves_swapped_rows_and_dedupes_colliding_ids() {
    use super::list_helpers::{list_item_store_key, list_meta_key, LISTS_ORDER_KEY};
    let fixture = test_store();
    let store = &fixture.store;
    store.set(LISTS_ORDER_KEY, serde_json::json!(["list_a", "missing"]));
    store.set(
        list_meta_key("list_a"),
        serde_json::json!({
            "id": "drifted", "name": "Favorites", "icon": "star",
            "item_ids": ["a", "b", "duplicate", "invalid", "absent"],
        }),
    );
    for (key, id, title) in [
        ("a", "b", "First"),
        ("b", "a", "Second"),
        ("duplicate", "b", "Discarded"),
    ] {
        let mut item = test_media_item(id, "movie");
        item.title = title.into();
        store.set(list_item_store_key("list_a", key), serde_json::json!(item));
    }
    store.set(
        list_item_store_key("list_a", "invalid"),
        serde_json::json!(null),
    );
    let rows = list_commands::read_lists(store).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "list_a");
    assert_eq!(rows[0].item_ids, ["b", "a"]);
    assert_eq!(
        rows[0]
            .items
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        ["First", "Second"]
    );
    for id in ["duplicate", "invalid", "absent"] {
        assert!(store.get(list_item_store_key("list_a", id)).is_none());
    }
    assert_eq!(
        store.get(LISTS_ORDER_KEY),
        Some(serde_json::json!(["list_a"]))
    );

    // A fresh registry reads the actual committed file, not the live map.
    let reopened = DurableStoreRegistry::default()
        .open_path(fixture.path.clone())
        .unwrap();
    assert_eq!(
        serde_json::to_value(list_commands::read_lists(&reopened).unwrap()).unwrap(),
        serde_json::to_value(rows).unwrap(),
    );
}

#[test]
fn list_identity_reads_preserve_canonical_sequence_rows() {
    use super::list_helpers::{list_item_store_key, list_meta_key, LISTS_ORDER_KEY};
    let fixture = test_store();
    let store = &fixture.store;
    let sequence = serde_json::json!([
        "sequence", "Sequence", null, null, null, null, null, null, null, "series"
    ]);
    let canonical: crate::providers::MediaItem = serde_json::from_value(sequence.clone()).unwrap();
    assert_eq!(canonical.type_, "series");
    store.set(LISTS_ORDER_KEY, serde_json::json!(["list_a"]));
    store.set(
        list_meta_key("list_a"),
        serde_json::json!({
            "id": "list_a", "name": "Favorites", "icon": "star",
            "item_ids": ["sequence", "malformed"],
        }),
    );
    store.set(list_item_store_key("list_a", "sequence"), sequence);
    store.set(
        list_item_store_key("list_a", "malformed"),
        serde_json::json!(["malformed", "Malformed", "movie"]),
    );
    let identities = list_commands::read_list_item_identities(store).unwrap();
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0].id, canonical.id);
    assert_eq!(identities[0].type_, canonical.type_);
    let reopened = DurableStoreRegistry::default()
        .open_path(fixture.path.clone())
        .unwrap();
    let lists = list_commands::read_lists(&reopened).unwrap();
    assert_eq!(lists[0].item_ids, ["sequence"]);
    assert_eq!(lists[0].items[0].id, "sequence");
    assert_eq!(
        reopened.get(list_item_store_key("list_a", "sequence")),
        Some(serde_json::json!(canonical))
    );
}

#[tokio::test]
async fn cancelled_queued_store_operation_does_not_run() {
    let guard = STORE_OP_LOCK.lock().await;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let operation = run_blocking_store_op(move || {
        let _ = sender.send(());
        Ok(())
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), operation)
            .await
            .is_err()
    );
    drop(guard);
    assert!(receiver.await.is_err());
}

#[tokio::test]
async fn external_file_work_does_not_wait_for_the_store_gate() {
    let _guard = STORE_OP_LOCK.lock().await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let path = std::env::temp_dir().join(format!("stremiro-backup-{}.json", uuid::Uuid::new_v4()));
    let result = run_blocking_op(deadline, "External file work timed out.", move || {
        write_atomic_file(&path, b"{}", false)?;
        let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
        std::fs::remove_file(&path).map_err(|error| error.to_string())?;
        Ok(bytes)
    })
    .await
    .expect("external file work completes while the store gate is held");
    assert_eq!(result, b"{}");

    let (sender, receiver) = tokio::sync::oneshot::channel();
    let expired = tokio::time::Instant::now() - std::time::Duration::from_secs(1);
    assert_eq!(
        run_blocking_op(expired, "Expired work.", move || {
            let _ = sender.send(());
            Ok(())
        })
        .await,
        Err("Expired work.".to_string())
    );
    assert!(receiver.await.is_err());
}

mod skip_times_orchestration {
    use super::super::skip_times_for_request as request;
    use crate::providers::enrichment::{EnrichmentClient, Source};
    use crate::providers::skip_times::{SkipTimesProvider, SkipTimesResult};
    use crate::test_helpers::TestHttpServer;

    const SKIPDB_OK: &str =
        r#"{"segments":{"intro":{"start_ms":61000,"end_ms":91000,"match":"exact"}}}"#;
    const SKIPDB_EMPTY: &str = r#"{"segments":{}}"#;
    const SKIPDB_EPISODE_PATH: &str =
        "/api/segments?imdb_id=tt0903747&season=1&episode=1&duration=1440&adjust=conservative";
    // ARM `/imdb` rows for Attack on Titan: cours 1+2 each own an IMDb season,
    // the two S3 cours share season 3.
    const ARM_AOT_ROWS: &str = r#"[
        {"myanimelist":16498,"kitsu":8620,"anilist":16498,"imdb":"tt2560140","thetvdb-season":1,"themoviedb-season":1},
        {"myanimelist":25777,"kitsu":8671,"anilist":20958,"imdb":"tt2560140","thetvdb-season":2,"themoviedb-season":2},
        {"myanimelist":34561,"kitsu":34498,"anilist":99714,"imdb":"tt2560140","thetvdb-season":3,"themoviedb-season":3},
        {"myanimelist":38524,"kitsu":41982,"anilist":101280,"imdb":"tt2560140","thetvdb-season":3,"themoviedb-season":3}
    ]"#;
    const AOT_IMDB_PATH: &str =
        "/api/v2/imdb?id=tt2560140&include=myanimelist,anilist,kitsu,imdb,thetvdb-season,themoviedb-season";

    type Responses = Vec<(u16, &'static str, Option<&'static str>)>;

    /// SkipDB server + provider, and an enrichment client with every source
    /// pointed at one ARM trap so any stray enrichment call is observable.
    fn servers(
        skipdb: Responses,
        arm: Responses,
    ) -> (
        TestHttpServer,
        SkipTimesProvider,
        TestHttpServer,
        EnrichmentClient,
    ) {
        let skipdb = TestHttpServer::new(skipdb);
        let mut skip = SkipTimesProvider::new();
        skip.set_segments_url(format!("{}/api/segments", skipdb.url));
        let arm = TestHttpServer::new(arm);
        let mut client = EnrichmentClient::new(None);
        for source in [Source::Arm, Source::Kitsu, Source::Tvmaze, Source::AniList] {
            client.set_base_url(source, arm.url.clone());
        }
        (skipdb, skip, arm, client)
    }

    fn is_miss(result: &SkipTimesResult) -> bool {
        result.segments.is_empty() && result.intro_estimate_secs.is_none()
    }

    async fn series_request(
        enrichment: &EnrichmentClient,
        skip: &SkipTimesProvider,
        duration: Option<f64>,
    ) -> Result<SkipTimesResult, String> {
        request(
            enrichment,
            skip,
            "series",
            "tt0903747",
            Some("tt0903747"),
            None,
            (Some(1), Some(1)),
            (Some(1), Some(1)),
            duration,
        )
        .await
    }

    /// Anime request at canonical S1E1 with a 24-minute duration.
    async fn anime_request(
        enrichment: &EnrichmentClient,
        skip: &SkipTimesProvider,
        id: &str,
        (imdb, lookup): (Option<&str>, Option<&str>),
        stream: (Option<u32>, Option<u32>),
    ) -> Result<SkipTimesResult, String> {
        let canonical = (Some(1), Some(1));
        request(
            enrichment,
            skip,
            "anime",
            id,
            imdb,
            lookup,
            canonical,
            stream,
            Some(1440.0),
        )
        .await
    }

    #[tokio::test]
    async fn skip_times_wrong_episode_is_never_cached() {
        let wrong = r#"{"episode":2,"segments":{"intro":{"start_ms":0,"end_ms":30000}}}"#;
        let (skipdb, skip, _arm, enrichment) =
            servers(vec![(200, wrong, None), (200, SKIPDB_OK, None)], vec![]);
        let fetch = || series_request(&enrichment, &skip, Some(1440.0));
        assert!(fetch().await.is_err());
        assert_eq!(fetch().await.unwrap().segments[0].start_time, 61.0);
        assert_eq!(skipdb.finish(), [SKIPDB_EPISODE_PATH; 2]);
    }

    #[tokio::test]
    async fn skip_times_episode_hits_skipdb_once_then_serves_cache() {
        let (skipdb, skip, _arm, enrichment) = servers(vec![(200, SKIPDB_OK, None)], vec![]);
        // Concurrent same-episode callers coalesce the very first fetch.
        let fetch = || series_request(&enrichment, &skip, Some(1440.0));
        let (a, b) = tokio::join!(fetch(), fetch());
        assert!(a.is_ok() && b.is_ok());
        // A repeat afterwards stays a cache hit too.
        let result = fetch().await.unwrap();
        assert_eq!(result.segments.len(), 1);
        assert_eq!(result.segments[0].start_time, 61.0);
        assert_eq!(skipdb.finish(), [SKIPDB_EPISODE_PATH]);
    }

    #[tokio::test]
    async fn skip_times_movie_scope_uses_coordinate_free_lookup() {
        for (id, coords) in [("tt0245429", (None, None)), ("mal:199", (Some(1), Some(1)))] {
            // An anime-flagged movie keeps media_type "movie": its anchor carries
            // no episode coordinates and SkipDB still answers directly.
            let (skipdb, skip, arm, enrichment) = servers(vec![(200, SKIPDB_OK, None)], vec![]);
            let result = request(
                &enrichment,
                &skip,
                "movie",
                id,
                Some("tt0245429"),
                None,
                coords,
                coords,
                Some(1440.0),
            )
            .await
            .unwrap();
            assert_eq!(result.segments.len(), 1, "{id}");
            assert_eq!(
                skipdb.finish(),
                ["/api/segments?imdb_id=tt0245429&duration=1440&adjust=conservative"],
                "{id}"
            );
            assert!(arm.finish().is_empty(), "{id}");
        }
    }

    #[tokio::test]
    async fn skip_times_anime_family_id_without_imdb_anchor_is_a_clean_miss() {
        // SkipDB is IMDb-keyed: bare anime-family ids and non-tt stand-ins are
        // definitive misses answered locally - nothing is bridged or guessed.
        let (skipdb, skip, arm, enrichment) = servers(vec![], vec![]);
        for (id, anchors) in [
            ("kitsu:8671", (None, None)),
            ("mal:16498", (None, None)),
            ("anilist:20958", (None, None)),
            ("kitsu:8671", (Some("kitsu:8671"), None)),
            ("kitsu:8671", (None, Some("mal:16498"))),
        ] {
            let result = anime_request(&enrichment, &skip, id, anchors, (Some(1), Some(1)))
                .await
                .unwrap();
            assert!(is_miss(&result), "{id} {anchors:?}");
        }
        assert!(skipdb.finish().is_empty());
        assert!(arm.finish().is_empty());
    }

    #[tokio::test]
    async fn skip_times_family_canonical_episode_remaps_onto_imdb_season() {
        // kitsu:8671 (AoT S2) episodes are numbered 1..12 locally while IMDb
        // numbers the cour S2E1..12. The ARM rows for the imdb anchor prove the
        // entry is the sole cour at season 2, so the episode carries over.
        for lookup in [None, Some("tt2560140")] {
            let (skipdb, skip, arm, enrichment) = servers(
                vec![(200, SKIPDB_OK, None)],
                vec![(200, ARM_AOT_ROWS, None)],
            );
            let anchors = (Some("tt2560140"), lookup);
            let result = anime_request(
                &enrichment,
                &skip,
                "kitsu:8671",
                anchors,
                (Some(1), Some(1)),
            )
            .await
            .unwrap();
            assert_eq!(result.segments.len(), 1, "{lookup:?}");
            assert_eq!(
                skipdb.finish(),
                ["/api/segments?imdb_id=tt2560140&season=2&episode=1&duration=1440&adjust=conservative"],
                "{lookup:?}"
            );
            assert_eq!(arm.finish(), [AOT_IMDB_PATH]);
        }
    }

    #[tokio::test]
    async fn skip_times_conflicting_family_rows_do_not_prove_alignment() {
        let rows = r#"[
            {"kitsu":8671,"imdb":"tt2560140","thetvdb-season":2},
            {"kitsu":8671,"imdb":"tt2560140","thetvdb-season":3,"themoviedb-season":4}
        ]"#;
        let (skipdb, skip, arm, enrichment) = servers(vec![], vec![(200, rows, None)]);
        let result = anime_request(
            &enrichment,
            &skip,
            "kitsu:8671",
            (Some("tt2560140"), None),
            (Some(1), Some(1)),
        )
        .await
        .unwrap();
        assert!(is_miss(&result));
        assert!(skipdb.finish().is_empty());
        assert_eq!(arm.finish(), [AOT_IMDB_PATH]);
    }

    #[tokio::test]
    async fn skip_times_family_split_cour_season_is_a_clean_miss() {
        // kitsu:41982 shares IMDb season 3 with another cour: the cour-local
        // episode is offset by an unknown amount, so nothing is served - and
        // the honest miss never reaches SkipDB. ARM is answered once and
        // cached by title, so the repeat needs no second response.
        let (skipdb, skip, arm, enrichment) = servers(vec![], vec![(200, ARM_AOT_ROWS, None)]);
        for _ in 0..2 {
            let anchors = (Some("tt2560140"), None);
            let result = anime_request(
                &enrichment,
                &skip,
                "kitsu:41982",
                anchors,
                (Some(1), Some(1)),
            )
            .await
            .unwrap();
            assert!(is_miss(&result));
        }
        assert!(skipdb.finish().is_empty());
        assert_eq!(arm.finish(), [AOT_IMDB_PATH]);
    }

    #[tokio::test]
    async fn skip_times_family_stream_remap_needs_no_bridge() {
        // Stream coordinates that differ from the canonical pair already name
        // the IMDb episode - they serve directly and never touch the bridge.
        let (skipdb, skip, arm, enrichment) = servers(vec![(200, SKIPDB_OK, None)], vec![]);
        let anchors = (Some("tt2560140"), Some("tt2560140"));
        let result = anime_request(
            &enrichment,
            &skip,
            "kitsu:8671",
            anchors,
            (Some(2), Some(5)),
        )
        .await
        .unwrap();
        assert_eq!(result.segments.len(), 1);
        assert_eq!(
            skipdb.finish(),
            ["/api/segments?imdb_id=tt2560140&season=2&episode=5&duration=1440&adjust=conservative"]
        );
        assert!(arm.finish().is_empty());
    }

    #[tokio::test]
    async fn skip_times_family_arm_transient_is_err_not_wrong_data() {
        // Without the bridge the canonical episode can't name an IMDb episode;
        // a transient ARM failure propagates rather than guessing season 1.
        let (skipdb, skip, arm, enrichment) = servers(vec![], vec![(503, "{}", None)]);
        let anchors = (Some("tt2560140"), None);
        assert!(anime_request(
            &enrichment,
            &skip,
            "kitsu:8671",
            anchors,
            (Some(1), Some(1))
        )
        .await
        .is_err());
        assert!(skipdb.finish().is_empty());
        assert_eq!(arm.finish().len(), 1);
    }

    #[tokio::test]
    async fn skip_times_stream_lookup_anchor_uses_stream_coordinates() {
        // The stream lookup id outranks the metadata imdb id and pairs with
        // the stream's own season/episode, not the title's canonical ones.
        let (skipdb, skip, arm, enrichment) = servers(vec![(200, SKIPDB_OK, None)], vec![]);
        request(
            &enrichment,
            &skip,
            "series",
            "kitsu:8671",
            Some("tt2560140"),
            Some("tt0903747"),
            (Some(1), Some(1)),
            (Some(2), Some(3)),
            Some(1440.0),
        )
        .await
        .unwrap();
        assert_eq!(
            skipdb.finish(),
            ["/api/segments?imdb_id=tt0903747&season=2&episode=3&duration=1440&adjust=conservative"]
        );
        assert!(arm.finish().is_empty());
    }

    #[tokio::test]
    async fn skip_times_unkeyable_or_incomplete_input_never_reaches_skipdb() {
        let (skipdb, skip, arm, enrichment) = servers(vec![], vec![]);
        for (id, coords) in [
            // A lone coordinate can't name an episode - never silently S1.
            ("tt0903747", (Some(1), None)),
            ("tt0903747", (None, Some(1))),
            // No usable IMDb anchor anywhere.
            ("garbage", (Some(1), Some(1))),
        ] {
            let result = request(
                &enrichment,
                &skip,
                "series",
                id,
                Some(id),
                None,
                coords,
                coords,
                Some(1440.0),
            )
            .await
            .unwrap();
            assert!(is_miss(&result), "{id} {coords:?}");
        }
        assert!(skipdb.finish().is_empty());
        assert!(arm.finish().is_empty());
    }

    #[tokio::test]
    async fn skip_times_transient_failure_is_err_and_never_cached() {
        // A transient upstream failure propagates so the caller can retry -
        // it is never recorded as "no data".
        let (skipdb, skip, _arm, enrichment) =
            servers(vec![(503, "{}", None), (200, SKIPDB_OK, None)], vec![]);
        assert!(series_request(&enrichment, &skip, Some(1440.0))
            .await
            .is_err());
        let result = series_request(&enrichment, &skip, Some(1440.0))
            .await
            .unwrap();
        assert_eq!(result.segments.len(), 1);
        assert_eq!(skipdb.finish().len(), 2);
    }

    #[tokio::test]
    async fn skip_times_definitive_misses_are_cached() {
        for body in [SKIPDB_EMPTY, "{bad json"] {
            let (skipdb, skip, _arm, enrichment) = servers(vec![(200, body, None)], vec![]);
            for _ in 0..2 {
                let result = series_request(&enrichment, &skip, Some(1440.0))
                    .await
                    .unwrap();
                assert!(is_miss(&result), "{body}");
            }
            assert_eq!(skipdb.finish().len(), 1);
        }
    }

    #[tokio::test]
    async fn skip_times_out_of_range_duration_never_reaches_the_query() {
        for duration in [f64::NAN, f64::INFINITY, -5.0, 0.0, 25.0 * 60.0 * 60.0] {
            let (skipdb, skip, _arm, enrichment) = servers(vec![(200, SKIPDB_OK, None)], vec![]);
            series_request(&enrichment, &skip, Some(duration))
                .await
                .unwrap();
            assert_eq!(
                skipdb.finish(),
                ["/api/segments?imdb_id=tt0903747&season=1&episode=1"],
                "{duration:?}"
            );
        }
    }
}

#[test]
fn media_id_bound_accepts_blob_style_addon_ids() {
    // Custom addon ids may embed encoded payloads above 512 chars.
    let blob_id = format!("addon:{}", "e".repeat(600));
    assert_eq!(
        normalize_media_id(&blob_id).as_deref(),
        Some(blob_id.as_str())
    );
    let overlong = "a".repeat(MEDIA_ID_MAX_CHARS + 1);
    assert_eq!(normalize_media_id(&overlong), None);
}

#[test]
fn generic_addon_names_do_not_merge_different_avatar_adaptations() {
    let make = |year, episode| {
        mk_stream(
            Some("Torrentio\n1080p"),
            Some(&format!(
                "Avatar.The.Last.Airbender.{year}.S01E{episode:02}.1080p.BluRay\n1.4 GB"
            )),
            Some("https://cdn.example/video.mkv"),
            None,
            None,
        )
    };
    let animated = prepared_stream_family(&make(2005, 5), "Alpha").unwrap();
    let live_action = prepared_stream_family(&make(2024, 5), "Alpha").unwrap();
    assert_ne!(animated, live_action);
    assert!(animated.ends_with("|release:avatar-the-last-airbender-2005-1080p-bluray"));
    assert_eq!(
        Some(animated),
        prepared_stream_family(&make(2005, 6), "Alpha")
    );
    assert_eq!(
        prepared_stream_family(
            &mk_stream(
                Some("Alpha Group S01E01 1080p WEB-DL"),
                Some("1.4 GB"),
                Some("https://cdn.example/video.mkv"),
                None,
                None,
            ),
            "Alpha"
        ),
        Some(format!(
            "{ALPHA_STREAM_FAMILY_SOURCE}|release:alpha-group-1080p-web-dl"
        ))
    );
}
