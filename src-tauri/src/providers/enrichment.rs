use super::fetch_policy::{cooldown_from_now, retry_after_delay, unix_now_secs};
use super::ttl_cache::{hash_segment, InFlight, TtlCache};
use super::{lock_or_recover, read_bounded_body};
use reqwest::{Client, RequestBuilder, StatusCode};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// External metadata/id services sharing one transport, cache and policy.
/// Scoped to these fixed providers - this is not a general request framework.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Arm,
    Kitsu,
    Tvmaze,
    AniList,
}

impl Source {
    fn index(self) -> usize {
        match self {
            Self::Arm => 0,
            Self::Kitsu => 1,
            Self::Tvmaze => 2,
            Self::AniList => 3,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Arm => "arm",
            Self::Kitsu => "kitsu",
            Self::Tvmaze => "tvmaze",
            Self::AniList => "anilist",
        }
    }

    fn base_url(self) -> &'static str {
        match self {
            Self::Arm => "https://arm.haglund.dev",
            Self::Kitsu => "https://kitsu.io/api/edge",
            Self::Tvmaze => "https://api.tvmaze.com",
            Self::AniList => "https://graphql.anilist.co",
        }
    }

    /// Minimum gap between proactive request starts; `None` = no artificial gap.
    fn min_request_gap(self) -> Option<Duration> {
        match self {
            // 30/min live rate - -2 s spacing; 20/10s - -500 ms.
            Self::AniList => Some(Duration::from_secs(2)),
            // 20/10s counting redirects: lookup entails a real second hop.
            Self::Tvmaze => Some(Duration::from_secs(1)),
            _ => None,
        }
    }
}

const MEMORY_ENTRIES: usize = 128;
const FULL_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const EMPTY_TTL: Duration = Duration::from_secs(60 * 60);
const FAILURE_TTL: Duration = Duration::from_secs(30);
const FAILURE_ENTRIES: usize = 128;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_BODY_BYTES: usize = 256 * 1024;
const DISK_MAX_ENTRIES: usize = 128;
const DISK_MAX_BYTES: usize = MAX_BODY_BYTES + 1024;
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(30);
const TRANSIENT_ERROR: &str = "Enrichment data is temporarily unavailable.";
const TOO_LARGE_ERROR: &str = "Enrichment response too large.";

// All filesystem work runs on blocking workers under this one gate.
static DISK_GATE: Mutex<()> = Mutex::new(());

/// Raw upstream bytes plus the expiry the producer assigned; the TtlCache
/// entry's own TTL only bounds retention - the inner stamp governs validity
/// so a disk hit can never extend a shorter original lifetime.
struct CachedBody {
    bytes: Arc<[u8]>,
    expires_at: SystemTime,
    persisted_to_disk: bool,
}

type CompactBody = fn(Vec<u8>) -> Result<Vec<u8>, String>;

/// One managed enrichment transport: bounded memory + disk caches, per-key
/// single-flight, per-source pacing and cooldowns. Fixed provider roots only.
pub(crate) struct EnrichmentClient {
    client: LazyLock<reqwest::Result<Client>>,
    #[cfg(test)]
    base_urls: [String; 4],
    cache: TtlCache<Arc<CachedBody>>,
    failures: TtlCache<String>,
    disk_dir: Option<PathBuf>,
    in_flight: InFlight,
    cooldowns: Mutex<[Option<Instant>; 4]>,
    gates: [tokio::sync::Mutex<Instant>; 4],
}

impl EnrichmentClient {
    pub(crate) fn purge_expired_caches(&self) {
        self.cache.purge_expired();
        self.failures.purge_expired();
        let mut cooldowns = lock_or_recover(&self.cooldowns);
        let now = Instant::now();
        for slot in cooldowns.iter_mut() {
            if slot.is_some_and(|until| until <= now) {
                *slot = None;
            }
        }
    }

    /// Evicts RAM copies that are safely backed on disk when the app is idle in tray.
    /// Diskless clients (or entries whose disk write failed) retain their memory entries.
    pub(crate) fn trim_idle_memory(&self) {
        if self.disk_dir.is_none() {
            return;
        }
        self.cache.retain(|entry| !entry.persisted_to_disk);
    }

    pub(crate) fn new(cache_dir: Option<PathBuf>) -> Self {
        Self {
            client: LazyLock::new(|| super::build_provider_http_client(Some(2))),
            #[cfg(test)]
            base_urls: [
                Source::Arm.base_url().to_string(),
                Source::Kitsu.base_url().to_string(),
                Source::Tvmaze.base_url().to_string(),
                Source::AniList.base_url().to_string(),
            ],
            cache: TtlCache::new(MEMORY_ENTRIES, FULL_TTL, EMPTY_TTL),
            failures: TtlCache::new(FAILURE_ENTRIES, FAILURE_TTL, FAILURE_TTL),
            disk_dir: cache_dir.map(|dir| dir.join("enrichment-v1")),
            in_flight: InFlight::default(),
            cooldowns: Mutex::new([None; 4]),
            gates: std::array::from_fn(|_| tokio::sync::Mutex::new(Instant::now())),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_base_url(&mut self, source: Source, url: String) {
        self.base_urls[source.index()] = url;
    }

    pub(crate) fn base_url(&self, source: Source) -> &str {
        #[cfg(test)]
        {
            &self.base_urls[source.index()]
        }
        #[cfg(not(test))]
        {
            source.base_url()
        }
    }

    fn http_client(&self) -> Result<&Client, String> {
        self.client
            .as_ref()
            .map_err(|_| TRANSIENT_ERROR.to_string())
    }

    pub(crate) fn get<'a>(
        &'a self,
        url: &'a str,
    ) -> impl FnOnce() -> Result<RequestBuilder, String> + 'a {
        move || Ok(self.http_client()?.get(url).timeout(REQUEST_TIMEOUT))
    }

    /// POST builder for AniList GraphQL queries (serialized body + Content-Type).
    pub(crate) fn post_json<'a>(
        &'a self,
        url: &'a str,
        body: Vec<u8>,
    ) -> impl FnOnce() -> Result<RequestBuilder, String> + 'a {
        move || {
            Ok(self
                .http_client()?
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .timeout(REQUEST_TIMEOUT))
        }
    }

    #[cfg(test)]
    pub(crate) fn cooldown_until(&self, source: Source) -> Option<Instant> {
        lock_or_recover(&self.cooldowns)[source.index()]
    }

    fn cooling_down(&self, source: Source) -> bool {
        let mut cooldowns = lock_or_recover(&self.cooldowns);
        let slot = &mut cooldowns[source.index()];
        match *slot {
            Some(until) if until > Instant::now() => true,
            Some(_) => {
                *slot = None;
                false
            }
            None => false,
        }
    }

    fn note_cooldown(&self, source: Source, until: Instant) {
        let mut cooldowns = lock_or_recover(&self.cooldowns);
        let slot = &mut cooldowns[source.index()];
        *slot = Some(slot.map_or(until, |existing| existing.max(until)));
    }

    fn cached(&self, key: &str) -> Option<Arc<CachedBody>> {
        self.cache
            .get(key)
            .filter(|entry| entry.expires_at > SystemTime::now())
    }

    /// Cached-load: decode runs on every path (fresh, memory, disk) so disk
    /// data is never trusted blindly. `decode` returns the value plus a
    /// definitive-empty flag that picks the shorter TTL.
    pub(crate) async fn load<T>(
        &self,
        key: &str,
        source: Source,
        request: impl FnOnce() -> Result<RequestBuilder, String> + Send,
        decode: impl Fn(&[u8]) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        self.load_compacted(key, source, request, MAX_BODY_BYTES, None, decode)
            .await
    }

    /// `load` for upstream bodies above the cache bound: a fresh body of up to
    /// `max_body` bytes passes through `compact`, and only its output - held
    /// to the cache bound - is decoded and cached.
    pub(crate) async fn load_compacted<T>(
        &self,
        key: &str,
        source: Source,
        request: impl FnOnce() -> Result<RequestBuilder, String> + Send,
        max_body: usize,
        compact: Option<CompactBody>,
        decode: impl Fn(&[u8]) -> Result<(T, bool), String>,
    ) -> Result<T, String> {
        if let Some(hit) = self.cached(key) {
            return decode(&hit.bytes).map(|(value, _)| value);
        }
        let failure_key = format!("{}:{}", source.name(), key);
        if let Some(error) = self.failures.get(&failure_key) {
            return Err(error);
        }
        let key_lock = self.in_flight.claim(key);
        let _permit = key_lock.lock().await;
        if let Some(hit) = self.cached(key) {
            return decode(&hit.bytes).map(|(value, _)| value);
        }
        if let Some(error) = self.failures.get(&failure_key) {
            return Err(error);
        }
        if let Some((body, expires_at)) = self.read_disk(key).await {
            let entry = Arc::new(CachedBody {
                bytes: body,
                expires_at,
                persisted_to_disk: true,
            });
            let value = decode(&entry.bytes).map(|(value, is_empty)| (entry, value, is_empty));
            if let Ok((entry, value, is_empty)) = value {
                let ttl = entry
                    .expires_at
                    .duration_since(SystemTime::now())
                    .unwrap_or_default()
                    .min(if is_empty { EMPTY_TTL } else { FULL_TTL });
                self.cache.put_for(key, entry, ttl, || true);
                return Ok(value);
            }
            // Undecodable disk bytes: fall through to a fresh fetch.
        }
        if self.cooling_down(source) {
            return Err(TRANSIENT_ERROR.to_string());
        }
        // One gate per origin serializes pacing AND the whole HTTP read;
        // the cooldown is re-checked under it so a 429 stamped by a
        // concurrent caller still blocks this request.
        let mut gate = self.gates[source.index()].lock().await;
        if self.cooling_down(source) {
            return Err(TRANSIENT_ERROR.to_string());
        }
        if let Some(gap) = source.min_request_gap() {
            let now = Instant::now();
            if *gate > now {
                tokio::time::sleep(*gate - now).await;
            }
            *gate = Instant::now() + gap;
        }
        let fetched = self.fetch(request()?, source, max_body).await;
        drop(gate);
        // Compaction parses, filters, and rewrites up to `max_body` bytes of
        // JSON on one thread — blocking work, so it joins disk IO on the
        // blocking pool instead of the runtime worker.
        let fetched = match (fetched, compact) {
            (Ok(body), Some(compact)) => tokio::task::spawn_blocking(move || {
                let body = compact(body)?;
                if body.len() > MAX_BODY_BYTES {
                    return Err(TOO_LARGE_ERROR.to_string());
                }
                Ok(body)
            })
            .await
            .unwrap_or_else(|error| Err(format!("compaction task failed: {error}"))),
            (fetched, _) => fetched,
        };
        let failed = |error: String| {
            crate::operational_log::log_warn(
                "enrichment",
                source.name(),
                "request_failed",
                &[crate::operational_log::field("error", &error)],
            );
            self.failures
                .put(&failure_key, error.clone(), true, || true);
            Err(error)
        };
        match fetched
            .and_then(|body| decode(&body).map(|(value, is_empty)| (body, value, is_empty)))
        {
            Ok((body, value, is_empty)) => {
                let body = Arc::<[u8]>::from(body);
                // Memory and disk share the original expiry.
                let expires_at = SystemTime::now() + if is_empty { EMPTY_TTL } else { FULL_TTL };
                let persisted_to_disk = self.write_disk(key, body.clone(), expires_at).await;
                self.cache.put(
                    key,
                    Arc::new(CachedBody {
                        bytes: body,
                        expires_at,
                        persisted_to_disk,
                    }),
                    is_empty,
                    || true,
                );
                Ok(value)
            }
            Err(error) => failed(error),
        }
    }

    /// Returns the raw body; the expiry stamp is assigned by `load` after
    /// decode, once definitive-empty is known. 404 maps to canonical `null`
    /// bytes so decoders see one "definitive miss" shape.
    async fn fetch(
        &self,
        request: RequestBuilder,
        source: Source,
        max_body: usize,
    ) -> Result<Vec<u8>, String> {
        let response = match request.send().await {
            Ok(response) => response,
            Err(_) => {
                self.note_cooldown(source, cooldown_from_now(DEFAULT_COOLDOWN));
                return Err(TRANSIENT_ERROR.to_string());
            }
        };
        let status = response.status();
        self.check_anilist_exhaustion(response.headers(), source);
        if status == StatusCode::NOT_FOUND {
            return Ok(b"null".to_vec());
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            self.note_cooldown(
                source,
                cooldown_from_now(retry_after_delay(response.headers(), DEFAULT_COOLDOWN)),
            );
            return Err(TRANSIENT_ERROR.to_string());
        }
        if status == StatusCode::REQUEST_TIMEOUT || status.is_server_error() {
            self.note_cooldown(source, cooldown_from_now(DEFAULT_COOLDOWN));
            return Err(TRANSIENT_ERROR.to_string());
        }
        if !status.is_success() {
            return Err(TRANSIENT_ERROR.to_string());
        }
        read_bounded_body(response, max_body, |_| TOO_LARGE_ERROR.to_string())
            .await
            .map_err(|error| {
                if matches!(&error, super::BoundedBodyError::Read(_)) {
                    self.note_cooldown(source, cooldown_from_now(DEFAULT_COOLDOWN));
                }
                error.into_message()
            })
    }

    fn check_anilist_exhaustion(&self, headers: &reqwest::header::HeaderMap, source: Source) {
        if source != Source::AniList {
            return;
        }
        let remaining = headers
            .get("x-ratelimit-remaining")
            .and_then(|value| value.to_str().ok());
        if remaining != Some("0") {
            return;
        }
        let reset = headers
            .get("x-ratelimit-reset")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        if let Some(epoch) = reset {
            self.note_cooldown(
                source,
                cooldown_from_now(Duration::from_secs(epoch.saturating_sub(unix_now_secs()))),
            );
        }
    }

    async fn read_disk(&self, key: &str) -> Option<(Arc<[u8]>, SystemTime)> {
        let path = self.disk_path(key)?;
        let key = key.to_string();
        tokio::task::spawn_blocking(move || {
            super::read_disk_envelope(&DISK_POLICY, &path, Some(&key), |raw| {
                Some(Arc::from(raw.as_bytes()))
            })
        })
        .await
        .ok()?
    }

    fn disk_path(&self, key: &str) -> Option<PathBuf> {
        Some(
            self.disk_dir
                .as_ref()?
                .join(format!("{}.json", hash_segment(key))),
        )
    }

    async fn write_disk(&self, key: &str, body: Arc<[u8]>, expires_at: SystemTime) -> bool {
        let Some(path) = self.disk_path(key) else {
            return false;
        };
        let key = key.to_string();
        tokio::task::spawn_blocking(move || {
            super::write_disk_envelope(&DISK_POLICY, &path, Some(key), &body, expires_at, || true)
                .is_some()
        })
        .await
        .unwrap_or(false)
    }
}

const DISK_POLICY: super::DiskCachePolicy = super::DiskCachePolicy {
    gate: &DISK_GATE,
    max_file_bytes: DISK_MAX_BYTES,
    max_body_bytes: MAX_BODY_BYTES,
    max_entries: DISK_MAX_ENTRIES,
    max_ttl: FULL_TTL,
};

#[cfg(test)]
fn read_disk_envelope(path: &std::path::Path, key: &str) -> Option<(Arc<[u8]>, SystemTime)> {
    super::read_disk_envelope(&DISK_POLICY, path, Some(key), |raw| {
        Some(Arc::from(raw.as_bytes()))
    })
}

#[cfg(test)]
fn write_disk_envelope(path: &std::path::Path, bytes: &[u8]) -> Option<()> {
    let _guard = lock_or_recover(&DISK_GATE);
    super::write_cache_file(path, bytes, DISK_MAX_ENTRIES)
}

#[cfg(test)]
mod tests;
