use super::*;
use crate::test_helpers::{TempPath, TestHttpServer};

const TVMAZE_SHOW: &str = r#"{"id":82,"name":"Game of Thrones","type":"Scripted","status":"Ended","runtime":60,"averageRuntime":61,"network":{"name":"HBO","country":{"timezone":"America/New_York"}},"webChannel":null,"schedule":{"days":["Sunday"],"time":"21:00"}}"#;
const TVMAZE_CAST: &str = r#"[
    {"person":{"name":"Peter Dinklage","image":{"medium":"https://static.tvmaze.com/p.jpg"}},"character":{"name":"Tyrion Lannister"}},
    {"person":{"name":"No Image","image":{"medium":"javascript:alert(1)"}},"character":{"name":"X"}},
    {"person":{"name":42},"character":{}},
    "wrong-type-row"
]"#;
const ANILIST_MEDIA: &str = r#"{"data":{"Media":{"id":16498,"idMal":16498,"status":"RELEASING","format":"TV","duration":24,"studios":{"nodes":[{"name":"Wit Studio"},{"name":"MAP"},{"name":"x"},{"name":"y"}]},"characters":{"edges":[
        {"role":"MAIN","node":{"name":{"full":"Eren Yeager"},"image":{"large":"https://img.co/e.jpg"}},"voiceActors":[{"name":{"full":"Yuki Kaji"}}]},
        {"role":"SUPPORTING","node":{"name":{"full":"Mikasa"},"image":{}},"voiceActors":[]},
        {"role":"BACKGROUND","node":{"name":{"full":"Drop me"},"image":{}},"voiceActors":[]}
    ]},"nextAiringEpisode":{"episode":7,"airingAt":1900000000},"externalLinks":[
        {"site":"Crunchyroll","url":"http://crunchyroll.com/series/1","type":"STREAMING","isDisabled":false},
        {"site":"crunchyroll","url":"https://dup.co/x","type":"STREAMING","isDisabled":false},
        {"site":"Bad","url":"javascript:alert(1)","type":"STREAMING","isDisabled":false}
    ]}}}"#;

#[tokio::test]
async fn tvmaze_lookup_and_cast_cache_separately_with_sibling_isolation() {
    let server = TestHttpServer::new(vec![(200, TVMAZE_SHOW, None), (200, TVMAZE_CAST, None)]);
    let mut client = EnrichmentClient::new(None);
    client.set_base_url(Source::Tvmaze, server.url.clone());
    for _ in 0..2 {
        let credits = get_title_credits(&client, "series", "tt0944947", None)
            .await
            .unwrap();
        assert_eq!(credits.source, Some("tvmaze"));
        // Malformed siblings dropped; valid rows and unsafe image handled.
        assert_eq!(credits.people.len(), 2);
        assert_eq!(credits.people[0].name, "Peter Dinklage");
        assert_eq!(credits.people[0].role, "Cast");
        assert_eq!(
            credits.people[0].character.as_deref(),
            Some("Tyrion Lannister")
        );
        assert!(credits.people[0].image_url.is_some());
        assert!(credits.people[1].image_url.is_none());
    }
    // Cached: no extra HTTP on repeat (lookup+cast = 2 requests total).
    assert_eq!(
        server.finish(),
        ["/lookup/shows?imdb=tt0944947", "/shows/82/cast"]
    );
}

#[tokio::test]
async fn tvmaze_lookup_miss_is_empty_and_server_error_is_err() {
    for (status, body, expect_err) in [
        (404, "{}", false),
        (503, "{}", true),
        (200, r#"{"id":0}"#, true),
        (200, r#"{"id":"82"}"#, true),
    ] {
        let server = TestHttpServer::new(vec![(status, body, None)]);
        let mut client = EnrichmentClient::new(None);
        client.set_base_url(Source::Tvmaze, server.url.clone());
        let result = get_title_credits(&client, "series", "tt0944947", None).await;
        assert_eq!(result.is_err(), expect_err, "{status}");
        if !expect_err {
            assert_eq!(result.unwrap(), TitleCredits::default());
        }
        assert_eq!(server.finish().len(), 1);
    }
    // A valid show without cast has no credits to display.
    let server = TestHttpServer::new(vec![(200, TVMAZE_SHOW, None), (404, "{}", None)]);
    let mut client = EnrichmentClient::new(None);
    client.set_base_url(Source::Tvmaze, server.url.clone());
    let credits = get_title_credits(&client, "series", "tt0944947", None)
        .await
        .unwrap();
    assert_eq!(credits, TitleCredits::default());
}

#[tokio::test]
async fn tvmaze_oversized_cast_keeps_people_and_caches_compacted() {
    // Unpaged cast above the 256 KiB cache bound (long-running shows).
    let row = r#"{"person":{"name":"Dan Castellaneta","image":{"medium":"https://static.tvmaze.com/d.jpg"},"bio":"PADDING"},"character":{"name":"Homer Simpson"}}"#
        .replace("PADDING", &"x".repeat(400));
    let cast: &'static str =
        Box::leak(format!("[{}]", vec![row; 1_000].join(",")).into_boxed_str());
    assert!(cast.len() > 256 * 1024);
    let dir = TempPath::dir("credits");
    let server = TestHttpServer::new(vec![(200, TVMAZE_SHOW, None), (200, cast, None)]);
    let mut client = EnrichmentClient::new(Some(dir.to_path_buf()));
    client.set_base_url(Source::Tvmaze, server.url.clone());
    let credits = get_title_credits(&client, "series", "tt0944947", None)
        .await
        .unwrap();
    assert_eq!(credits.people.len(), MAX_PEOPLE);
    assert_eq!(
        credits.people[0].character.as_deref(),
        Some("Homer Simpson")
    );
    assert_eq!(server.finish().len(), 2);
    // The compacted cast fits the disk bound and replays without HTTP.
    let trap = TestHttpServer::new(vec![]);
    let mut restarted = EnrichmentClient::new(Some(dir.to_path_buf()));
    restarted.set_base_url(Source::Tvmaze, trap.url.clone());
    let replayed = get_title_credits(&restarted, "series", "tt0944947", None)
        .await
        .unwrap();
    assert_eq!(replayed, credits);
    assert!(trap.finish().is_empty());
}

#[test]
fn anilist_request_carries_exactly_one_identifier() {
    // The body shape is fixed: one variable key, matching Media argument.
    let body: serde_json::Value = serde_json::from_slice(&anilist_media_request_body(
        "TitleCredits",
        "idMal",
        16498,
        ANILIST_CREDITS_FIELDS,
    ))
    .unwrap();
    let variables = body["variables"].as_object().unwrap();
    assert_eq!(variables.len(), 1);
    assert_eq!(variables["idMal"], 16498);
    let query = body["query"].as_str().unwrap();
    assert!(query.contains("Media(idMal: $idMal, type: ANIME)"));
    assert!(!query.contains("$id:") && !query.contains("id: $id"));
}

#[tokio::test]
async fn anilist_direct_mal_posts_once_with_zero_bridge() {
    let anilist = TestHttpServer::new(vec![(200, ANILIST_MEDIA, None)]);
    let arm = TestHttpServer::new(vec![]);
    let mut client = EnrichmentClient::new(None);
    client.set_base_url(Source::AniList, anilist.url.clone());
    client.set_base_url(Source::Arm, arm.url.clone());
    let credits = get_title_credits(&client, "anime", "mal:16498", None)
        .await
        .unwrap();
    assert_eq!(credits.source, Some("anilist"));
    assert_eq!(credits.people.len(), 2); // BACKGROUND dropped
    assert_eq!(credits.people[0].name, "Eren Yeager");
    assert_eq!(
        credits.people[0].image_url.as_deref(),
        Some("https://img.co/e.jpg")
    );
    assert_eq!(credits.people[0].role, "Main");
    assert_eq!(credits.people[0].voice_actor.as_deref(), Some("Yuki Kaji"));
    assert_eq!(
        credits.next_airing_episode,
        Some(NextAiringEpisode {
            episode: 7,
            airing_at: 1_900_000_000
        })
    );
    get_title_credits(&client, "anime", "mal:16498", None)
        .await
        .unwrap();
    assert_eq!(anilist.finish().len(), 1);
    assert!(arm.finish().is_empty());
}

#[tokio::test]
async fn anilist_graphql_and_shape_failures_are_errors_not_misses() {
    // GraphQL errors at 200, malformed roots, missing data/Media: all Err.
    for (index, body) in [
        r#"{"errors":[{"message":"boom"}],"data":{"Media":null}}"#,
        r#"{}"#,
        r#"{"data":{}}"#,
        r#"{"data":{"Media":{}}}"#,
        r#"{"data":{"Media":{"id":0}}}"#,
        r#"{"errors":"nope","data":{"Media":null}}"#,
    ]
    .iter()
    .enumerate()
    {
        let server = TestHttpServer::new(vec![(200, body, None)]);
        let mut client = EnrichmentClient::new(None);
        client.set_base_url(Source::AniList, server.url.clone());
        let id = format!("anilist:{}", 10_000 + index);
        assert!(
            get_title_credits(&client, "anime", &id, None)
                .await
                .is_err(),
            "{body}"
        );
        assert_eq!(server.finish().len(), 1);
    }
    // Explicit data.Media:null is the one documented definitive miss.
    let server = TestHttpServer::new(vec![(200, r#"{"data":{"Media":null}}"#, None)]);
    let mut client = EnrichmentClient::new(None);
    client.set_base_url(Source::AniList, server.url.clone());
    let credits = get_title_credits(&client, "anime", "anilist:999", None)
        .await
        .unwrap();
    assert_eq!(credits, TitleCredits::default());
    assert_eq!(server.finish().len(), 1);
}

#[test]
fn incomplete_anilist_airing_data_preserves_other_credits() {
    use serde_json::json;

    for airing in [
        json!({}),
        json!({"episode": 7}),
        json!({"airingAt": 1_900_000_000}),
        json!({"episode": null, "airingAt": 1_900_000_000}),
        json!({"episode": "7", "airingAt": 1_900_000_000}),
        json!({"episode": 7, "airingAt": 4_102_444_801_u64}),
        json!({"episode": u64::MAX, "airingAt": 1_900_000_000}),
    ] {
        let bytes = serde_json::to_vec(&json!({
            "data": {"Media": {"id": 1, "characters": {"edges": [{
                "role": "MAIN", "node": {"name": {"full": "A character"}}
            }]}, "nextAiringEpisode": airing}}
        }))
        .unwrap();
        let (credits, empty) = decode_anilist_credits(&bytes, "id", 1).unwrap();
        assert!(!empty);
        assert_eq!(credits.people[0].name, "A character");
        assert_eq!(credits.next_airing_episode, None, "{airing}");
    }
}

#[tokio::test]
async fn empty_payloads_serialize_without_source() {
    // No cast or schedule uses the shorter empty-result TTL.
    let server = TestHttpServer::new(vec![(
        200,
        r#"{"data":{"Media":{"id":16498,"idMal":16498,"status":null,"format":null,"duration":null,"studios":{"nodes":[]},"characters":{"edges":[]},"nextAiringEpisode":null,"externalLinks":[]}}}"#,
        None,
    )]);
    let mut client = EnrichmentClient::new(None);
    client.set_base_url(Source::AniList, server.url.clone());
    let credits = get_title_credits(&client, "anime", "mal:16498", None)
        .await
        .unwrap();
    assert_eq!(credits, TitleCredits::default());
}

#[tokio::test]
async fn movie_and_unkeyable_ids_make_no_requests() {
    let server = TestHttpServer::new(vec![]);
    let mut client = EnrichmentClient::new(None);
    client.set_base_url(Source::Tvmaze, server.url.clone());
    client.set_base_url(Source::AniList, server.url.clone());
    client.set_base_url(Source::Arm, server.url.clone());
    assert_eq!(
        get_title_credits(&client, "movie", "tt0133093", None)
            .await
            .unwrap(),
        TitleCredits::default()
    );
    assert_eq!(
        get_title_credits(&client, "series", "custom:42", None)
            .await
            .unwrap(),
        TitleCredits::default()
    );
    // Unknown media types also stay silent.
    assert_eq!(
        get_title_credits(&client, "special", "tt0133093", None)
            .await
            .unwrap(),
        TitleCredits::default()
    );
    assert!(server.finish().is_empty());
}

#[tokio::test]
async fn anilist_rejects_unrelated_media_for_both_id_namespaces() {
    for id in ["mal:25777", "anilist:20958"] {
        let server = TestHttpServer::new(vec![(200, ANILIST_MEDIA, None)]);
        let mut client = EnrichmentClient::new(None);
        client.set_base_url(Source::AniList, server.url.clone());
        assert!(
            get_title_credits(&client, "anime", id, None).await.is_err(),
            "{id}"
        );
        assert_eq!(server.finish().len(), 1);
    }
}
