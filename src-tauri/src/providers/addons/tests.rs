use super::stream_match::*;
use super::transport::*;
use super::*;
use crate::test_helpers::test_stream;
use std::sync::atomic::Ordering;

impl AddonTransport {
    pub(crate) fn seed_stream_cache(
        &self,
        media_type: &str,
        id: &str,
        addon_url: &str,
        source: (&str, &str),
        streams: Vec<AddonStream>,
    ) {
        let key = stream_cache_key(media_type, id, &config_cache_segment(addon_url), source);
        let is_empty = streams.is_empty();
        self.cache.put(&key, streams.into(), is_empty, || true);
    }
}

fn episode_matches_text(text: &str, season: u32, episode: u32) -> bool {
    episode_matches_text_final(text, season, episode, false)
}

/// `final_season` mirrors the backend's mapping-index fact for the request:
/// the battery needs it to resolve a numberless "final season" naming
/// claim (see `SeasonClaims::matches`).
fn episode_matches_text_final(text: &str, season: u32, episode: u32, final_season: bool) -> bool {
    let t = normalize_separators(text).to_lowercase();
    episode_matches_lowered(
        &t,
        season,
        episode,
        SeasonClaims::of(&t).matches(season, final_season),
    )
}

fn stream_contains_batch(s: &AddonStream) -> bool {
    stream_contains_batch_texts(s.match_texts())
}

fn stream_episode_match(
    s: &AddonStream,
    season: u32,
    episode: u32,
    final_season: bool,
) -> StreamEpisodeMatch {
    stream_episode_match_texts(s.match_texts(), season, episode, final_season)
}

fn stream_episode_match_kind(s: &AddonStream, season: u32, episode: u32) -> StreamEpisodeMatchKind {
    stream_episode_match(s, season, episode, false).kind
}

/// Magnet-only pack stream with a display `name` — the shape batch and
/// season-pack tests build repeatedly.
fn named_pack(name: &str) -> AddonStream {
    let mut stream = mk_stream(None, Some("magnet:?xt=urn:btih:pack"), false);
    stream.name = Some(name.to_string());
    stream
}

// ── episode_matches_text ──────────────────────────────────────────────

#[test]
fn episode_text_matches_preserve_formats_and_digit_boundaries() {
    for (label, (text, season, episode), expected) in [
        ("standard", ("Show.S01E05.1080p", 1, 5), true),
        ("zero padded", ("Show.S15E52.BluRay", 15, 52), true),
        ("unpadded", ("show s1e5 hdtv", 1, 5), true),
        ("x format", ("Show.1x05.HDTV", 1, 5), true),
        ("keyword", ("Show Episode 12 1080p", 1, 12), true),
        (
            "season conflict",
            ("Show Season 2 Episode 1 1080p", 1, 1),
            false,
        ),
        ("wrong episode", ("Show.S01E10.1080p", 1, 5), false),
        ("wrong season", ("Show.S02E05.1080p", 1, 5), false),
        ("empty", ("", 1, 1), false),
        ("digit prefix", ("Show.S01E10.1080p", 1, 1), false),
        ("digit prefix", ("Show.S1E12.1080p", 1, 1), false),
        ("digit prefix", ("Show.S1E1000.1080p", 1, 100), false),
        ("digit prefix", ("Show.Episode 10.1080p", 1, 1), false),
        ("digit prefix", ("Show.Ep.12.1080p", 1, 1), false),
        ("digit prefix", ("Show #12 [1080p]", 1, 1), false),
        ("digit prefix", ("Show - 100 [1080p]", 1, 10), false),
        ("x boundary", ("Show.11x01.HDTV", 1, 1), false),
        ("x boundary", ("Show.1x1000.HDTV", 1, 100), false),
        ("x boundary", ("Show.1x01.HDTV", 1, 1), true),
        ("mixed padding", ("Show.S1E05.1080p", 1, 5), true),
        ("mixed padding", ("Show.S01E5.1080p", 1, 5), true),
        ("mixed padding", ("Show.1x5.HDTV", 1, 5), true),
        ("mixed padding", ("Show.S01.Episode.05.1080p", 1, 5), true),
        ("mixed padding", ("Show_ep_05_1080p", 1, 5), true),
        ("mixed padding", ("Show.S01.E05.1080p", 1, 5), true),
        ("mixed padding", ("Show.S02.E05.1080p", 1, 5), false),
        ("mixed padding", ("Show.E5.1080p", 1, 5), false),
        ("mixed padding", ("Show.S1E05.1080p", 1, 50), false),
        ("mixed padding", ("Show.S1E50.1080p", 1, 5), false),
        ("bare season", ("Show.S02.Episode.5.1080p", 1, 5), false),
        ("bare season", ("Show.S01.Episode.5.1080p", 1, 5), true),
    ] {
        assert_eq!(
            episode_matches_text(text, season, episode),
            expected,
            "{label}: {text}, S{season}E{episode}"
        );
    }
}

#[test]
fn stream_episode_match_kind_detects_bare_season_and_complete_series_packs() {
    let season_pack = named_pack("Show.S01.COMPLETE.1080p");
    assert_eq!(
        stream_episode_match_kind(&season_pack, 1, 7),
        StreamEpisodeMatchKind::SeasonPack
    );
    assert!(stream_contains_batch(&season_pack));

    let series_pack = named_pack("Show.Complete.Series.1080p");
    assert_eq!(
        stream_episode_match_kind(&series_pack, 3, 7),
        StreamEpisodeMatchKind::SeasonPack
    );

    // A pack that names a different season is not a match candidate.
    let other_season = named_pack("Show.S02.COMPLETE.1080p");
    assert_eq!(
        stream_episode_match_kind(&other_season, 1, 7),
        StreamEpisodeMatchKind::None
    );

    // A bare keyword with no season marker is not a pack (movie titles
    // like "Complete Unknown" must not trip the batch filter).
    let movie = named_pack("Complete.Unknown.2016.1080p");
    assert!(!stream_contains_batch(&movie));
}

#[test]
fn final_season_release_does_not_cross_match_other_seasons() {
    // Attack on Titan shape: S1 releases and Final Season releases both use
    // the per-season dash form with no numeric claim, so the titled form is
    // the only distinguishing evidence. Without the named claim the
    // final-season file Exact-matched an S01E04 request and a cached 4K
    // encode of the wrong season could outrank the right file.
    let season_one = "Shingeki no Kyojin - 04 [1080p]";
    let final_season = "[SubsPlease] Shingeki no Kyojin - The Final Season - 04 (1080p)";

    // S1 request: the S1 dash file matches; the titled final-season file is
    // an explicit claim of a different season and must not match.
    assert!(episode_matches_text_final(season_one, 1, 4, false));
    assert!(!episode_matches_text_final(final_season, 1, 4, false));

    // Final-season request (the fact arrives from the mapping index): the
    // titled file matches its own season again.
    assert!(episode_matches_text_final(final_season, 4, 4, true));
    // A request the mapping fact could not confirm degrades to no-match on
    // the titled release — never a cross-season false positive.
    assert!(!episode_matches_text_final(final_season, 4, 4, false));

    // Part-suffixed titles still carry the claim.
    let part_two = "[SubsPlease] Shingeki no Kyojin - The Final Season Part 2 - 09 (1080p)";
    assert!(episode_matches_text_final(part_two, 4, 9, true));
    assert!(!episode_matches_text_final(part_two, 1, 9, false));
}

#[test]
fn final_season_pack_is_season_pack_only_for_its_own_season() {
    let pack = named_pack("Shingeki no Kyojin - The Final Season Complete Batch 1080p");

    // Final-season request: the pack claims the requested season, so it
    // contains the episode with the claim verified.
    let matched = stream_episode_match(&pack, 4, 7, true);
    assert_eq!(matched.kind, StreamEpisodeMatchKind::SeasonPack);
    assert!(matched.season_claim_verified);
    // S1 request: the same pack is another season's content and must
    // neither SeasonPack-match nor loose-match the episode.
    assert_eq!(
        stream_episode_match(&pack, 1, 7, false).kind,
        StreamEpisodeMatchKind::None
    );
}

#[test]
fn ordinal_season_claims_match_their_own_season_only() {
    for (text, season, episode, expected) in [
        ("Re Zero 2nd Season - 05 [1080p]", 2, 5, true),
        ("Re Zero Second Season - 05 [1080p]", 2, 5, true),
        ("Re Zero 2nd Season - 05 [1080p]", 1, 5, false),
        ("Overlord First Season - 04 [1080p]", 1, 4, true),
        ("Re Zero 2nd Season - 05 [1080p]", 3, 5, false),
    ] {
        assert_eq!(
            episode_matches_text(text, season, episode),
            expected,
            "{text}: S{season}E{episode}"
        );
    }
}

#[test]
fn season_claim_verified_separates_titled_from_bare_dash_matches() {
    // A final-season request in a mixed pool: both files Exact-match the
    // dash form; the titled one carries the verified claim while the bare
    // S1-style file stays an assumed match.
    let bare = named_pack("Shingeki no Kyojin - 04 [2160p]");
    let titled = named_pack("Shingeki no Kyojin - The Final Season - 04 [1080p]");

    let bare_match = stream_episode_match(&bare, 4, 4, true);
    assert_eq!(bare_match.kind, StreamEpisodeMatchKind::Exact);
    assert!(!bare_match.season_claim_verified);
    let titled_match = stream_episode_match(&titled, 4, 4, true);
    assert_eq!(titled_match.kind, StreamEpisodeMatchKind::Exact);
    assert!(titled_match.season_claim_verified);
}

// ── BATCH_REGEX ───────────────────────────────────────────────────────

/// Table-driven `BATCH_REGEX` cases: `input => expected is_match`. Each row
/// keeps its own named `#[test]` and echoes the input on failure.
macro_rules! batch_regex_tests {
    ($($name:ident: $input:expr => $matches:expr;)*) => {
        $(
            #[test]
            fn $name() {
                assert_eq!(BATCH_REGEX.is_match($input), $matches, "{}", $input);
            }
        )*
    };
}

batch_regex_tests! {
    batch_regex_detects_season_pack: "Show Complete Season Pack 2024" => true;
    batch_regex_detects_season_range: "Naruto S01-S23 Complete 1080p" => true;
    batch_regex_detects_episode_range: "One.Piece.E001-E1100.HDTV" => true;
    // A single episode title should not trigger the batch regex.
    batch_regex_does_not_false_positive_single_episode: "Show.S01E05.1080p.BluRay" => false;
    batch_regex_does_not_false_positive_plain_title: "The Dark Knight 2008 1080p BluRay" => false;
}

#[test]
fn match_texts_read_episode_claims_from_name_and_pack_words_from_title() {
    let stream = AddonStream {
        name: Some("Show.S03E07".to_string()),
        title: Some("Other text".to_string()),
        ..test_stream()
    };
    assert_eq!(
        stream_episode_match_kind(&stream, 3, 7),
        StreamEpisodeMatchKind::Exact
    );

    let stream = AddonStream {
        name: Some("Butter".to_string()),
        title: Some("Complete Season Pack".to_string()),
        ..test_stream()
    };
    assert!(stream_contains_batch(&stream));
}

#[test]
fn bare_anime_episode_ranges_are_not_exact_or_unbounded_packs() {
    for (name, start, end) in [
        ("[Group] Show - 01-12 Batch [2160p]", 1, 12),
        ("[Group] Show - 01~12 [2160p]", 1, 12),
        ("[Group] Show - 1-12.1080p", 1, 12),
        ("[Group] Show - 1000-1012 [1080p]", 1000, 1012),
    ] {
        let stream = named_stream(name);
        for episode in [start, start + 5, end] {
            assert_eq!(
                stream_episode_match_kind(&stream, 1, episode),
                StreamEpisodeMatchKind::EpisodeRange,
                "{name}, episode={episode}"
            );
            assert!(!stream_conflicts(&stream, &[(1, episode)]), "{name}");
        }
        assert_eq!(
            stream_episode_match_kind(&stream, 1, end + 1),
            StreamEpisodeMatchKind::None,
            "{name}"
        );
        assert!(stream_conflicts(&stream, &[(1, end + 1)]), "{name}");
        assert!(stream_contains_batch(&stream), "{name}");
    }
    for (name, episode) in [
        ("Show - 1080p", 1080),
        ("Show - 2019-2020", 2019),
        ("Show - 01-12GB", 1),
        ("Show - 01-12 GB", 1),
        ("Show - 01-12.5 GB", 1),
        ("Show.S01E05 - 2.5 GB", 3),
        ("Show.S01E05 - 2,5 GiB", 3),
        ("Show.1x05 - 2.5 MiB", 3),
        ("Show.S01 E05 - 2.5 MB", 3),
        ("Show.S01E05 - 1080p", 3),
    ] {
        let stream = named_stream(name);
        assert_eq!(
            stream_episode_match_kind(&stream, 1, episode),
            StreamEpisodeMatchKind::None,
            "{name}"
        );
        assert!(!stream_contains_batch(&stream), "{name}");
        assert!(!stream_conflicts(&stream, &[(1, 5)]), "{name}");
    }
    let stream = named_stream("[Group] Show - 05 - 720p");
    assert_eq!(
        stream_episode_match_kind(&stream, 1, 5),
        StreamEpisodeMatchKind::Exact
    );
}

#[test]
fn stream_episode_range_endpoints_are_not_standalone_exact_tokens() {
    for name in [
        "Show.S01E03-E07.1080p",
        "Show.S01E03-07.1080p",
        "Show.S01 E03-E07.1080p",
        "Show.1x03-1x07.1080p",
        "Show.Season.1.Episode.03-07.1080p",
    ] {
        let stream = named_stream(name);
        assert!(stream_contains_batch(&stream), "{name}");
        for episode in [3, 4, 7] {
            assert_eq!(
                stream_episode_match_kind(&stream, 1, episode),
                StreamEpisodeMatchKind::EpisodeRange,
                "{name}, episode={episode}"
            );
            let exact = named_stream(&format!("{name} S01E{episode:02}"));
            assert_eq!(
                stream_episode_match_kind(&exact, 1, episode),
                StreamEpisodeMatchKind::Exact,
                "{name} plus standalone episode={episode}"
            );
        }
    }
}

#[test]
fn unicode_numeric_claims_do_not_panic_or_match_episode_ranges() {
    for name in [
        "Show.١x01-02.1080p",
        "Show.1x١-02.1080p",
        "Show.1x01-٢.1080p",
        "Show.1x01-١x02.1080p",
        "Show.1x01-1x٢.1080p",
        "Show.S١E01-E02.1080p",
        "Show.S01E١-E02.1080p",
        "Show.S01E01-E٢.1080p",
        "Show.Season.١-٢.Episode.١-٢",
        "Show.Season.١.Episode.١",
        "Show - ١-٢",
    ] {
        let stream = named_stream(name);
        for (season, episode) in [(1, 1), (1, 2), (2, 1)] {
            assert_ne!(
                stream_episode_match_kind(&stream, season, episode),
                StreamEpisodeMatchKind::EpisodeRange,
                "{name}"
            );
            let _ = episode_matches_text(name, season, episode);
            let _ = stream_conflicts(&stream, &[(season, episode)]);
        }
    }
}

#[test]
fn cross_season_x_ranges_compare_complete_endpoints() {
    for name in ["Show.1x20-2x03", "Show.2x03~1x20.Batch"] {
        let stream = named_stream(name);
        assert!(stream_contains_batch(&stream), "{name}");
        for (season, episode, matches) in [
            (1, 3, false),
            (1, 19, false),
            (1, 20, true),
            (1, 25, true),
            (2, 1, true),
            (2, 3, true),
            (2, 4, false),
            (3, 1, false),
        ] {
            let matched = stream_episode_match(&stream, season, episode, false);
            assert_eq!(
                matched.kind,
                if matches {
                    StreamEpisodeMatchKind::EpisodeRange
                } else {
                    StreamEpisodeMatchKind::None
                },
                "{name}, {season}x{episode}"
            );
            assert_eq!(matched.season_claim_verified, matches, "{name}");
            assert_eq!(
                stream_conflicts(&stream, &[(season, episode)]),
                !matches,
                "{name}"
            );
        }
    }
    let stream = named_stream("Show.1x20-3x03");
    assert_eq!(
        stream_episode_match_kind(&stream, 2, 5),
        StreamEpisodeMatchKind::EpisodeRange
    );
    assert!(!stream_conflicts(&stream, &[(2, 5)]));
}

#[test]
fn stream_episode_match_kind_detects_episode_ranges_and_targeted_packs() {
    for (name, season, episode, expected) in [
        (
            "One.Piece.E1000-E1010.1080p",
            21,
            1004,
            StreamEpisodeMatchKind::EpisodeRange,
        ),
        (
            "Show Complete Season 3 Pack 1080p",
            3,
            7,
            StreamEpisodeMatchKind::SeasonPack,
        ),
    ] {
        assert_eq!(
            stream_episode_match_kind(&named_stream(name), season, episode),
            expected,
            "{name}"
        );
    }
}

fn stream_conflicts(s: &AddonStream, targets: &[(u32, u32)]) -> bool {
    stream_conflicts_with_episode_targets(s.match_texts(), targets, None)
}

fn named_stream(name: &str) -> AddonStream {
    stream_fixture(Some(name), None)
}

#[test]
fn episode_claim_gate_rejects_conflicting_numeric_claims() {
    let requested = [(1u32, 5u32)];
    for (name, conflict) in [
        ("Show.S01E05.1080p", false),
        ("Show.S02E05.1080p", true),
        ("Show.S01E06.1080p", true),
        ("Show.S01E07 - 2.5 GB", true),
        ("Show.1x07 - 2,5 GiB", true),
        ("Show.S01 E07 - 2.5 MiB", true),
        ("Show.S01.E05.1080p", false),
        ("Show_S01_E06.1080p", true),
        ("Show.1x05.1080p", false),
        ("Show.2x05.1080p", true),
        ("Show.Episode.6.1080p", true),
        ("Show - 005.1080p", false),
        ("Show - 006.1080p", true),
        ("Show #5.1080p", false),
        ("Show #6.1080p", true),
        ("Show.1080p.Release", false),
        ("Show.S01.COMPLETE.1080p", false),
        ("Show.S02.COMPLETE.1080p", true),
    ] {
        assert_eq!(
            stream_conflicts(&named_stream(name), &requested),
            conflict,
            "{name}"
        );
    }
}

#[test]
fn episode_claim_gate_evaluates_episode_ranges() {
    for (name, admitted, rejected) in [
        ("Show.S01E03-E07.1080p", (1, 5), (1, 8)),
        ("Show.E03-E07.1080p", (1, 5), (1, 8)),
        ("Show.S01E05E06.1080p", (1, 6), (1, 7)),
        ("Show.S01E03-E07.S01E08.1080p", (1, 8), (1, 9)),
    ] {
        let stream = named_stream(name);
        assert!(!stream_conflicts(&stream, &[admitted]), "{name}");
        assert!(stream_conflicts(&stream, &[rejected]), "{name}");
    }
    let double = named_stream("Show.S01E05E06.1080p");
    assert!(stream_conflicts(&double, &[(2, 5)]));
    for episode in [5, 6] {
        assert_eq!(
            stream_episode_match_kind(&double, 1, episode),
            StreamEpisodeMatchKind::EpisodeRange,
            "episode={episode}"
        );
    }
    let mixed = named_stream("Show.S01E03-E07.S01E08.1080p");
    assert_eq!(
        stream_episode_match_kind(&mixed, 1, 8),
        StreamEpisodeMatchKind::Exact
    );
    for name in [
        "Show.S01E01-E03.Batch.2160p",
        "Show.S01.Episode.01-03.Batch.2160p",
        "Show.1x01-1x03.Batch.2160p",
    ] {
        let stream = named_stream(name);
        assert_eq!(
            stream_episode_match_kind(&stream, 1, 5),
            StreamEpisodeMatchKind::None,
            "{name}"
        );
        assert!(stream_conflicts(&stream, &[(1, 5)]), "{name}");
    }
}

#[test]
fn episode_claim_gate_prioritizes_filename_over_name_and_title() {
    let mut wrong_filename = named_stream("Show.S01E05.1080p");
    wrong_filename.title = Some("Show.S01E05".to_string());
    wrong_filename.behavior_hints = Some(BehaviorHints {
        filename: Some("Show.S02E05.1080p.mkv".to_string()),
        ..Default::default()
    });
    assert!(stream_conflicts(&wrong_filename, &[(1, 5)]));

    let mut right_filename = named_stream("Show.S02E05.1080p");
    right_filename.title = Some("Show.S02E05".to_string());
    right_filename.behavior_hints = Some(BehaviorHints {
        filename: Some("Show.S01E05.1080p.mkv".to_string()),
        ..Default::default()
    });
    assert!(!stream_conflicts(&right_filename, &[(1, 5)]));
    let mut absolute_filename = named_stream("Show.S01.Complete");
    absolute_filename.behavior_hints = Some(BehaviorHints {
        filename: Some("Show - 05.mkv".to_string()),
        ..Default::default()
    });
    assert!(!stream_conflicts(&absolute_filename, &[(1, 5)]));
    assert!(stream_conflicts(&absolute_filename, &[(1, 6)]));
}

#[test]
fn season_only_fields_do_not_hide_explicit_episode_conflicts() {
    for (filename, title, name) in [
        (Some("Show.S01.mkv"), Some("Show.S01E06"), "Show.S01E05"),
        (Some("Show.S01.mkv"), None, "Show.S01E06"),
        (None, Some("Show.S01.Complete"), "Show.S01E06"),
    ] {
        let mut stream = named_stream(name);
        stream.title = title.map(str::to_string);
        stream.behavior_hints = Some(BehaviorHints {
            filename: filename.map(str::to_string),
            ..Default::default()
        });
        assert!(
            stream_conflicts(&stream, &[(1, 5)]),
            "{filename:?} {title:?}"
        );
        assert_eq!(
            stream_episode_match_kind(&stream, 1, 5),
            StreamEpisodeMatchKind::None,
        );
        assert!(!stream_conflicts(&stream, &[(1, 6)]));
        assert_eq!(
            stream_episode_match_kind(&stream, 1, 6),
            StreamEpisodeMatchKind::Exact,
        );
        // Alternate coordinates must satisfy both the season and episode claims.
        assert!(stream_conflicts(&stream, &[(1, 5), (2, 6)]));
        assert!(!stream_conflicts(&stream, &[(2, 5), (1, 6)]));
    }
}

#[test]
fn season_only_filename_preserves_alternate_source_numbering() {
    let mut stream = named_stream("Show");
    stream.title = Some("Show.S01E1000".into());
    stream.behavior_hints = Some(BehaviorHints {
        filename: Some("Show.S21.mkv".into()),
        ..Default::default()
    });
    assert!(!stream_conflicts(
        &stream,
        &[(21, 5), (21, 1000), (1, 1000)]
    ));
    assert!(stream_conflicts(&stream, &[(2, 5)]));
}

#[test]
fn episode_claim_gate_accepts_complete_pairs_and_empty_targets() {
    assert!(!stream_conflicts(&named_stream("Show.S02E05.1080p"), &[]));
    let targets = [(1u32, 17u32), (2u32, 5u32)];
    for (name, conflict) in [
        ("Show.S01E17.1080p", false),
        ("Show.S02E05.1080p", false),
        ("Show.S03E05.1080p", true),
    ] {
        assert_eq!(
            stream_conflicts(&named_stream(name), &targets),
            conflict,
            "{name}"
        );
    }
}

#[test]
fn episode_claim_gate_honors_final_season_named_claim() {
    // "Final Season" is a numberless named claim for the show's last season:
    // with the fact supplied the resolve pool keeps the row (matching the
    // ranker); without it the claim counts as a different-season conflict.
    let stream = named_stream("Show Final Season Episode 04");
    let requested = [(5u32, 4u32)];
    assert!(stream_conflicts(&stream, &requested));
    assert!(!stream_conflicts_with_episode_targets(
        stream.match_texts(),
        &requested,
        Some(5)
    ));
    // A season the fact was not computed for keeps the conservative read.
    assert!(stream_conflicts_with_episode_targets(
        stream.match_texts(),
        &requested,
        Some(3)
    ));
}

#[test]
fn final_season_only_filename_keeps_authority_over_episode_labels() {
    let mut stream = named_stream("Show.S01E05");
    stream.title = Some("Show.S01E05".into());
    stream.behavior_hints = Some(BehaviorHints {
        filename: Some("Show.Final.Season.Complete.mkv".into()),
        ..Default::default()
    });
    assert!(stream_conflicts(&stream, &[(1, 5)]));
    assert_eq!(
        stream_episode_match_kind(&stream, 1, 5),
        StreamEpisodeMatchKind::None,
    );
    assert!(!stream_conflicts_with_episode_targets(
        stream.match_texts(),
        &[(1, 5)],
        Some(1),
    ));
    assert_eq!(
        stream_episode_match(&stream, 1, 5, true).kind,
        StreamEpisodeMatchKind::Exact,
    );
    let pack = named_stream("Show.Final.Season.Complete");
    assert!(stream_conflicts(&pack, &[(1, 5)]));
    assert!(!stream_conflicts_with_episode_targets(
        pack.match_texts(),
        &[(1, 5)],
        Some(1),
    ));
}

#[test]
fn final_season_filename_requires_a_matching_episode_or_supplied_alias() {
    let target = [(4, 5)];
    let aliases = [(4, 5), (4, 1000), (1, 1000)];
    for (title, targets, conflict) in [
        ("Show.S02E06", target.as_slice(), true),
        ("Show.S04E05", target.as_slice(), false),
        ("Show.S01E1000", target.as_slice(), true),
        ("Show.S01E1000", aliases.as_slice(), false),
    ] {
        let mut stream = named_stream("Show");
        stream.title = Some(title.into());
        stream.behavior_hints = Some(BehaviorHints {
            filename: Some("Show.Final.Season.mkv".into()),
            ..Default::default()
        });
        assert_eq!(
            stream_conflicts_with_episode_targets(stream.match_texts(), targets, Some(4)),
            conflict,
            "{title} {targets:?}",
        );
    }
}

fn mk_stream(content_hash: Option<&str>, url: Option<&str>, cached: bool) -> AddonStream {
    AddonStream {
        name: Some("src".to_string()),
        title: Some("title".to_string()),
        content_hash: content_hash.map(|s| s.to_string()),
        url: url.map(|s| s.to_string()),
        cached,
        ..test_stream()
    }
}

fn stream_fixture(name: Option<&str>, url: Option<&str>) -> AddonStream {
    AddonStream {
        name: name.map(|value| value.to_string()),
        url: url.map(|value| value.to_string()),
        ..test_stream()
    }
}

#[test]
fn hydration_marks_cached_only_for_lightning_hints() {
    for (name, url, cached) in [
        (None, Some("https://example.com/file.mp4"), false),
        (Some("Release \u{26A1}"), None, true),
        (
            Some("Release \u{2B07}"),
            Some("https://example.com/file.mp4"),
            false,
        ),
    ] {
        let mut stream = stream_fixture(name, url);
        AddonTransport::hydrate_streams(std::slice::from_mut(&mut stream));
        assert_eq!(stream.cached, cached, "{name:?}");
    }
}

#[test]
fn hydration_parses_grouped_seeders_without_truncating_decimals() {
    for (text, expected) in [
        ("👤1,234", Some(1234)),
        ("👤 1.234", Some(1234)),
        ("👤1,234,567", Some(1_234_567)),
        ("👤1234", Some(1234)),
        ("👤 12", Some(12)),
        ("👤 12.5", None),
        ("👤 1,23", None),
        ("👤 1,234.56", None),
        ("👤 1,2345", None),
        ("👤 1.2345", None),
    ] {
        let mut stream = named_stream(text);
        AddonTransport::hydrate_streams(std::slice::from_mut(&mut stream));
        assert_eq!(stream.seeders, expected, "{text}");
    }
}

#[test]
fn hydration_parses_emoji_binary_sizes_in_every_supported_unit() {
    for (text, video_size, expected) in [
        ("💾21GiB", None, Some(21 * 1024_u64.pow(3))),
        ("💾1.5TiB", None, Some(3 * 1024_u64.pow(4) / 2)),
        ("💾10KiB", None, Some(10 * 1024)),
        ("💾2MiB", None, Some(2 * 1024_u64.pow(2))),
        ("💾21gib", None, Some(21 * 1024_u64.pow(3))),
        ("💾2GB", None, Some(2 * 1024_u64.pow(3))),
        ("21 gib", None, Some(21 * 1024_u64.pow(3))),
        ("💾 60,0 GB 👤100", None, Some(60 * 1024_u64.pow(3))),
        ("💾1,5TiB", None, Some(3 * 1024_u64.pow(4) / 2)),
        ("1,234 MB", None, Some(1234 * 1024_u64.pow(2))),
        ("1,5GB", None, Some(3 * 1024_u64.pow(3) / 2)),
        ("1.5GB", None, Some(3 * 1024_u64.pow(3) / 2)),
        ("60,0 GB", None, Some(60 * 1024_u64.pow(3))),
        ("0 GB", None, Some(0)),
        ("", None, None),
        ("1,234,567 MB", None, None),
        ("60,0,0 GB", None, None),
        ("1.234.5 GB", None, None),
        ("2 GB", Some(serde_json::json!(64)), Some(64)),
        (
            "2 GB",
            Some(serde_json::json!(20 * 1024_u64.pow(3))),
            Some(20 * 1024_u64.pow(3)),
        ),
        ("2 GB", Some(serde_json::json!(" 128 ")), Some(128)),
        ("", Some(serde_json::json!(u64::MAX)), Some(u64::MAX)),
        (
            "2 GB",
            Some(serde_json::json!(0)),
            Some(2 * 1024_u64.pow(3)),
        ),
        (
            "2 GB",
            Some(serde_json::json!(-1)),
            Some(2 * 1024_u64.pow(3)),
        ),
        (
            "2 GB",
            Some(serde_json::json!(1.5)),
            Some(2 * 1024_u64.pow(3)),
        ),
        (
            "2 GB",
            Some(serde_json::json!("bad")),
            Some(2 * 1024_u64.pow(3)),
        ),
        (
            "2 GB",
            Some(serde_json::json!({})),
            Some(2 * 1024_u64.pow(3)),
        ),
    ] {
        let mut stream = named_stream(text);
        stream.behavior_hints = video_size.map(|size| {
            serde_json::from_value(serde_json::json!({"videoSize": size})).expect("tolerant hints")
        });
        AddonTransport::hydrate_streams(std::slice::from_mut(&mut stream));
        assert_eq!(stream.size_bytes, expected, "{text}");
    }
}

#[test]
fn decode_stream_items_skips_malformed_siblings() {
    let bytes = br#"{"streams": [
            {"name": "Valid"},
            {"name": 42},
            {"url": "https://example.com/file.mp4"}
        ]}"#;
    let streams = decode_stream_items(bytes).expect("decodes");
    assert_eq!(streams.len(), 2);
    assert_eq!(streams[0].name.as_deref(), Some("Valid"));
    assert_eq!(
        streams[1].url.as_deref(),
        Some("https://example.com/file.mp4")
    );
}

#[test]
fn decode_stream_items_caps_valid_rows_in_source_order() {
    let streams: Vec<_> = (0..=DECODED_STREAMS_MAX)
        .flat_map(|index| {
            [
                serde_json::json!({"name": 42}),
                serde_json::json!({"name": format!("stream-{index}")}),
            ]
        })
        .collect();
    let bytes = serde_json::to_vec(&serde_json::json!({"streams": streams})).unwrap();
    let decoded = decode_stream_items(&bytes).expect("streams");
    assert_eq!(decoded.len(), DECODED_STREAMS_MAX);
    for (index, stream) in decoded.iter().enumerate() {
        assert_eq!(
            stream.name.as_deref(),
            Some(format!("stream-{index}").as_str())
        );
    }

    // An invalid prefix never consumes valid-row capacity or discards the survivor.
    let decoded =
        decode_stream_items(br#"{"streams":[42,null,{"name":"survivor"}]}"#).expect("decodes");
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].name.as_deref(), Some("survivor"));

    // `]}` truncation reopens the array: the tail is validated, never decoded.
    let capped_streams = || {
        let mut bytes = serde_json::to_vec(&serde_json::json!({
            "streams": (0..DECODED_STREAMS_MAX)
                .map(|index| serde_json::json!({"name": format!("stream-{index}")}))
                .collect::<Vec<_>>()
        }))
        .unwrap();
        bytes.truncate(bytes.len() - 2);
        bytes
    };
    let mut bytes = capped_streams();
    bytes.extend_from_slice(
        br#",{"name":42},{"overflow":1e999,"huge":999999999999999999999999999999}]}"#,
    );
    let decoded = decode_stream_items(&bytes).expect("well-formed tail is ignored");
    assert_eq!(decoded.len(), DECODED_STREAMS_MAX);

    let mut bytes = capped_streams();
    bytes.extend_from_slice(b",{");
    assert!(decode_stream_items(&bytes).is_err());
}

#[test]
fn decode_stream_items_keeps_missing_and_invalid_envelope_behavior() {
    assert!(decode_stream_items(br#"{}"#).unwrap().is_empty());
    assert!(decode_stream_items(br#"{"streams":[]}"#)
        .unwrap()
        .is_empty());
    for bytes in [
        br#"{"streams":null}"#.as_slice(),
        br#"{"streams":{}}"#,
        br#"{"streams":"invalid"}"#,
        br#"{"streams":[{"name":42}]}"#,
        br#"{"streams":[],"streams":[]}"#,
    ] {
        assert!(decode_stream_items(bytes).is_err());
    }
}

#[test]
fn decode_stream_items_decodes_typed_protocol_fields() {
    let bytes = br#"{"streams": [{
            "name": "Release",
            "externalUrl": "https://example.com/open",
            "behaviorHints": {
                "bingeGroup": "group-1",
                "filename": "release.mkv",
                "notWebReady": true,
                "proxyHeaders": {"request": {"Authorization": "Bearer x"}},
                "futureHint": "keep-me"
            },
            "futureField": "keep-me"
        }]}"#;
    let streams = decode_stream_items(bytes).expect("decodes");
    let stream = &streams[0];
    let hints = stream.behavior_hints.as_ref().expect("hints");
    assert_eq!(hints.binge_group.as_deref(), Some("group-1"));
    assert!(hints.proxy_headers.is_some());
}

#[test]
fn stream_sources_decode_leniently_and_only_keep_bounded_trackers() {
    for sources in [Value::Null, serde_json::json!(42), serde_json::json!({})] {
        let stream: AddonStream = serde_json::from_value(serde_json::json!({
            "url": "https://cdn.example/video.mkv",
            "sources": sources
        }))
        .expect("malformed sources preserve the stream");
        assert!(stream.sources.is_empty());
    }
    let mut sources = vec![
        serde_json::json!(null),
        serde_json::json!(12),
        serde_json::json!("dht:node"),
        serde_json::json!("tracker:file:///private"),
        serde_json::json!(format!(
            "tracker:https://tracker.example/{}",
            "x".repeat(512)
        )),
    ];
    for scheme in ["udp", "http", "https", "wss"] {
        sources.push(serde_json::json!(format!(
            "tracker:{scheme}://tracker.example/announce"
        )));
    }
    sources.extend(
        (0..30).map(|index| serde_json::json!(format!("tracker:https://tracker.example/{index}"))),
    );
    let stream: AddonStream = serde_json::from_value(serde_json::json!({
        "sources": sources
    }))
    .expect("decodes mixed sources");
    assert_eq!(stream.sources.len(), 24);
    assert_eq!(stream.sources[0], "tracker:udp://tracker.example/announce");
    assert_eq!(stream.sources[3], "tracker:wss://tracker.example/announce");
    assert!(serde_json::to_value(&stream)
        .expect("serializes")
        .get("sources")
        .is_none());
}

#[test]
fn decode_stream_items_discards_spoofed_derived_ranking_inputs() {
    // `seeders`/`sizeBytes`/`cached` are `skip_deserializing`: hydration is
    // the only writer, so a malicious addon cannot float to the top of
    // Smart/size/seeds ordering plus auto-pick by asserting huge values.
    let bytes = br#"{"streams": [{
            "name": "Release 1080p",
            "url": "https://example.com/file.mp4",
            "seeders": 999999,
            "sizeBytes": 99999999999,
            "source_name": "Spoofed Source",
            "sourceId": 42,
            "streamFamily": ["spoofed"],
            "streamKey": null,
            "selectionPriority": ["exact", true, 4, 4, 6]
        }]}"#;
    let mut streams = decode_stream_items(bytes).expect("decodes");
    let stream = &mut streams[0];
    assert_eq!(stream.seeders, None);
    assert_eq!(stream.size_bytes, None);
    assert_eq!(stream.source_name, None);
    assert_eq!(stream.source_id, None);
    assert_eq!(stream.stream_family, None);
    assert!(stream.stream_key.is_empty());
    assert_eq!(stream.url.as_deref(), Some("https://example.com/file.mp4"));
    assert_eq!(stream.selection_priority, None);
    stream.selection_priority = Some(SelectionPriority {
        episode_match: StreamEpisodeMatchKind::Exact,
        season_claim_verified: true,
        year_not_conflicting: true,
        title_match: 4,
        viability: 4,
        language: 6,
    });
    let json = serde_json::to_value(stream).expect("serializes");
    assert!(json.get("selectionPriority").is_none());
    assert!(json.get("selection_priority").is_none());
}

#[test]
fn stream_resource_url_preserves_config_and_encodes_id() {
    let url = crate::providers::addon_resource::build_resource_url(
        "https://example.com/addon/v1?token=abc",
        "stream",
        "movie",
        "tt1234567:1:2",
        &[],
    )
    .expect("endpoint");
    assert_eq!(
        url,
        "https://example.com/addon/v1/stream/movie/tt1234567%3A1%3A2.json?token=abc"
    );
    for token in ["abc/", "abc/manifest.json"] {
        let url = crate::providers::addon_resource::build_resource_url(
            &format!("https://example.com/addon/v1/manifest.json?token={token}"),
            "stream",
            "movie",
            "tt1234567",
            &[],
        )
        .expect("configured manifest endpoint");
        assert_eq!(
            url,
            format!("https://example.com/addon/v1/stream/movie/tt1234567.json?token={token}")
        );
    }
}

#[tokio::test]
async fn stream_request_builder_failure_does_not_cool_the_addon() {
    let transport = AddonTransport::new();
    let url = "ftp://addon.example/manifest.json";
    assert!(transport
        .get_streams_fresh(
            "movie",
            "tt1",
            url,
            ("Addon", "addon"),
            None,
            |streams, _, _| { streams }
        )
        .await
        .is_err());
    assert!(!transport
        .fetch_failures
        .cooling_down(&config_cache_segment(url)));
}

#[test]
fn fetch_failure_cooldown_blocks_and_clear_cache_releases() {
    let transport = AddonTransport::new();
    let addon_key = config_cache_segment("https://dead.example.com");

    assert!(!transport.fetch_failures.cooling_down(&addon_key));
    let generation = transport.generation.load(Ordering::SeqCst);
    transport
        .fetch_failures
        .note(&addon_key, &transport.generation, generation);
    assert!(transport.fetch_failures.cooling_down(&addon_key));

    // A config change (clear_cache) must give the host a fresh try.
    transport.clear_cache();
    assert!(!transport.fetch_failures.cooling_down(&addon_key));
}

#[tokio::test]
async fn cancelled_stream_refresh_releases_allowance_but_completed_refresh_stays_throttled() {
    let transport = AddonTransport::new();
    {
        let mut refresh = std::pin::pin!(async {
            let claim = transport.claim_stream_refresh("movie|tt123").unwrap();
            std::future::pending::<()>().await;
            claim.complete();
        });
        assert!(futures_util::poll!(refresh.as_mut()).is_pending());
        assert!(transport.claim_stream_refresh("movie|tt123").is_none());
    }
    transport
        .claim_stream_refresh("movie|tt123")
        .expect("cancelled refresh releases its allowance")
        .complete();
    assert!(transport.claim_stream_refresh("movie|tt123").is_none());
}

#[test]
fn stale_stream_refresh_guards_cannot_release_or_complete_new_claims() {
    let transport = AddonTransport::new();
    for complete_stale in [false, true] {
        let stale = transport.claim_stream_refresh("movie|tt123").unwrap();
        transport.clear_cache();
        let fresh = transport.claim_stream_refresh("movie|tt123").unwrap();
        if complete_stale {
            stale.complete();
        } else {
            drop(stale);
        }
        assert!(transport.claim_stream_refresh("movie|tt123").is_none());
        drop(fresh);
        assert!(transport.claim_stream_refresh("movie|tt123").is_some());
    }
}

#[test]
fn fetch_failure_for_url_respects_caller_generation() {
    let transport = AddonTransport::new();
    let addon_url = "https://dead.example.com";
    let addon_key = config_cache_segment(addon_url);
    let stale = transport.generation.load(Ordering::SeqCst);

    // A fetcher timeout recorded after `clear_cache` ran must not
    // reinstall the cooldown the clear just wiped.
    transport.clear_cache();
    transport.note_fetch_failure_for_url(addon_url, stale);
    assert!(!transport.fetch_failures.cooling_down(&addon_key));

    // A timeout at the current generation still records.
    let fresh = transport.generation.load(Ordering::SeqCst);
    transport.note_fetch_failure_for_url(addon_url, fresh);
    assert!(transport.fetch_failures.cooling_down(&addon_key));
}

#[test]
fn stale_fetch_success_cannot_clear_fresh_cooldown() {
    let transport = AddonTransport::new();
    let addon_key = config_cache_segment("https://flaky.example.com");
    let stale = transport.generation.load(Ordering::SeqCst);

    transport.clear_cache();
    let fresh = transport.generation.load(Ordering::SeqCst);
    transport
        .fetch_failures
        .note(&addon_key, &transport.generation, fresh);

    // A fetch that started before the clear must not wipe the new
    // generation's cooldown on success.
    transport
        .fetch_failures
        .clear_for_success(&addon_key, &transport.generation, stale);
    assert!(transport.fetch_failures.cooling_down(&addon_key));

    // A success at the current generation still clears it.
    transport
        .fetch_failures
        .clear_for_success(&addon_key, &transport.generation, fresh);
    assert!(!transport.fetch_failures.cooling_down(&addon_key));
}

#[test]
fn sanitize_redacts_signed_query_keys_and_path_config_blobs() {
    let redacted = sanitize_addon_log(
        "error sending request for url (https://cdn.example/v.m3u8?sig=abcdef0123456789): timeout",
    );
    assert!(!redacted.contains("abcdef0123456789"), "{redacted}");
    assert!(redacted.contains("sig=[redacted]"), "{redacted}");

    let blob = "eyJmaWx0ZXJzIjpbXSwiZGVicmlkLWtleSI6InNlY3JldCJ9";
    let redacted = sanitize_addon_log(&format!(
            "error sending request for url (https://addon.example.com/{blob}/stream/series/tt1234567.json): timeout"
        ));
    assert!(!redacted.contains(blob), "{redacted}");
    assert!(redacted.contains("/[redacted-path]/"), "{redacted}");
    for blob in [
        "%7B%22credential%22%3A%22demo-secret%22%7D",
        "long~opaque~configuration~demo-secret",
    ] {
        assert_eq!(
            sanitize_addon_log(&format!("https://addon.example/{blob}/manifest.json")),
            "https://addon.example/[redacted-path]/manifest.json",
            "{blob}"
        );
    }
    assert_eq!(
        sanitize_addon_log(
            "https://addon.example/manifest.json?credential=demo-secret&mode=fast&empty=#section"
        ),
        "https://addon.example/manifest.json?credential=[redacted]&mode=[redacted]&empty=#section"
    );
    assert_eq!(
        sanitize_addon_log(
            "https://addon.example/manifest.json?credential=abc/def%7Eghi&custom=value"
        ),
        "https://addon.example/manifest.json?credential=[redacted]&custom=[redacted]"
    );
    assert_eq!(
        sanitize_addon_log(
            "https://addon.example/providers=a,b|quality=480p|service=0123456789abcdef0123/manifest.json"
        ),
        "https://addon.example/providers=a,b|quality=480p|service=[redacted]/manifest.json"
    );
}

#[test]
fn sanitize_redacts_userinfo_and_preserves_plain_urls() {
    for url in [
        "https://v3-cinemeta.strem.io/catalog/series/top/skip=50.json",
        "https://v3-cinemeta.strem.io/meta/series/tt1234567.json",
        // An @ in the path or fragment must not consume the hostname or another URL.
        "https://cdn.example/a@b#c@d https://other.example/video",
    ] {
        assert_eq!(sanitize_addon_log(url), url);
    }
    assert_eq!(
        sanitize_addon_log("https://cdn.example/video?=secret&other=token"),
        "https://cdn.example/video?=[redacted]&other=[redacted]"
    );
    assert_eq!(
        sanitize_addon_log("failed https://user:pa@ss@cdn.example/video"),
        "failed https://[redacted-userinfo]@cdn.example/video"
    );
}

#[test]
fn decode_strips_blocked_url_but_keeps_stream_and_magnets() {
    let bytes = br#"{"streams": [
            {"name": "Good", "url": "https://example.com/video.mp4"},
            {"name": "File", "url": "file:///etc/passwd"},
            {"name": "Loopback", "url": "http://127.0.0.1:9999/video.mp4"},
            {"name": "Creds", "url": "https://user:pass@example.com/video.mp4"},
            {"name": "HttpsIp", "url": "https://8.8.8.8/video.mp4"},
            {"name": "HttpsNumericIp", "url": "https://134744072/video.mp4"},
            {"name": "HttpsIpv6", "url": "https://[2606:4700::1111]/video.mp4"},
            {"name": "Magnet", "url": "magnet:?xt=urn:btih:abc123"},
            {"name": "HttpIp", "url": "http://8.8.8.8/video.mp4"}
        ]}"#;
    let streams = decode_stream_items(bytes).expect("decodes");
    assert_eq!(streams.len(), 9);
    assert_eq!(
        streams[0].url.as_deref(),
        Some("https://example.com/video.mp4")
    );
    for (index, blocked) in streams.iter().enumerate().skip(1).take(6) {
        assert!(
            blocked.url.is_none(),
            "stream {index} url must be stripped: {blocked:?}"
        );
    }
    assert_eq!(
        streams[7].url.as_deref(),
        Some("magnet:?xt=urn:btih:abc123")
    );
    assert_eq!(streams[8].url.as_deref(), Some("http://8.8.8.8/video.mp4"));
}

#[test]
fn decode_rejects_oversized_stream_urls_without_aliasing() {
    for character in ["a", "界"] {
        let base = "https://cdn.example/video?signature=";
        let prefix = format!("{base}{}", character.repeat(2_048 - base.len()));
        let bytes = serde_json::to_vec(&serde_json::json!({"streams": [
            {"url": prefix},
            {"url": format!("{prefix}a")},
            {"url": format!("{prefix}b")}
        ]}))
        .unwrap();
        let mut streams = decode_stream_items(&bytes).unwrap();
        let mut hashed = mk_stream(
            Some("0123456789012345678901234567890123456789"),
            Some(&format!("{prefix}a")),
            false,
        );
        truncate_stream_item(&mut hashed);
        streams.push(hashed);
        assert_eq!(streams.len(), 4);
        assert_eq!(streams[0].url.as_deref(), Some(prefix.as_str()));
        assert!(streams[1..].iter().all(|stream| stream.url.is_none()));
        assert_eq!(
            streams[3].content_hash.as_deref(),
            Some("0123456789012345678901234567890123456789")
        );
    }
}

#[test]
fn sanitize_redacts_mixed_case_and_full_signed_query_hint_family() {
    for raw in [
        "https://cdn.example/v.m3u8?Token=signed-secret",
        "https://cdn.example/v.m3u8?APIKEY=signed-secret",
        "https://cdn.example/v.m3u8?Sig=signed-secret",
        "https://cdn.example/v.m3u8?expires=1700000000&sig=signed-secret",
        "https://cdn.example/v.m3u8?exp=1700000000",
        "https://cdn.example/v.m3u8?policy=signed-secret",
        "https://cdn.example/v.m3u8?hdnts=signed-secret",
        "https://cdn.example/v.m3u8?md5=signed-secret",
        "https://cdn.example/v.m3u8?x-amz-signature=signed-secret",
        "https://cdn.example/v.m3u8?x-goog-expires=1700000000",
    ] {
        let redacted = sanitize_addon_log(&format!("probe failed for url ({raw}): timeout"));
        assert!(!redacted.contains("signed-secret"), "{redacted}");
        assert!(!redacted.contains("1700000000"), "{redacted}");
        assert!(redacted.contains("[redacted]"), "{redacted}");
    }
}

fn hints_with_proxy_headers(headers: Value) -> BehaviorHints {
    BehaviorHints {
        proxy_headers: Some(headers),
        ..Default::default()
    }
}

#[test]
fn proxy_request_headers_extracts_bounded_request_entries() {
    let hints = hints_with_proxy_headers(serde_json::json!({
        "request": {
            "Authorization": "Bearer secret",
            "User-Agent": "Addon/1.0",
            "Referer": "https://example.com/",
            "Range": "bytes=100-200",
            "HOST": "evil.example",
            "Content-Length": "12",
            "Connection": "keep-alive",
            "Proxy-Authorization": "Basic c2VjcmV0",
            "X-Retry": 3,
            "X-Inject": "a\nb",
            "Bad Name": "dropped",
            "": "dropped",
            "X-Null": null,
            "X-List": ["dropped"]
        },
        "response": {"X-Response": "ignored"}
    }));
    let headers = hints.proxy_request_headers();
    assert_eq!(
        headers,
        vec![
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("Referer".to_string(), "https://example.com/".to_string()),
            ("User-Agent".to_string(), "Addon/1.0".to_string()),
            ("X-Retry".to_string(), "3".to_string()),
        ]
    );
}

#[test]
fn proxy_request_headers_ignores_missing_or_response_only_hints() {
    assert!(BehaviorHints::default().proxy_request_headers().is_empty());
    let hints = hints_with_proxy_headers(serde_json::json!({
        "response": {"X-Response": "ignored"}
    }));
    assert!(hints.proxy_request_headers().is_empty());
    let hints = hints_with_proxy_headers(serde_json::json!(["not", "an", "object"]));
    assert!(hints.proxy_request_headers().is_empty());
}

#[test]
fn proxy_request_headers_enforces_entry_cap() {
    let mut request = serde_json::Map::new();
    for index in 0..12 {
        request.insert(
            format!("X-Header-{index}"),
            Value::String("value".to_string()),
        );
    }
    let hints = hints_with_proxy_headers(Value::Object({
        let mut root = serde_json::Map::new();
        root.insert("request".to_string(), Value::Object(request));
        root
    }));
    assert_eq!(hints.proxy_request_headers().len(), 8);
}

#[test]
fn truncate_stream_item_drops_oversized_fields() {
    let mut hashed = mk_stream(Some(&"a".repeat(113)), None, false);
    truncate_stream_item(&mut hashed);
    assert!(hashed.content_hash.is_none());

    let mut stream = stream_fixture(None, Some("https://example.com/video.mp4"));
    stream.behavior_hints = Some(hints_with_proxy_headers(serde_json::json!({
        "request": {"Authorization": "Bearer kept"}
    })));
    truncate_stream_item(&mut stream);
    assert!(stream
        .behavior_hints
        .as_ref()
        .and_then(|hints| hints.proxy_headers.as_ref())
        .is_some());

    let mut bloated = stream_fixture(None, Some("https://example.com/video.mp4"));
    bloated.behavior_hints = Some(hints_with_proxy_headers(serde_json::json!({
        "request": {"Authorization": "x".repeat(9_000)}
    })));
    truncate_stream_item(&mut bloated);
    assert!(bloated
        .behavior_hints
        .as_ref()
        .and_then(|hints| hints.proxy_headers.as_ref())
        .is_none());
}

fn flags_for(text: &str) -> StreamFlags {
    detect_stream_flags(&normalize_separators(text).to_lowercase())
}

#[test]
fn audio_tags_respect_word_boundaries_and_filename_fallback() {
    for (title, filename_audio, expected) in [
        ("The Fairly OddParents", "AAC2.0", (false, false, true)),
        ("Isaac", "EAC3", (false, true, false)),
        ("Atmosphere", "AAC2.0", (false, false, true)),
        ("DD+5.1", "AAC2.0", (false, true, false)),
        ("DDP5.1", "AAC2.0", (false, true, false)),
        ("EAC3", "AAC2.0", (false, true, false)),
        ("AAC2.0", "EAC3", (false, false, true)),
        ("TrueHD", "AAC2.0", (false, false, false)),
        ("Atmos", "AAC2.0", (true, false, false)),
    ] {
        let stream = AddonStream {
            title: Some(title.to_string()),
            behavior_hints: Some(BehaviorHints {
                filename: Some(format!("Show.S01E01.{filename_audio}.mkv")),
                ..Default::default()
            }),
            ..test_stream()
        };
        let flags = stream.match_texts().flags;
        assert_eq!((flags.atmos, flags.eac3, flags.aac), expected, "{title}");
        assert_eq!(flags.truehd, title == "TrueHD", "{title}");
    }
}

#[test]
fn release_flags_reject_lookalike_tokens() {
    // "HDRip" is a capture-format tag, not HDR video — a raw `hdr`
    // substring probe awarded it the HDR badge and +50 quality. "4Kids"
    // is a dub tag, not P2160. "5.1 GB"/"7.1 GB" are sizes, not layouts.
    let flags = flags_for("Show.S01E01.HDRip.x264-GROUP");
    assert!(!flags.hdr);

    let flags = flags_for("Show.4Kids.Dub.1080p");
    assert_eq!(flags.resolution, StreamResolutionTier::P1080);

    let flags = flags_for("Show.S01E01.1080p.5.1 GB.WEB-DL");
    assert!(!flags.surround);
    for text in [
        "camera",
        "camp",
        "webcast",
        "show.ts",
        "video.ts",
        "Movie.1080p.WEB-DL.ts",
        "https://cdn.example/Movie.1080p.ts",
        "https://cdn.example/video.ts?download=1",
        "Movie.ts/1080p",
        "Movie.r5:1080p",
        "hdcaster",
        "typescript",
        "district",
        "r500",
    ] {
        assert!(!flags_for(text).capture_release, "{text}");
    }
    let flags = flags_for("Show.S01E01.1080p.7.1 GB.WEB-DL");
    assert!(!flags.surround);
}

#[test]
fn release_flags_keep_real_markers() {
    let flags = flags_for("Show.S01E01.2160p.HDR10.5.1.WEB-DL.x265");
    assert!(flags.hdr);
    assert!(flags.surround);
    assert_eq!(flags.resolution, StreamResolutionTier::P2160);
    // Plain DD5.1 is AC3 surround, not the DD+ (E-AC3) badge.
    for (text, eac3, surround) in [
        ("Show.1080p.WEB-DL.DD5.1.H264", false, true),
        ("Show.1080p.WEB-DL.DDP5.1.H264", true, false),
        ("Show.1080p.WEB-DL.DD+5.1.H264", true, true),
        ("Show.1080p.WEB-DL.EAC3.5.1.H264", true, true),
    ] {
        let flags = flags_for(text);
        assert_eq!((flags.eac3, flags.surround), (eac3, surround), "{text}");
    }
    for marker in [
        "CAM", "CAMRip", "HDCAM", "HD-CAM", "TELESYNC", "HDTS", "HD-TS", "TELECINE", "HDTC",
        "SCREENER", "DVDSCR", "TS", "TC", "R5",
    ] {
        assert!(
            flags_for(&format!("Show.{marker}.[1080p]")).capture_release,
            "{marker}"
        );
    }
    for text in [
        "Movie.1080p.TS",
        "show.tc",
        "Movie.1080p-TC",
        "Movie_1080p_r5",
        "Movie [TS] (1080p)",
        "Movie (tc) 1080p",
        "Movie R5 1080p",
    ] {
        assert!(flags_for(text).capture_release, "{text}");
    }

    let flags = flags_for("Show.4K.HDR.WEB-DL");
    assert!(flags.hdr);
    assert_eq!(flags.resolution, StreamResolutionTier::P2160);
}

#[test]
fn pack_coverage_uses_existing_season_and_episode_claims() {
    use serde_json::json;
    for (name, expected) in [
        ("Show.S01.COMPLETE", json!({"seasons": [1]})),
        ("Show.S03-S01.COMPLETE", json!({"seasons": [1, 2, 3]})),
        (
            "Show.S01E03-E05",
            json!({"seasons": [1], "episodeRanges": [{"season": 1, "start": 3, "end": 5}]}),
        ),
        (
            "Show.E03-E05",
            json!({"seasons": [], "episodeRanges": [{"start": 3, "end": 5}]}),
        ),
        (
            "Show.S01E03-E05.S01E08",
            json!({"seasons": [1], "episodeRanges": [{"season": 1, "start": 3, "end": 5}, {"season": 1, "start": 8, "end": 8}]}),
        ),
        (
            "Show.S01E03-E05 + - 08 #10",
            json!({"seasons": [1], "episodeRanges": [{"season": 1, "start": 3, "end": 5}, {"start": 8, "end": 8}, {"start": 10, "end": 10}]}),
        ),
        (
            "Show.1x12-2x03",
            json!({"seasons": [1, 2], "episodeRanges": [{"season": 1, "start": 12, "end": u32::MAX}, {"season": 2, "start": 0, "end": 3}]}),
        ),
        ("Show.Second.Season.Batch", json!({"seasons": [2]})),
        ("Show Batch", json!(null)),
        ("Show.S01E03", json!(null)),
        ("Show - 2020-2021 Batch", json!(null)),
    ] {
        assert_eq!(
            serde_json::to_value(&named_stream(name).match_texts().pack_coverage).unwrap(),
            expected,
            "{name}"
        );
    }
    let mut stream = named_stream("Show Batch");
    stream.title = Some("Show.S01-S02.Complete".to_string());
    stream.behavior_hints = Some(BehaviorHints {
        filename: Some("Show.S01E01.mkv".to_string()),
        ..Default::default()
    });
    assert_eq!(
        serde_json::to_value(&stream.match_texts().pack_coverage).unwrap(),
        json!({"seasons": [1, 2]})
    );
    let mut bare_range = named_stream("Show S02");
    bare_range.title = Some("E03-E05".into());
    assert_eq!(
        serde_json::to_value(&bare_range.match_texts().pack_coverage).unwrap(),
        json!({"seasons": [2], "episodeRanges": [{"start": 3, "end": 5}]})
    );
}

#[test]
fn stream_flags_share_badge_and_rank_vocabulary() {
    // Match-text probes consume lowercase text for both badges and ranking.
    assert!(detect_stream_flags("show s01e01 dual.audio 1080p").dual_audio);
    assert!(detect_stream_flags("show s01e01 dub + sub 1080p").dual_audio);
    assert!(detect_stream_flags("show s01e01 dubbed/subbed 1080p").dual_audio);
    assert!(!detect_stream_flags("show s01e01 1080p").dual_audio);

    assert!(detect_stream_flags("show s01e01 multiaudio 1080p").multi_audio);
    assert!(detect_stream_flags("show s01e01 multi-lang 1080p").multi_audio);
    assert!(detect_stream_flags("show s01e01 multi subtitle 1080p").multi_sub);
    assert!(!detect_stream_flags("show s01e01 1080p").multi_audio);
    assert!(!detect_stream_flags("show s01e01 1080p").multi_sub);
}
