//! Loopback HTTP/1.1 media proxy owned by Rust so `libmpv` does not receive
//! addon request headers and proxied playback loads route through Rust's TLS stack.
//!
//! Every playback load gets an ephemeral random session token bound to
//! `127.0.0.1`. Rust performs upstream HTTP(S) fetches via `reqwest`
//! (`rustls` + platform verifier + system proxy), enforces `fetch_policy`
//! redirect and same-origin rules across redirects and rewritten UTF-8 HLS/DASH
//! manifests (up to `MAX_MANIFEST_BYTES` on 200 or full-file 206 responses),
//! and streams media bytes to `libmpv` with `Range` and keep-alive.

use crate::providers::fetch_policy::{
    is_local_address, redirect_target_allowed, resolve_redirect_url, same_origin_for_proxy_headers,
    MAX_REDIRECT_HOPS,
};
use crate::providers::lock_or_recover;
use futures_util::StreamExt;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, StatusCode, Url};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OnceCell};

const REQUEST_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const UPSTREAM_RESPONSE_TIMEOUT: Duration = Duration::from_secs(20);
const UPSTREAM_BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const LOCAL_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REQUEST_HEADER_BYTES: usize = 16 * 1024;
const MAX_REQUEST_HEADERS: usize = 64;
const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_REWRITTEN_BYTES: usize = MAX_MANIFEST_BYTES * 2;
const MAX_DASH_DEPTH: usize = 64;
const MANIFEST_SNIFF_BYTES: usize = 512;
const MAX_SESSION_RESOURCES: usize = 16_384;
const MAX_CONCURRENT_CONNECTIONS: usize = 64;
const DEFAULT_RESOURCE_SUFFIX: &str = "stream";

static GLOBAL_PROXY: OnceCell<Arc<MediaProxy>> = OnceCell::const_new();

pub(super) async fn global_proxy() -> Result<Arc<MediaProxy>, String> {
    GLOBAL_PROXY
        .get_or_try_init(|| async {
            let client = build_proxy_upstream_client()?;
            MediaProxy::start_with_client(client).await
        })
        .await
        .map(Arc::clone)
}

pub(super) fn clear_global_session() {
    if let Some(proxy) = GLOBAL_PROXY.get() {
        proxy.clear_session();
    }
}

fn build_proxy_upstream_client() -> Result<Client, String> {
    crate::providers::ensure_rustls_crypto_provider();
    Client::builder()
        .user_agent("libmpv")
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .build()
        .map_err(|_| "Could not initialize the media proxy HTTP client.".to_string())
}

struct RegisteredResource {
    url: Arc<Url>,
    suffix: String,
    effective_base: Option<Url>,
}

#[derive(Default)]
struct ResourceTable {
    next_id: u64,
    by_id: HashMap<u64, RegisteredResource>,
    by_url: HashMap<Arc<Url>, u64>,
    eviction_order: VecDeque<u64>,
}

impl ResourceTable {
    fn register(&mut self, url: Url) -> (u64, String) {
        if let Some(&id) = self.by_url.get(&url) {
            return (id, self.by_id[&id].suffix.clone());
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let suffix = safe_resource_suffix(&url);
        let url = Arc::new(url);
        self.by_url.insert(Arc::clone(&url), id);
        self.by_id.insert(
            id,
            RegisteredResource {
                url,
                suffix: suffix.clone(),
                effective_base: None,
            },
        );
        // Resource zero is the session root and must survive child eviction.
        if id != 0 {
            self.eviction_order.push_back(id);
        }
        while self.by_id.len() > MAX_SESSION_RESOURCES {
            let Some(evicted_id) = self.eviction_order.pop_front() else {
                break;
            };
            if let Some(entry) = self.by_id.remove(&evicted_id) {
                self.by_url.remove(&entry.url);
            }
        }
        (id, suffix)
    }

    fn target(&self, id: u64, tail: Option<&str>) -> Option<(Url, bool)> {
        let entry = self.by_id.get(&id)?;
        let direct = tail.is_none_or(|value| value == entry.suffix);
        let base = if direct {
            entry.url.as_ref()
        } else {
            entry.effective_base.as_ref().unwrap_or(&entry.url)
        };
        Some((base.clone(), direct))
    }

    fn update_effective_base(&mut self, id: u64, base: &Url) {
        if let Some(entry) = self.by_id.get_mut(&id) {
            entry.effective_base = (base != entry.url.as_ref()).then(|| base.clone());
        }
    }
}

struct ProxySession {
    token: String,
    initial_url: Url,
    headers: HeaderMap,
    resources: Mutex<ResourceTable>,
    revoked: AtomicBool,
    cancel: Notify,
}

impl ProxySession {
    fn new(initial_url: Url, headers: HeaderMap) -> (Self, String) {
        let token = format!(
            "{:032x}{:032x}",
            uuid::Uuid::new_v4().as_u128(),
            uuid::Uuid::new_v4().as_u128()
        );
        let mut table = ResourceTable::default();
        let (_, suffix) = table.register(initial_url.clone());
        (
            Self {
                token,
                initial_url,
                headers,
                resources: Mutex::new(table),
                revoked: AtomicBool::new(false),
                cancel: Notify::new(),
            },
            suffix,
        )
    }

    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        self.cancel.notify_waiters();
    }

    fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }

    async fn cancelled(&self) {
        let notified = self.cancel.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_revoked() {
            return;
        }
        notified.await;
    }

    fn register_child(&self, url: Url, port: u16, absolute: bool) -> String {
        let (id, suffix) = lock_or_recover(&self.resources).register(url);
        if absolute {
            format!("http://127.0.0.1:{port}/s/{}/{id}/{suffix}", self.token)
        } else {
            format!("/s/{}/{id}/{suffix}", self.token)
        }
    }

    fn register_base_dir(&self, url: Url, port: u16) -> String {
        let (id, _) = lock_or_recover(&self.resources).register(url);
        format!("http://127.0.0.1:{port}/s/{}/{id}/", self.token)
    }
}

pub(super) struct MediaProxy {
    port: u16,
    client: Client,
    active_session: Mutex<Option<Arc<ProxySession>>>,
    connection_limit: Arc<tokio::sync::Semaphore>,
}

impl MediaProxy {
    pub(super) async fn start_with_client(client: Client) -> Result<Arc<Self>, String> {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|_| "Could not bind the local media proxy.".to_string())?;
        let port = listener
            .local_addr()
            .map_err(|_| "Could not determine the local media proxy port.".to_string())?
            .port();
        let proxy = Arc::new(Self {
            port,
            client,
            active_session: Mutex::new(None),
            connection_limit: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CONNECTIONS)),
        });
        let accept_proxy = Arc::clone(&proxy);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _peer)) = listener.accept().await else {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let Ok(permit) = Arc::clone(&accept_proxy.connection_limit).try_acquire_owned()
                else {
                    drop(stream);
                    continue;
                };
                let conn_proxy = Arc::clone(&accept_proxy);
                tokio::spawn(async move {
                    let _permit = permit;
                    conn_proxy.serve_connection(stream).await;
                });
            }
        });
        Ok(proxy)
    }

    pub(super) fn reject_self_target(&self, url: &Url) -> Result<(), String> {
        if is_proxy_self_target(url, self.port) {
            return Err("mpv stream URL cannot target the local media proxy".to_string());
        }
        Ok(())
    }

    pub(super) fn open_session(&self, initial_url: Url, headers: HeaderMap) -> Url {
        let (session, suffix) = ProxySession::new(initial_url, headers);
        let url_str = format!(
            "http://127.0.0.1:{}/s/{}/0/{suffix}",
            self.port, session.token
        );
        let previous = lock_or_recover(&self.active_session).replace(Arc::new(session));
        if let Some(previous) = previous {
            previous.revoke();
        }
        Url::parse(&url_str).expect("loopback proxy URL is always valid")
    }

    pub(super) fn clear_session(&self) {
        if let Some(previous) = lock_or_recover(&self.active_session).take() {
            previous.revoke();
        }
    }

    #[cfg(test)]
    pub(super) fn port(&self) -> u16 {
        self.port
    }

    async fn serve_connection(&self, mut stream: TcpStream) {
        let mut read_buf = Vec::with_capacity(2048);
        loop {
            let request = match read_http_request(&mut stream, &mut read_buf).await {
                Ok(Some(req)) => req,
                Ok(None) => break,
                Err(status) => {
                    let _ = write_simple_response(&mut stream, status, true).await;
                    break;
                }
            };
            let keep_alive = self.handle_request(&mut stream, request).await;
            if !keep_alive {
                break;
            }
        }
    }

    async fn handle_request(&self, stream: &mut TcpStream, req: ParsedRequest) -> bool {
        let expected_host = format!("127.0.0.1:{}", self.port);
        if !req
            .host
            .as_deref()
            .is_some_and(|host| host.eq_ignore_ascii_case(&expected_host))
        {
            let _ = write_simple_response(stream, StatusCode::FORBIDDEN, true).await;
            return false;
        }
        let method = match req.method.as_str() {
            "GET" => Method::GET,
            "HEAD" => Method::HEAD,
            _ => {
                let _ = write_simple_response(stream, StatusCode::METHOD_NOT_ALLOWED, true).await;
                return false;
            }
        };

        let Some(session) = lock_or_recover(&self.active_session).clone() else {
            let _ = write_simple_response(stream, StatusCode::FORBIDDEN, true).await;
            return false;
        };

        let Some((token, resource_id, rest)) = parse_proxy_target(&req.target) else {
            let _ = write_simple_response(stream, StatusCode::NOT_FOUND, !req.keep_alive).await;
            return req.keep_alive;
        };
        if !constant_time_eq(token.as_bytes(), session.token.as_bytes()) {
            let _ = write_simple_response(stream, StatusCode::FORBIDDEN, true).await;
            return false;
        }

        let Some((base, is_direct_resource)) =
            lock_or_recover(&session.resources).target(resource_id, rest)
        else {
            let _ = write_simple_response(stream, StatusCode::NOT_FOUND, !req.keep_alive).await;
            return req.keep_alive;
        };

        let target_url = if let Some(tail) = rest.filter(|_| !is_direct_resource) {
            let Ok(resolved) = resolve_redirect_url(&base, tail) else {
                let _ = write_simple_response(stream, StatusCode::BAD_REQUEST, true).await;
                return false;
            };
            if !redirect_target_allowed(&session.initial_url, &base, &resolved)
                || is_proxy_self_target(&resolved, self.port)
            {
                let _ = write_simple_response(stream, StatusCode::FORBIDDEN, true).await;
                return false;
            }
            resolved
        } else {
            base
        };

        let (effective_url, mut response) = match self
            .fetch_upstream(&session, method.clone(), target_url, &req.forward_headers)
            .await
        {
            Ok(result) => result,
            Err(status) => {
                let _ = write_simple_response(stream, status, !req.keep_alive).await;
                return req.keep_alive;
            }
        };

        if is_direct_resource {
            lock_or_recover(&session.resources).update_effective_base(resource_id, &effective_url);
        }

        let status = response.status();
        let declared_len = response.content_length();
        let mut headers = std::mem::take(response.headers_mut());

        if method == Method::HEAD
            || status == StatusCode::NO_CONTENT
            || status == StatusCode::NOT_MODIFIED
            || status.is_informational()
        {
            let content_length = headers
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            return write_response_headers(
                &session,
                stream,
                status,
                &headers,
                content_length,
                false,
                req.keep_alive,
            )
            .await
            .is_ok()
                && req.keep_alive;
        }

        let content_type = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();

        // libmpv/FFmpeg routinely sends `Range: bytes=0-` even for manifests.
        // Rewrite full 200 responses and full-file 206 (`bytes 0-(N-1)/N`) responses.
        let is_full_partial_manifest =
            status == StatusCode::PARTIAL_CONTENT && is_full_content_range(&headers);
        let candidate_manifest = (status == StatusCode::OK || is_full_partial_manifest)
            && declared_len.is_none_or(|len| len <= MAX_MANIFEST_BYTES as u64);

        let mut body_stream = response.bytes_stream();
        let mut sniff_chunks = Vec::new();
        let mut sniff_len = 0usize;
        let mut manifest_kind = None;

        if candidate_manifest {
            if let Some(hint) = classify_manifest_hint(content_type, &effective_url) {
                manifest_kind = Some(hint);
            } else {
                // Keep waiting on split manifest prefixes, but release ordinary media immediately.
                let mut sniff_buf = Vec::with_capacity(MANIFEST_SNIFF_BYTES);
                while sniff_buf.len() < MANIFEST_SNIFF_BYTES {
                    match next_stream_chunk(&session, &mut body_stream).await {
                        ChunkRead::Data(chunk) => {
                            if chunk.is_empty() {
                                continue;
                            }
                            let take = (MANIFEST_SNIFF_BYTES - sniff_buf.len()).min(chunk.len());
                            sniff_buf.extend_from_slice(&chunk[..take]);
                            sniff_len = sniff_len.saturating_add(chunk.len());
                            sniff_chunks.push(chunk);
                            if !could_start_manifest(&sniff_buf) {
                                break;
                            }
                        }
                        ChunkRead::Eof => break,
                        ChunkRead::Error => {
                            let _ =
                                write_simple_response(stream, StatusCode::BAD_GATEWAY, true).await;
                            return false;
                        }
                        ChunkRead::Cancelled => return false,
                    }
                }
                if sniff_chunks.is_empty() {
                    return write_response_headers(
                        &session,
                        stream,
                        status,
                        &headers,
                        Some(0),
                        false,
                        req.keep_alive,
                    )
                    .await
                    .is_ok()
                        && req.keep_alive;
                }
                manifest_kind = sniff_manifest_bytes(&sniff_buf);
            }
        }

        if let Some(kind) = manifest_kind {
            if sniff_len > MAX_MANIFEST_BYTES {
                let _ = write_simple_response(stream, StatusCode::BAD_GATEWAY, true).await;
                return false;
            }
            let mut body = Vec::with_capacity(
                declared_len
                    .unwrap_or(sniff_len as u64)
                    .min(MAX_MANIFEST_BYTES as u64) as usize,
            );
            for chunk in sniff_chunks {
                body.extend_from_slice(&chunk);
            }
            loop {
                match next_stream_chunk(&session, &mut body_stream).await {
                    ChunkRead::Data(chunk) => {
                        if body.len().saturating_add(chunk.len()) > MAX_MANIFEST_BYTES {
                            let _ =
                                write_simple_response(stream, StatusCode::BAD_GATEWAY, true).await;
                            return false;
                        }
                        body.extend_from_slice(&chunk);
                    }
                    ChunkRead::Eof => break,
                    ChunkRead::Error => {
                        let _ = write_simple_response(stream, StatusCode::BAD_GATEWAY, true).await;
                        return false;
                    }
                    ChunkRead::Cancelled => return false,
                }
            }

            let rewritten = match (kind, std::str::from_utf8(&body)) {
                (ManifestKind::Hls, Ok(text)) if looks_like_hls_text(text) => {
                    rewrite_hls_playlist(text, &effective_url, &session, self.port)
                }
                (ManifestKind::Dash, Ok(text)) if looks_like_dash_text(text) => {
                    rewrite_dash_mpd(text, &effective_url, &session, self.port)
                }
                // A misleading extension or MIME type must not corrupt ordinary media.
                _ => {
                    return stream_buffered_body(
                        &session,
                        stream,
                        status,
                        &headers,
                        &body,
                        req.keep_alive,
                    )
                    .await
                }
            };
            drop(body);

            let rewritten = match rewritten {
                Ok(text) => text,
                Err(status) => {
                    let _ = write_simple_response(stream, status, !req.keep_alive).await;
                    return req.keep_alive;
                }
            };

            let rewritten_bytes = rewritten.as_bytes();
            let response_status = if is_full_partial_manifest {
                if let Some(end) = rewritten_bytes.len().checked_sub(1) {
                    if let Ok(value) =
                        HeaderValue::from_str(&format!("bytes 0-{end}/{}", rewritten_bytes.len()))
                    {
                        headers.insert(reqwest::header::CONTENT_RANGE, value);
                    }
                    StatusCode::PARTIAL_CONTENT
                } else {
                    headers.remove(reqwest::header::CONTENT_RANGE);
                    StatusCode::OK
                }
            } else {
                status
            };

            return stream_buffered_body(
                &session,
                stream,
                response_status,
                &headers,
                rewritten_bytes,
                req.keep_alive,
            )
            .await;
        }

        // Passthrough streaming for binary media, partial ranges, and non-200 replies.
        let use_chunked = declared_len.is_none();
        if write_response_headers(
            &session,
            stream,
            status,
            &headers,
            declared_len,
            use_chunked,
            req.keep_alive,
        )
        .await
        .is_err()
        {
            return false;
        }

        for chunk in sniff_chunks {
            if write_stream_chunk(&session, stream, &chunk, use_chunked)
                .await
                .is_err()
            {
                return false;
            }
        }

        loop {
            match next_stream_chunk(&session, &mut body_stream).await {
                ChunkRead::Data(chunk) => {
                    if write_stream_chunk(&session, stream, &chunk, use_chunked)
                        .await
                        .is_err()
                    {
                        return false;
                    }
                }
                ChunkRead::Eof => break,
                ChunkRead::Error | ChunkRead::Cancelled => return false,
            }
        }

        if use_chunked
            && write_all_cancellable(&session, stream, b"0\r\n\r\n")
                .await
                .is_err()
        {
            return false;
        }
        req.keep_alive && !session.is_revoked()
    }

    async fn fetch_upstream(
        &self,
        session: &ProxySession,
        method: Method,
        initial_target: Url,
        forward_headers: &HeaderMap,
    ) -> Result<(Url, reqwest::Response), StatusCode> {
        let mut current = initial_target;
        if is_proxy_self_target(&current, self.port) {
            return Err(StatusCode::FORBIDDEN);
        }

        for _ in 0..=MAX_REDIRECT_HOPS {
            if session.is_revoked() {
                return Err(StatusCode::FORBIDDEN);
            }
            let mut request = self.client.request(method.clone(), current.clone());
            if same_origin_for_proxy_headers(&session.initial_url, &current) {
                request = request.headers(session.headers.clone());
            }
            for (name, value) in forward_headers {
                request = request.header(name, value);
            }
            if forward_headers.contains_key(reqwest::header::RANGE) {
                // Keep byte offsets exact: transparent decompression would shift Content-Range.
                request = request.header(reqwest::header::ACCEPT_ENCODING, "identity");
            }

            let response = tokio::select! {
                biased;
                _ = session.cancelled() => return Err(StatusCode::FORBIDDEN),
                res = tokio::time::timeout(UPSTREAM_RESPONSE_TIMEOUT, request.send()) => {
                    res.map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
                        .map_err(|_| StatusCode::BAD_GATEWAY)?
                }
            };

            if !matches!(
                response.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                return Ok((current, response));
            }

            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or(StatusCode::BAD_GATEWAY)?;
            let next =
                resolve_redirect_url(&current, location).map_err(|_| StatusCode::BAD_GATEWAY)?;
            if next.as_str().len() > MAX_REQUEST_HEADER_BYTES {
                return Err(StatusCode::BAD_GATEWAY);
            }
            if !redirect_target_allowed(&session.initial_url, &current, &next)
                || is_proxy_self_target(&next, self.port)
            {
                return Err(StatusCode::FORBIDDEN);
            }
            drop(response);
            current = next;
        }

        Err(StatusCode::BAD_GATEWAY)
    }
}

enum ChunkRead<B> {
    Data(B),
    Eof,
    Error,
    Cancelled,
}

async fn next_stream_chunk<S, B>(session: &ProxySession, body_stream: &mut S) -> ChunkRead<B>
where
    S: futures_util::Stream<Item = reqwest::Result<B>> + Unpin,
{
    tokio::select! {
        biased;
        _ = session.cancelled() => ChunkRead::Cancelled,
        res = tokio::time::timeout(UPSTREAM_BODY_IDLE_TIMEOUT, body_stream.next()) => {
            match res {
                Ok(Some(Ok(chunk))) => ChunkRead::Data(chunk),
                Ok(None) => ChunkRead::Eof,
                Ok(Some(Err(_))) | Err(_) => ChunkRead::Error,
            }
        }
    }
}

async fn write_all_timed(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    tokio::time::timeout(LOCAL_WRITE_TIMEOUT, stream.write_all(bytes))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "local write timed out"))?
}

async fn write_all_cancellable(
    session: &ProxySession,
    stream: &mut TcpStream,
    bytes: &[u8],
) -> std::io::Result<()> {
    tokio::select! {
        biased;
        _ = session.cancelled() => Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionAborted,
            "session revoked",
        )),
        res = write_all_timed(stream, bytes) => res,
    }
}

fn is_full_content_range(headers: &HeaderMap) -> bool {
    let Some(raw) = headers
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some(spec) = raw.trim().strip_prefix("bytes ") else {
        return false;
    };
    let Some((range_part, total_part)) = spec.trim().split_once('/') else {
        return false;
    };
    let Some((start_str, end_str)) = range_part.split_once('-') else {
        return false;
    };
    let (Ok(start), Ok(end), Ok(total)) = (
        start_str.trim().parse::<u64>(),
        end_str.trim().parse::<u64>(),
        total_part.trim().parse::<u64>(),
    ) else {
        return false;
    };
    start == 0 && total > 0 && end.checked_add(1) == Some(total)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManifestKind {
    Hls,
    Dash,
}

fn classify_manifest_hint(content_type: &str, url: &Url) -> Option<ManifestKind> {
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    if [
        "application/vnd.apple.mpegurl",
        "application/x-mpegurl",
        "audio/mpegurl",
        "audio/x-mpegurl",
    ]
    .iter()
    .any(|kind| media_type.eq_ignore_ascii_case(kind))
    {
        return Some(ManifestKind::Hls);
    }
    if media_type.eq_ignore_ascii_case("application/dash+xml") {
        return Some(ManifestKind::Dash);
    }
    let (_, ext) = url.path().rsplit_once('.')?;
    if ext.eq_ignore_ascii_case("m3u8") || ext.eq_ignore_ascii_case("m3u") {
        return Some(ManifestKind::Hls);
    }
    ext.eq_ignore_ascii_case("mpd")
        .then_some(ManifestKind::Dash)
}

fn could_start_manifest(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(text) => {
            let start = manifest_text_start(text);
            start.is_empty() || start.starts_with(['#', '<'])
        }
        Err(error) => error.error_len().is_none(),
    }
}

fn sniff_manifest_bytes(bytes: &[u8]) -> Option<ManifestKind> {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        // The sniff window may end inside a character. The full body is checked before rewriting.
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    if looks_like_hls_text(text) {
        return Some(ManifestKind::Hls);
    }
    if looks_like_dash_text(text) {
        return Some(ManifestKind::Dash);
    }
    None
}

fn manifest_text_start(text: &str) -> &str {
    text.trim_start_matches('\u{feff}').trim_start()
}

fn looks_like_hls_text(text: &str) -> bool {
    manifest_text_start(text)
        .lines()
        .next()
        .is_some_and(|line| line.trim_end() == "#EXTM3U")
}

fn looks_like_dash_text(text: &str) -> bool {
    let trimmed = manifest_text_start(text);
    if !(trimmed.starts_with('<')) {
        return false;
    }
    if trimmed.contains("<MPD") {
        return true;
    }
    // Support XML namespace prefixes on the root element, e.g. `<mpd:MPD ...>`.
    let bytes = trimmed.as_bytes();
    let mut cursor = 0usize;
    while let Some(rel) = trimmed[cursor..].find(":MPD") {
        let pos = cursor + rel;
        let after = pos + 4;
        let valid_after = bytes
            .get(after)
            .is_some_and(|b| matches!(b, b'>' | b' ' | b'\t' | b'\r' | b'\n'));
        if valid_after {
            let mut ns_start = pos;
            while ns_start > 0
                && matches!(
                    bytes[ns_start - 1],
                    b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'
                )
            {
                ns_start -= 1;
            }
            if ns_start > 0 && ns_start < pos && bytes[ns_start - 1] == b'<' {
                return true;
            }
        }
        cursor = after;
    }
    false
}

fn resolve_and_validate_child(
    session: &ProxySession,
    playlist_url: &Url,
    raw_uri: &str,
    port: u16,
) -> Result<Url, StatusCode> {
    let resolved =
        resolve_redirect_url(playlist_url, raw_uri.trim()).map_err(|_| StatusCode::BAD_GATEWAY)?;
    if resolved.as_str().len() > MAX_REQUEST_HEADER_BYTES {
        return Err(StatusCode::BAD_GATEWAY);
    }
    if !redirect_target_allowed(&session.initial_url, playlist_url, &resolved)
        || is_proxy_self_target(&resolved, port)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(resolved)
}

fn rewrite_hls_playlist(
    playlist: &str,
    playlist_url: &Url,
    session: &ProxySession,
    port: u16,
) -> Result<String, StatusCode> {
    let content = playlist.trim_start_matches('\u{feff}');
    let mut output = String::with_capacity(content.len() + 256);

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            output.push_str(line);
        } else if trimmed.starts_with('#') {
            if trimmed.starts_with("#EXT-X-") && line.contains("URI=\"") {
                rewrite_hls_uri_attributes(line, playlist_url, session, port, &mut output)?;
            } else {
                output.push_str(line);
            }
        } else {
            let child = resolve_and_validate_child(session, playlist_url, trimmed, port)?;
            output.push_str(&session.register_child(child, port, false));
        }
        output.push('\n');
        if output.len() > MAX_REWRITTEN_BYTES {
            return Err(StatusCode::BAD_GATEWAY);
        }
    }
    if !content.ends_with('\n') && output.ends_with('\n') {
        output.pop();
    }
    Ok(output)
}

fn rewrite_hls_uri_attributes(
    line: &str,
    playlist_url: &Url,
    session: &ProxySession,
    port: u16,
    output: &mut String,
) -> Result<(), StatusCode> {
    let mut cursor = 0usize;
    let bytes = line.as_bytes();

    while let Some(rel_pos) = line[cursor..].find("URI=\"") {
        let match_start = cursor + rel_pos;
        let valid_boundary =
            match_start == 0 || matches!(bytes[match_start - 1], b':' | b',' | b' ' | b'\t');
        let value_start = match_start + 5;
        let Some(rel_end) = line[value_start..].find('"') else {
            break;
        };
        let value_end = value_start + rel_end;
        if !valid_boundary {
            output.push_str(&line[cursor..=value_end]);
            cursor = value_end + 1;
            continue;
        }
        let raw_uri = &line[value_start..value_end];
        let child = resolve_and_validate_child(session, playlist_url, raw_uri, port)?;
        let proxied = session.register_child(child, port, false);
        output.push_str(&line[cursor..value_start]);
        output.push_str(&proxied);
        if output.len() > MAX_REWRITTEN_BYTES {
            return Err(StatusCode::BAD_GATEWAY);
        }
        output.push('"');
        cursor = value_end + 1;
    }

    output.push_str(&line[cursor..]);
    Ok(())
}

fn rewrite_dash_mpd(
    xml: &str,
    mpd_url: &Url,
    session: &ProxySession,
    port: u16,
) -> Result<String, StatusCode> {
    let mut output = String::with_capacity(xml.len() + 128);
    let mut cursor = 0usize;
    let mut scope_bases: Vec<(&str, Url, Option<Url>)> = vec![("", mpd_url.clone(), None)];

    while let Some(rel_lt) = xml[cursor..].find('<') {
        if output.len() > MAX_REWRITTEN_BYTES {
            return Err(StatusCode::BAD_GATEWAY);
        }
        let tag_start = cursor + rel_lt;
        let rest = &xml[tag_start..];
        if rest.starts_with("<!--") {
            let Some(end_rel) = rest.find("-->") else {
                break;
            };
            let next_pos = tag_start + end_rel + 3;
            output.push_str(&xml[cursor..next_pos]);
            cursor = next_pos;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let Some(end_rel) = rest.find("]]>") else {
                break;
            };
            let next_pos = tag_start + end_rel + 3;
            output.push_str(&xml[cursor..next_pos]);
            cursor = next_pos;
            continue;
        }
        let Some(gt_rel) = rest.find('>') else {
            break;
        };
        let tag_end = tag_start + gt_rel + 1;
        let tag_inner = xml[tag_start + 1..tag_end - 1].trim();
        if tag_inner.starts_with('?') || tag_inner.starts_with('!') {
            output.push_str(&xml[cursor..tag_end]);
            cursor = tag_end;
            continue;
        }

        if let Some(closing) = tag_inner.strip_prefix('/') {
            let close_name = closing.trim();
            if scope_bases.len() > 1 {
                if let Some(idx) = scope_bases
                    .iter()
                    .rposition(|(name, _, _)| *name == close_name)
                {
                    if idx > 0 {
                        scope_bases.truncate(idx);
                    }
                }
            }
            output.push_str(&xml[cursor..tag_end]);
            cursor = tag_end;
            continue;
        }

        let self_closing = tag_inner.ends_with('/');
        let raw_name = tag_inner
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        let local_name = raw_name.rsplit_once(':').map_or(raw_name, |(_, l)| l);

        if local_name == "BaseURL" && !self_closing {
            let close_tag = format!("</{raw_name}>");
            let close_rel = xml[tag_end..]
                .find(&close_tag)
                .ok_or(StatusCode::BAD_GATEWAY)?;
            let value_end = tag_end + close_rel;
            let raw = unescape_xml_entities(xml[tag_end..value_end].trim());
            output.push_str(&xml[cursor..tag_end]);
            if !raw.is_empty() {
                let inherited = scope_bases.last().map_or(mpd_url, |(_, url, _)| url);
                let child = resolve_and_validate_child(session, inherited, &raw, port)?;
                if let Some((_, _, active_base)) = scope_bases.last_mut() {
                    active_base.get_or_insert_with(|| child.clone());
                }
                let proxied = if child.path().ends_with('/') {
                    session.register_base_dir(child, port)
                } else {
                    session.register_child(child, port, true)
                };
                output.push_str(&proxied);
            }
            output.push_str(&close_tag);
            cursor = value_end + close_tag.len();
            continue;
        }

        let base = scope_bases.last().map_or(mpd_url, |(_, inherited, own)| {
            own.as_ref().unwrap_or(inherited)
        });
        output.push_str(&xml[cursor..tag_start]);
        rewrite_dash_url_attributes(&xml[tag_start..tag_end], base, session, port, &mut output)?;
        if !self_closing && !raw_name.is_empty() {
            if scope_bases.len() > MAX_DASH_DEPTH {
                return Err(StatusCode::BAD_GATEWAY);
            }
            scope_bases.push((raw_name, base.clone(), None));
        }
        cursor = tag_end;
    }

    output.push_str(&xml[cursor..]);
    if output.len() > MAX_REWRITTEN_BYTES {
        return Err(StatusCode::BAD_GATEWAY);
    }
    Ok(output)
}

fn rewrite_dash_url_attributes(
    tag: &str,
    base: &Url,
    session: &ProxySession,
    port: u16,
    output: &mut String,
) -> Result<(), StatusCode> {
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\s([^\s=/'"<>]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
            .expect("valid XML attribute regex")
    });
    let mut cursor = 0;
    for captures in ATTRIBUTE.captures_iter(tag) {
        if !matches!(
            &captures[1],
            "media" | "initialization" | "sourceURL" | "index" | "xlink:href"
        ) {
            continue;
        }
        let Some(value) = captures.get(2).or_else(|| captures.get(3)) else {
            continue;
        };
        let raw = unescape_xml_entities(value.as_str());
        let uri = raw.trim();
        let path = uri.split(['?', '#']).next().unwrap_or_default();
        // A parent reference can move above the resource ID in the loopback URL.
        if !uri.starts_with('/')
            && !uri.starts_with('?')
            && !path.split('/').any(|component| component == "..")
            && !uri.split_once("://").is_some_and(|(scheme, _)| {
                scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
            })
        {
            continue;
        }
        output.push_str(&tag[cursor..value.start()]);
        let child = resolve_and_validate_child(session, base, uri, port)?;
        // Keep DASH substitutions in the path mpv sees, while registering the directory.
        let path = child.path();
        let query = child.query();
        if path.contains('$') || query.is_some_and(|query| query.contains('$')) {
            let prefix = path.split('$').next().unwrap_or(path);
            let split = prefix.rfind('/').map_or(0, |slash| slash + 1);
            let (prefix, suffix) = path.split_at(split);
            let mut directory = child.clone();
            directory.set_path(prefix);
            directory.set_query(None);
            directory.set_fragment(None);
            output.push_str(&session.register_base_dir(directory, port));
            output.push_str(&escape_xml_attr(suffix));
            if let Some(query) = query {
                output.push('?');
                output.push_str(&escape_xml_attr(query));
            }
        } else {
            output.push_str(&session.register_child(child, port, true));
        }
        cursor = value.end();
        if output.len() > MAX_REWRITTEN_BYTES {
            return Err(StatusCode::BAD_GATEWAY);
        }
    }
    output.push_str(&tag[cursor..]);
    Ok(())
}

fn unescape_xml_entities(input: &str) -> std::borrow::Cow<'_, str> {
    if !input.contains('&') {
        return input.into();
    }
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .into()
}

fn escape_xml_attr(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn is_proxy_self_target(url: &Url, proxy_port: u16) -> bool {
    is_local_address(url) && url.port_or_known_default() == Some(proxy_port)
}

fn safe_resource_suffix(url: &Url) -> String {
    let segment = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or("");
    let Some((_, ext)) = segment.rsplit_once('.') else {
        return DEFAULT_RESOURCE_SUFFIX.to_string();
    };
    if (1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        format!("{DEFAULT_RESOURCE_SUFFIX}.{}", ext.to_ascii_lowercase())
    } else {
        DEFAULT_RESOURCE_SUFFIX.to_string()
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn parse_proxy_target(target: &str) -> Option<(&str, u64, Option<&str>)> {
    let rest = target.strip_prefix("/s/")?;
    let (token, after_token) = rest.split_once('/')?;
    if token.is_empty() {
        return None;
    }
    let (id_str, tail) = match after_token.split_once('/') {
        Some((id, tail)) if !tail.is_empty() => (id, Some(tail)),
        Some((id, _)) => (id, None),
        None => (after_token, None),
    };
    let id = id_str.parse::<u64>().ok()?;
    Some((token, id, tail))
}

struct ParsedRequest {
    method: String,
    target: String,
    host: Option<String>,
    keep_alive: bool,
    forward_headers: HeaderMap,
}

async fn read_http_request(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
) -> Result<Option<ParsedRequest>, StatusCode> {
    let header_end = tokio::time::timeout(REQUEST_HEADER_TIMEOUT, async {
        loop {
            if let Some(pos) = find_header_end(buf) {
                if pos > MAX_REQUEST_HEADER_BYTES {
                    return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
                }
                return Ok(Some(pos));
            }
            if buf.len() >= MAX_REQUEST_HEADER_BYTES + 4 {
                return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
            }
            let max_read = (MAX_REQUEST_HEADER_BYTES + 4 - buf.len()).min(2048);
            let mut chunk = [0u8; 2048];
            let read = stream
                .read(&mut chunk[..max_read])
                .await
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            if read == 0 {
                return if buf.is_empty() {
                    Ok(None)
                } else {
                    Err(StatusCode::BAD_REQUEST)
                };
            }
            buf.extend_from_slice(&chunk[..read]);
        }
    })
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)??;

    let Some(header_end) = header_end else {
        return Ok(None);
    };

    let header_bytes = &buf[..header_end];
    let header_text = std::str::from_utf8(header_bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or(StatusCode::BAD_REQUEST)?;
    let mut parts = request_line.split(' ');
    let method = parts.next().ok_or(StatusCode::BAD_REQUEST)?.to_string();
    let target = parts.next().ok_or(StatusCode::BAD_REQUEST)?.to_string();
    let version = parts.next().ok_or(StatusCode::BAD_REQUEST)?;
    if parts.next().is_some()
        || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
        || !target.starts_with('/')
        || target
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let mut host = None;
    let mut seen_content_length = false;
    let mut connection_header = None;
    let mut forward_headers = HeaderMap::new();
    let mut count = 0usize;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_REQUEST_HEADERS {
            return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
        }
        let (name, value) = line.split_once(':').ok_or(StatusCode::BAD_REQUEST)?;
        // RFC 9112 §5.1: no whitespace is allowed between the field name and colon.
        if name.is_empty()
            || name
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            if host.is_some() {
                return Err(StatusCode::BAD_REQUEST);
            }
            host = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            // Only bodiless GET/HEAD requests are permitted; reject framed bodies to prevent smuggling.
            return Err(StatusCode::BAD_REQUEST);
        } else if name.eq_ignore_ascii_case("content-length") {
            if seen_content_length {
                return Err(StatusCode::BAD_REQUEST);
            }
            seen_content_length = true;
            let parsed_len = value.parse::<u64>().map_err(|_| StatusCode::BAD_REQUEST)?;
            if parsed_len != 0 {
                return Err(StatusCode::BAD_REQUEST);
            }
        } else if name.eq_ignore_ascii_case("connection") {
            connection_header = Some(value.to_ascii_lowercase());
        } else if matches!(
            name.to_ascii_lowercase().as_str(),
            "range" | "if-range" | "if-none-match" | "if-modified-since"
        ) {
            if let (Ok(header_name), Ok(header_value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                forward_headers.insert(header_name, header_value);
            }
        }
    }

    let keep_alive = match version {
        "HTTP/1.1" => !connection_header
            .as_deref()
            .is_some_and(|v| v.split(',').any(|tok| tok.trim() == "close")),
        _ => connection_header
            .as_deref()
            .is_some_and(|v| v.split(',').any(|tok| tok.trim() == "keep-alive")),
    };

    buf.drain(..header_end + 4);

    Ok(Some(ParsedRequest {
        method,
        target,
        host,
        keep_alive,
        forward_headers,
    }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn write_simple_response(
    stream: &mut TcpStream,
    status: StatusCode,
    close: bool,
) -> std::io::Result<()> {
    let reason = status.canonical_reason().unwrap_or("Error");
    let conn = if close { "close" } else { "keep-alive" };
    let response = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Length: 0\r\nConnection: {conn}\r\n\r\n",
        status.as_u16()
    );
    write_all_timed(stream, response.as_bytes()).await?;
    if close {
        let _ = stream.shutdown().await;
    }
    Ok(())
}

const FORWARDED_RESPONSE_HEADERS: &[HeaderName] = &[
    reqwest::header::CONTENT_TYPE,
    reqwest::header::CONTENT_RANGE,
    reqwest::header::ACCEPT_RANGES,
    reqwest::header::ETAG,
    reqwest::header::LAST_MODIFIED,
    reqwest::header::CACHE_CONTROL,
    reqwest::header::CONTENT_DISPOSITION,
];

async fn write_response_headers(
    session: &ProxySession,
    stream: &mut TcpStream,
    status: StatusCode,
    upstream_headers: &HeaderMap,
    content_length: Option<u64>,
    chunked: bool,
    keep_alive: bool,
) -> std::io::Result<()> {
    let reason = status.canonical_reason().unwrap_or("OK");
    let mut out = Vec::with_capacity(512);
    use std::io::Write;
    let _ = write!(out, "HTTP/1.1 {} {reason}\r\n", status.as_u16());
    for name in FORWARDED_RESPONSE_HEADERS {
        if let Some(value) = upstream_headers.get(name) {
            if let Ok(text) = value.to_str() {
                if !text.contains(['\r', '\n']) {
                    let _ = write!(out, "{name}: {text}\r\n");
                }
            }
        }
    }
    if chunked {
        out.extend_from_slice(b"Transfer-Encoding: chunked\r\n");
    } else if let Some(len) = content_length {
        let _ = write!(out, "Content-Length: {len}\r\n");
    }
    if keep_alive {
        out.extend_from_slice(b"Connection: keep-alive\r\n\r\n");
    } else {
        out.extend_from_slice(b"Connection: close\r\n\r\n");
    }
    write_all_cancellable(session, stream, &out).await
}

async fn write_stream_chunk(
    session: &ProxySession,
    stream: &mut TcpStream,
    chunk: &[u8],
    chunked: bool,
) -> std::io::Result<()> {
    if chunk.is_empty() {
        return Ok(());
    }
    if chunked {
        let header = format!("{:x}\r\n", chunk.len());
        write_all_cancellable(session, stream, header.as_bytes()).await?;
        write_all_cancellable(session, stream, chunk).await?;
        write_all_cancellable(session, stream, b"\r\n").await
    } else {
        write_all_cancellable(session, stream, chunk).await
    }
}

async fn stream_buffered_body(
    session: &ProxySession,
    stream: &mut TcpStream,
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    keep_alive: bool,
) -> bool {
    if write_response_headers(
        session,
        stream,
        status,
        headers,
        Some(body.len() as u64),
        false,
        keep_alive,
    )
    .await
    .is_err()
    {
        return false;
    }
    if !body.is_empty() && write_all_cancellable(session, stream, body).await.is_err() {
        return false;
    }
    keep_alive && !session.is_revoked()
}

#[cfg(test)]
mod tests;
