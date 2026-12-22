use super::*;

fn url(value: &str) -> reqwest::Url {
    reqwest::Url::parse(value).expect("valid test url")
}

#[test]
fn blocked_ip_literals_cover_loopback_private_and_metadata_ranges() {
    for host in [
        "127.0.0.1",
        "10.0.0.8",
        "100.64.0.1",
        "100.127.255.255",
        "192.168.1.10",
        "172.16.4.2",
        "0.0.0.0",
        "169.254.169.254",
        "224.0.0.1",
        "[::1]",
        "[::]",
        "[::ffff:127.0.0.1]",
        "[fc00::1]",
        "[fe80::1]",
        "[fec0::1]",
        "[feff:ffff::1]",
        // IPv4-embedding transition prefixes: 6to4 and Teredo.
        "[2002:7f00:1::]",
        "[2001:0:4136:e378:8000:63bf:3fff:fdd2]",
    ] {
        assert!(
            is_blocked_ip_literal(&url(&format!("http://{host}/"))),
            "{host} must be blocked"
        );
    }
}

#[test]
fn public_hosts_and_ips_are_not_blocked() {
    for host in [
        "v3-cinemeta.strem.io",
        "8.8.8.8",
        "1.1.1.1",
        "100.63.255.255",
        "100.128.0.0",
        "kitsu.io",
        "example-addon.test",
        "[2606:4700:4700::1111]",
        "[2001:4860:4860::8888]",
        "[::ffff:8.8.8.8]",
        // Non-standard numerics routing to public space must also pass.
        "134744072", // 8.8.8.8 as a single decimal
        "0x8080808", // 8.8.8.8 as a single hex
        "8.8.8",     // 8.8.0.8 abbreviated form
        "dead.beef", // hex-looking labels without numeric syntax are DNS
    ] {
        assert!(
            !is_blocked_ip_literal(&url(&format!("http://{host}/"))),
            "{host} must pass"
        );
    }
}

#[test]
fn public_to_private_redirect_is_blocked() {
    let initial = url("http://public-addon.test/manifest.json");
    for target in [
        "http://127.0.0.1:11470/admin",
        "http://169.254.169.254/latest/meta-data/",
        "http://192.168.1.1/",
        "http://localhost:11470/admin",
        "http://LOCALHOST:11470/admin",
        "http://localhost.:11470/admin",
        "http://LOCALHOST.:11470/admin",
        "http://x.localhost:11470/admin",
        "http://a.b.LocalHost.:11470/admin",
        // Numeric and IPv6 forms must hit the same block as their canonical literal.
        "http://2130706433/admin",
        "http://0x7f.0.0.1/admin",
        "http://0177.0.0.1/admin",
        "http://2852039166/latest/meta-data/",
        "http://[::1]/admin",
        "http://[::ffff:127.0.0.1]/admin",
        "http://[fc00::1]/admin",
        "http://[fec0::1]/admin",
    ] {
        assert!(
            !redirect_target_allowed(&initial, &initial, &url(target)),
            "{target} must be blocked"
        );
    }
}

#[test]
fn url_parser_normalizes_routable_numerics_before_the_gate() {
    for invalid in ["http://256.1.1.1/", "http://[fe80::1%25eth0]/"] {
        assert!(reqwest::Url::parse(invalid).is_err(), "{invalid}");
    }
    for (raw, canonical) in [
        ("http://2130706433/", "127.0.0.1"),
        ("http://0x7f000001/", "127.0.0.1"),
        ("http://0x7f.0.0.1/", "127.0.0.1"),
        ("http://0177.0.0.1/", "127.0.0.1"),
        ("http://127.1/", "127.0.0.1"),
        ("http://10.1/", "10.0.0.1"),
        ("http://3232235777/", "192.168.1.1"),
        ("http://2852039166/", "169.254.169.254"),
        ("http://0xc0.0xa8.0x1.0x1/", "192.168.1.1"),
        ("http://0/", "0.0.0.0"),
        ("http://[::1]/", "[::1]"),
        ("http://[::ffff:127.0.0.1]/", "[::ffff:7f00:1]"),
        ("http://[fc00::1]/", "[fc00::1]"),
    ] {
        let parsed = url(raw);
        assert_eq!(
            parsed.host_str().unwrap_or(""),
            canonical,
            "{raw} must normalize"
        );
        assert!(is_blocked_ip_literal(&parsed), "{raw} must be blocked");
    }
}

#[test]
fn public_to_public_and_non_http_targets() {
    let initial = url("https://evil-addon.test/manifest.json");
    for target in [
        "https://cdn.test/streams.json",
        "https://[2606:4700:4700::1111]/streams.json",
        "https://notlocalhost.com/streams.json",
        "https://localhost.example.com/streams.json",
    ] {
        assert!(
            redirect_target_allowed(&initial, &initial, &url(target)),
            "{target} must pass"
        );
    }
    assert!(!redirect_target_allowed(
        &initial,
        &initial,
        &url("file:///etc/passwd")
    ));
}

#[test]
fn local_addon_same_host_redirect_stays_allowed() {
    let initial = url("http://127.0.0.1:11470/manifest.json");
    assert!(redirect_target_allowed(
        &initial,
        &initial,
        &url("http://127.0.0.1:11470/stream/movie/tt1234567.json")
    ));
    assert!(!redirect_target_allowed(
        &initial,
        &initial,
        &url("http://192.168.1.5/stream.json")
    ));
    // Same IP but a different local port is a different origin: a
    // redirecting payload must not port-scan sideways on loopback.
    assert!(!redirect_target_allowed(
        &initial,
        &initial,
        &url("http://127.0.0.1:9999/admin")
    ));
    let initial = url("http://[::1]:11470/manifest.json");
    assert!(redirect_target_allowed(
        &initial,
        &initial,
        &url("http://[::1]:11470/stream.json")
    ));
    assert!(!redirect_target_allowed(
        &initial,
        &initial,
        &url("http://[::1]:9999/admin")
    ));
    for host in ["localhost", "LOCALHOST.", "x.localhost", "a.b.LocalHost."] {
        let initial = url(&format!("http://{host}:11470/manifest.json"));
        assert!(
            crate::providers::addon_manifest::build_manifest_url(initial.as_str()).is_ok(),
            "{host} must remain available as an explicitly configured addon"
        );
        assert!(
            crate::providers::addon_resource::parse_fetchable_http_url(initial.as_str()).is_none(),
            "{host} must be blocked for addon-supplied resources"
        );
        assert!(
            redirect_target_allowed(
                &initial,
                &initial,
                &url(&format!("http://{host}:11470/stream.json"))
            ),
            "{host} must allow the same host and port"
        );
        assert!(
            !redirect_target_allowed(
                &initial,
                &initial,
                &url(&format!("http://{host}:9999/admin"))
            ),
            "{host} must block a different port"
        );
    }
}

#[test]
fn redirect_targets_with_embedded_credentials_are_rejected() {
    let initial = url("https://cdn.test/manifest.json");
    assert!(!redirect_target_allowed(
        &initial,
        &initial,
        &url("https://user:pass@cdn.test/streams.json")
    ));
    let local = url("http://127.0.0.1:11470/manifest.json");
    assert!(!redirect_target_allowed(
        &local,
        &local,
        &url("http://user:pass@127.0.0.1:11470/stream.json")
    ));
}

#[test]
fn a_redirect_cannot_downgrade_an_https_hop() {
    let http = url("http://addon.test/start");
    let https = url("https://addon.test/upgrade");
    let cdn = url("https://cdn.test/stream");
    assert!(redirect_target_allowed(&http, &http, &https));
    assert!(redirect_target_allowed(&http, &https, &cdn));
    assert!(!redirect_target_allowed(&http, &https, &http));
    assert!(!redirect_target_allowed(&https, &https, &http));
}

#[tokio::test]
async fn manifest_rate_limit_blocks_other_resources_at_the_same_origin() {
    use crate::providers::{
        addon_manifest::fetch_addon_manifest_snapshot, addon_resource::AddonResourceClient,
    };
    use crate::test_helpers::TestHttpServer;

    let limited = TestHttpServer::with_headers(vec![(429, "{}", vec![("Retry-After", "90")])]);
    let limited_url = limited.url.clone();
    let available = TestHttpServer::new(vec![(200, "{\"metas\":[]}", None)]);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let origin = url(&limited_url).origin().ascii_serialization();
    let limit = Arc::new(Semaphore::new(ADDON_REQUESTS_PER_ORIGIN));
    lock_or_recover(&ADDON_ORIGINS).insert(origin.clone(), Arc::downgrade(&limit));
    let _busy = limit.acquire_many(3).await.unwrap();
    let manifest = fetch_addon_manifest_snapshot(&client, &limited_url, false);
    tokio::pin!(manifest);
    assert!(futures_util::poll!(manifest.as_mut()).is_pending());
    assert_eq!(limit.available_permits(), 0);
    let resources = AddonResourceClient::new();
    let queued =
        resources.fetch_catalog(&limited_url, "movie", "feed", &[], std::convert::identity);
    tokio::pin!(queued);
    assert!(futures_util::poll!(queued.as_mut()).is_pending());
    let error = manifest.as_mut().await.unwrap_err();
    assert!(error.contains("429"), "{error}");
    assert_eq!(queued.as_mut().await.unwrap_err(), ADDON_RATE_LIMITED);
    assert!(ADDON_RATE_LIMITS.get(&origin).unwrap() >= Instant::now() + Duration::from_secs(75));
    resources
        .fetch_catalog(&available.url, "movie", "feed", &[], std::convert::identity)
        .await
        .unwrap();
    assert_eq!(limited.finish(), ["/manifest.json"]);
    assert_eq!(available.finish(), ["/catalog/movie/feed.json"]);
}

#[tokio::test]
async fn addon_service_unavailable_with_retry_after_defers_retry() {
    let server = crate::test_helpers::TestHttpServer::with_headers(vec![(
        503,
        "{}",
        vec![("Retry-After", "90")],
    )]);
    let resources = crate::providers::addon_resource::AddonResourceClient::new();
    let result = resources
        .fetch_catalog(&server.url, "movie", "feed", &[], std::convert::identity)
        .await;
    assert!(result.unwrap_err().contains("503"));
    assert_eq!(server.finish(), ["/catalog/movie/feed.json"]);
}

#[test]
fn retry_after_rejects_invalid_http_dates() {
    for value in [
        "Sun, 06 Nov 1994 08:49:37:99 GMT",
        "Sun, 06 Nov 1994 24:00:00 GMT",
        "Sun, 30 Feb 2024 00:00:00 GMT",
        "Sun, 06 Nov 1994 08:49:37 PST",
    ] {
        assert_eq!(parse_imf_fixdate(value), None, "{value}");
    }
}

#[test]
fn redirects_inherit_replace_or_clear_playback_fragments() {
    let initial = reqwest::Url::parse("https://cdn.test/start#filename.mkv").unwrap();
    for (location, expected) in [
        ("/video", "https://cdn.test/video#filename.mkv"),
        ("next", "https://cdn.test/next#filename.mkv"),
        (
            "/video%23part",
            "https://cdn.test/video%23part#filename.mkv",
        ),
        (
            "https://other.test/video",
            "https://other.test/video#filename.mkv",
        ),
        (
            "/video#replacement.mkv",
            "https://cdn.test/video#replacement.mkv",
        ),
        (
            "https://cdn.test/video#replacement.mkv",
            "https://cdn.test/video#replacement.mkv",
        ),
        ("/video#", "https://cdn.test/video#"),
        ("https://cdn.test/video#", "https://cdn.test/video#"),
    ] {
        let target = resolve_redirect_url(&initial, location).unwrap();
        assert_eq!(target.as_str(), expected, "{location}");
    }
}

#[test]
fn redirect_chains_inherit_the_previous_hops_fragment() {
    let mut target = url("https://cdn.test/start#filename.mkv");
    for (location, expected_fragment) in [
        ("/hop", "filename.mkv"),
        ("https://other.test/video", "filename.mkv"),
        ("/replacement#other.mkv", "other.mkv"),
        ("/next", "other.mkv"),
        ("/empty#", ""),
        ("/final", ""),
    ] {
        target = resolve_redirect_url(&target, location).unwrap();
        assert_eq!(target.fragment(), Some(expected_fragment));
    }
    assert_eq!(target.as_str(), "https://other.test/final#");
}

#[tokio::test]
async fn media_redirects_stop_at_the_shared_hop_limit() {
    let server = crate::test_helpers::TestHttpServer::new(vec![
        (302, "", Some("/next"));
        MAX_REDIRECT_HOPS + 2
    ]);
    let client = build_media_http_client(Duration::from_secs(2)).unwrap();
    let initial = url(&server.url);
    let response = client.get(initial.clone()).send().await.unwrap();
    let error = follow_media_redirects(
        &initial,
        response,
        &reqwest::header::HeaderMap::new(),
        |url| client.get(url),
    )
    .await
    .unwrap_err();
    assert!(error.contains("hop limit"), "{error}");
    assert_eq!(server.finish().len(), MAX_REDIRECT_HOPS + 1);
}
