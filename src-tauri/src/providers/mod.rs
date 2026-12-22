use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

const URI_COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub(crate) const ADDON_URL_INVALID_MESSAGE: &str =
    "Invalid addon URL. Please provide a valid http(s) or stremiro:// URL.";
pub(crate) const MAGNET_PREFIX: &str = "magnet:";
pub(crate) const CONTENT_HASH_URN_PREFIX: &str = "urn:btih:";

pub(crate) fn encode_uri_component(s: &str) -> std::borrow::Cow<'_, str> {
    percent_encoding::utf8_percent_encode(s, URI_COMPONENT).into()
}

/// Per-field tolerance: one malformed value drops to `None` without losing siblings.
pub(crate) fn lenient_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?
        .and_then(|value| serde_json::from_value::<T>(value).ok()))
}

/// Saturating `usize` → `u64` widening for response-size budget comparisons.
pub(crate) fn usize_to_u64_saturating(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// Trim + char-bound + empty-reject for untrusted provider fields.
pub(crate) fn trim_to_max(value: &str, max_chars: usize) -> Option<String> {
    let trimmed = value.trim();
    let end = if trimmed.len() <= max_chars {
        trimmed.len()
    } else {
        trimmed
            .char_indices()
            .nth(max_chars)
            .map_or(trimmed.len(), |(index, _)| index)
    };
    // Truncation can expose trailing whitespace; trimming it keeps normalization idempotent.
    let trimmed = trimmed[..end].trim_end();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// `trim_to_max` for optional fields — an all-empty result becomes `None`.
pub(crate) fn bound_optional(value: Option<String>, max_chars: usize) -> Option<String> {
    value.and_then(|value| {
        // Byte length bounds char count: an already-trimmed short value keeps its buffer.
        if !value.is_empty() && value.len() <= max_chars && value.trim().len() == value.len() {
            Some(value)
        } else {
            trim_to_max(&value, max_chars)
        }
    })
}

/// Whitespace-only text counts as missing.
pub(crate) fn non_blank(value: &str) -> bool {
    !value.trim().is_empty()
}

/// `non_blank` for optional fields, for `or_else` fallback chains.
pub(crate) fn non_blank_opt(value: Option<&str>) -> Option<&str> {
    value.filter(|text| non_blank(text))
}

/// `/manifest.json` suffix for addon-URL normalization (case-insensitive, trailing-slash tolerant).
pub(crate) const MANIFEST_JSON_SUFFIX: &str = "/manifest.json";

pub(crate) fn has_manifest_suffix(path: &str) -> bool {
    let trimmed = path.trim_end_matches('/');
    trimmed.len() >= MANIFEST_JSON_SUFFIX.len()
        && trimmed
            .get(trimmed.len() - MANIFEST_JSON_SUFFIX.len()..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(MANIFEST_JSON_SUFFIX))
}

pub(crate) fn strip_manifest_suffix(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if has_manifest_suffix(trimmed) {
        &trimmed[..trimmed.len() - MANIFEST_JSON_SUFFIX.len()]
    } else {
        trimmed
    }
}

/// Dedup-push for ordered string sets; empty values never enter.
pub(crate) fn push_unique(values: &mut Vec<String>, value: impl AsRef<str> + Into<String>) {
    let candidate = value.as_ref();
    if candidate.is_empty() || values.iter().any(|existing| existing == candidate) {
        return;
    }

    values.push(value.into());
}

/// Poison-recovering mutex lock: a panicking holder must not wedge later callers.
pub(crate) fn lock_or_recover<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Shared retry contract: one back-off retry before a transport failure earns
/// `FetchFailureCooldown`; a full-timeout attempt skips the retry.
pub(crate) const FETCH_ATTEMPTS: u8 = 2;
pub(crate) const FETCH_RETRY_BACKOFF: Duration = Duration::from_millis(800);

/// `TooLarge` is deterministic (a retry re-reads the same bytes); `Read` is a
/// transient mid-stream error. Callers classify by variant, not message text.
pub(crate) enum BoundedBodyError {
    TooLarge(String),
    Read(String),
}

impl BoundedBodyError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::TooLarge(message) | Self::Read(message) => message,
        }
    }
}

/// Read a response body with a content-length pre-check and a streaming cap
/// so oversized untrusted payloads are rejected before allocation.
/// `too_large_error` receives the declared content length when sent.
pub(crate) async fn read_bounded_body(
    response: reqwest::Response,
    max_bytes: usize,
    too_large_error: impl Fn(Option<u64>) -> String,
) -> Result<Vec<u8>, BoundedBodyError> {
    let declared_length = response.content_length();
    if declared_length.is_some_and(|length| length > usize_to_u64_saturating(max_bytes)) {
        return Err(BoundedBodyError::TooLarge(too_large_error(declared_length)));
    }

    // Pre-size from the declared length; chunked reads would otherwise double-grow up to the cap.
    let mut bytes = Vec::with_capacity(
        declared_length
            .unwrap_or(0)
            .min(usize_to_u64_saturating(max_bytes)) as usize,
    );
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|error| {
            BoundedBodyError::Read(format!(
                "Failed to read response body: {}",
                error.without_url()
            ))
        })?;
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BoundedBodyError::TooLarge(too_large_error(None)));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct MediaItem {
    pub id: String,
    pub title: String,
    // `None` omits rather than emits `null` — the TS contract is `field?: T`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    /// Ranking signal re-derived from `year` on load — serialized for sorting;
    /// inbound values are ignored (every ingress re-derives it).
    #[serde(
        rename = "primaryYear",
        skip_serializing_if = "Option::is_none",
        skip_deserializing
    )]
    pub primary_year: Option<u32>,
    #[serde(rename = "displayYear", skip_serializing_if = "Option::is_none")]
    pub display_year: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genres: Option<Vec<String>>,
    // Request-local relevance from catalog credits; never persisted or accepted over IPC.
    #[serde(skip)]
    pub matches_search_credit: bool,
    // First claimant's declared catalog filter; request-local, never persisted or accepted over IPC.
    #[serde(skip)]
    pub catalog_genre: Option<Arc<str>>,
    #[serde(rename = "type")]
    pub type_: String,
}

// Serialize-only: meta payloads are parsed field-by-field (`parse_meta_item`),
// never serde-decoded — untrusted input can't reach `release_date`.
#[derive(Debug, Serialize, Clone)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct MediaDetails {
    pub id: String,
    #[serde(rename = "imdbId", skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(rename = "displayYear", skip_serializing_if = "Option::is_none")]
    pub display_year: Option<String>,
    /// `build_media_schedule` input only — never crosses IPC.
    #[serde(skip_serializing)]
    pub release_date: Option<String>,
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    #[serde(rename = "ratingPercent", skip_serializing_if = "Option::is_none")]
    pub rating_percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genres: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub awards: Option<String>,
    /// Derived by `normalize_media_details` from type/id/genre+country — addon
    /// input never sets it (parse writes `false`).
    #[serde(rename = "isAnime")]
    pub is_anime: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trailers: Option<Vec<Trailer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episodes: Option<Vec<Episode>>,
    #[serde(rename = "episodeArtwork", skip_serializing_if = "Option::is_none")]
    pub episode_artwork: Option<addon_resource::EpisodeArtworkPlan>,
    /// Season summary of the sorted `episodes` — populated iff `episodes` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seasons: Option<Vec<MediaSeason>>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MediaSeason {
    pub number: u32,
    pub start_index: usize,
    pub episode_count: usize,
}

#[derive(Debug, Serialize, Clone)]
pub(crate) struct Trailer {
    /// Strict 11-char YouTube video id; the frontend builds the embed URL.
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct Episode {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub season: u32,
    pub episode: u32,
    /// Raw addon air date; only the normalized `release_date` crosses IPC.
    #[serde(skip_serializing)]
    pub released: Option<String>,
    #[serde(rename = "releaseDate", skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    /// Backend-normalized playback lookup ID.
    #[serde(rename = "streamLookupId", skip_serializing_if = "Option::is_none")]
    pub stream_lookup_id: Option<String>,
    /// Backend-normalized source season for stream resolution.
    #[serde(rename = "streamSeason", skip_serializing_if = "Option::is_none")]
    pub stream_season: Option<u32>,
    /// Backend-normalized source episode for stream resolution.
    #[serde(rename = "streamEpisode", skip_serializing_if = "Option::is_none")]
    pub stream_episode: Option<u32>,
    /// Repair-only provider video identity; never changes public episode coordinates.
    #[serde(skip)]
    pub alternate_video_id: Option<String>,
}

/// Canonical IMDb title identity for provider lookups.
pub(crate) fn normalize_imdb_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let bytes = trimmed.as_bytes();
    if !(3..=32).contains(&bytes.len())
        || !bytes[..2].eq_ignore_ascii_case(b"tt")
        || !bytes[2..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }

    Some(trimmed.to_ascii_lowercase())
}

fn resolve_imdb_id(id: &str, imdb_id: Option<&str>) -> Option<String> {
    imdb_id
        .and_then(normalize_imdb_id)
        .or_else(|| normalize_imdb_id(id))
}

pub(crate) mod addon_manifest;
pub(crate) mod addon_resource;
pub(crate) mod addons;
mod anilist;
pub(crate) mod anime_ids;
pub(crate) mod anime_recommendations;
pub(crate) mod enrichment;
pub(crate) mod fetch_policy;
pub(crate) mod skip_times;
pub(crate) mod title_credits;
pub(crate) mod ttl_cache;
mod tvmaze;

/// First 4-ASCII-digit run at or after `start`, with the run's start index so
/// a caller can resume one byte later ("1232019" skips 1232, finds 2019).
fn first_ascii_year_run_from(text: &str, start: usize) -> Option<(usize, u32)> {
    for (offset, digits) in text.as_bytes().get(start..)?.windows(4).enumerate() {
        if digits.iter().all(u8::is_ascii_digit) {
            let year = digits
                .iter()
                .fold(0, |year, digit| year * 10 + u32::from(digit - b'0'));
            return Some((start + offset, year));
        }
    }

    None
}

/// Raw first-4-ASCII-digit-run scan — no range policy; callers own any bounds.
pub(crate) fn first_ascii_year_run(text: &str) -> Option<u32> {
    first_ascii_year_run_from(text, 0).map(|(_, year)| year)
}

pub(crate) fn extract_primary_year(value: Option<&str>) -> Option<u32> {
    let value = value?.trim();
    // An out-of-bounds run doesn't end the scan: the first in-bounds run wins.
    let mut start = 0;
    while let Some((index, year)) = first_ascii_year_run_from(value, start) {
        if (1889..=2100).contains(&year) {
            return Some(year);
        }
        start = index + 1;
    }

    None
}

/// reqwest runs `rustls-no-provider`: install the ring provider before any
/// `Client` builds (idempotent).
pub(crate) fn ensure_rustls_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub(crate) fn provider_http_builder() -> reqwest::ClientBuilder {
    ensure_rustls_crypto_provider();
    Client::builder()
        .redirect(fetch_policy::ssrf_redirect_policy())
        // Auto-Referer could carry a credential-bearing path or query to a redirect target.
        .referer(false)
}

pub(crate) fn build_provider_http_client(
    max_idle_per_host: Option<usize>,
) -> reqwest::Result<Client> {
    // Generic provider identity; the addon transport keeps its own Chrome version.
    let mut builder = provider_http_builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .pool_idle_timeout(Duration::from_secs(90));

    if let Some(max_idle_per_host) = max_idle_per_host {
        builder = builder.pool_max_idle_per_host(max_idle_per_host);
    }

    builder.build()
}

pub(crate) fn json_u64(value: Option<&serde_json::Value>) -> Option<u64> {
    match value? {
        serde_json::Value::Number(number) => number.as_u64(),
        serde_json::Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Shared disk-cache payload: `key` binds an enrichment file to its logical cache
/// key; subtitle entries omit it and keep their existing on-disk shape.
#[derive(Serialize, Deserialize)]
pub(crate) struct DiskEnvelope<'a> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub expires_at: std::time::SystemTime,
    #[serde(borrow)]
    pub response: &'a serde_json::value::RawValue,
}

/// Bounded read of one disk-cache file; oversize files are a miss. Callers hold their disk gate.
fn read_cache_file(path: &std::path::Path, max_bytes: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= max_bytes).then_some(bytes)
}

/// Writes one `.json` disk-cache file after evicting the oldest siblings down to
/// `max_entries`. Callers hold their disk gate. A victim that cannot be deleted
/// is skipped; if no room can be made, the optional cache write is skipped too.
pub(crate) fn write_cache_file(
    path: &std::path::Path,
    bytes: &[u8],
    max_entries: usize,
) -> Option<()> {
    let directory = path.parent()?;
    std::fs::create_dir_all(directory).ok()?;
    let files: Vec<_> = std::fs::read_dir(directory)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file = entry.path();
            (file != path && file.extension().is_some_and(|ext| ext == "json")).then(|| {
                let modified = entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                std::cmp::Reverse((modified, file))
            })
        })
        .collect();
    if files.len() >= max_entries {
        let mut excess = files.len() - max_entries + 1;
        let mut oldest = std::collections::BinaryHeap::from(files);
        while excess > 0 {
            let std::cmp::Reverse((_, victim)) = oldest.pop()?;
            if std::fs::remove_file(victim).is_ok() {
                excess -= 1;
            }
        }
    }
    std::fs::write(path, bytes).ok()
}

pub(crate) struct DiskCachePolicy {
    pub gate: &'static std::sync::Mutex<()>,
    pub max_file_bytes: usize,
    pub max_body_bytes: usize,
    pub max_entries: usize,
    pub max_ttl: Duration,
}

pub(crate) fn read_disk_envelope<T>(
    policy: &DiskCachePolicy,
    path: &std::path::Path,
    expected_key: Option<&str>,
    decode: impl FnOnce(&str) -> Option<T>,
) -> Option<(T, std::time::SystemTime)> {
    let bytes = {
        let _guard = lock_or_recover(policy.gate);
        read_cache_file(path, policy.max_file_bytes)?
    };
    let envelope: DiskEnvelope = serde_json::from_slice(&bytes).ok()?;
    if expected_key.is_some_and(|key| envelope.key.as_deref() != Some(key))
        || envelope.response.get().len() > policy.max_body_bytes
    {
        return None;
    }
    let remaining = envelope
        .expires_at
        .duration_since(std::time::SystemTime::now())
        .ok()?;
    // A farther-future stamp than the producer TTL is forged - reject it.
    if remaining > policy.max_ttl {
        return None;
    }
    Some((decode(envelope.response.get())?, envelope.expires_at))
}

pub(crate) fn write_disk_envelope(
    policy: &DiskCachePolicy,
    path: &std::path::Path,
    key: Option<String>,
    body: &[u8],
    expires_at: std::time::SystemTime,
    still_fresh: impl FnOnce() -> bool,
) -> Option<()> {
    if body.len() > policy.max_body_bytes {
        return None;
    }
    let response = serde_json::from_slice(body).ok()?;
    let bytes = serde_json::to_vec(&DiskEnvelope {
        key,
        expires_at,
        response,
    })
    .ok()?;
    if bytes.len() > policy.max_file_bytes {
        return None;
    }
    let _guard = lock_or_recover(policy.gate);
    if !still_fresh() {
        return None;
    }
    write_cache_file(path, &bytes, policy.max_entries)
}
