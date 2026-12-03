use super::{
    build_resolved_direct_stream_from_url, format_mpv_http_header_fields, is_advisory_probe_status,
    proxy_header_map, resolve_stream_inner, validate_probe_content_type,
};
use crate::commands::streaming_helpers::PLAYBACK_URL_MAX_BYTES;
use crate::providers::addons::sanitize_addon_log;

#[test]
fn probe_content_types_allow_media_and_reject_document_payloads() {
    for (label, content_type, allowed) in [
        ("missing", None, true),
        ("hls", Some("application/vnd.apple.mpegurl"), true),
        (
            "hls case",
            Some("Application/X-MpegURL; charset=utf-8"),
            true,
        ),
        ("dash", Some("application/dash+xml"), true),
        ("binary", Some("application/octet-stream"), true),
        ("mp4", Some("video/mp4"), true),
        ("html", Some("text/html"), false),
        ("xhtml", Some("application/xhtml+xml"), false),
        ("json", Some("application/json; charset=utf-8"), false),
    ] {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(content_type) = content_type {
            headers.insert(
                reqwest::header::CONTENT_TYPE,
                reqwest::header::HeaderValue::from_str(content_type).unwrap(),
            );
        }
        let result = validate_probe_content_type(&headers);
        assert_eq!(result.is_ok(), allowed, "{label}");
    }
}

#[test]
fn resolved_headers_stay_on_first_hop_origin() {
    let initial = reqwest::Url::parse("https://cdn.test/start").unwrap();
    let headers = || vec![("Authorization".to_string(), "Bearer fixture".to_string())];
    for (final_url, keep_headers) in [
        ("https://cdn.test/next.mkv", true),
        ("https://other.test/next.mkv", false),
        ("http://cdn.test/next.mkv", false),
        ("https://cdn.test:444/next.mkv", false),
    ] {
        let resolved =
            build_resolved_direct_stream_from_url(&initial, final_url.parse().unwrap(), &headers())
                .expect("valid urls resolve");
        assert_eq!(resolved.url, final_url);
        if keep_headers {
            assert_eq!(
                resolved.mpv_http_header_fields,
                "Authorization: Bearer fixture"
            );
        } else {
            assert!(
                resolved.mpv_http_header_fields.is_empty(),
                "{final_url} must drop cross-origin headers"
            );
        }
    }
}

#[test]
fn resolved_playback_urls_preserve_unicode_encoding_and_opaque_fragments() {
    let prefix = "https://cdn.test/";
    let initial = reqwest::Url::parse(prefix).unwrap();
    let fragment = "#file=Episode%201.mkv&hint=%2f%2F+opaque";
    for character in ["漢", "\u{10000}"] {
        let raw = format!(
            "{prefix}{}{fragment}",
            character.repeat(2_048 - prefix.len() - fragment.len())
        );
        assert_eq!(raw.chars().count(), 2_048);
        let canonical = reqwest::Url::parse(&raw).unwrap().to_string();
        assert!(canonical.len() > 4_096);
        assert!(canonical.len() <= PLAYBACK_URL_MAX_BYTES);
        let resolved =
            build_resolved_direct_stream_from_url(&initial, raw.parse().unwrap(), &[]).unwrap();
        assert_eq!(resolved.url, canonical);
        assert!(resolved.url.ends_with(fragment));
    }
}

#[test]
fn resolved_playback_urls_enforce_native_bounds_and_schemes() {
    let prefix = "https://cdn.test/";
    let initial = reqwest::Url::parse(prefix).unwrap();
    let at_limit = format!(
        "{prefix}{}",
        "x".repeat(PLAYBACK_URL_MAX_BYTES - prefix.len())
    );
    let resolved =
        build_resolved_direct_stream_from_url(&initial, at_limit.parse().unwrap(), &[]).unwrap();
    assert_eq!(resolved.url, at_limit);
    assert!(build_resolved_direct_stream_from_url(
        &initial,
        format!("{at_limit}x").parse().unwrap(),
        &[]
    )
    .is_err());

    let raw = format!(
        "{prefix}{}",
        "\u{10000}".repeat(PLAYBACK_URL_MAX_BYTES / 12 + 1)
    );
    assert!(raw.len() <= PLAYBACK_URL_MAX_BYTES);
    let canonical = reqwest::Url::parse(&raw).unwrap();
    assert!(canonical.as_str().len() > PLAYBACK_URL_MAX_BYTES);
    assert!(build_resolved_direct_stream_from_url(&initial, canonical, &[]).is_err());

    for final_url in [
        "file:///C:/video.mkv",
        "ftp://cdn.test/video.mkv",
        "magnet:?xt=urn:btih:x",
    ] {
        assert!(
            build_resolved_direct_stream_from_url(&initial, final_url.parse().unwrap(), &[])
                .is_err()
        );
    }
    for final_url in [
        "http://127.0.0.1:11470/video",
        "http://localhost:11470/video",
        "http://[::1]:11470/video",
    ] {
        let resolved =
            build_resolved_direct_stream_from_url(&initial, final_url.parse().unwrap(), &[])
                .unwrap();
        assert_eq!(resolved.url, final_url);
    }
}

#[test]
fn mpv_http_header_fields_escape_commas_and_backslashes() {
    assert_eq!(format_mpv_http_header_fields(&[]), "");
    let resolved = build_resolved_direct_stream_from_url(
        &reqwest::Url::parse("https://cdn.test/start").unwrap(),
        "https://cdn.test/video.mkv".parse().unwrap(),
        &[
            ("X-Custom".to_string(), r"one,two\three\,four".to_string()),
            ("Authorization".to_string(), "Bearer fixture".to_string()),
        ],
    )
    .unwrap();
    assert_eq!(
        resolved.mpv_http_header_fields,
        r"X-Custom: one\,two\\three\\\,four,Authorization: Bearer fixture"
    );
    let payload = serde_json::to_value(resolved).unwrap();
    assert!(payload.get("format").is_none());
    assert!(payload.get("mpvHttpHeaderFields").is_some());
    assert!(payload.get("requestHeaders").is_none());
}

#[test]
fn advisory_probe_statuses_pass_through_but_dead_links_fail_over() {
    for status in [401, 403, 407, 405, 501, 416] {
        assert!(
            is_advisory_probe_status(status),
            "{status} must pass through"
        );
    }
    for status in [400, 404, 408, 429, 500, 502, 503] {
        assert!(!is_advisory_probe_status(status), "{status} must fail over");
    }
}

#[tokio::test]
async fn a_rate_limited_head_does_not_send_a_range_request() {
    let server = crate::test_helpers::TestHttpServer::new(vec![(429, "", None)]);
    let url = reqwest::Url::parse(&format!("{}/video", server.url)).unwrap();
    let error = resolve_stream_inner(&url, &[]).await.unwrap_err();
    assert!(error.rate_limited);
    assert_eq!(server.finish(), ["/video"]);
}

#[tokio::test]
async fn an_advisory_redirect_keeps_the_vetted_url() {
    use crate::test_helpers::TestHttpServer;

    let server = TestHttpServer::new(vec![(302, "", Some("/landed")), (403, "", None)]);
    let url = reqwest::Url::parse(&format!("{}/video#movie.mkv", server.url)).unwrap();
    let headers = [("Authorization".to_string(), "Bearer fixture".to_string())];
    let resolved = resolve_stream_inner(&url, &headers).await.unwrap();
    assert_eq!(resolved.url, format!("{}/landed#movie.mkv", server.url));
    assert_eq!(
        resolved.mpv_http_header_fields,
        "Authorization: Bearer fixture"
    );
    assert_eq!(server.finish(), ["/video", "/landed"]);
}

#[test]
fn proxy_header_map_keeps_valid_entries_and_skips_malformed_ones() {
    let map = proxy_header_map(&[
        ("Authorization".to_string(), "Bearer secret".to_string()),
        ("X-Custom".to_string(), "value".to_string()),
        ("Bad Name".to_string(), "dropped".to_string()),
        ("X-Inject".to_string(), "a\nb".to_string()),
    ]);
    assert_eq!(map.len(), 2);
    assert_eq!(
        map.get("authorization")
            .map(|value| value.to_str().unwrap()),
        Some("Bearer secret")
    );
    assert_eq!(
        map.get("x-custom").map(|value| value.to_str().unwrap()),
        Some("value")
    );
}

#[test]
fn probe_error_redaction_strips_signed_query_and_userinfo() {
    let redacted = sanitize_addon_log(
            "error sending request for url (https://cdn.example/video.m3u8?token=signed-secret): operation timed out",
        );
    assert!(!redacted.contains("signed-secret"), "{redacted}");
    assert!(redacted.contains("token=[redacted]"), "{redacted}");

    let redacted =
        sanitize_addon_log("error sending request for url (https://user:pass@cdn.example/v)");
    assert!(!redacted.contains("user:pass"), "{redacted}");
    assert!(redacted.contains("[redacted-userinfo]@"), "{redacted}");
}
