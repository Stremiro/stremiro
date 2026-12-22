use super::*;
use crate::providers::addon_manifest::{parse_addon_manifest, snapshot_is_classified};
use crate::providers::DiskEnvelope;
use crate::test_helpers::{
    cinemeta_manifest, test_details, test_episode, TempPath, TestHttpServer,
};

fn extra(name: &str, value: &str) -> CatalogExtra {
    CatalogExtra {
        name: name.to_string(),
        value: value.to_string(),
    }
}

fn anime_details(id: &str, type_: &str, episodes: Vec<Episode>) -> MediaDetails {
    MediaDetails {
        is_anime: true,
        episodes: Some(episodes),
        ..test_details(id, type_)
    }
}

fn meta_cached(client: &AddonResourceClient, url: &str, details: MediaDetails) {
    client.meta_cache.put(
        &resource_cache_key("meta", url),
        Arc::new(details),
        false,
        || true,
    );
}

fn catalog_item(value: serde_json::Value) -> Option<MediaItem> {
    let json = serde_json::to_string(&value).unwrap();
    parse_catalog_item(serde_json::from_str(&json).expect("catalog item"))
}

fn subtitle_item(value: serde_json::Value) -> Option<AddonSubtitle> {
    let json = serde_json::to_string(&value).ok()?;
    parse_subtitle_item(serde_json::from_str(&json).ok()?)
}

fn parse_meta_item(value: serde_json::Value) -> Option<MediaDetails> {
    super::parse_meta_item(&serde_json::value::to_raw_value(&value).ok()?)
}

#[tokio::test]
async fn deferred_series_artwork_uses_cinemeta_first_without_changing_episode_rows() {
    use crate::providers::enrichment::{EnrichmentClient, Source};

    let client = AddonResourceClient::new();
    let episode = Episode {
        title: Some("A regular episode".into()),
        release_date: Some("2025-01-01".into()),
        ..test_episode("canonical:1:1", 1, 1)
    };
    let thumbnail = "https://episodes.metahub.space/tt1/1/4/w780.jpg";
    let details = MediaDetails {
        episodes: Some(vec![episode.clone()]),
        ..test_details("tt1", "series")
    };
    let url = build_resource_url(
        "https://cinemeta-live.strem.io",
        "meta",
        "series",
        "tt1",
        &[],
    )
    .unwrap();
    meta_cached(
        &client,
        &url,
        MediaDetails {
            episodes: Some(vec![Episode {
                thumbnail: Some(thumbnail.into()),
                ..episode
            }]),
            ..test_details("tt1", "series")
        },
    );
    let trap = TestHttpServer::new(vec![]);
    let mut enrichment = EnrichmentClient::new(None);
    enrichment.set_base_url(Source::Tvmaze, trap.url.clone());
    let plan = episode_artwork_plan(&details, &[]).unwrap();
    let result = EpisodeArtworkRequest {
        plan,
        is_anime: false,
        episodes: vec![EpisodeArtworkInput {
            season: 1,
            title: Some("A regular episode".into()),
            release_date: Some("2025-01-01".into()),
        }],
    }
    .fetch(&client, &enrichment, |_| {
        panic!("provider cache should supply artwork")
    })
    .await;
    assert_eq!(result.unwrap(), [(0, thumbnail.to_string())]);
    assert!(details.episodes.unwrap()[0].thumbnail.is_none());
    assert!(trap.finish().is_empty());
}

#[tokio::test]
async fn tvmaze_episode_artwork_compacts_large_responses_and_replays_gaps() {
    use crate::providers::enrichment::{EnrichmentClient, Source};

    assert!(compact_tvmaze_episodes(b"[] trailing".to_vec()).is_err());
    for padding in [0, 150_000] {
        let row = |name: &str, date: &str, special: bool| {
            serde_json::json!({
                "name": name, "airdate": date, "season": 2024,
                "type": if special { "significant_special" } else { "regular" },
                "number": if special { None } else { Some(999) },
                "image": {"original": "http://static.tvmaze.com/blocked.jpg", "medium": format!("https://static.tvmaze.com/{date}-{special}.jpg")},
                "summary": "x".repeat(padding),
            })
        };
        let body = serde_json::to_string(&vec![
            row("Different provider title", "2004-06-20", false),
            row("A Really Long Episode Title", "2023-12-04", false),
            row("Regular", "2024-01-01", false),
            row("Special", "2024-01-01", true),
            row("Sibling with artwork", "2024-01-02", false),
            serde_json::json!({
                "name": "Sibling without artwork", "airdate": "2024-01-02",
                "type": "regular", "number": 2, "image": null,
            }),
        ])
        .unwrap();
        assert_eq!(body.len() > 256 * 1024, padding > 0);
        let compacted = compact_tvmaze_episodes(body.clone().into_bytes()).unwrap();
        assert!(compacted.len() < 200 * 1024);
        let dir = TempPath::dir("episode-artwork");
        let server = TestHttpServer::new(vec![
            (200, r#"{"id":859}"#, None),
            (200, Box::leak(body.into_boxed_str()), None),
        ]);
        let mut client = EnrichmentClient::new(Some(dir.to_path_buf()));
        client.set_base_url(Source::Tvmaze, server.url.clone());
        let episode = |id: &str, season, date: &str, title: &str| Episode {
            title: Some(title.into()),
            release_date: Some(date.into()),
            ..test_episode(id, season, 1)
        };
        let details = anime_details(
            "tt0388629",
            "series",
            vec![
                Episode {
                    thumbnail: Some(
                        "https://episodes.metahub.space/tt0388629/10/1/w780.jpg".into(),
                    ),
                    ..episode("tt0388629:10:1", 10, "2004-06-20", "TVDB Title")
                },
                episode(
                    "tt0388629:22:1",
                    22,
                    "2023-12-03",
                    " a  REALLY long episode title ",
                ),
                episode("tt0388629:1:1", 1, "2024-01-01", "Regular"),
                episode("tt0388629:0:1", 0, "2024-01-01", "Special"),
                episode("tt0388629:1:2", 1, "2024-01-02", "Title mismatch"),
            ],
        );
        let mut repaired = details.clone();
        let request = EpisodeArtworkRequest {
            plan: episode_artwork_plan(&details, &[]).unwrap(),
            is_anime: true,
            episodes: details
                .episodes
                .as_ref()
                .unwrap()
                .iter()
                .map(|episode| EpisodeArtworkInput {
                    season: episode.season,
                    title: episode.title.clone(),
                    release_date: episode.release_date.clone(),
                })
                .collect(),
        };
        assert!(repaired.episodes.as_ref().unwrap()[1].thumbnail.is_none());
        let patches = request
            .fetch(&AddonResourceClient::new(), &client, |details| details)
            .await
            .unwrap();
        for (index, url) in patches {
            repaired.episodes.as_mut().unwrap()[index].thumbnail = Some(url);
        }
        let episodes = repaired.episodes.as_ref().unwrap();
        for (index, suffix) in [
            "2004-06-20-false",
            "2023-12-04-false",
            "2024-01-01-false",
            "2024-01-01-true",
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(
                episodes[index].thumbnail,
                Some(format!("https://static.tvmaze.com/{suffix}.jpg"))
            );
            assert!(episodes[index].alternate_video_id.is_none());
        }
        assert!(episodes[4].thumbnail.is_none());
        assert_eq!(
            server.finish(),
            [
                "/lookup/shows?imdb=tt0388629",
                "/shows/859/episodes?specials=1"
            ]
        );
        let trap = TestHttpServer::new(vec![]);
        let mut restarted = EnrichmentClient::new(Some(dir.to_path_buf()));
        restarted.set_base_url(Source::Tvmaze, trap.url.clone());
        let mut replay = details.clone();
        enrich_missing_episode_artwork(&restarted, &mut replay, &[]).await;
        assert_eq!(
            serde_json::to_value(&replay).unwrap(),
            serde_json::to_value(&repaired).unwrap()
        );
        let mut protected = details;
        protected.episodes.as_mut().unwrap()[0].thumbnail =
            Some("https://episodes.metahub.space/tt0388629/7/196/w780.jpg".into());
        let before = protected.episodes.as_ref().unwrap()[0].thumbnail.clone();
        enrich_missing_episode_artwork(&restarted, &mut protected, &[true]).await;
        assert_eq!(protected.episodes.as_ref().unwrap()[0].thumbnail, before);
        assert!(trap.finish().is_empty());
    }
}

#[test]
fn cinemeta_one_piece_matches_titles_dates_and_special_buckets_without_changing_identity() {
    let episode = |id: &str, season, number, title: &str, date: &str| Episode {
        title: Some(title.into()),
        release_date: Some(date.into()),
        thumbnail: Some(format!("https://episodes.metahub.space/{id}/w780.jpg")),
        ..test_episode(id, season, number)
    };
    let mut details = anime_details(
        "tt0388629",
        "anime",
        vec![
            episode("tt0388629:10:1", 10, 1, "TVDB Title", "2004-06-20"),
            Episode {
                thumbnail: None,
                ..episode("tt0388629:22:1", 22, 1, " A New  Adventure ", "2023-12-03")
            },
            Episode {
                thumbnail: None,
                ..episode("tt0388629:0:1", 0, 1, "A New Adventure", "2023-12-03")
            },
        ],
    );
    let artwork = MediaDetails {
        episodes: Some(vec![
            episode("tt0388629:7:196", 7, 196, "TMDB Title", "2004-06-20"),
            episode(
                "tt0388629:21:1086",
                21,
                1086,
                "a new adventure",
                "2023-12-03",
            ),
        ]),
        ..test_details("tt0388629", "series")
    };
    assert!(cinemeta_artwork_anchor(&details).is_some());
    assert_eq!(
        cinemeta_video_id(&details, &artwork, 0),
        Some("tt0388629:7:196")
    );
    assert_eq!(
        cinemeta_video_id(&details, &artwork, 1),
        Some("tt0388629:21:1086")
    );
    assert_eq!(cinemeta_video_id(&details, &artwork, 2), None);
    assert_eq!(
        merge_cinemeta_artwork(&mut details, &artwork),
        [true, true, false]
    );
    let episodes = details.episodes.as_ref().unwrap();
    for (index, id) in ["tt0388629:7:196", "tt0388629:21:1086"].iter().enumerate() {
        assert_eq!(episodes[index].alternate_video_id.as_deref(), Some(*id));
        assert_eq!(
            episodes[index].thumbnail,
            Some(format!("https://episodes.metahub.space/{id}/w780.jpg"))
        );
        assert!(serde_json::to_value(&episodes[index])
            .unwrap()
            .get("alternate_video_id")
            .is_none());
    }
    assert_eq!(
        (&*episodes[0].id, episodes[0].season, episodes[0].episode),
        ("tt0388629:10:1", 10, 1)
    );
    assert!(episodes[2].thumbnail.is_none());
    let mut series = MediaDetails {
        imdb_id: Some("tt0388629".into()),
        episodes: Some(vec![Episode {
            thumbnail: None,
            ..artwork.episodes.as_ref().unwrap()[0].clone()
        }]),
        ..test_details("provider:1", "series")
    };
    assert!(cinemeta_artwork_anchor(&series).is_some());
    merge_cinemeta_artwork(&mut series, &artwork);
    assert!(series.episodes.as_ref().unwrap()[0].thumbnail.is_some());
    assert!(series.episodes.as_ref().unwrap()[0]
        .alternate_video_id
        .is_none());
    assert!(normalize_image_url("http://images.example/episode.jpg").is_none());
    assert_eq!(
        normalize_image_url(" https://images.example/episode.jpg ").as_deref(),
        Some("https://images.example/episode.jpg")
    );
}

#[test]
fn artwork_pairing_rejects_global_date_and_long_title_ambiguity() {
    let identity = |special, title: &str, day| ArtworkIdentity {
        special,
        title: artwork_title(Some(title)),
        day,
    };
    let source = [
        identity(false, "First Episode", Some("2024-01-01")),
        identity(false, "Other Episode", Some("2024-01-01")),
        identity(false, "Generic", Some("2024-01-03")),
        identity(true, "First Episode", Some("2024-01-01")),
    ];
    let target = [
        identity(false, "first episode", Some("2024-01-01")),
        identity(false, "Different Title", Some("2024-01-01")),
        identity(false, "Generic", Some("2024-01-04")),
    ];
    assert_eq!(
        pair_episode_artwork(&source, &target, 3),
        [Some(0), None, None, None]
    );
}

#[tokio::test]
async fn cinemeta_artwork_cache_repairs_images_without_changing_episode_identity() {
    let original_url = "https://episodes.metahub.space/tt0388629/2/1/w780.jpg";
    let corrected_url = "https://episodes.metahub.space/tt0388629/1/9/w780.jpg";
    let episode = Episode {
        title: Some("The Honorable Liar? Captain Usopp!".into()),
        release_date: Some("2000-01-12".into()),
        thumbnail: Some(original_url.into()),
        stream_lookup_id: Some("original-lookup".into()),
        stream_season: Some(2),
        stream_episode: Some(1),
        ..test_episode("tt0388629:2:1", 2, 1)
    };
    let mut details = anime_details("tt0388629", "series", vec![episode]);
    let mut artwork = details.clone();
    let target = &mut artwork.episodes.as_mut().unwrap()[0];
    target.season = 1;
    target.episode = 9;
    target.thumbnail = Some(corrected_url.into());
    let client = AddonResourceClient::new();
    let url = build_resource_url(
        "https://cinemeta-live.strem.io",
        "meta",
        "series",
        "tt0388629",
        &[],
    )
    .unwrap();
    meta_cached(&client, &url, artwork);
    for _ in 0..2 {
        client
            .repair_episode_artwork(&mut details, |_| panic!("cached artwork normalized again"))
            .await;
        let episode = &details.episodes.as_ref().unwrap()[0];
        assert_eq!(episode.thumbnail.as_deref(), Some(corrected_url));
        assert_eq!(
            (&*episode.id, episode.season, episode.episode),
            ("tt0388629:2:1", 2, 1)
        );
        assert_eq!(episode.stream_lookup_id.as_deref(), Some("original-lookup"));
        assert_eq!(
            (episode.stream_season, episode.stream_episode),
            (Some(2), Some(1))
        );
    }
    for (id, type_) in [("tt1234567", "series"), ("tt0388629", "movie")] {
        let mut unrelated = details.clone();
        unrelated.id = id.into();
        unrelated.type_ = type_.into();
        unrelated.episodes.as_mut().unwrap()[0].thumbnail = Some(corrected_url.into());
        meta_cached(&client, &url, unrelated);
        details.episodes.as_mut().unwrap()[0].thumbnail = Some(original_url.into());
        client
            .repair_episode_artwork(&mut details, |_| panic!("cached artwork normalized again"))
            .await;
        assert_eq!(
            details.episodes.as_ref().unwrap()[0].thumbnail.as_deref(),
            Some(original_url)
        );
    }
}

#[test]
fn cinemeta_artwork_rejects_ambiguous_identity_and_preserves_other_artwork() {
    let episode = |id: &str, title: Option<&str>, day: Option<&str>, thumbnail: &str| Episode {
        title: title.map(str::to_string),
        release_date: day.map(str::to_string),
        thumbnail: Some(thumbnail.into()),
        ..test_episode(id, 2, 1)
    };
    let original = "https://episodes.metahub.space/tt123/2/1/w780.jpg";
    let corrected = "https://episodes.metahub.space/tt123/1/9/w780.jpg";
    let day = Some("2024-01-01");
    let mut details = MediaDetails {
        is_anime: true,
        episodes: Some(vec![
            episode("target-duplicate", Some("Target duplicate"), day, original),
            episode(
                "source-duplicate-a",
                Some("Source duplicate"),
                day,
                original,
            ),
            episode(
                "source-duplicate-b",
                Some("Source duplicate"),
                day,
                original,
            ),
            episode("different-date", Some("Different date"), day, original),
            episode(
                "custom-art",
                Some("Custom art"),
                day,
                "https://cdn.example/thumb.jpg",
            ),
            episode("no-title", None, day, original),
            episode("no-date", Some("No date"), None, original),
        ]),
        ..test_details("tt123", "series")
    };
    let artwork = MediaDetails {
        episodes: Some(vec![
            episode("a", Some("Target duplicate"), day, corrected),
            episode("b", Some("Target duplicate"), day, corrected),
            episode("c", Some("Source duplicate"), day, corrected),
            episode("d", Some("Different date"), Some("2024-01-02"), corrected),
            episode("e", Some("Custom art"), day, corrected),
            episode("f", None, day, corrected),
            episode("g", Some("No date"), None, corrected),
        ]),
        ..test_details("tt123", "series")
    };
    let before = serde_json::to_value(&details).unwrap();
    let selected: Vec<_> = (0..details.episodes.as_ref().unwrap().len())
        .map(|index| cinemeta_video_id(&details, &artwork, index))
        .collect();
    merge_cinemeta_artwork(&mut details, &artwork);
    assert!(details
        .episodes
        .iter()
        .flatten()
        .map(|ep| ep.alternate_video_id.as_deref())
        .eq(selected));
    assert_eq!(serde_json::to_value(&details).unwrap(), before);
}

#[tokio::test]
async fn cinemeta_artwork_failure_and_metadata_only_shapes_preserve_original_details() {
    let mut details = MediaDetails {
        is_anime: true,
        ..test_details("tt0388629", "series")
    };
    assert!(cinemeta_artwork_anchor(&details).is_none());
    details.episodes = Some(vec![Episode {
        thumbnail: Some("https://episodes.metahub.space/tt0388629/2/1/w780.jpg".into()),
        ..test_episode("tt0388629:2:1", 2, 1)
    }]);
    assert!(cinemeta_artwork_anchor(&details).is_none());
    assert!(episode_artwork_plan(&details, &[]).is_none());
    let row = &mut details.episodes.as_mut().unwrap()[0];
    row.title = Some("A long enough title".into());
    assert!(episode_artwork_plan(&details, &[]).is_some());
    details.episodes.as_mut().unwrap()[0].release_date = Some("2000-01-12".into());
    assert!(cinemeta_artwork_anchor(&details).is_some());
    for (id, kind, anime) in [
        ("kitsu:1", "series", true),
        ("tt0388629", "movie", true),
        ("tt0388629", "series", false),
    ] {
        let mut rejected = details.clone();
        rejected.id = id.into();
        rejected.type_ = kind.into();
        rejected.is_anime = anime;
        assert!(cinemeta_artwork_anchor(&rejected).is_none());
    }
    let client = AddonResourceClient::new();
    let url = build_resource_url(
        "https://cinemeta-live.strem.io",
        "meta",
        "series",
        "tt0388629",
        &[],
    )
    .unwrap();
    client.failure_cache.put(
        &resource_cache_key("meta", &url),
        "Artwork unavailable".into(),
        false,
        || true,
    );
    let before = serde_json::to_value(&details).unwrap();
    client
        .repair_episode_artwork(&mut details, |_| panic!("failed artwork normalized"))
        .await;
    assert_eq!(serde_json::to_value(details).unwrap(), before);
}

#[test]
fn resource_ids_reject_oversized_values_without_aliasing() {
    let prefix = "x".repeat(crate::commands::MEDIA_ID_MAX_CHARS);
    for id in [
        format!("{prefix}a"),
        format!("{prefix}b"),
        format!("valid{}suffix", " ".repeat(MAX_STRING_CHARS)),
        "null".into(),
        " Undefined ".into(),
    ] {
        let value = serde_json::json!({"id": id, "name": "Title", "type": "movie"});
        assert!(catalog_item(value.clone()).is_none(), "catalog id: {id:?}");
        assert!(parse_meta_item(value).is_none(), "metadata id: {id:?}");
    }
    assert_eq!(
        catalog_item(serde_json::json!({
            "id": prefix, "name": "Title", "type": "movie"
        }))
        .unwrap()
        .id,
        prefix
    );
    let details = parse_meta_item(serde_json::json!({
        "id": "custom", "name": "Title", "type": "series",
        "imdb_id": format!("{prefix}a"), "imdbId": "tt1",
        "videos": [{"id": format!("{prefix}b")}, {"id": "tt1:1:1", "season": 1, "episode": 1}]
    }))
    .unwrap();
    assert_eq!(details.imdb_id.as_deref(), Some("tt1"));
    assert_eq!(
        details
            .episodes
            .unwrap()
            .iter()
            .map(|episode| episode.id.as_str())
            .collect::<Vec<_>>(),
        ["tt1:1:1"]
    );
}

#[tokio::test]
async fn request_errors_omit_urls_with_short_credentials() {
    let transport = crate::providers::addons::AddonTransport::new();
    let client = crate::providers::provider_http_builder().no_proxy().build();
    let base = "ftp://user:pass@addon.test/key=short/blob?token=tiny";
    let resource_error = match fetch_bounded_json(&client, base, "catalog", CATALOG_MAX_BYTES).await
    {
        Err(FetchFailure::Fatal(error)) => error,
        Err(error) => panic!("request builder failures must be fatal: {error:?}"),
        Ok(_) => panic!("unsupported scheme must fail"),
    };
    let manifest_error = crate::providers::addon_manifest::fetch_addon_manifest_snapshot(
        client.as_ref().unwrap(),
        base,
        false,
    )
    .await
    .unwrap_err();
    let stream_error = transport
        .get_streams_fresh(
            "movie",
            "tt1",
            base,
            ("Addon", "addon"),
            None,
            |streams, _, _| streams,
        )
        .await
        .unwrap_err();
    for error in [resource_error, manifest_error, stream_error] {
        assert!(
            !["addon.test", "short", "tiny", "user:pass"]
                .iter()
                .any(|secret| error.contains(secret)),
            "{error}"
        );
    }
}

#[tokio::test]
async fn redirect_policy_failures_are_negative_cached_without_addon_cooldown() {
    let server = TestHttpServer::new(vec![(302, "", Some("http://169.254.169.254/blocked"))]);
    let url = server.url.clone();
    let mut client = AddonResourceClient::new();
    client.client = LazyLock::new(|| crate::providers::provider_http_builder().no_proxy().build());
    let error = client
        .fetch_catalog(&url, "movie", "top", &[], |item| item)
        .await
        .unwrap_err();
    assert!(error.contains("redirect"));
    assert!(!client.fetch_failures.cooling_down(&hash_segment(&url)));
    let resource_url = build_resource_url(&url, "catalog", "movie", "top", &[]).unwrap();
    assert_eq!(
        client
            .failure_cache
            .get(&resource_cache_key("catalog", &resource_url)),
        Some(error.clone())
    );
    assert_eq!(
        client
            .fetch_catalog(&url, "movie", "top", &[], |item| item)
            .await
            .unwrap_err(),
        error
    );
    assert_eq!(server.finish(), ["/catalog/movie/top.json"]);
}

#[tokio::test]
async fn cache_hits_skip_normalizers_and_keep_shared_metadata_request_agnostic() {
    let client = AddonResourceClient::new();
    let base = "https://addon.test";
    let catalog_url = build_resource_url(base, "catalog", "movie", "top", &[]).unwrap();
    let page = parse_catalog_page(
        serde_json::from_slice(
            br#"{"metas":[{"id":"tt1","name":" A\t title ","type":"movie","year":"2024"}]}"#,
        )
        .unwrap(),
        |item| item,
        None,
    );
    client.catalog_cache.put(
        &resource_cache_key("catalog", &catalog_url),
        Arc::new(page),
        false,
        || true,
    );
    let hit = client
        .fetch_catalog(base, "movie", "top", &[], |_| {
            panic!("cache hit normalized")
        })
        .await
        .unwrap();
    assert_eq!(hit.items[0].id, "tt1");

    let meta_url = build_resource_url(base, "meta", "series", "kitsu:1", &[]).unwrap();
    let details = parse_meta_item(serde_json::json!({
        "id": "tt1", "name": "Title", "type": "series"
    }))
    .unwrap();
    meta_cached(&client, &meta_url, details);
    let hit = client
        .fetch_meta(base, "series", "kitsu:1", |_| {
            panic!("cache hit normalized")
        })
        .await
        .unwrap();
    let again = client
        .fetch_meta(base, "series", "kitsu:1", |_| {
            panic!("cache hit normalized")
        })
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&hit, &again));
    assert_eq!(hit.imdb_id.as_deref(), Some("tt1"));
    assert_eq!(again.id, "tt1");
}

#[tokio::test(flavor = "current_thread")]
async fn uncached_resources_normalize_off_async_worker_and_join_failures_stay_request_local() {
    use std::cell::Cell;

    thread_local! {
        static ON_ASYNC_WORKER: Cell<bool> = const { Cell::new(false) };
    }
    ON_ASYNC_WORKER.set(true);
    let catalog = r#"{"metas":[{"id":"tt1","name":"Catalog title","type":"movie"}]}"#;
    let meta = r#"{"meta":{"id":"tt1","name":"Metadata title","type":"series"}}"#;
    let server = TestHttpServer::new(
        [catalog, meta, catalog, meta]
            .map(|body| (200, body, None))
            .to_vec(),
    );
    let base = server.url.clone();
    let mut client = AddonResourceClient::new();
    client.client = LazyLock::new(|| crate::providers::provider_http_builder().no_proxy().build());
    let catalog = client
        .fetch_catalog(&base, "movie", "top", &[], |mut item| {
            assert!(!ON_ASYNC_WORKER.get());
            item.title = "Normalized catalog".to_string();
            item
        })
        .await
        .unwrap();
    assert_eq!(catalog.items[0].title, "Normalized catalog");
    let meta = client
        .fetch_meta(&base, "series", "tt1", |mut details| {
            assert!(!ON_ASYNC_WORKER.get());
            details.title = "Normalized metadata".to_string();
            details
        })
        .await
        .unwrap();
    assert_eq!(meta.title, "Normalized metadata");
    let catalog_error = client
        .fetch_catalog(&base, "movie", "panic", &[], |_| {
            panic!("private catalog processing detail")
        })
        .await
        .unwrap_err();
    let meta_error = client
        .fetch_meta(&base, "series", "panic", |_| {
            panic!("private metadata processing detail")
        })
        .await
        .unwrap_err();
    assert_eq!(
        server.finish(),
        [
            "/catalog/movie/top.json",
            "/meta/series/tt1.json",
            "/catalog/movie/panic.json",
            "/meta/series/panic.json",
        ]
    );
    for (resource, type_, error, expected) in [
        (
            "catalog",
            "movie",
            catalog_error,
            "Catalog response processing task failed.",
        ),
        (
            "meta",
            "series",
            meta_error,
            "Metadata response processing task failed.",
        ),
    ] {
        assert_eq!(error, expected);
        let url = build_resource_url(&base, resource, type_, "panic", &[]).unwrap();
        assert_eq!(
            client
                .failure_cache
                .get(&resource_cache_key(resource, &url)),
            Some(error)
        );
    }
    assert!(!client.fetch_failures.cooling_down(&hash_segment(&base)));
}

#[test]
fn build_resource_url_preserves_configured_path_and_query() {
    let url = build_resource_url(
        "https://example.com/addon/v1?token=abc",
        "catalog",
        "movie",
        "top",
        &[extra("search", "dune")],
    )
    .expect("url");

    assert_eq!(
        url,
        "https://example.com/addon/v1/catalog/movie/top/search=dune.json?token=abc"
    );
    assert_eq!(
        crate::providers::addon_manifest::build_manifest_url(
            "https://example.com/addon/v1?token=abc"
        )
        .expect("manifest url"),
        "https://example.com/addon/v1/manifest.json?token=abc"
    );
}

#[test]
fn build_resource_url_encodes_id_and_extras() {
    let url = build_resource_url(
        "https://v3-cinemeta.strem.io",
        "meta",
        "series",
        "tt0944947:1:2",
        &[],
    )
    .expect("url");
    assert_eq!(
        url,
        "https://v3-cinemeta.strem.io/meta/series/tt0944947%3A1%3A2.json"
    );
    let id = "界".repeat(crate::commands::MEDIA_ID_MAX_CHARS);
    assert!(crate::commands::normalize_media_id(&id).is_some());
    let lookup = format!("{id}:{}:{}", u32::MAX, u32::MAX);
    for resource in ["stream", "subtitles"] {
        let url = build_resource_url("https://example.com", resource, "series", &lookup, &[])
            .expect("maximum lookup id");
        assert_eq!(
            url,
            format!(
                "https://example.com/{resource}/series/{}.json",
                encode_uri_component(&lookup)
            )
        );
    }
}

#[test]
fn build_resource_url_encodes_genre_and_skip_catalog_extras() {
    let url = build_resource_url(
        "https://v3-cinemeta.strem.io",
        "catalog",
        "series",
        "top",
        &[extra("genre", "Animation"), extra("skip", "50")],
    )
    .expect("url");
    assert_eq!(
        url,
        "https://v3-cinemeta.strem.io/catalog/series/top/genre=Animation&skip=50.json"
    );
}

#[test]
fn snapshot_rejects_undeclared_search_extra() {
    let snapshot = cinemeta_manifest();
    let extras = [extra("search", "dune")];
    let top = declared_catalog(&snapshot, "movie", "top").unwrap();
    validate_catalog_extras(top, &extras).expect("top allows search");
    let featured = declared_catalog(&snapshot, "movie", "imdbRating").unwrap();
    let error =
        validate_catalog_extras(featured, &extras).expect_err("featured does not declare search");
    assert!(error.contains("does not declare extra search"));
}

#[test]
fn parse_catalog_skips_malformed_siblings() {
    let response: CatalogResponse<'_> = serde_json::from_slice(
        br#"{"metas": [
            {"id": "tt1", "name": "Valid", "type": "movie"},
            {"name": "Missing id"},
            null,
            42,
            false,
            "invalid",
            ["array", "Array row", "radio", null, null, null, null, null, null, null, null, null],
            {"id": "tt2", "name": "Also valid", "type": "series"}
        ]}"#,
    )
    .expect("catalog response");
    let page = parse_catalog_page(response, |item| item, None);
    assert_eq!(page.source_item_count, 8);
    assert_eq!(page.items.len(), 3);
    assert_eq!(page.items[0].id, "tt1");
    assert_eq!(page.items[1].id, "array");
    assert_eq!(page.items[2].id, "tt2");
}

#[tokio::test]
async fn sparse_catalog_near_payload_limit_keeps_late_valid_rows() {
    let valid = r#"{"id":"late","name":"Late valid row","type":"radio"}"#;
    let rejected_rows = (CATALOG_MAX_BYTES - valid.len() - 12) / 2;
    let body = format!(r#"{{"metas":[{}{valid}]}}"#, "0,".repeat(rejected_rows));
    assert!(body.len() <= CATALOG_MAX_BYTES);
    assert!(CATALOG_MAX_BYTES - body.len() < 2);
    let server = TestHttpServer::new(vec![(200, body.leak(), None)]);
    let started = std::time::Instant::now();
    let page = AddonResourceClient::new()
        .fetch_catalog(&server.url, "radio", "live", &[], |item| item)
        .await
        .expect("sparse catalog");
    assert_eq!(page.source_item_count, rejected_rows + 1);
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, "late");
    eprintln!("Sparse catalog fetch and decode: {:?}", started.elapsed());
    assert_eq!(server.finish(), ["/catalog/radio/live.json"]);
}

#[test]
fn catalog_rejects_invalid_json_after_the_accepted_row_limit() {
    let row = r#"{"id":"tt1","name":"Valid","type":"movie"},"#;
    let body = format!(r#"{{"metas":[{}{{"id":]}}"#, row.repeat(MAX_CATALOG_ITEMS));
    assert!(serde_json::from_str::<CatalogResponse<'_>>(&body).is_err());
}

#[test]
fn parse_catalog_normalizes_caps_valid_rows_and_counts_consumed_source_rows() {
    let metas: Vec<_> = (0..=MAX_CATALOG_ITEMS)
        .flat_map(|index| {
            [
                serde_json::json!({"id": "missing-fields"}),
                serde_json::json!({"id": index, "name": index, "type": "movie"}),
            ]
        })
        .collect();
    let bytes = serde_json::to_vec(&serde_json::json!({"metas": metas})).unwrap();
    let page = parse_catalog_page(
        serde_json::from_slice(&bytes).unwrap(),
        |mut item| {
            item.primary_year = Some(2024);
            if item.id == "0" {
                item.title.clear();
            }
            item
        },
        None,
    );
    assert_eq!(page.source_item_count, MAX_CATALOG_ITEMS * 2);
    assert_eq!(page.items.len(), MAX_CATALOG_ITEMS);
    for (index, item) in page.items.iter().enumerate() {
        assert_eq!(item.id, index.to_string());
        assert_eq!(
            item.title,
            if index == 0 {
                String::new()
            } else {
                index.to_string()
            }
        );
        assert_eq!(item.primary_year, Some(2024));
    }
}

#[test]
fn catalog_and_metadata_years_keep_precedence_and_normalized_fallbacks() {
    use serde_json::json;

    for (year, release_info, expected) in [
        (json!(" 2024 "), json!("1999"), Some("2024")),
        (json!(2024), json!("1999"), Some("2024")),
        (json!(" "), json!(" 2023– "), Some("2023–")),
        (json!({}), json!(2022), Some("2022")),
        (json!(null), json!(null), None),
    ] {
        let value = json!({
            "id": "tt1", "name": "Title", "type": "movie",
            "year": year, "releaseInfo": release_info,
        });
        assert_eq!(
            catalog_item(value.clone()).unwrap().year.as_deref(),
            expected
        );
        assert_eq!(parse_meta_item(value).unwrap().year.as_deref(), expected);
    }
}

#[test]
fn resource_item_envelopes_keep_missing_and_invalid_field_behavior() {
    for bytes in [br#"{}"#.as_slice(), br#"{"metas":[],"subtitles":[]}"#] {
        let catalog = parse_catalog_page(
            serde_json::from_slice::<CatalogResponse<'_>>(bytes).unwrap(),
            |item| item,
            None,
        );
        assert_eq!(catalog.source_item_count, 0);
        assert!(catalog.items.is_empty());
        assert!(serde_json::from_slice::<SubtitleResponse>(bytes)
            .unwrap()
            .subtitles
            .is_empty());
    }
    for field in ["metas", "subtitles"] {
        for value in ["null", "{}", "42", "\"invalid\""] {
            let bytes = format!(r#"{{"{field}":{value}}}"#);
            if field == "metas" {
                assert!(serde_json::from_str::<CatalogResponse<'_>>(&bytes).is_err());
            } else {
                assert!(serde_json::from_str::<SubtitleResponse>(&bytes).is_err());
            }
        }
    }
}

#[test]
fn parse_subtitles_skips_malformed_siblings_and_keeps_label_coercions() {
    let response = serde_json::from_slice(
        br#"{"subtitles":[
            {"id":"first","url":"https://subs.test/first.srt","label":{},"title":" ","name":42},
            {"id":42,"url":"https://subs.test/invalid.srt"},
            null,
            42,
            {"url":"http://127.0.0.1/blocked.srt"},
            {"id":"last","url":"https://subs.test/last.srt","label":" Preferred ","title":"Ignored"}
        ]}"#,
    )
    .unwrap();
    let SubtitleResponse { subtitles } = response;
    assert_eq!(subtitles.len(), 2);
    assert_eq!(subtitles[0].id, "first");
    assert_eq!(subtitles[0].label.as_deref(), Some("42"));
    assert_eq!(subtitles[1].id, "last");
    assert_eq!(subtitles[1].label.as_deref(), Some("Preferred"));
}

#[test]
fn subtitle_urls_reject_oversized_values_without_aliasing() {
    for character in ["a", "界"] {
        let base = "https://subs.test/subtitle?signature=";
        let prefix = format!("{base}{}", character.repeat(MAX_STRING_CHARS - base.len()));
        let subtitle = subtitle_item(serde_json::json!({"url": prefix})).unwrap();
        assert_eq!(subtitle.url, prefix);
        for suffix in ["a", "b"] {
            assert!(
                subtitle_item(serde_json::json!({"url": format!("{prefix}{suffix}")})).is_none()
            );
        }
    }
}

#[test]
fn parse_subtitles_caps_first_valid_rows_in_source_order() {
    let subtitles: Vec<_> = (0..=MAX_SUBTITLES_PER_ADDON)
        .flat_map(|index| {
            [
                serde_json::json!({"id": false, "url": "https://subs.test/invalid.srt"}),
                serde_json::json!({"url": "http://127.0.0.1/blocked.srt"}),
                serde_json::json!({
                    "id": format!("sub-{index}"), "url": format!("https://subs.test/{index}.srt")
                }),
            ]
        })
        .collect();
    let bytes = serde_json::to_vec(&serde_json::json!({"subtitles": subtitles})).unwrap();
    let decoded = serde_json::from_slice::<SubtitleResponse>(&bytes)
        .unwrap()
        .subtitles;
    assert_eq!(decoded.len(), MAX_SUBTITLES_PER_ADDON);
    for (index, subtitle) in decoded.iter().enumerate() {
        assert_eq!(subtitle.id, format!("sub-{index}"));
        assert_eq!(subtitle.url, format!("https://subs.test/{index}.srt"));
    }
    let mut broken = bytes;
    broken.truncate(broken.len() - 2);
    broken.extend_from_slice(b",invalid]}");
    assert!(serde_json::from_slice::<SubtitleResponse>(&broken).is_err());
}

#[test]
fn parse_catalog_reads_declared_genres_and_ignores_full_meta_fields() {
    for (label, input, (id, genres)) in [
        (
            "full meta",
            serde_json::json!({
                "id": "tt5607616", "name": "Re:Zero", "type": "series", "poster": "poster",
                "cast": ["Actor One", "Actor Two"],
                "trailers": [{"source": "abc", "type": "Trailer"}],
                "links": [{"name": "share", "url": "https://example.test"}],
                "behaviorHints": {"hasScheduledVideos": true},
                "genre": ["Animation", "Adventure", "Drama"]
            }),
            ("tt5607616", &["Animation", "Adventure", "Drama"][..]),
        ),
        (
            "genre array",
            serde_json::json!({
                "id": "tt5607616", "name": "Re:Zero", "type": "series",
                "genre": ["Animation", "Adventure", "Drama"]
            }),
            ("tt5607616", &["Animation", "Adventure", "Drama"][..]),
        ),
        (
            "genre string",
            serde_json::json!({
                "id": "tt2", "name": "String Genre", "type": "series", "genre": "Animation"
            }),
            ("tt2", &["Animation"][..]),
        ),
    ] {
        let item = catalog_item(input).expect(label);
        assert_eq!(item.id, id, "{label}");
        assert_eq!(item.genres.expect(label), genres, "{label}");
    }
}

#[test]
fn catalog_credit_matches_are_exact_bounded_and_search_only() {
    for (links, query, expected) in [
        (
            serde_json::json!([{"category":"Cast", "name":"Leonardo DiCaprio"}]),
            "leonardo dicaprio",
            true,
        ),
        (
            serde_json::json!([{"category":"Directors", "name":"Chloé Zhao"}]),
            "chloe zhao",
            true,
        ),
        (
            serde_json::json!([null, {"category":"cast", "name":"Tom Hanks"}]),
            "tom hanks",
            true,
        ),
        (
            serde_json::json!([{"category":"Cast", "name":"Tom Hanks Jr."}]),
            "tom hanks",
            false,
        ),
        (
            serde_json::json!([{"category":"Genres", "name":"Tom Hanks"}]),
            "tom hanks",
            false,
        ),
        (
            serde_json::json!([{"name":"Tom Hanks"}]),
            "tom hanks",
            false,
        ),
        (
            serde_json::json!({"category":"Cast", "name":"Tom Hanks"}),
            "tom hanks",
            false,
        ),
    ] {
        let bytes = serde_json::to_vec(&serde_json::json!({"metas":[{"id":"tt1", "type":"movie", "name":"Film", "links":links}]})).unwrap();
        for search in [None, Some(query)] {
            let page =
                parse_catalog_page(serde_json::from_slice(&bytes).unwrap(), |item| item, search);
            assert_eq!(page.items.len(), 1);
            assert_eq!(
                page.items[0].matches_search_credit,
                search.is_some() && expected,
                "{links}"
            );
        }
    }
    let mut links = vec![serde_json::json!({}); MAX_SEARCH_CREDIT_LINKS];
    links.push(serde_json::json!({"category":"Cast", "name":"Tom Hanks"}));
    let raw = serde_json::value::to_raw_value(&links).unwrap();
    assert!(!catalog_matches_search_credit(Some(&raw), "tom hanks"));
}

#[test]
fn parse_meta_skips_malformed_episode_siblings() {
    let details = parse_meta_item(serde_json::json!({
        "id": "tt1",
        "name": "Show",
        "type": "series",
        "videos": [
            {"id": "tt1:1:1", "name": "Pilot", "season": 1, "episode": 1},
            null, 42, [], {"id": false}, {"id": " "},
            {"name": "missing-id"},
            {"id": "tt1:1:2", "title": "Next", "season": 1, "number": 2}
        ]
    }))
    .expect("meta");
    let episodes = details.episodes.expect("episodes");
    assert_eq!(episodes.len(), 2);
    assert_eq!(episodes[1].episode, 2);
    for videos in serde_json::json!([null, 42, {}, "bad", []])
        .as_array()
        .unwrap()
    {
        let details = parse_meta_item(serde_json::json!({
            "id": "tt1", "name": "Show", "type": "series", "videos": videos
        }))
        .unwrap();
        assert!(details.episodes.is_none());
        assert!(details.seasons.is_none());
    }
}

#[test]
fn unused_episode_and_credit_fields_do_not_discard_valid_metadata() {
    let raw = RawValue::from_string(
        r#"{
            "id":"tt1","name":"Show","type":"series",
            "videos":[{
                "id":"tt1:1:1","name":false,"title":"Pilot","season":"1","number":"2",
                "ep\u0069sode":3,"episode":4,"overview":"Synopsis",
                "addonExtension":{"overflow":1e999,"rows":[{},null,42]}
            },{"id":"tt1:1:5","season":1,"episode":5,"number":99}]
        }"#
        .into(),
    )
    .unwrap();
    let details = super::parse_meta_item(&raw).unwrap();
    let episodes = details.episodes.unwrap();
    assert_eq!(episodes.len(), 2);
    let episode = &episodes[0];
    assert_eq!(episode.title.as_deref(), Some("Pilot"));
    assert_eq!((episode.season, episode.episode), (1, 4));
    assert_eq!(episode.overview.as_deref(), Some("Synopsis"));
    assert_eq!(episodes[1].episode, 5);

    for (category, expected) in [("Cast", true), ("Genres", false)] {
        let links = RawValue::from_string(format!(
            r#"[{{"category":"Cast","category":"{category}","name":"Tom Hanks","unused":1e999}}]"#
        ))
        .unwrap();
        assert_eq!(
            catalog_matches_search_credit(Some(&links), "tom hanks"),
            expected
        );
    }
}

#[test]
fn meta_decode_caps_valid_episodes_before_sorting_and_rejects_invalid_tail_json() {
    let videos: Vec<_> = (0..=MAX_EPISODES)
        .flat_map(|index| {
            [
                serde_json::json!({"id": false}),
                serde_json::json!({
                    "id": index, "season": if index == MAX_EPISODES { 0 } else { 1 },
                    "episode": MAX_EPISODES - index
                }),
            ]
        })
        .collect();
    let bytes = serde_json::to_vec(&serde_json::json!({
        "meta": {"id": "tt1", "name": "Show", "type": "series", "videos": videos}
    }))
    .unwrap();
    let response: MetaResponse<'_> = serde_json::from_slice(&bytes).unwrap();
    let details = response.meta.and_then(super::parse_meta_item).unwrap();
    let episodes = details.episodes.unwrap();
    assert_eq!(episodes.len(), MAX_EPISODES);
    assert_eq!(episodes.first().unwrap().id, (MAX_EPISODES - 1).to_string());
    assert_eq!(episodes.last().unwrap().id, "0");
    let seasons = details.seasons.unwrap();
    assert_eq!(seasons.len(), 1);
    assert_eq!(
        (seasons[0].number, seasons[0].episode_count),
        (1, MAX_EPISODES)
    );
    let invalid = String::from_utf8(bytes)
        .unwrap()
        .replace(&format!(r#""id":{MAX_EPISODES}"#), r#""id":"#);
    assert!(serde_json::from_str::<MetaResponse<'_>>(&invalid).is_err());
}

#[test]
fn meta_genres_prefer_direct_fields_and_fall_back_to_link_names() {
    let mut value = serde_json::json!({
        "id": "tt1", "name": "Title", "type": "movie", "runtime": 142,
        "genre": ["Action"],
        "links": [
            {"name": "Drama", "category": "Genres"},
            {"name": "Ignored", "category": "imdb"}
        ]
    });
    let direct = parse_meta_item(value.clone()).unwrap();
    assert_eq!(direct.runtime.as_deref(), Some("142"));
    assert_eq!(direct.genres.unwrap(), ["Action"]);
    value.as_object_mut().unwrap().remove("genre");
    let fallback = parse_meta_item(value).unwrap();
    assert_eq!(fallback.genres.unwrap(), ["Drama"]);
}

#[test]
fn meta_parses_country_and_awards_without_coercing_scalars() {
    // Live-shaped Cinemeta payload: string country/awards.
    let details = parse_meta_item(serde_json::json!({
        "id": "tt2560140", "name": "Show", "type": "series",
        "country": "Japan",
        "awards": "42 wins & 88 nominations total"
    }))
    .expect("meta");
    assert_eq!(details.country.as_deref(), Some("Japan"));
    assert_eq!(
        details.awards.as_deref(),
        Some("42 wins & 88 nominations total")
    );
    // `is_anime` is derived by normalization, never by addon input.
    assert!(!details.is_anime);
    assert_eq!(
        serde_json::to_value(&details).unwrap()["isAnime"],
        serde_json::json!(false)
    );

    // Non-string scalars/objects drop instead of stringifying into the hero.
    for value in [
        serde_json::json!(42),
        serde_json::json!(true),
        serde_json::json!({"name": "Japan"}),
        serde_json::json!(["Japan"]),
    ] {
        let details = parse_meta_item(serde_json::json!({
            "id": "tt1", "name": "Show", "type": "series",
            "country": value, "awards": value
        }))
        .unwrap();
        assert_eq!(details.country, None, "{value}");
        assert_eq!(details.awards, None, "{value}");
    }

    // Absent fields omit their keys rather than serializing null.
    let absent = parse_meta_item(serde_json::json!({
        "id": "tt1", "name": "Show", "type": "movie"
    }))
    .unwrap();
    assert!(absent.country.is_none());
    assert!(absent.awards.is_none());
    let wire = serde_json::to_value(&absent).unwrap();
    for key in ["country", "awards"] {
        assert!(wire.get(key).is_none(), "{key} must be omitted");
    }

    // Lite and full shapes carry identical origin/award fields.
    let lite = meta_for_shape(&details, false);
    let full = meta_for_shape(&details, true);
    assert_eq!(lite.country, full.country);
    assert_eq!(lite.awards, full.awards);
    assert_eq!(lite.is_anime, full.is_anime);
}

#[test]
fn parse_meta_orders_episodes_by_season_episode_with_stable_duplicates() {
    let details = parse_meta_item(serde_json::json!({
        "id": "tt1",
        "name": "Show",
        "type": "series",
        "videos": [
            {"id": "tt1:2:1", "season": 2, "episode": 1},
            {"id": "tt1:1:3", "season": 1, "episode": 3},
            {"name": "missing-id", "season": 0, "episode": 1},
            {"id": "tt1:0:2", "season": 0, "episode": 2},
            {"id": "tt1:1:1", "season": 1, "episode": 1},
            {"id": "tt1:0:1", "season": 0, "episode": 1},
            {"id": "tt1:1:1-alt", "season": 1, "episode": 1}
        ]
    }))
    .expect("meta");

    // Sorted once natively — specials (season 0) lead, malformed siblings
    // drop, and the stable sort keeps addon order for duplicate coordinates.
    let episodes = details.episodes.expect("episodes");
    let ids: Vec<&str> = episodes.iter().map(|episode| episode.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "tt1:0:1",
            "tt1:0:2",
            "tt1:1:1",
            "tt1:1:1-alt",
            "tt1:1:3",
            "tt1:2:1"
        ]
    );

    // The season summary mirrors those contiguous sorted runs.
    let seasons = details.seasons.expect("seasons");
    assert_eq!(
        seasons
            .iter()
            .map(|season| (season.number, season.start_index, season.episode_count))
            .collect::<Vec<_>>(),
        [(0, 0, 2), (1, 2, 3), (2, 5, 1)]
    );
}

#[test]
fn meta_card_shape_drops_episodes_and_seasons_only() {
    let details = parse_meta_item(serde_json::json!({
        "id": "tt1",
        "name": "Show",
        "type": "series",
        "description": "A show",
        "runtime": "45 min",
        "country": "United States",
        "videos": [
            {"id": "tt1:1:1", "season": 1, "episode": 1},
            {"id": "tt1:1:2", "season": 1, "episode": 2}
        ]
    }))
    .expect("meta");
    let lite = meta_for_shape(&details, false);
    let full = meta_for_shape(&details, true);
    assert!(lite.episodes.is_none());
    assert!(lite.seasons.is_none());
    assert_eq!(full.episodes.as_ref().map(Vec::len), Some(2));
    // The parse-derived season summary rides the full shape only.
    assert_eq!(
        serde_json::to_value(&full.seasons).expect("serialize seasons"),
        serde_json::json!([{ "number": 1, "startIndex": 0, "episodeCount": 2 }])
    );

    // Card shaping drops episodes, keeping all other fields.
    let lite_json = serde_json::to_value(&lite).expect("serialize lite");
    let mut full_json = serde_json::to_value(&full).expect("serialize full");
    let full_object = full_json.as_object_mut().unwrap();
    full_object.remove("episodes");
    full_object.remove("seasons");
    assert_eq!(lite_json, full_json);
}

#[test]
fn meta_card_prefers_full_trailers_and_keeps_provider_order_for_ties() {
    let details = parse_meta_item(serde_json::json!({
        "id": "tt1", "name": "The Clip", "type": "movie",
        "trailerStreams": [
            {"ytId": "00000000001", "title": "Official teaser trailer"},
            {"ytId": "00000000002", "title": "The Clip"},
            {"ytId": "00000000003", "title": "Trailer 2"},
            {"ytId": "00000000004", "title": "Official Trailer [HD]"},
            {"ytId": "00000000005", "title": "Official trailer 2"},
            {"ytId": "00000000006", "title": "Behind-the-scenes featurette"},
            {"ytId": "00000000007"},
            {"ytId": "00000000008", "title": "Official Concept Trailer"}
        ]
    }))
    .expect("meta");
    let order = |include_episodes| {
        meta_for_shape(&details, include_episodes)
            .trailers
            .expect("trailers")
            .into_iter()
            .map(|trailer| trailer.id)
            .collect::<Vec<_>>()
    };
    let ids = |indices: [u8; 8]| indices.map(|index| format!("{index:011}"));
    assert_eq!(order(false), ids([4, 5, 3, 2, 7, 1, 6, 8]));
    assert_eq!(order(true), ids([1, 2, 3, 4, 5, 6, 7, 8]));
}

#[test]
fn episode_numbers_reject_u32_overflow_instead_of_wrapping() {
    // 2^32+1 would wrap to 1 under a plain `as u32`, aliasing episodes.
    let details = parse_meta_item(serde_json::json!({
        "id": "tt1",
        "name": "Show",
        "type": "series",
        "videos": [
            {"id": "tt1:1:1", "season": 4294967297u64, "episode": 4294967301u64}
        ]
    }))
    .expect("meta");
    let episode = &details.episodes.expect("episodes")[0];
    assert_eq!(episode.season, 0);
    assert_eq!(episode.episode, 0);
}

#[test]
fn catalog_images_degrade_to_none_instead_of_dropping_rows() {
    let item = catalog_item(serde_json::json!({
            "id": "tt1",
            "name": "Gated",
            "type": "movie",
            "poster": "file:///etc/passwd",
            "background": "http://127.0.0.1:11470/backdrop.jpg",
            "logo": "https://cdn.test/logo.png"
    }))
    .expect("row survives gated images");
    assert_eq!(item.poster, None);
    assert_eq!(item.backdrop, None);
    assert_eq!(item.logo.as_deref(), Some("https://cdn.test/logo.png"));
}

#[test]
fn meta_images_and_thumbnails_are_fetch_gated() {
    let details = parse_meta_item(serde_json::json!({
        "id": "tt1",
        "name": "Gated",
        "type": "series",
        "poster": "javascript:alert(1)",
        "background": "https://cdn.test/backdrop.jpg",
        "videos": [
            {"id": "tt1:1:1", "season": 1, "episode": 1, "thumbnail": "data:text/html,evil"}
        ]
    }))
    .expect("meta");
    assert_eq!(details.poster, None);
    assert_eq!(
        details.backdrop.as_deref(),
        Some("https://cdn.test/backdrop.jpg")
    );
    assert_eq!(details.episodes.expect("episodes")[0].thumbnail, None);
}

#[test]
fn artwork_urls_bound_raw_and_canonical_values_without_truncation() {
    let base = "https://cdn.test/image?signature=";
    let prefix = format!("{base}{}", "a".repeat(MAX_STRING_CHARS - base.len()));
    for (url, accepted) in [
        (prefix.clone(), true),
        (format!("{prefix}a"), true),
        (format!("{prefix}'"), false),
        (format!(" {prefix}"), false),
        (
            format!(
                "{base}{}",
                "a".repeat(MAX_SERIALIZED_IMAGE_URL_CHARS - base.len())
            ),
            true,
        ),
        (
            format!(
                "{base}{}",
                "a".repeat(MAX_SERIALIZED_IMAGE_URL_CHARS - base.len() + 1)
            ),
            false,
        ),
    ] {
        let expected = accepted.then_some(url.as_str());
        let item = catalog_item(serde_json::json!({
            "id": "tt1", "name": "Title", "type": "movie",
            "poster": url, "background": url, "logo": url
        }))
        .unwrap();
        assert_eq!(item.poster.as_deref(), expected);
        assert_eq!(item.backdrop.as_deref(), expected);
        assert_eq!(item.logo.as_deref(), expected);
        let details = parse_meta_item(serde_json::json!({
            "id": "tt1", "name": "Title", "type": "series",
            "poster": url, "background": url, "logo": url,
            "videos": [{"id": "tt1:1:1", "season": 1, "episode": 1, "thumbnail": url}]
        }))
        .unwrap();
        assert_eq!(details.poster.as_deref(), expected);
        assert_eq!(details.backdrop.as_deref(), expected);
        assert_eq!(details.logo.as_deref(), expected);
        assert_eq!(details.episodes.unwrap()[0].thumbnail.as_deref(), expected);
    }
}

#[test]
fn trailer_source_rejects_non_youtube_tokens() {
    let valid = parse_trailers(
        Some(&serde_json::json!([
            {"source": "dQw4w9WgXcQ", "type": "Trailer"}
        ])),
        None,
    )
    .expect("valid trailer list");
    assert_eq!(valid.len(), 1);
    assert_eq!(valid[0].id, "dQw4w9WgXcQ");
    // Query-smuggling, overlong, short, and non-token values drop the
    // row instead of interpolating attacker bytes into the embed URL.
    for source in [
        "abc&list=evil",
        "dQw4w9WgXcQextra",
        "short",
        "not a token!!",
        "",
    ] {
        assert!(
            parse_trailers(
                Some(&serde_json::json!([
                    {"source": source, "type": "Trailer"}
                ])),
                Some(&serde_json::json!([{"ytId": source, "title": "Trailer"}])),
            )
            .is_none(),
            "{source} must be rejected"
        );
    }
}

#[test]
fn trailers_merge_names_in_source_order_and_keep_unique_bounded_ids() {
    let trailers = parse_trailers(
        Some(&serde_json::json!([
            {"source": "dQw4w9WgXcQ", "type": "Trailer"},
            {"source": "dQw4w9WgXcQ", "type": "Trailer"},
            {"source": "abcdefghijk", "type": "Trailer"},
            {"source": "xxxxxxxxxxx", "type": "Clip"}
        ])),
        Some(&serde_json::json!([
            {"ytId": "abcdefghijk", "title": " \t Official  trailer \n"},
            {"ytId": "dQw4w9WgXcQ", "title": "   "},
            {"ytId": "dQw4w9WgXcQ", "title": "Teaser"},
            {"ytId": "12345678901", "title": "n".repeat(200)},
            {"ytId": "12345678901", "title": "Duplicate"}
        ])),
    )
    .unwrap();
    assert_eq!(trailers.len(), 3);
    assert_eq!(trailers[0].id, "dQw4w9WgXcQ");
    assert_eq!(trailers[0].name.as_deref(), Some("Teaser"));
    assert_eq!(trailers[1].name.as_deref(), Some("Official trailer"));
    assert_eq!(trailers[2].name.as_ref().unwrap().chars().count(), 80);
    let streams = serde_json::json!((0..40)
        .map(|index| serde_json::json!({"ytId": format!("{index:011}"), "title": "Trailer"}))
        .collect::<Vec<_>>());
    let bounded = parse_trailers(None, Some(&streams)).unwrap();
    assert_eq!(bounded.len(), MAX_TRAILERS);
    assert_eq!(bounded.last().unwrap().id, "00000000031");
}

#[test]
fn resource_cache_key_is_stable_distinct_and_credential_free() {
    let key_a = resource_cache_key("meta", "https://user:pass@addon.test/meta/series/tt1.json");
    let key_b = resource_cache_key("meta", "https://addon.test/meta/series/tt1.json");
    let key_c = resource_cache_key("meta", "https://addon.test/meta/series/tt2.json");

    assert_eq!(
        key_a,
        resource_cache_key("meta", "https://user:pass@addon.test/meta/series/tt1.json"),
        "same request must key identically"
    );
    assert_ne!(key_b, key_c, "distinct urls must not alias");
    // The URL can carry credentials — keys must keep only a hash segment.
    assert!(!key_a.contains("addon.test"));
    assert!(!key_a.contains("pass"));
    assert!(!key_a.contains("https"));
}

#[test]
fn subtitle_item_rejects_private_targets_and_userinfo() {
    // Plain public subtitle URLs pass, but mpv-fetchable targets aiming at
    // loopback, LAN, metadata IPs, non-http schemes, or embedded
    // credentials are dropped at parse time.
    for url in [
        "https://subs.test/en.srt",
        "https://[2606:4700:4700::1111]/en.srt",
    ] {
        assert!(subtitle_item(serde_json::json!({"id": "en", "url": url})).is_some());
    }
    for blocked in [
        "http://127.0.0.1:11470/subs/en.srt",
        "http://169.254.169.254/latest/meta-data",
        "http://192.168.1.1/subs/en.srt",
        "http://[::1]/subs/en.srt",
        "http://[::ffff:127.0.0.1]/subs/en.srt",
        "http://[fc00::1]/subs/en.srt",
        "file:///etc/passwd",
        "https://user:pass@subs.test/en.srt",
    ] {
        assert!(
            subtitle_item(serde_json::json!({"id": "x", "url": blocked})).is_none(),
            "{blocked} must be rejected"
        );
    }
}

#[test]
fn catalog_routing_requires_search_and_required_extras_but_not_advisory_extras() {
    let snapshot = parse_addon_manifest(
        br#"{
            "name": "Catalogs only",
            "catalogs": [
                {"type": "movie", "id": "top", "extra": [{"name": "genre"}]},
                {"type": "movie", "id": "gated", "extra": [{"name": "genre", "isRequired": true}]}
            ]
        }"#,
    )
    .expect("snapshot");
    assert!(snapshot_is_classified(&snapshot));
    for (media_type, catalog, extras, allowed) in [
        ("movie", "top", vec![], true),
        ("series", "top", vec![], false),
        ("movie", "TOP", vec![extra("genre", "Action")], true),
        (
            "movie",
            "top",
            vec![extra("genre", "Action"), extra("skip", "50")],
            true,
        ),
        ("movie", "top", vec![extra("year", "2024")], true),
        ("movie", "top", vec![extra("search", "dune")], false),
        ("movie", "gated", vec![], false),
        ("movie", "gated", vec![extra("genre", "Action")], true),
    ] {
        assert_eq!(
            declared_catalog(&snapshot, media_type, catalog)
                .is_some_and(|catalog| validate_catalog_extras(catalog, &extras).is_ok()),
            allowed,
            "{media_type}/{catalog} {extras:?}"
        );
    }
}

#[test]
fn transport_failures_cool_down_and_clear_recovers() {
    let client = AddonResourceClient::new();
    let addon_key = hash_segment("https://dead-addon.test");

    assert!(!client.fetch_failures.cooling_down(&addon_key));
    client
        .fetch_failures
        .note(&addon_key, &client.generation, 0);
    assert!(client.fetch_failures.cooling_down(&addon_key));
    assert!(client.meta_is_recent_straggler("https://dead-addon.test", "movie", "tt1"));

    // A record written under a superseded generation is dropped: a fetch
    // that outlived a clear_cache must not reinstall the wiped cooldown.
    client.clear_cache();
    assert!(!client.fetch_failures.cooling_down(&addon_key));
    assert!(!client.meta_is_recent_straggler("https://dead-addon.test", "movie", "tt1"));
    client
        .fetch_failures
        .note(&addon_key, &client.generation, 0);
    assert!(!client.fetch_failures.cooling_down(&addon_key));
    client
        .fetch_failures
        .note(&addon_key, &client.generation, 1);
    assert!(client.fetch_failures.cooling_down(&addon_key));
}

#[test]
fn deterministic_failures_negative_cache_until_clear() {
    let client = AddonResourceClient::new();
    let base = "https://slow-addon.test";
    client.note_meta_straggler(base, "movie", "tt1", client.cache_generation());
    assert!(client.meta_is_recent_straggler(base, "movie", "tt1"));
    assert!(!client.meta_is_recent_straggler(base, "movie", "tt2"));
    client.fetch_contract().cache_failure("meta:x", "boom", 0);
    assert_eq!(client.failure_cache.get("meta:x").as_deref(), Some("boom"));

    // Same generation guard as the value caches: a clear_cache mid-fetch
    // revokes the negative-cache write too.
    client.clear_cache();
    assert!(!client.meta_is_recent_straggler(base, "movie", "tt1"));
    client.note_meta_straggler(base, "movie", "tt1", 0);
    assert!(!client.meta_is_recent_straggler(base, "movie", "tt1"));
    assert_eq!(client.failure_cache.get("meta:x"), None);
    client.fetch_contract().cache_failure("meta:x", "boom", 0);
    assert_eq!(client.failure_cache.get("meta:x"), None);
}

struct SubtitleDiskTest(TempPath);

impl SubtitleDiskTest {
    fn new() -> Self {
        Self(TempPath::dir("subtitles"))
    }

    fn client(&self) -> AddonResourceClient {
        let mut client = AddonResourceClient::with_subtitle_cache_dir(Some(self.0.to_path_buf()));
        client.client =
            LazyLock::new(|| crate::providers::provider_http_builder().no_proxy().build());
        client
    }

    async fn fetch(&self, base: &str, type_: &str, id: &str) -> Arc<[AddonSubtitle]> {
        self.client()
            .fetch_subtitles(base, type_, id)
            .await
            .unwrap()
    }

    fn file(&self, base: &str, type_: &str, id: &str) -> PathBuf {
        let url = build_resource_url(base, "subtitles", type_, id, &[]).unwrap();
        self.0.join("subtitles-v1").join(format!(
            "{}.json",
            hash_segment(&resource_cache_key("subtitles", &url))
        ))
    }
}

const DISK_SUBTITLE_RESPONSE: &str =
    r#"{"subtitles":[{"id":"en","url":"https://subs.test/en.srt?token=signed","lang":"eng"}]}"#;

#[tokio::test]
async fn subtitle_disk_cache_reuses_positive_response_after_restart_without_rewriting_expiration() {
    let disk = SubtitleDiskTest::new();
    let baseline = TestHttpServer::new(vec![(200, DISK_SUBTITLE_RESPONSE, None); 2]);
    for _ in 0..2 {
        let mut client = disk.client();
        client.subtitle_disk_dir = None;
        client
            .fetch_subtitles(&baseline.url, "series", "tt1:1:2")
            .await
            .unwrap();
    }
    assert_eq!(baseline.finish().len(), 2, "memory-only clients each fetch");
    let server = TestHttpServer::new(vec![(200, DISK_SUBTITLE_RESPONSE, None)]);
    let first = disk.fetch(&server.url, "series", "tt1:1:2").await;
    let path = disk.file(&server.url, "series", "tt1:1:2");
    let original = std::fs::read(&path).unwrap();
    let restarted = disk.client();
    let disk_hit = restarted
        .fetch_subtitles(&server.url, "series", "tt1:1:2")
        .await
        .unwrap();
    assert_eq!(disk_hit, first);
    for _ in 0..2 {
        let memory_hit = restarted
            .fetch_subtitles(&server.url, "series", "tt1:1:2")
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&memory_hit, &disk_hit));
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        restarted
            .fetch_subtitles(&server.url, "series", "tt1:1:2")
            .await
            .unwrap(),
        first,
        "a validated disk hit must be reused in memory"
    );
    assert_eq!(server.finish(), ["/subtitles/series/tt1%3A1%3A2.json"]);
}

#[tokio::test]
async fn subtitle_disk_cache_isolates_configured_source_type_and_episode() {
    let disk = SubtitleDiskTest::new();
    let server = TestHttpServer::new(vec![(200, DISK_SUBTITLE_RESPONSE, None); 4]);
    let configured = format!("{}?lang=fra&hash=different", server.url);
    for (base, type_, id) in [
        (server.url.as_str(), "series", "tt1:1:2"),
        (configured.as_str(), "series", "tt1:1:2"),
        (server.url.as_str(), "movie", "tt1:1:2"),
        (server.url.as_str(), "series", "tt1:1:3"),
    ] {
        for _ in 0..2 {
            assert_eq!(disk.fetch(base, type_, id).await.len(), 1);
        }
    }
    assert_eq!(
        server.finish(),
        [
            "/subtitles/series/tt1%3A1%3A2.json",
            "/subtitles/series/tt1%3A1%3A2.json?lang=fra&hash=different",
            "/subtitles/movie/tt1%3A1%3A2.json",
            "/subtitles/series/tt1%3A1%3A3.json",
        ]
    );
}

#[tokio::test]
async fn subtitle_disk_hits_do_not_extend_signed_url_lifetime_in_memory() {
    let disk = SubtitleDiskTest::new();
    let fresh = r#"{"subtitles":[{"id":"en","url":"https://subs.test/en.srt?token=fresh"}]}"#;
    let server = TestHttpServer::new(vec![
        (200, DISK_SUBTITLE_RESPONSE, None),
        (200, fresh, None),
    ]);
    disk.fetch(&server.url, "movie", "tt1").await;
    let path = disk.file(&server.url, "movie", "tt1");
    let bytes = std::fs::read(&path).unwrap();
    let mut entry: DiskEnvelope = serde_json::from_slice(&bytes).unwrap();
    entry.expires_at = SystemTime::now() + Duration::from_millis(500);
    std::fs::write(&path, serde_json::to_vec(&entry).unwrap()).unwrap();
    let restarted = disk.client();
    assert!(restarted
        .fetch_subtitles(&server.url, "movie", "tt1")
        .await
        .unwrap()[0]
        .url
        .ends_with("token=signed"));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(restarted
        .fetch_subtitles(&server.url, "movie", "tt1")
        .await
        .unwrap()[0]
        .url
        .ends_with("token=fresh"));
    assert_eq!(server.finish().len(), 2);
}

#[tokio::test]
async fn subtitle_disk_corruption_oversize_and_unsafe_urls_fall_back_to_http() {
    let disk = SubtitleDiskTest::new();
    let server = TestHttpServer::new(vec![(200, DISK_SUBTITLE_RESPONSE, None); 5]);
    disk.fetch(&server.url, "movie", "tt1").await;
    let path = disk.file(&server.url, "movie", "tt1");
    let unsafe_entry = serde_json::to_vec(&DiskEnvelope {
        key: None,
        expires_at: SystemTime::now() + RESOURCE_CACHE_TTL,
        response: serde_json::from_str(
            r#"{"subtitles":[{"id":"en","url":"http://127.0.0.1/private"}]}"#,
        )
        .unwrap(),
    })
    .unwrap();
    let future_entry = serde_json::to_vec(&DiskEnvelope {
        key: None,
        expires_at: SystemTime::now() + RESOURCE_CACHE_TTL * 2,
        response: serde_json::from_str(DISK_SUBTITLE_RESPONSE).unwrap(),
    })
    .unwrap();
    for bytes in [
        b"broken json".to_vec(),
        vec![b' '; SUBTITLE_DISK_MAX_BYTES + 1],
        unsafe_entry,
        future_entry,
    ] {
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            disk.fetch(&server.url, "movie", "tt1").await[0].url,
            "https://subs.test/en.srt?token=signed"
        );
    }
    assert_eq!(server.finish().len(), 5);
}

#[tokio::test]
async fn subtitle_disk_cache_does_not_persist_empty_or_failed_responses_and_write_errors_are_optional(
) {
    let disk = SubtitleDiskTest::new();
    let server = TestHttpServer::new(vec![
        (200, r#"{"subtitles":[]}"#, None),
        (404, "{}", None),
        (200, "broken json", None),
        (200, DISK_SUBTITLE_RESPONSE, None),
        (200, DISK_SUBTITLE_RESPONSE, None),
    ]);
    for attempt in 0..3 {
        let result = disk
            .client()
            .fetch_subtitles(&server.url, "movie", "tt1")
            .await;
        if attempt == 0 {
            assert!(result.unwrap().is_empty());
        } else {
            assert!(result.is_err());
        }
        assert!(!disk.file(&server.url, "movie", "tt1").exists());
    }
    let blocked = disk.0.join("blocked");
    std::fs::write(&blocked, "not a directory").unwrap();
    for _ in 0..2 {
        let mut client = disk.client();
        client.subtitle_disk_dir = Some(blocked.join("subtitles-v1"));
        assert_eq!(
            client
                .fetch_subtitles(&server.url, "movie", "tt1")
                .await
                .unwrap()
                .len(),
            1
        );
    }
    assert_eq!(server.finish().len(), 5);
}

#[tokio::test]
async fn subtitle_disk_cache_bounds_files_under_concurrent_writers() {
    use futures_util::StreamExt;

    let disk = SubtitleDiskTest::new();
    let count = SUBTITLE_CACHE_MAX_ENTRIES + 4;
    let server = TestHttpServer::new(vec![(200, DISK_SUBTITLE_RESPONSE, None); count]);
    let client = disk.client();
    futures_util::stream::iter(0..count)
        .map(|index| {
            let client = &client;
            let base = &server.url;
            async move {
                client
                    .fetch_subtitles(base, "movie", &format!("tt{index}"))
                    .await
                    .unwrap()
            }
        })
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
    let files: Vec<_> = std::fs::read_dir(disk.0.join("subtitles-v1"))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(files.len(), SUBTITLE_CACHE_MAX_ENTRIES);
    assert!(files
        .iter()
        .all(|file| file.metadata().unwrap().len() <= SUBTITLE_DISK_MAX_BYTES as u64));
    assert_eq!(server.finish().len(), count);
}
