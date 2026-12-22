use super::*;
use reqwest::header::{HeaderValue, AUTHORIZATION, COOKIE};
use std::io::{Read, Write};
use std::net::{TcpListener as StdTcpListener, TcpStream as StdTcpStream};

fn std_listener() -> (StdTcpListener, u16) {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn read_http_req(stream: &mut StdTcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut b = [0u8; 1];
        if stream.read_exact(&mut b).is_err() {
            break;
        }
        bytes.push(b[0]);
        assert!(bytes.len() < 32 * 1024);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn start_test_proxy(resolutions: &[(&str, SocketAddr)]) -> Arc<MediaProxy> {
    crate::providers::ensure_rustls_crypto_provider();
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3));
    for (host, addr) in resolutions {
        builder = builder.resolve(host, *addr);
    }
    MediaProxy::start_with_client(builder.build().unwrap())
        .await
        .unwrap()
}

fn test_client() -> Client {
    crate::providers::ensure_rustls_crypto_provider();
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn proxy_reads_chunks_without_copying_their_payload() {
    let (session, _) = ProxySession::new(
        Url::parse("https://origin.test/movie.mkv").unwrap(),
        HeaderMap::new(),
    );
    let chunk = vec![42; 65_536];
    let address = chunk.as_ptr();
    let mut body = futures_util::stream::iter([Ok(chunk)]);

    let ChunkRead::Data(forwarded) = next_stream_chunk(&session, &mut body).await else {
        panic!("Expected the original media chunk");
    };
    assert_eq!(forwarded.as_ptr(), address);
    assert_eq!(forwarded.len(), 65_536);
}

#[tokio::test]
async fn a_replaced_session_cannot_forward_its_buffered_manifest() {
    let (session, _) = ProxySession::new(
        Url::parse("https://origin.test/playlist.m3u8").unwrap(),
        HeaderMap::new(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (mut stream, _) = listener.accept().await.unwrap();
    session.revoke();

    assert!(
        !stream_buffered_body(
            &session,
            &mut stream,
            StatusCode::OK,
            &HeaderMap::new(),
            b"#EXTM3U\n",
            true,
        )
        .await
    );
    drop(stream);
    let mut response = Vec::new();
    client.read_to_end(&mut response).await.unwrap();
    assert!(response.is_empty());
}

#[tokio::test]
async fn cross_origin_redirect_strips_addon_headers_while_same_origin_keeps_them() {
    let (origin_listener, origin_port) = std_listener();
    let (cdn_listener, cdn_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();
    let cdn_addr = cdn_listener.local_addr().unwrap();

    let origin_handle = std::thread::spawn(move || {
        let mut received = Vec::new();
        for location in [
            "/hop2".to_string(),
            format!("http://cdn.test:{cdn_port}/video.bin"),
        ] {
            let (mut conn, _) = origin_listener.accept().unwrap();
            received.push(read_http_req(&mut conn));
            write!(
                conn,
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        }
        received
    });

    let cdn_handle = std::thread::spawn(move || {
        let (mut conn, _) = cdn_listener.accept().unwrap();
        let req = read_http_req(&mut conn);
        let body = b"0123456789abcdef";
        write!(
            conn,
            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 4-9/16\r\nContent-Length: 6\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        conn.write_all(&body[4..10]).unwrap();
        req
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr), ("cdn.test", cdn_addr)]).await;
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer top-secret"));
    headers.insert(COOKIE, HeaderValue::from_static("sid=abc123"));
    headers.insert("x-addon-key", HeaderValue::from_static("addon-secret"));

    let initial = Url::parse(&format!("http://origin.test:{origin_port}/start.mp4")).unwrap();
    let proxy_url = proxy.open_session(initial, headers);

    let response = test_client()
        .get(proxy_url)
        .header(reqwest::header::RANGE, "bytes=4-9")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .unwrap(),
        "bytes 4-9/16"
    );
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"456789");

    let origin_reqs = origin_handle.join().unwrap();
    assert_eq!(origin_reqs.len(), 2);
    for req in &origin_reqs {
        let lower = req.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer top-secret"), "{req}");
        assert!(lower.contains("cookie: sid=abc123"), "{req}");
        assert!(lower.contains("x-addon-key: addon-secret"), "{req}");
        assert!(lower.contains("range: bytes=4-9"), "{req}");
        assert!(lower.contains("accept-encoding: identity"), "{req}");
    }

    let cdn_req = cdn_handle.join().unwrap();
    let cdn_lower = cdn_req.to_ascii_lowercase();
    assert!(
        !cdn_lower.contains("authorization"),
        "leaked auth: {cdn_req}"
    );
    assert!(!cdn_lower.contains("cookie"), "leaked cookie: {cdn_req}");
    assert!(
        !cdn_lower.contains("x-addon-key"),
        "leaked custom: {cdn_req}"
    );
    assert!(!cdn_lower.contains("top-secret"), "leaked value: {cdn_req}");
    assert!(cdn_lower.contains("range: bytes=4-9"), "{cdn_req}");
}

#[tokio::test]
async fn hls_manifest_rewrites_uris_and_scopes_headers_across_segments_and_keys() {
    let (origin_listener, origin_port) = std_listener();
    let (cdn_listener, cdn_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();
    let cdn_addr = cdn_listener.local_addr().unwrap();

    let origin_handle = std::thread::spawn(move || {
        let mut reqs = Vec::new();
        // 1) Master/media playlist request
        let (mut conn, _) = origin_listener.accept().unwrap();
        reqs.push(read_http_req(&mut conn));
        let prefix = format!(
            "#EXTM3U\n\
             #EXT-X-VERSION:3\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"/keys/key.bin\"\n\
             #EXT-X-MAP:URI=\"http://cdn.test:{cdn_port}/init.mp4\"\n\
             #EXTINF:4.0,"
        );
        let playlist = format!(
            "{prefix}{}é\nhttp://cdn.test:{cdn_port}/seg0.ts\n",
            "a".repeat(MANIFEST_SNIFF_BYTES - prefix.len() - 1)
        );
        assert!(std::str::from_utf8(&playlist.as_bytes()[..MANIFEST_SNIFF_BYTES]).is_err());
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{playlist}",
            playlist.len()
        )
        .unwrap();

        // 2) Same-origin key request
        let (mut conn, _) = origin_listener.accept().unwrap();
        reqs.push(read_http_req(&mut conn));
        let key = b"0123456789abcdef";
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            key.len()
        )
        .unwrap();
        conn.write_all(key).unwrap();
        reqs
    });

    let cdn_handle = std::thread::spawn(move || {
        let mut reqs = Vec::new();
        for payload in [b"INITDATA".as_slice(), b"SEG0DATA".as_slice()] {
            let (mut conn, _) = cdn_listener.accept().unwrap();
            reqs.push(read_http_req(&mut conn));
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            )
            .unwrap();
            conn.write_all(payload).unwrap();
        }
        reqs
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr), ("cdn.test", cdn_addr)]).await;
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer hls-secret"));
    let initial = Url::parse(&format!("http://origin.test:{origin_port}/live/playlist")).unwrap();
    let proxy_url = proxy.open_session(initial, headers);

    let client = test_client();
    let playlist_resp = client.get(proxy_url.clone()).send().await.unwrap();
    assert_eq!(playlist_resp.status(), StatusCode::OK);
    let rewritten = playlist_resp.text().await.unwrap();
    assert!(
        !rewritten.contains("cdn.test"),
        "unrewritten CDN URL: {rewritten}"
    );
    assert!(
        !rewritten.contains("/keys/key.bin"),
        "unrewritten key URI: {rewritten}"
    );

    // Extract the rewritten key URI, init URI, and segment URI.
    let key_uri = rewritten
        .lines()
        .find(|line| line.starts_with("#EXT-X-KEY:"))
        .and_then(|line| line.split("URI=\"").nth(1))
        .and_then(|rest| rest.split('"').next())
        .unwrap();
    let map_uri = rewritten
        .lines()
        .find(|line| line.starts_with("#EXT-X-MAP:"))
        .and_then(|line| line.split("URI=\"").nth(1))
        .and_then(|rest| rest.split('"').next())
        .unwrap();
    let seg_uri = rewritten
        .lines()
        .find(|line| !line.starts_with('#') && !line.trim().is_empty())
        .unwrap();

    let base = format!("http://127.0.0.1:{}", proxy.port());
    let key_bytes = client
        .get(format!("{base}{key_uri}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(key_bytes.as_ref(), b"0123456789abcdef");

    let map_bytes = client
        .get(format!("{base}{map_uri}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(map_bytes.as_ref(), b"INITDATA");

    let seg_bytes = client
        .get(format!("{base}{seg_uri}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(seg_bytes.as_ref(), b"SEG0DATA");

    let origin_reqs = origin_handle.join().unwrap();
    for req in &origin_reqs {
        assert!(
            req.to_ascii_lowercase()
                .contains("authorization: bearer hls-secret"),
            "same-origin HLS request missed auth: {req}"
        );
    }

    let cdn_reqs = cdn_handle.join().unwrap();
    for req in &cdn_reqs {
        assert!(
            !req.to_ascii_lowercase().contains("authorization"),
            "cross-origin HLS request leaked auth: {req}"
        );
    }
}

#[tokio::test]
async fn loopback_proxy_rejects_bad_token_bad_host_wrong_method_revoked_session_and_self_target() {
    let proxy = start_test_proxy(&[]).await;
    let initial = Url::parse("https://cdn.example/video.mp4").unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());
    let port = proxy.port();

    assert!(proxy
        .reject_self_target(&Url::parse(&format!("http://127.0.0.1:{port}/s/foo/0")).unwrap())
        .is_err());
    assert!(proxy
        .reject_self_target(&Url::parse(&format!("http://localhost:{port}/video.mp4")).unwrap())
        .is_err());

    // Wrong token
    let bad_token = format!("http://127.0.0.1:{port}/s/deadbeef/0/stream.mp4");
    let resp = test_client().get(&bad_token).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Wrong Host header (DNS rebinding defense)
    let mut raw = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: evil.rebind:{port}\r\nConnection: close\r\n\r\n",
        proxy_url.path()
    );
    raw.write_all(req.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    raw.read_to_end(&mut reply).await.unwrap();
    let reply = String::from_utf8_lossy(&reply);
    assert!(reply.starts_with("HTTP/1.1 403 "), "{reply}");

    // Disallowed method (POST)
    let resp = test_client().post(proxy_url.clone()).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);

    // Revoked session
    proxy.clear_session();
    let resp = test_client().get(proxy_url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn proxy_blocks_redirect_to_loopback_from_remote_origin() {
    let (origin_listener, origin_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();

    let origin_handle = std::thread::spawn(move || {
        let (mut conn, _) = origin_listener.accept().unwrap();
        let _ = read_http_req(&mut conn);
        write!(
            conn,
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr)]).await;
    let initial = Url::parse(&format!("http://origin.test:{origin_port}/video.mp4")).unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());

    let resp = test_client().get(proxy_url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    origin_handle.join().unwrap();
}

#[test]
fn repeated_playlist_urls_reuse_ids_and_keep_the_root_pinned() {
    let root = Url::parse("https://origin.example/live.m3u8").unwrap();
    let (session, _) = ProxySession::new(root.clone(), HeaderMap::new());
    let mut resources = lock_or_recover(&session.resources);
    assert_eq!(resources.register(root.clone()).0, 0);
    let segment = root.join("part.ts").unwrap();
    assert_eq!(resources.register(segment.clone()).0, 1);
    assert_eq!(resources.register(segment).0, 1);
    assert_eq!(resources.eviction_order, [1]);
}

#[test]
fn manifest_rewrites_bound_expansion_and_preserve_hls_line_endings() {
    let initial = Url::parse("https://origin.example/playlist.m3u8").unwrap();
    let (session, _) = ProxySession::new(initial.clone(), HeaderMap::new());
    let rewrite = |text| rewrite_hls_playlist(text, &initial, &session, 54321);
    assert!(matches!(
        classify_manifest_hint("Application/DASH+xml; charset=utf-8", &initial),
        Some(ManifestKind::Dash)
    ));
    assert_eq!(rewrite("#EXTM3U\n").unwrap(), "#EXTM3U\n");
    assert_eq!(rewrite("#EXTM3U").unwrap(), "#EXTM3U");
    let nested = format!("<MPD>{}</MPD>", "<Period>".repeat(128));
    assert_eq!(
        rewrite_dash_mpd(&nested, &initial, &session, 54321),
        Err(StatusCode::BAD_GATEWAY)
    );
    let long = "a".repeat(MAX_REQUEST_HEADER_BYTES + 1);
    assert_eq!(rewrite(&long), Err(StatusCode::BAD_GATEWAY));
    assert_eq!(unescape_xml_entities("?id=a&amp;lt;b"), "?id=a&lt;b");
}

#[test]
fn dash_mpd_rewrites_sibling_bases_and_root_relative_segment_paths() {
    let initial = Url::parse("https://origin.example/dash/manifest.mpd").unwrap();
    let (session, _) = ProxySession::new(initial.clone(), HeaderMap::new());
    let mpd = r#"<?xml version="1.0"?>
<MPD type="static">
  <BaseURL>https://cdn.example/media/</BaseURL>
  <Period>
    <BaseURL>primary/</BaseURL>
    <BaseURL>backup/</BaseURL>
    <AdaptationSet>
      <SegmentTemplate initialization = '/init/a.mp4' media="../chunks/$Number$.m4s"/>
      <SegmentURL media="local.m4s" index="//cdn.example/chunks/index.sidx"/>
      <SegmentTemplate media="?part=$Number$&amp;path=a/b"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
    let rewritten = rewrite_dash_mpd(mpd, &initial, &session, 54321).unwrap();
    assert!(!rewritten.contains("https://cdn.example/"), "{rewritten}");
    assert!(
        rewritten.contains("<BaseURL>http://127.0.0.1:54321/s/"),
        "{rewritten}"
    );
    assert!(rewritten.contains("$Number$.m4s\""), "{rewritten}");
    assert!(rewritten.contains("media=\"local.m4s\""), "{rewritten}");
    assert!(
        rewritten.contains("?part=$Number$&amp;path=a/b\""),
        "{rewritten}"
    );
    for (source, attribute) in [
        ("https://cdn.example/media/primary/", "<BaseURL>"),
        ("https://cdn.example/media/backup/", "<BaseURL>"),
        ("https://cdn.example/init/a.mp4", "initialization = '"),
        ("https://cdn.example/media/chunks/", "media=\""),
        ("https://cdn.example/chunks/index.sidx", "index=\""),
    ] {
        let resources = lock_or_recover(&session.resources);
        let id = resources.by_url[&Url::parse(source).unwrap()];
        assert!(
            rewritten.contains(&format!(
                "{attribute}http://127.0.0.1:54321/s/{}/{id}/",
                session.token
            )),
            "{rewritten}",
        );
    }
}

#[tokio::test]
async fn proxy_supports_head_chunked_streaming_and_http11_keep_alive() {
    let (origin_listener, origin_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();
    let (first_chunk_delivered, wait_for_first_chunk) = std::sync::mpsc::channel();

    let origin_handle = std::thread::spawn(move || {
        // 1) HEAD request
        let (mut conn, _) = origin_listener.accept().unwrap();
        let req1 = read_http_req(&mut conn);
        assert!(req1.starts_with("HEAD "), "{req1}");
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Type: video/x-matroska\r\nAccept-Ranges: bytes\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n"
        )
        .unwrap();

        // 2) GET with no Content-Length (proxied as Transfer-Encoding: chunked)
        let (mut conn, _) = origin_listener.accept().unwrap();
        let req2 = read_http_req(&mut conn);
        assert!(req2.starts_with("GET "), "{req2}");
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Type: video/x-matroska\r\nConnection: close\r\n\r\nhello"
        )
        .unwrap();
        wait_for_first_chunk
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        conn.write_all(b" world").unwrap();
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr)]).await;
    let initial = Url::parse(&format!("http://origin.test:{origin_port}/movie.mkv")).unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());
    let port = proxy.port();

    // Send both HEAD and GET over a single persistent HTTP/1.1 connection.
    let mut conn = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let reqs = format!(
        "HEAD {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\nGET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
        proxy_url.path(),
        proxy_url.path()
    );
    conn.write_all(reqs.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let first_chunk = b"5\r\nhello\r\n";
    tokio::time::timeout(Duration::from_secs(3), async {
        while !raw.ends_with(first_chunk) {
            assert_ne!(conn.read_buf(&mut raw).await.unwrap(), 0);
        }
    })
    .await
    .expect("proxy should deliver initial media bytes before upstream sends the rest");
    first_chunk_delivered.send(()).unwrap();
    conn.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(text.contains("HTTP/1.1 200 OK"), "{text}");
    assert!(text.contains("Content-Length: 1024"), "{text}");
    assert!(text.contains("Transfer-Encoding: chunked"), "{text}");
    assert!(
        text.contains("5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"),
        "{text}"
    );
    origin_handle.join().unwrap();
}
#[tokio::test]
async fn hls_manifest_still_rewrites_when_client_sends_range_from_zero() {
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nhttps://cdn.other.test/seg0.ts\n#EXT-X-ENDLIST\n";
    let (origin_listener, origin_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();
    let playlist_bytes = playlist.as_bytes().to_vec();
    let origin_handle = std::thread::spawn(move || {
        // Request 1: upstream replies 200 OK despite Range: bytes=0-
        let (mut conn1, _) = origin_listener.accept().unwrap();
        let _ = read_http_req(&mut conn1);
        write!(
            conn1,
            "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            playlist_bytes.len()
        )
        .unwrap();
        conn1.write_all(&playlist_bytes).unwrap();

        // Request 2: upstream replies 206 Partial Content covering the entire playlist
        let (mut conn2, _) = origin_listener.accept().unwrap();
        let _ = read_http_req(&mut conn2);
        write!(
            conn2,
            "HTTP/1.1 206 Partial Content\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            playlist_bytes.len() - 1,
            playlist_bytes.len(),
            playlist_bytes.len()
        )
        .unwrap();
        conn2.write_all(&playlist_bytes).unwrap();
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr)]).await;
    let initial = Url::parse(&format!("http://origin.test:{origin_port}/live/index.m3u8")).unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());
    let client = test_client();

    // 200 OK with Range: bytes=0- must still rewrite remote URLs through the proxy.
    let res1 = client
        .get(proxy_url.clone())
        .header(reqwest::header::RANGE, "bytes=0-")
        .send()
        .await
        .unwrap();
    assert_eq!(res1.status(), StatusCode::OK);
    let body1 = res1.text().await.unwrap();
    assert!(!body1.contains("https://cdn.other.test"), "{body1}");
    assert!(body1.contains("/s/"), "{body1}");

    // 206 Partial Content covering bytes 0-(N-1)/N must rewrite and update Content-Range.
    let res2 = client
        .get(proxy_url)
        .header(reqwest::header::RANGE, "bytes=0-")
        .send()
        .await
        .unwrap();
    assert_eq!(res2.status(), StatusCode::PARTIAL_CONTENT);
    let content_range = res2
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    let body2 = res2.text().await.unwrap();
    assert!(!body2.contains("https://cdn.other.test"), "{body2}");
    assert!(body2.contains("/s/"), "{body2}");
    assert_eq!(
        content_range,
        format!("bytes 0-{}/{}", body2.len() - 1, body2.len())
    );
    origin_handle.join().unwrap();
}

#[tokio::test]
async fn proxy_rejects_smuggled_request_bodies_and_non_origin_targets() {
    let proxy = start_test_proxy(&[]).await;
    let initial = Url::parse("http://origin.test:8080/movie.mkv").unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());
    let port = proxy.port();

    for raw_req in [
        format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
            proxy_url.path()
        ),
        format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n",
            proxy_url.path()
        ),
        format!(
            "GET http://127.0.0.1:{port}{} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
            proxy_url.path()
        ),
    ] {
        let mut conn = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        conn.write_all(raw_req.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        conn.read_to_end(&mut resp).await.unwrap();
        let text = String::from_utf8_lossy(&resp);
        assert!(text.starts_with("HTTP/1.1 400 "), "{text}");
    }
}

#[tokio::test]
async fn clearing_session_aborts_in_flight_upstream_fetch_immediately() {
    let (origin_listener, origin_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();
    let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let origin_handle = std::thread::spawn(move || {
        let (mut conn, _) = origin_listener.accept().unwrap();
        let _ = read_http_req(&mut conn);
        let _ = accepted_tx.send(());
        // Hold upstream silent until test finishes so cancellation must come from clear_session().
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(5));
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr)]).await;
    let initial = Url::parse(&format!("http://origin.test:{origin_port}/slow.mkv")).unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());

    let client = test_client();
    let req_task = tokio::spawn(async move { client.get(proxy_url).send().await });
    tokio::task::spawn_blocking(move || {
        accepted_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
    })
    .await
    .unwrap();

    proxy.clear_session();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), req_task)
        .await
        .expect("clear_session must abort in-flight request quickly")
        .unwrap();
    assert_eq!(outcome.unwrap().status(), StatusCode::FORBIDDEN);
    let _ = release_tx.send(());
    origin_handle.join().unwrap();
}

#[tokio::test]
async fn dash_rewrites_single_quoted_attributes_namespaced_base_url_and_xlink() {
    let mpd = r#"<?xml version="1.0"?>
<mpd:MPD xmlns:mpd="urn:mpeg:dash:schema:mpd:2011" xmlns:xlink="http://www.w3.org/1999/xlink">
  <mpd:Period xlink:href='https://remote.test/period.xml'>
    <mpd:BaseURL>https://cdn.test/base/</mpd:BaseURL>
    <mpd:AdaptationSet>
      <mpd:SegmentTemplate initialization='https://cdn.test/init.mp4' media='https://cdn.test/seg-$Number$.m4s'/>
    </mpd:AdaptationSet>
  </mpd:Period>
</mpd:MPD>"#;
    let (origin_listener, origin_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();
    let mpd_bytes = mpd.as_bytes().to_vec();
    let origin_handle = std::thread::spawn(move || {
        let (mut conn, _) = origin_listener.accept().unwrap();
        let _ = read_http_req(&mut conn);
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Type: application/dash+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            mpd_bytes.len()
        )
        .unwrap();
        conn.write_all(&mpd_bytes).unwrap();
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr)]).await;
    let initial = Url::parse(&format!("http://origin.test:{origin_port}/stream.mpd")).unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());

    let rewritten = test_client()
        .get(proxy_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!rewritten.contains("https://remote.test"), "{rewritten}");
    assert!(!rewritten.contains("https://cdn.test"), "{rewritten}");
    assert!(rewritten.contains("</mpd:BaseURL>"), "{rewritten}");
    assert!(rewritten.contains("seg-$Number$.m4s'"), "{rewritten}");
    origin_handle.join().unwrap();
}

#[tokio::test]
async fn proxy_omits_chunked_encoding_on_not_modified_and_no_content() {
    let (origin_listener, origin_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();
    let origin_handle = std::thread::spawn(move || {
        let (mut conn, _) = origin_listener.accept().unwrap();
        let _ = read_http_req(&mut conn);
        write!(
            conn,
            "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr)]).await;
    let initial = Url::parse(&format!("http://origin.test:{origin_port}/movie.mkv")).unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());
    let port = proxy.port();

    let mut conn = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nIf-None-Match: \"v1\"\r\nConnection: close\r\n\r\n",
        proxy_url.path()
    );
    conn.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    conn.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(text.starts_with("HTTP/1.1 304 Not Modified\r\n"), "{text}");
    assert!(!text.contains("Transfer-Encoding"), "{text}");
    origin_handle.join().unwrap();
}

#[tokio::test]
async fn proxy_rejects_oversized_headers_whitespace_names_and_duplicate_content_length() {
    let proxy = start_test_proxy(&[]).await;
    let initial = Url::parse("http://origin.test:8080/movie.mkv").unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());
    let port = proxy.port();

    for (raw_req, expected_prefix) in [
        (
            format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Pad: {}\r\nConnection: close\r\n\r\n",
                proxy_url.path(),
                "a".repeat(MAX_REQUEST_HEADER_BYTES + 32)
            ),
            "HTTP/1.1 431 ",
        ),
        (
            format!(
                "GET {} HTTP/1.1\r\nHost : 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
                proxy_url.path()
            ),
            "HTTP/1.1 400 ",
        ),
        (
            format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                proxy_url.path()
            ),
            "HTTP/1.1 400 ",
        ),
    ] {
        let mut conn = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (mut reader, mut writer) = conn.split();
        let write_fut = async {
            let _ = writer.write_all(raw_req.as_bytes()).await;
            let _ = writer.shutdown().await;
        };
        let mut resp = Vec::new();
        let read_fut = async {
            let mut buf = [0u8; 256];
            loop {
                match reader.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        resp.extend_from_slice(&buf[..n]);
                        if resp.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
        };
        tokio::join!(write_fut, read_fut);
        let text = String::from_utf8_lossy(&resp);
        assert!(text.starts_with(expected_prefix), "expected {expected_prefix}, got {text}");
    }
}

#[tokio::test]
async fn dash_resolves_nested_relative_base_urls_and_escapes_single_quotes() {
    let mpd = r#"<?xml version="1.0"?>
<MPD>
  <BaseURL>https://cdn.test/root/</BaseURL>
  <Period>
    <BaseURL>1080p/</BaseURL>
    <AdaptationSet>
      <SegmentTemplate media='https://cdn.test/seg/a&apos;b-$Number$.m4s'/>
    </AdaptationSet>
  </Period>
</MPD>"#;
    let (origin_listener, origin_port) = std_listener();
    let origin_addr = origin_listener.local_addr().unwrap();
    let mpd_bytes = mpd.as_bytes().to_vec();
    let origin_handle = std::thread::spawn(move || {
        let (mut conn, _) = origin_listener.accept().unwrap();
        let _ = read_http_req(&mut conn);
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Type: application/dash+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            mpd_bytes.len()
        )
        .unwrap();
        conn.write_all(&mpd_bytes).unwrap();
    });

    let proxy = start_test_proxy(&[("origin.test", origin_addr)]).await;
    let initial = Url::parse(&format!("http://origin.test:{origin_port}/stream.mpd")).unwrap();
    let proxy_url = proxy.open_session(initial, HeaderMap::new());

    let rewritten = test_client()
        .get(proxy_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!rewritten.contains("https://cdn.test"), "{rewritten}");
    assert!(
        rewritten.contains("a&apos;b-$Number$.m4s'"),
        "single-quoted template attribute must preserve &apos;: {rewritten}"
    );
    // Verify the nested `<BaseURL>1080p/</BaseURL>` resolved against `https://cdn.test/root/`, not `origin.test`.
    let session = proxy.active_session.lock().unwrap().clone().unwrap();
    let table = session.resources.lock().unwrap();
    assert!(
        table
            .by_url
            .contains_key(&Url::parse("https://cdn.test/root/1080p/").unwrap()),
        "expected nested BaseURL https://cdn.test/root/1080p/ in {:?}",
        table.by_url.keys().collect::<Vec<_>>()
    );
    origin_handle.join().unwrap();
}
