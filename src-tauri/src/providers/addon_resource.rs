use super::ttl_cache::{
    hash_segment, FetchContract, FetchFailure, FetchFailureCooldown, InFlight, TtlCache,
};
use super::{
    addon_manifest::{AddonCatalogCapability, AddonManifest},
    bound_optional, build_provider_http_client, encode_uri_component, strip_manifest_suffix,
    trim_to_max, Episode, MediaDetails, MediaItem, MediaSeason, Trailer, ADDON_URL_INVALID_MESSAGE,
    MAGNET_PREFIX,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{value::RawValue, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

/// 2MiB bound, ~3x headroom over measured catalog pages (decompressed,
/// 2026-09-03): series `top` ~537KB, `top` + `genre=Animation` ~695KB.
const CATALOG_MAX_BYTES: usize = 2 * 1024 * 1024;
const META_MAX_BYTES: usize = 4 * 1024 * 1024;
const SUBTITLE_MAX_BYTES: usize = 512 * 1024;
/// Catalog pages run ~0.5-0.7MiB decompressed — a tighter timeout misreads
/// slow international routes as dead hosts.
const RESOURCE_TIMEOUT_SECS: u64 = 20;
const CINEMETA_ARTWORK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CATALOG_ITEMS: usize = 500;
const MAX_EPISODES: usize = 2_000;
const MAX_TRAILERS: usize = 32;
const MAX_TRAILER_NAME_CHARS: usize = 80;
const MAX_GENRES: usize = 32;
const MAX_SEARCH_CREDIT_LINKS: usize = 72 + MAX_GENRES;
const MAX_STRING_CHARS: usize = 2_048;
const MAX_SERIALIZED_IMAGE_URL_CHARS: usize = MAX_STRING_CHARS * 4 * 3;
const MAX_ID_CHARS: usize = 256;
const MAX_LOOKUP_ID_CHARS: usize = crate::commands::MEDIA_ID_MAX_CHARS + 2 * (1 + 10);
const MAX_EXTRA_NAME_CHARS: usize = 64;
const MAX_EXTRA_VALUE_CHARS: usize = 256;
const MAX_EXTRAS: usize = 16;
const MAX_SUBTITLE_LABEL_CHARS: usize = 256;
const MAX_SUBTITLES_PER_ADDON: usize = 50;

/// Addon payloads are stable for minutes; empty answers get the shorter window so new content surfaces fast.
const RESOURCE_CACHE_TTL: Duration = Duration::from_secs(180);
const RESOURCE_CACHE_EMPTY_TTL: Duration = Duration::from_secs(30);
const META_CACHE_MAX_ENTRIES: usize = 48;
const CATALOG_CACHE_MAX_ENTRIES: usize = 48;
const SUBTITLE_CACHE_MAX_ENTRIES: usize = 64;
const SUBTITLE_DISK_MAX_BYTES: usize = SUBTITLE_MAX_BYTES + 128;
// All filesystem work runs on blocking workers; one gate bounds writers across clients.
static SUBTITLE_DISK_GATE: Mutex<()> = Mutex::new(());
// Transport failures apply to the addon across resource URLs.
const RESOURCE_FETCH_FAILURE_TTL: Duration = Duration::from_secs(30);
/// Negative-cache bound for deterministic per-request failures.
const RESOURCE_FAILURE_CACHE_MAX_ENTRIES: usize = 64;

/// The request URL embeds the (possibly credential-bearing) addon base, so cache keys keep only a hash segment.
fn resource_cache_key(resource: &str, url: &str) -> String {
    format!("{resource}:{}", hash_segment(url))
}

const SUBTITLE_DISK_POLICY: super::DiskCachePolicy = super::DiskCachePolicy {
    gate: &SUBTITLE_DISK_GATE,
    max_file_bytes: SUBTITLE_DISK_MAX_BYTES,
    max_body_bytes: SUBTITLE_MAX_BYTES,
    max_entries: SUBTITLE_CACHE_MAX_ENTRIES,
    max_ttl: RESOURCE_CACHE_TTL,
};

fn read_subtitle_disk(path: &Path) -> Option<(Arc<[AddonSubtitle]>, SystemTime)> {
    let (subtitles, expires_at) =
        super::read_disk_envelope(&SUBTITLE_DISK_POLICY, path, None, |raw| {
            // Disk is untrusted too: reapply the URL, item-count and field validation.
            let SubtitleResponse { subtitles } = serde_json::from_str(raw).ok()?;
            (!subtitles.is_empty()).then_some(subtitles)
        })?;
    (SystemTime::now() < expires_at).then_some((subtitles, expires_at))
}

fn write_subtitle_disk(
    path: &Path,
    bytes: &[u8],
    expires_at: SystemTime,
    generation: &AtomicU64,
    expected: u64,
) -> Option<()> {
    super::write_disk_envelope(&SUBTITLE_DISK_POLICY, path, None, bytes, expires_at, || {
        generation.load(Ordering::SeqCst) == expected && SystemTime::now() < expires_at
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogExtra {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CatalogPage {
    // Skip counts source entries, including cards rejected during parsing.
    pub source_item_count: usize,
    pub items: Vec<MediaItem>,
}

fn deserialize_optional_json<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    let raw = Option::<&RawValue>::deserialize(deserializer)?;
    Ok(raw.and_then(|raw| serde_json::from_str(raw.get()).ok()))
}

/// Card-only decode — search endpoints return full meta objects, so decoding
/// only card fields keeps memory proportional to what browse renders.
#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CatalogItemJson<'a> {
    id: Option<Value>,
    name: Option<Value>,
    #[serde(rename = "type")]
    type_: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    poster: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    background: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    logo: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    description: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    year: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    release_info: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    genre: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    genres: Option<Value>,
    #[serde(borrow)]
    links: Option<&'a RawValue>,
}

#[derive(Debug, Deserialize, Default)]
struct CatalogResponse<'a> {
    #[serde(borrow, default)]
    metas: CatalogItems<'a>,
}

#[derive(Debug, Default)]
struct CatalogItems<'a> {
    rows: Vec<(MediaItem, Option<&'a RawValue>)>,
    source_item_count: usize,
}

// Stop collecting at each resource's limit, but still validate the remaining JSON.
fn visit_raw_array<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    visit: impl FnMut(&'de RawValue) -> bool,
) -> Result<(), D::Error> {
    struct Rows<F>(F);
    impl<'de, F: FnMut(&'de RawValue) -> bool> serde::de::Visitor<'de> for Rows<F> {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an array")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            mut self,
            mut sequence: A,
        ) -> Result<(), A::Error> {
            while let Some(row) = sequence.next_element::<&RawValue>()? {
                if !(self.0)(row) {
                    while sequence.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    break;
                }
            }
            Ok(())
        }
    }
    deserializer.deserialize_seq(Rows(visit))
}

impl<'de: 'a, 'a> Deserialize<'de> for CatalogItems<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut items = Self::default();
        visit_raw_array(deserializer, |raw| {
            items.source_item_count += 1;
            let json = raw.get();
            if !json.starts_with(['{', '[']) {
                return true;
            }
            if let Ok(value) = serde_json::from_str::<CatalogItemJson<'_>>(json) {
                let links = value.links;
                if let Some(item) = parse_catalog_item(value) {
                    items.rows.push((item, links));
                }
            }
            items.rows.len() < MAX_CATALOG_ITEMS
        })?;
        Ok(items)
    }
}

#[derive(Debug, Deserialize, Default)]
struct MetaResponse<'a> {
    #[serde(borrow)]
    meta: Option<&'a RawValue>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SubtitleItem {
    id: Option<String>,
    url: Option<String>,
    lang: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    label: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    title: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    name: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    subtitle_file_name: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    movie_release_name: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    release_name: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    file_name: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_json")]
    filename: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
struct SubtitleResponse {
    #[serde(default, deserialize_with = "parse_subtitle_items")]
    subtitles: Arc<[AddonSubtitle]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AddonSubtitle {
    pub id: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl AddonSubtitle {
    pub(crate) fn dedup_identity(&self) -> (&str, &str, String) {
        let lang = self
            .lang
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_lowercase)
            .unwrap_or_default();
        (&self.id, &self.url, lang)
    }
}

/// Cooldown message served while an addon sits inside its failure window.
const RESOURCE_COOLDOWN_MESSAGE: &str =
    "Addon fetch skipped: the source is cooling down after a recent transport failure.";

pub(crate) struct AddonResourceClient {
    client: LazyLock<reqwest::Result<Client>>,
    // Shared parsed metadata; shape-specific clones happen outside the cache lock.
    meta_cache: TtlCache<Arc<MediaDetails>>,
    // A title that exhausted the priority grace should not pay it again on every open.
    meta_stragglers: TtlCache<()>,
    catalog_cache: TtlCache<Arc<CatalogPage>>,
    subtitle_cache: TtlCache<Arc<[AddonSubtitle]>>,
    subtitle_disk_dir: Option<PathBuf>,
    /// Per-addon cooldown keyed by base-URL hash — same contract as the transport's `fetch_failures`.
    fetch_failures: FetchFailureCooldown,
    /// Short-TTL negative cache — a deterministic failure (status, size cap,
    /// decode, missing meta) replays identically for the same request.
    failure_cache: TtlCache<String>,
    /// Single-flight locks keyed by request URL — followers wait on the
    /// leader and re-read the cache.
    in_flight: InFlight,
    /// Bumped by `clear_cache`: in-flight fetches must not repopulate cleared entries.
    generation: Arc<AtomicU64>,
}

/// Lite shape rebuilt field-by-field so a card hit never copies the discarded
/// episodes; a new `MediaDetails` field fails this literal on purpose. Credits stay:
/// the details hero paints from this shape and must not grow when the full one lands.
pub(crate) fn meta_for_shape(details: &MediaDetails, include_episodes: bool) -> MediaDetails {
    if include_episodes {
        return details.clone();
    }
    let mut trailers = details.trailers.clone();
    if let Some(trailers) = &mut trailers {
        trailers.sort_by_cached_key(|trailer| {
            preview_trailer_priority(trailer.name.as_deref(), &details.title)
        });
    }
    MediaDetails {
        id: details.id.clone(),
        imdb_id: details.imdb_id.clone(),
        title: details.title.clone(),
        poster: details.poster.clone(),
        backdrop: details.backdrop.clone(),
        logo: details.logo.clone(),
        year: details.year.clone(),
        display_year: details.display_year.clone(),
        release_date: details.release_date.clone(),
        type_: details.type_.clone(),
        description: details.description.clone(),
        rating: details.rating.clone(),
        rating_percent: details.rating_percent,
        runtime: details.runtime.clone(),
        genres: details.genres.clone(),
        country: details.country.clone(),
        awards: details.awards.clone(),
        is_anime: details.is_anime,
        trailers,
        episodes: None,
        episode_artwork: None,
        seasons: None,
    }
}

fn preview_trailer_priority(name: Option<&str>, media_title: &str) -> u8 {
    let Some(name) = name.filter(|name| !name.eq_ignore_ascii_case(media_title)) else {
        return 2;
    };
    let name = name.to_ascii_lowercase();
    let mut official = false;
    let mut trailer = false;
    let mut teaser = false;
    for word in name.split(|ch: char| !ch.is_ascii_alphanumeric()) {
        match word {
            "official" => official = true,
            "trailer" => trailer = true,
            "teaser" => teaser = true,
            "clip" | "featurette" | "interview" | "reaction" | "concept" | "fanmade" | "spot" => {
                return 4;
            }
            _ => {}
        }
    }
    match (teaser, trailer, official) {
        (true, _, _) => 3,
        (false, true, true) => 0,
        (false, true, false) => 1,
        _ => 2,
    }
}

impl AddonResourceClient {
    pub(crate) fn new() -> Self {
        Self {
            client: LazyLock::new(|| build_provider_http_client(Some(10))),
            meta_cache: TtlCache::new(
                META_CACHE_MAX_ENTRIES,
                RESOURCE_CACHE_TTL,
                RESOURCE_CACHE_EMPTY_TTL,
            ),
            meta_stragglers: TtlCache::new(
                META_CACHE_MAX_ENTRIES,
                RESOURCE_CACHE_EMPTY_TTL,
                RESOURCE_CACHE_EMPTY_TTL,
            ),
            catalog_cache: TtlCache::new(
                CATALOG_CACHE_MAX_ENTRIES,
                RESOURCE_CACHE_TTL,
                RESOURCE_CACHE_EMPTY_TTL,
            ),
            subtitle_cache: TtlCache::new(
                SUBTITLE_CACHE_MAX_ENTRIES,
                RESOURCE_CACHE_TTL,
                RESOURCE_CACHE_EMPTY_TTL,
            ),
            subtitle_disk_dir: None,
            fetch_failures: FetchFailureCooldown::new(RESOURCE_FETCH_FAILURE_TTL),
            // Failures take the short empty TTL: a fixed addon recovers fast.
            failure_cache: TtlCache::new(
                RESOURCE_FAILURE_CACHE_MAX_ENTRIES,
                RESOURCE_CACHE_EMPTY_TTL,
                RESOURCE_CACHE_EMPTY_TTL,
            ),
            in_flight: InFlight::default(),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn with_subtitle_cache_dir(cache_dir: Option<PathBuf>) -> Self {
        Self {
            subtitle_disk_dir: cache_dir.map(|directory| directory.join("subtitles-v1")),
            ..Self::new()
        }
    }

    /// Clear in-memory resource caches (e.g. addon set changed): bump the generation
    /// first so in-flight fetches can't repopulate; cooldowns clear too.
    /// Disk responses retain their exact source-URL key and original expiration.
    pub(crate) fn clear_cache(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.meta_cache.clear();
        self.meta_stragglers.clear();
        self.catalog_cache.clear();
        self.subtitle_cache.clear();
        self.failure_cache.clear();
        self.fetch_failures.clear();
    }

    pub(crate) fn purge_expired_caches(&self) {
        self.meta_cache.purge_expired();
        self.meta_stragglers.purge_expired();
        self.catalog_cache.purge_expired();
        self.subtitle_cache.purge_expired();
        self.failure_cache.purge_expired();
        self.fetch_failures.purge_expired();
    }

    pub(crate) fn cache_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub(crate) fn meta_is_recent_straggler(&self, base_url: &str, type_: &str, id: &str) -> bool {
        self.fetch_failures.cooling_down(&hash_segment(base_url))
            || self.meta_missed_grace(base_url, type_, id)
    }

    fn meta_cache_key(base_url: &str, type_: &str, id: &str) -> Option<String> {
        let url = build_resource_url(base_url, "meta", type_, id, &[]).ok()?;
        Some(resource_cache_key("meta", &url))
    }

    pub(crate) fn meta_missed_grace(&self, base_url: &str, type_: &str, id: &str) -> bool {
        Self::meta_cache_key(base_url, type_, id)
            .is_some_and(|key| self.meta_stragglers.get(&key).is_some())
    }

    pub(crate) fn cached_meta(
        &self,
        base_url: &str,
        type_: &str,
        id: &str,
    ) -> Option<Arc<MediaDetails>> {
        self.meta_cache
            .get(&Self::meta_cache_key(base_url, type_, id)?)
    }

    pub(crate) fn note_meta_straggler(
        &self,
        base_url: &str,
        type_: &str,
        id: &str,
        generation: u64,
    ) {
        if let Some(key) = Self::meta_cache_key(base_url, type_, id) {
            self.meta_stragglers
                .put(&key, (), false, || self.cache_generation() == generation);
        }
    }

    /// Shared fetch contract wired with this client's caches and resource policy.
    fn fetch_contract(&self) -> FetchContract<'_> {
        FetchContract {
            failure_cache: &self.failure_cache,
            fetch_failures: &self.fetch_failures,
            in_flight: &self.in_flight,
            generation: &self.generation,
            request_timeout: Duration::from_secs(RESOURCE_TIMEOUT_SECS),
            cooldown_message: RESOURCE_COOLDOWN_MESSAGE,
        }
    }

    // Command-owned normalization runs before insertion, never on a cache hit.
    pub(crate) async fn fetch_catalog(
        &self,
        base_url: &str,
        type_: &str,
        catalog_id: &str,
        extras: &[CatalogExtra],
        normalize: fn(MediaItem) -> MediaItem,
    ) -> Result<Arc<CatalogPage>, String> {
        let url = build_resource_url(base_url, "catalog", type_, catalog_id, extras)?;
        let cache_key = resource_cache_key("catalog", &url);
        let addon_key = hash_segment(base_url);
        self.fetch_contract()
            .run(
                &self.catalog_cache,
                &cache_key,
                &addon_key,
                |page| page.items.is_empty(),
                || async {
                    let what = format!("catalog {type_}/{catalog_id}");
                    let bytes =
                        fetch_bounded_json(&self.client, &url, &what, CATALOG_MAX_BYTES).await?;
                    let query = extras
                        .iter()
                        .find(|extra| extra.name == "search")
                        .map(|extra| {
                            crate::commands::search_commands::normalize_search_text(&extra.value)
                        });
                    tokio::task::spawn_blocking(move || {
                        let response: CatalogResponse<'_> = serde_json::from_slice(&bytes)
                            .map_err(|_| {
                                FetchFailure::Fatal("Invalid catalog response format.".to_string())
                            })?;
                        Ok(Arc::new(parse_catalog_page(
                            response,
                            normalize,
                            query.as_deref(),
                        )))
                    })
                    .await
                    .map_err(|_| {
                        FetchFailure::Fatal("Catalog response processing task failed.".to_string())
                    })?
                },
            )
            .await
    }

    pub(crate) async fn fetch_meta(
        &self,
        base_url: &str,
        type_: &str,
        id: &str,
        normalize: fn(MediaDetails) -> MediaDetails,
    ) -> Result<Arc<MediaDetails>, String> {
        let url = build_resource_url(base_url, "meta", type_, id, &[])?;
        let cache_key = resource_cache_key("meta", &url);
        let addon_key = hash_segment(base_url);
        self.fetch_contract()
            .run(
                &self.meta_cache,
                &cache_key,
                &addon_key,
                // Meta is success-or-error: a stored entry always earns the full TTL.
                |_| false,
                || async {
                    let what = format!("meta {type_}/{id}");
                    let bytes =
                        fetch_bounded_json(&self.client, &url, &what, META_MAX_BYTES).await?;
                    let details = tokio::task::spawn_blocking(move || {
                        let response: MetaResponse<'_> =
                            serde_json::from_slice(&bytes).map_err(|_| {
                                FetchFailure::Fatal("Invalid metadata response format.".to_string())
                            })?;
                        response
                            .meta
                            .and_then(parse_meta_item)
                            .map(normalize)
                            .map(Arc::new)
                            .ok_or_else(|| FetchFailure::Fatal("Metadata not found.".to_string()))
                    })
                    .await
                    .map_err(|_| {
                        FetchFailure::Fatal("Metadata response processing task failed.".to_string())
                    })??;
                    // Invalid payloads belong in the short failure cache, never the shared success cache.
                    validate_meta_identity(&details, type_, id)?;
                    Ok(details)
                },
            )
            .await
    }

    pub(crate) async fn repair_episode_artwork(
        &self,
        details: &mut MediaDetails,
        normalize: fn(MediaDetails) -> MediaDetails,
    ) -> Vec<bool> {
        let Some(artwork) = self.cinemeta_artwork_for(details, normalize).await else {
            return Vec::new();
        };
        merge_cinemeta_artwork(details, &artwork)
    }

    pub(crate) async fn cinemeta_artwork_for(
        &self,
        details: &MediaDetails,
        normalize: fn(MediaDetails) -> MediaDetails,
    ) -> Option<Arc<MediaDetails>> {
        let imdb_id = cinemeta_artwork_anchor(details)?;
        self.load_cinemeta_episode_artwork(&imdb_id, normalize)
            .await
    }

    async fn load_cinemeta_episode_artwork(
        &self,
        imdb_id: &str,
        normalize: fn(MediaDetails) -> MediaDetails,
    ) -> Option<Arc<MediaDetails>> {
        let artwork = tokio::time::timeout(
            CINEMETA_ARTWORK_TIMEOUT,
            self.fetch_meta(
                "https://cinemeta-live.strem.io",
                "series",
                imdb_id,
                normalize,
            ),
        )
        .await
        .ok()?
        .ok()?;
        (artwork.type_ == "series" && canonical_imdb_anchor(&artwork).as_deref() == Some(imdb_id))
            .then_some(artwork)
    }

    pub(crate) async fn fetch_subtitles(
        &self,
        base_url: &str,
        type_: &str,
        id: &str,
    ) -> Result<Arc<[AddonSubtitle]>, String> {
        let url = build_resource_url(base_url, "subtitles", type_, id, &[])?;
        let cache_key = resource_cache_key("subtitles", &url);
        let addon_key = hash_segment(base_url);
        if let Some(subtitles) = self.subtitle_cache.get(&cache_key) {
            return Ok(subtitles);
        }
        let generation = self.cache_generation();
        let disk_path = self
            .subtitle_disk_dir
            .as_ref()
            .map(|directory| directory.join(format!("{}.json", hash_segment(&cache_key))));
        if let Some(path) = disk_path.clone() {
            let cached = tokio::task::spawn_blocking(move || read_subtitle_disk(&path))
                .await
                .ok()
                .flatten();
            if self.cache_generation() != generation {
                return Err("Addon request was superseded. Please try again.".to_string());
            }
            if let Some((subtitles, expires_at)) = cached {
                if let Ok(ttl) = expires_at.duration_since(SystemTime::now()) {
                    self.subtitle_cache
                        .put_for(&cache_key, subtitles.clone(), ttl, || {
                            self.cache_generation() == generation
                        });
                    return Ok(subtitles);
                }
            }
        }
        self.fetch_contract()
            .run(
                &self.subtitle_cache,
                &cache_key,
                &addon_key,
                |subtitles| subtitles.is_empty(),
                || async {
                    let what = format!("subtitles {type_}/{id}");
                    let bytes =
                        fetch_bounded_json(&self.client, &url, &what, SUBTITLE_MAX_BYTES).await?;
                    let expires_at = SystemTime::now() + RESOURCE_CACHE_TTL;
                    let disk_path = disk_path.clone();
                    let cache_generation = self.generation.clone();
                    tokio::task::spawn_blocking(move || {
                        let SubtitleResponse { subtitles } = serde_json::from_slice(&bytes)
                            .map_err(|_| {
                                FetchFailure::Fatal("Invalid subtitle response format.".to_string())
                            })?;
                        if !subtitles.is_empty() {
                            if let Some(path) = disk_path {
                                let _ = write_subtitle_disk(
                                    &path,
                                    &bytes,
                                    expires_at,
                                    &cache_generation,
                                    generation,
                                );
                            }
                        }
                        Ok(subtitles)
                    })
                    .await
                    .map_err(|_| {
                        FetchFailure::Fatal("Subtitle response processing task failed.".to_string())
                    })?
                },
            )
            .await
    }
}

impl Default for AddonResourceClient {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn catalog_declares_extra(catalog: &AddonCatalogCapability, extra_name: &str) -> bool {
    catalog
        .extras
        .iter()
        .any(|extra| extra.name.eq_ignore_ascii_case(extra_name))
}

pub(crate) fn declared_catalog<'a>(
    snapshot: &'a AddonManifest,
    type_: &str,
    catalog_id: &str,
) -> Option<&'a AddonCatalogCapability> {
    snapshot
        .catalogs
        .iter()
        .find(|catalog| catalog.type_.eq_ignore_ascii_case(type_) && catalog.id == catalog_id)
        .or_else(|| {
            snapshot.catalogs.iter().find(|catalog| {
                catalog.type_.eq_ignore_ascii_case(type_)
                    && catalog.id.eq_ignore_ascii_case(catalog_id)
            })
        })
}

pub(crate) fn catalog_request_extras(
    catalog: &AddonCatalogCapability,
    mut extras: Vec<CatalogExtra>,
) -> Vec<CatalogExtra> {
    extras.retain_mut(|extra| {
        if !extra.name.eq_ignore_ascii_case("genre") {
            return true;
        }
        let Some(genre) = catalog
            .extras
            .iter()
            .find(|declared| declared.name.eq_ignore_ascii_case("genre"))
        else {
            return false;
        };
        if genre.options.is_empty() {
            return true;
        }
        let Some(option) = genre
            .options
            .iter()
            .find(|option| option.eq_ignore_ascii_case(&extra.value))
        else {
            return false;
        };
        extra.value.clone_from(option);
        true
    });
    if !extras
        .iter()
        .any(|extra| extra.name.eq_ignore_ascii_case("skip"))
        && catalog
            .extras
            .iter()
            .any(|extra| extra.name.eq_ignore_ascii_case("skip") && extra.is_required)
    {
        extras.push(CatalogExtra {
            name: "skip".to_string(),
            value: "0".to_string(),
        });
    }
    extras
}

pub(crate) fn validate_catalog_extras(
    catalog: &AddonCatalogCapability,
    extras: &[CatalogExtra],
) -> Result<(), String> {
    // `search` is a hard capability gate (an undeclaring catalog echoes bogus
    // rows); other extras are advisory — callers enforce unsupported filters locally.
    if extras
        .iter()
        .any(|extra| extra.name.eq_ignore_ascii_case("search"))
        && !catalog_declares_extra(catalog, "search")
    {
        return Err(format!(
            "Catalog {} does not declare extra search.",
            catalog.id
        ));
    }

    for required in catalog.extras.iter().filter(|extra| extra.is_required) {
        if !extras
            .iter()
            .any(|extra| extra.name.eq_ignore_ascii_case(&required.name))
        {
            return Err(format!(
                "Catalog {} requires extra {}.",
                catalog.id, required.name
            ));
        }
    }

    Ok(())
}

fn json_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => trim_to_max(text, MAX_STRING_CHARS),
        Value::Number(number) => trim_to_max(&number.to_string(), MAX_STRING_CHARS),
        _ => None,
    }
}

fn json_media_id(value: &Value) -> Option<String> {
    match value {
        Value::String(id) => crate::commands::normalize_media_id(id),
        Value::Number(id) => crate::commands::normalize_media_id(&id.to_string()),
        _ => None,
    }
}

fn json_string_list(value: Option<&Value>, max_items: usize) -> Option<Vec<String>> {
    match value? {
        Value::Array(items) => {
            let values: Vec<String> = items
                .iter()
                .filter_map(json_string)
                .take(max_items)
                .collect();
            (!values.is_empty()).then_some(values)
        }
        other => json_string(other).map(|value| vec![value]),
    }
}

fn json_u32(value: &Value) -> Option<u32> {
    // Reject on overflow: a wrapping cast would corrupt season/episode mappings.
    u32::try_from(super::json_u64(Some(value))?).ok()
}

fn meta_link_names(value: &Value, category: &str, max_items: usize) -> Option<Vec<String>> {
    let names: Vec<String> = value
        .get("links")?
        .as_array()?
        .iter()
        .filter(|link| {
            link.get("category")
                .and_then(Value::as_str)
                .is_some_and(|value| value.trim().eq_ignore_ascii_case(category))
        })
        .filter_map(|link| json_string_field(link, "name"))
        .take(max_items)
        .collect();
    (!names.is_empty()).then_some(names)
}

fn parse_catalog_page(
    response: CatalogResponse<'_>,
    normalize: fn(MediaItem) -> MediaItem,
    query: Option<&str>,
) -> CatalogPage {
    let items = response
        .metas
        .rows
        .into_iter()
        .map(|(mut item, links)| {
            item.matches_search_credit = query
                .filter(|query| !query.is_empty())
                .is_some_and(|query| catalog_matches_search_credit(links, query));
            normalize(item)
        })
        .collect();
    CatalogPage {
        source_item_count: response.metas.source_item_count,
        items,
    }
}

fn catalog_matches_search_credit(links: Option<&RawValue>, query: &str) -> bool {
    let Some(links) = links else { return false };
    let mut remaining = MAX_SEARCH_CREDIT_LINKS;
    let mut matched = false;
    let mut decoder = serde_json::Deserializer::from_str(links.get());
    visit_raw_array(&mut decoder, |link| {
        remaining -= 1;
        matched = matches_credit(link, query);
        !matched && remaining > 0
    })
    .is_ok()
        && matched
}

fn matches_credit(link: &RawValue, query: &str) -> bool {
    let Some([category, name]) = parse_object_fields(link, ["category", "name"]) else {
        return false;
    };
    let Some(category) = category.as_str().map(str::trim) else {
        return false;
    };
    (category.eq_ignore_ascii_case("Cast") || category.eq_ignore_ascii_case("Directors"))
        && name.as_str().is_some_and(|name| {
            name.chars().nth(MAX_STRING_CHARS).is_none()
                && crate::commands::search_commands::normalize_search_text(name) == query
        })
}

// A few known fields per row. Missing and null are equivalent, and the last duplicate wins.
fn parse_object_fields<const N: usize>(raw: &RawValue, keys: [&str; N]) -> Option<[Value; N]> {
    #[derive(Deserialize)]
    struct Key<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);
    struct Fields<'a, const N: usize>([&'a str; N]);

    impl<'de, const N: usize> serde::de::Visitor<'de> for Fields<'_, N> {
        type Value = [Value; N];

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut fields: A,
        ) -> Result<Self::Value, A::Error> {
            let mut values = [const { Value::Null }; N];
            while let Some(Key(key)) = fields.next_key()? {
                if let Some(index) = self.0.iter().position(|&name| name == key) {
                    values[index] = fields.next_value()?;
                } else {
                    fields.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(values)
        }
    }

    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    serde::Deserializer::deserialize_map(&mut deserializer, Fields(keys)).ok()
}

fn parse_catalog_item(value: CatalogItemJson<'_>) -> Option<MediaItem> {
    let id = value.id.as_ref().and_then(json_media_id)?;
    let title = value.name.as_ref().and_then(json_string)?;
    let type_ = value.type_.as_ref().and_then(json_string)?;

    Some(MediaItem {
        id,
        title,
        poster: sanitize_image_url(value.poster.as_ref()),
        backdrop: sanitize_image_url(value.background.as_ref()),
        logo: sanitize_image_url(value.logo.as_ref()),
        description: value.description.as_ref().and_then(json_string),
        year: value
            .year
            .as_ref()
            .and_then(json_string)
            .or_else(|| value.release_info.as_ref().and_then(json_string)),
        primary_year: None,
        display_year: None,
        genres: json_string_list(value.genre.as_ref(), MAX_GENRES)
            .or_else(|| json_string_list(value.genres.as_ref(), MAX_GENRES)),
        matches_search_credit: false,
        catalog_genre: None,
        type_,
    })
}

fn parse_meta_item(raw: &RawValue) -> Option<MediaDetails> {
    // Decode consumed fields only; episodes have a separate bounded decoder.
    // `Cow` keys stay borrowed until an escape needs unescaping.
    let mut fields: BTreeMap<std::borrow::Cow<'_, str>, &RawValue> =
        serde_json::from_str(raw.get()).ok()?;
    let videos = fields.remove("videos");
    let value = Value::Object(
        fields
            .into_iter()
            .filter(|(key, _)| {
                matches!(
                    key.as_ref(),
                    "id" | "name"
                        | "type"
                        | "imdb_id"
                        | "imdbId"
                        | "poster"
                        | "background"
                        | "logo"
                        | "year"
                        | "releaseInfo"
                        | "released"
                        | "description"
                        | "imdbRating"
                        | "rating"
                        | "runtime"
                        | "genre"
                        | "genres"
                        | "links"
                        | "country"
                        | "awards"
                        | "trailers"
                        | "trailerStreams"
                )
            })
            .filter_map(|(key, raw)| {
                Some((key.into_owned(), serde_json::from_str(raw.get()).ok()?))
            })
            .collect(),
    );
    let id = json_media_id(value.get("id")?)?;
    let title = json_string(value.get("name")?)?;
    let type_ = json_string(value.get("type")?)?;
    // `imdb_id` is a lookup id embedded in stream query paths — it shares `id`'s bound.
    let imdb_id = super::normalize_imdb_id(&id).or_else(|| {
        value
            .get("imdb_id")
            .and_then(json_media_id)
            .or_else(|| value.get("imdbId").and_then(json_media_id))
    });

    // `seasons` is populated iff `episodes` is, so the lite shape drops both together.
    let episodes = parse_episodes(videos);
    let seasons = episodes.as_deref().map(media_seasons_from_episodes);

    Some(MediaDetails {
        id,
        imdb_id,
        title,
        poster: sanitize_image_url(value.get("poster")),
        backdrop: sanitize_image_url(value.get("background")),
        logo: sanitize_image_url(value.get("logo")),
        year: json_string_field(&value, "year")
            .or_else(|| json_string_field(&value, "releaseInfo")),
        display_year: None,
        // Raw `released` ISO date is the schedule source of truth; the
        // year-only fallback keeps unstamped metas working.
        release_date: json_string_field(&value, "released"),
        type_,
        description: json_string_field(&value, "description"),
        rating: json_string_field(&value, "imdbRating")
            .or_else(|| json_string_field(&value, "rating")),
        rating_percent: None,
        runtime: json_string_field(&value, "runtime"),
        genres: json_string_list(value.get("genre"), MAX_GENRES)
            .or_else(|| json_string_list(value.get("genres"), MAX_GENRES))
            .or_else(|| meta_link_names(&value, "Genres", MAX_GENRES)),
        country: json_text_field(&value, "country"),
        awards: json_text_field(&value, "awards"),
        // Derived in `normalize_media_details`; inbound flags never land.
        is_anime: false,
        trailers: parse_trailers(value.get("trailers"), value.get("trailerStreams")),
        // Lite-shape trimming happens post-cache in `meta_for_shape`.
        episodes,
        episode_artwork: None,
        seasons,
    })
}

/// One entry per contiguous season run; input must already be (season, episode)-sorted.
fn media_seasons_from_episodes(episodes: &[Episode]) -> Vec<MediaSeason> {
    let mut start_index = 0;
    episodes
        .chunk_by(|left, right| left.season == right.season)
        .map(|run| {
            let season = MediaSeason {
                number: run[0].season,
                start_index,
                episode_count: run.len(),
            };
            start_index += run.len();
            season
        })
        .collect()
}

fn json_string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(json_string)
}

/// Display-only scalars accept strings as-is — never coerce numbers or objects.
fn json_text_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .and_then(|text| trim_to_max(text, MAX_STRING_CHARS))
}

/// Accept only 11-character YouTube tokens, never URL parameters or markup.
fn is_youtube_video_token(source: &str) -> bool {
    source.len() == 11
        && source
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Image fields reach the webview `<img>`, so they share the subtitle/stream
/// ingress gate; a rejected URL degrades to no artwork, not a dropped row.
pub(crate) fn sanitize_image_url(value: Option<&Value>) -> Option<String> {
    let url = value?.as_str()?;
    // Raw addon padding must not bypass the ingress bound; persisted URLs normalize first.
    if url != url.trim() && url.chars().nth(MAX_STRING_CHARS).is_some() {
        return None;
    }
    normalize_image_url(url)
}

pub(crate) fn normalize_image_url(url: &str) -> Option<String> {
    let url = url.trim();
    let exceeds = |limit| url.len() > limit && url.chars().nth(limit).is_some();
    if exceeds(MAX_SERIALIZED_IMAGE_URL_CHARS) {
        return None;
    }
    let parsed = parse_fetchable_http_url(url)?;
    (parsed.scheme() == "https" && (!exceeds(MAX_STRING_CHARS) || parsed.as_str() == url))
        .then(|| parsed.into())
}

fn normalize_trailer_name(title: &str) -> Option<String> {
    let mut name = String::with_capacity(title.len().min(MAX_TRAILER_NAME_CHARS));
    let mut remaining = MAX_TRAILER_NAME_CHARS;
    for word in title.split_whitespace() {
        if remaining == 0 {
            break;
        }
        if !name.is_empty() {
            name.push(' ');
            remaining -= 1;
        }
        for character in word.chars().take(remaining) {
            name.push(character);
            remaining -= 1;
        }
    }
    // The bound may land on the separator before the next word.
    if name.ends_with(' ') {
        name.pop();
    }
    (!name.is_empty()).then_some(name)
}

fn parse_trailers(value: Option<&Value>, streams: Option<&Value>) -> Option<Vec<Trailer>> {
    let mut trailers: Vec<Trailer> = Vec::new();
    for item in value.and_then(Value::as_array).into_iter().flatten() {
        let Some(source) =
            json_string_field(item, "source").filter(|source| is_youtube_video_token(source))
        else {
            continue;
        };
        if !json_string_field(item, "type")
            .is_some_and(|type_| type_.eq_ignore_ascii_case("trailer"))
            || trailers.iter().any(|trailer| trailer.id == source)
        {
            continue;
        }
        trailers.push(Trailer {
            id: source,
            name: None,
        });
        if trailers.len() == MAX_TRAILERS {
            break;
        }
    }
    for item in streams.and_then(Value::as_array).into_iter().flatten() {
        let Some(id) = json_string_field(item, "ytId").filter(|id| is_youtube_video_token(id))
        else {
            continue;
        };
        let name =
            json_string_field(item, "title").and_then(|title| normalize_trailer_name(&title));
        if let Some(trailer) = trailers.iter_mut().find(|trailer| trailer.id == id) {
            if trailer.name.is_none() {
                trailer.name = name;
            }
        } else if trailers.len() < MAX_TRAILERS {
            trailers.push(Trailer { id, name });
        }
    }
    (!trailers.is_empty()).then_some(trailers)
}

fn parse_episodes(value: Option<&RawValue>) -> Option<Vec<Episode>> {
    let mut episodes = Vec::new();
    let mut decoder = serde_json::Deserializer::from_str(value?.get());
    visit_raw_array(&mut decoder, |raw| {
        let Some([id, name, title, season, episode, number, released, overview, thumbnail]) =
            parse_object_fields(
                raw,
                [
                    "id",
                    "name",
                    "title",
                    "season",
                    "episode",
                    "number",
                    "released",
                    "overview",
                    "thumbnail",
                ],
            )
        else {
            return true;
        };
        let Some(id) = json_media_id(&id) else {
            return true;
        };
        episodes.push(Episode {
            id,
            title: json_string(&name).or_else(|| json_string(&title)),
            season: json_u32(&season).unwrap_or(0),
            episode: json_u32(&episode)
                .or_else(|| json_u32(&number))
                .unwrap_or(0),
            released: json_string(&released),
            release_date: None,
            overview: json_string(&overview),
            thumbnail: sanitize_image_url(Some(&thumbnail)),
            stream_lookup_id: None,
            stream_season: None,
            stream_episode: None,
            alternate_video_id: None,
        });
        episodes.len() < MAX_EPISODES
    })
    .ok()?;

    // Sort after the cap; ties keep addon order. Consumers read this cached order over IPC.
    episodes.sort_by_key(|episode| (episode.season, episode.episode));

    (!episodes.is_empty()).then_some(episodes)
}

fn parse_subtitle_items<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Arc<[AddonSubtitle]>, D::Error> {
    let mut seen = HashSet::new();
    let mut subtitles = Vec::new();
    visit_raw_array(deserializer, |raw| {
        let Some(item) = serde_json::from_str(raw.get())
            .ok()
            .and_then(parse_subtitle_item)
        else {
            return true;
        };
        let (id, url, lang) = item.dedup_identity();
        if seen.insert((id.to_owned(), url.to_owned(), lang)) {
            subtitles.push(item);
        }
        subtitles.len() < MAX_SUBTITLES_PER_ADDON
    })?;
    Ok(subtitles.into())
}

fn parse_subtitle_item(parsed: SubtitleItem) -> Option<AddonSubtitle> {
    let url = bound_optional(
        parsed.url.filter(|url| {
            url.len() <= MAX_STRING_CHARS || url.chars().nth(MAX_STRING_CHARS).is_none()
        }),
        MAX_STRING_CHARS,
    )?;
    if !is_fetchable_http_url(&url) {
        return None;
    }
    let id = bound_optional(parsed.id, MAX_ID_CHARS).unwrap_or_else(|| url.clone());
    let label = [
        &parsed.label,
        &parsed.title,
        &parsed.name,
        &parsed.subtitle_file_name,
        &parsed.movie_release_name,
        &parsed.release_name,
        &parsed.file_name,
        &parsed.filename,
    ]
    .into_iter()
    .find_map(|value| value.as_ref().and_then(json_string));
    Some(AddonSubtitle {
        id,
        url,
        lang: bound_optional(parsed.lang, MAX_EXTRA_NAME_CHARS),
        label: bound_optional(label, MAX_SUBTITLE_LABEL_CHARS),
    })
}

/// Magnet URLs are identifiers, not fetch targets: no SSRF surface, so
/// scheme-rejecting gates must recognize them first.
pub(crate) fn is_magnet_url(url: &str) -> bool {
    url.trim()
        .get(..MAGNET_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(MAGNET_PREFIX))
}

/// Gate for player-fetchable URLs before a privileged fetch path (mpv
/// subtitle/stream fetch, direct-stream probe): http(s) only, no credentials, no non-routable IP literal.
pub(crate) fn is_fetchable_http_url(url: &str) -> bool {
    parse_fetchable_http_url(url).is_some()
}

pub(crate) fn parse_fetchable_http_url(url: &str) -> Option<reqwest::Url> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !crate::providers::fetch_policy::is_plain_http_url(&parsed) {
        return None;
    }
    (parsed.has_host() && !super::fetch_policy::is_local_address(&parsed)).then_some(parsed)
}

fn encode_path_segment(value: &str, max_chars: usize) -> Result<std::borrow::Cow<'_, str>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("Addon resource path is empty.".to_string());
    }
    if matches!(trimmed, "." | "..")
        || (trimmed.len() > max_chars && trimmed.chars().nth(max_chars).is_some())
    {
        return Err("Addon resource path is invalid.".to_string());
    }
    Ok(encode_uri_component(trimmed))
}

pub(crate) fn build_resource_url(
    base_url: &str,
    resource: &str,
    type_: &str,
    id: &str,
    extras: &[CatalogExtra],
) -> Result<String, String> {
    let mut parsed =
        reqwest::Url::parse(base_url).map_err(|_| ADDON_URL_INVALID_MESSAGE.to_string())?;
    let base_path = strip_manifest_suffix(parsed.path());

    let resource = encode_path_segment(resource, MAX_ID_CHARS)?;
    let type_ = encode_path_segment(type_, MAX_ID_CHARS)?;
    let id = encode_path_segment(id, MAX_LOOKUP_ID_CHARS)?;
    if extras.len() > MAX_EXTRAS {
        return Err("Catalog extras exceed the per-request limit.".to_string());
    }
    let base_path = if base_path == "/" { "" } else { base_path };
    let mut path =
        String::with_capacity(base_path.len() + resource.len() + type_.len() + id.len() + 8);
    path.push_str(base_path);
    for segment in [resource, type_, id] {
        path.push('/');
        path.push_str(&segment);
    }
    for (index, extra) in extras.iter().enumerate() {
        let name = trim_to_max(&extra.name, MAX_EXTRA_NAME_CHARS)
            .ok_or_else(|| "Catalog extra name is empty.".to_string())?;
        let value = extra.value.trim();
        let end = value
            .char_indices()
            .nth(MAX_EXTRA_VALUE_CHARS)
            .map_or(value.len(), |(i, _)| i);
        path.push(if index == 0 { '/' } else { '&' });
        path.push_str(&encode_uri_component(&name));
        path.push('=');
        path.push_str(&encode_uri_component(&value[..end]));
    }
    path.push_str(".json");
    parsed.set_path(&path);
    Ok(parsed.into())
}

fn is_metahub_episode_thumbnail(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        url.scheme() == "https" && url.host_str() == Some("episodes.metahub.space")
    })
}

fn validate_meta_identity(
    details: &MediaDetails,
    type_: &str,
    id: &str,
) -> Result<(), FetchFailure> {
    use crate::commands::normalize_watch_progress_type;
    if let Some(requested) = super::normalize_imdb_id(id) {
        if canonical_imdb_anchor(details).is_some_and(|actual| actual != requested) {
            return Err(FetchFailure::Fatal(
                "Metadata IMDb ID does not match the requested title.".into(),
            ));
        }
    }
    let actual = normalize_watch_progress_type(&details.type_);
    if actual.is_none() || actual != normalize_watch_progress_type(type_) {
        return Err(FetchFailure::Fatal(
            "Metadata type does not match the requested media type.".into(),
        ));
    }
    Ok(())
}

fn canonical_imdb_anchor(details: &MediaDetails) -> Option<String> {
    super::resolve_imdb_id(&details.id, details.imdb_id.as_deref())
}

fn cinemeta_artwork_anchor(details: &MediaDetails) -> Option<String> {
    if !matches!(details.type_.as_str(), "series" | "anime") {
        return None;
    }
    let episodes = details.episodes.as_deref()?;
    let needed = if details.is_anime {
        // Anime also uses the matched IDs for playback.
        episodes.iter().any(|ep| ep.release_date.is_some())
            && episodes.iter().any(|ep| {
                ep.thumbnail
                    .as_deref()
                    .is_none_or(is_metahub_episode_thumbnail)
            })
    } else {
        episodes
            .iter()
            .any(|ep| ep.release_date.is_some() && ep.thumbnail.is_none())
    };
    needed.then(|| canonical_imdb_anchor(details)).flatten()
}

fn artwork_title(title: Option<&str>) -> Option<String> {
    let mut normalized = String::new();
    for word in title?.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.extend(word.chars().flat_map(char::to_lowercase));
    }
    (!normalized.is_empty()).then_some(normalized)
}

struct ArtworkIdentity<'a> {
    special: bool,
    title: Option<String>,
    day: Option<&'a str>,
}

impl<'a> ArtworkIdentity<'a> {
    fn episode(episode: &'a Episode) -> Self {
        Self {
            special: episode.season == 0,
            title: artwork_title(episode.title.as_deref()),
            day: episode
                .release_date
                .as_deref()
                .filter(|day| !day.is_empty()),
        }
    }

    fn key(&self, pass: usize) -> Option<(bool, Option<&str>, Option<&str>)> {
        let (title, day) = match pass {
            0 => (Some(self.title.as_deref()?), Some(self.day?)),
            1 => (None, Some(self.day?)),
            _ => (
                Some(
                    self.title
                        .as_deref()
                        .filter(|title| title.chars().nth(7).is_some())?,
                ),
                None,
            ),
        };
        Some((self.special, title, day))
    }
}

/// Ambiguity is measured across the full lists, not just remaining holes.
fn pair_episode_artwork<'k>(
    source: &'k [ArtworkIdentity<'_>],
    target: &'k [ArtworkIdentity<'_>],
    passes: usize,
) -> Vec<Option<usize>> {
    let mut pairs = vec![None; source.len()];
    let mut used = vec![false; target.len()];
    let mut matched = 0;
    for pass in 0..passes {
        if matched == source.len().min(target.len()) {
            break;
        }
        let unique = |rows: &'k [ArtworkIdentity<'_>]| {
            let mut keys = HashMap::new();
            for (index, row) in rows.iter().enumerate() {
                if let Some(key) = row.key(pass) {
                    keys.entry(key)
                        .and_modify(|index| *index = None)
                        .or_insert(Some(index));
                }
            }
            keys
        };
        let source_keys = unique(source);
        let target_keys = unique(target);
        for (key, index) in source_keys {
            if let (Some(index), Some(Some(target))) = (index, target_keys.get(&key)) {
                if pairs[index].is_none() && !used[*target] {
                    used[*target] = true;
                    pairs[index] = Some(*target);
                    matched += 1;
                }
            }
        }
    }
    pairs
}

pub(crate) fn cinemeta_video_id<'a>(
    details: &MediaDetails,
    artwork: &'a MediaDetails,
    index: usize,
) -> Option<&'a str> {
    let episodes = details.episodes.as_deref()?;
    let episode = episodes.get(index)?;
    let day = episode.release_date.as_deref()?;
    // Both Cinemeta passes require the same day. Keep every same-day sibling for ambiguity checks.
    let same_day = |row: &&Episode| row.release_date.as_deref() == Some(day);
    let targets: Vec<_> = artwork
        .episodes
        .as_deref()?
        .iter()
        .filter(same_day)
        .collect();
    if targets.is_empty() {
        return None;
    }
    let source_index = episodes[..index].iter().filter(same_day).count();
    let sources: Vec<_> = episodes
        .iter()
        .filter(same_day)
        .map(ArtworkIdentity::episode)
        .collect();
    let identities: Vec<_> = targets
        .iter()
        .copied()
        .map(ArtworkIdentity::episode)
        .collect();
    let target = pair_episode_artwork(&sources, &identities, 2)[source_index]?;
    let id = targets[target].id.as_str();
    (!id.trim().is_empty() && id != episode.id).then_some(id)
}

pub(crate) fn merge_cinemeta_artwork(
    details: &mut MediaDetails,
    artwork: &MediaDetails,
) -> Vec<bool> {
    let episodes = details.episodes.as_deref_mut().unwrap_or_default();
    let targets = artwork.episodes.as_deref().unwrap_or_default();
    let pairs = pair_episode_artwork(
        &episodes
            .iter()
            .map(ArtworkIdentity::episode)
            .collect::<Vec<_>>(),
        &targets
            .iter()
            .map(ArtworkIdentity::episode)
            .collect::<Vec<_>>(),
        2,
    );
    for (episode, target) in episodes.iter_mut().zip(&pairs) {
        let Some(target) = target.map(|index| &targets[index]) else {
            continue;
        };
        if let Some(thumbnail) = &target.thumbnail {
            if episode.thumbnail.is_none()
                || (details.is_anime
                    && episode
                        .thumbnail
                        .as_deref()
                        .is_some_and(is_metahub_episode_thumbnail)
                    && is_metahub_episode_thumbnail(thumbnail))
            {
                episode.thumbnail = Some(thumbnail.clone());
            }
        }
        if details.is_anime && !target.id.trim().is_empty() && target.id != episode.id {
            episode.alternate_video_id = Some(target.id.clone());
        }
    }
    pairs.iter().map(Option::is_some).collect()
}

#[derive(Serialize, Deserialize)]
struct TvmazeEpisodeArtwork {
    special: bool,
    airdate: Option<String>,
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
}

#[derive(Deserialize)]
struct RawTvmazeEpisode {
    #[serde(rename = "type", default)]
    type_: Value,
    #[serde(default)]
    number: Value,
    #[serde(default)]
    airdate: Value,
    #[serde(default)]
    name: Value,
    #[serde(default)]
    image: Value,
}

fn compact_tvmaze_episodes(body: Vec<u8>) -> Result<Vec<u8>, String> {
    let mut decoder = serde_json::Deserializer::from_slice(&body);
    let mut out = Vec::from(*b"[");
    let mut row_buf = Vec::new();
    let mut count = 0;
    visit_raw_array(&mut decoder, |raw| {
        let Ok(row) = serde_json::from_str::<RawTvmazeEpisode>(raw.get()) else {
            return true;
        };
        let image = ["original", "medium"]
            .into_iter()
            .find_map(|size| row.image[size].as_str().and_then(normalize_image_url));
        let row = TvmazeEpisodeArtwork {
            special: row.type_.as_str() != Some("regular") || row.number.is_null(),
            airdate: json_string(&row.airdate),
            title: artwork_title(json_string(&row.name).as_deref()),
            image,
        };
        row_buf.clear();
        if serde_json::to_writer(&mut row_buf, &row).is_err() {
            return false;
        }
        let sep = usize::from(out.len() > 1);
        // Leave headroom below the shared 256 KiB enrichment cache envelope.
        if out.len() + sep + row_buf.len() + 1 > 200 * 1024 {
            return false;
        }
        if sep == 1 {
            out.push(b',');
        }
        out.extend_from_slice(&row_buf);
        count += 1;
        count < 2_500
    })
    .and_then(|()| decoder.end())
    .map_err(|e| e.to_string())?;
    out.push(b']');
    Ok(out)
}

fn decode_tvmaze_episodes(bytes: &[u8]) -> Result<(Vec<TvmazeEpisodeArtwork>, bool), String> {
    let rows: Vec<TvmazeEpisodeArtwork> =
        serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let empty = rows.iter().all(|row| row.image.is_none());
    Ok((rows, empty))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EpisodeArtworkPlan {
    imdb_id: String,
    candidates: Vec<usize>,
}

pub(crate) fn episode_artwork_plan(
    details: &MediaDetails,
    cinemeta_matched: &[bool],
) -> Option<EpisodeArtworkPlan> {
    if !matches!(details.type_.as_str(), "series" | "anime") {
        return None;
    }
    let imdb_id = canonical_imdb_anchor(details)?;
    let candidates: Vec<_> = details
        .episodes
        .as_deref()?
        .iter()
        .enumerate()
        .filter_map(|(index, ep)| {
            let needs_artwork = ep.thumbnail.is_none()
                || (details.is_anime
                    && ep.season != 1
                    && !cinemeta_matched.get(index).copied().unwrap_or(false)
                    && ep
                        .thumbnail
                        .as_deref()
                        .is_some_and(is_metahub_episode_thumbnail));
            // Only TVmaze's anime pass can pair an undated episode by title.
            (needs_artwork
                && (ep.release_date.is_some()
                    || (details.is_anime && ArtworkIdentity::episode(ep).key(2).is_some())))
            .then_some(index)
        })
        .collect();
    (!candidates.is_empty()).then_some(EpisodeArtworkPlan {
        imdb_id,
        candidates,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EpisodeArtworkInput {
    season: u32,
    title: Option<String>,
    release_date: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EpisodeArtworkRequest {
    plan: EpisodeArtworkPlan,
    is_anime: bool,
    episodes: Vec<EpisodeArtworkInput>,
}

impl EpisodeArtworkRequest {
    pub(crate) async fn fetch(
        self,
        client: &AddonResourceClient,
        enrichment: &super::enrichment::EnrichmentClient,
        normalize: fn(MediaDetails) -> MediaDetails,
    ) -> Result<Vec<(usize, String)>, String> {
        let imdb_id = super::normalize_imdb_id(&self.plan.imdb_id)
            .ok_or_else(|| "Invalid episode artwork title.".to_string())?;
        if self.episodes.len() > MAX_EPISODES
            || self.plan.candidates.len() > self.episodes.len()
            || self
                .plan
                .candidates
                .iter()
                .any(|index| *index >= self.episodes.len())
            || self.episodes.iter().any(|row| {
                row.title
                    .as_ref()
                    .is_some_and(|title| title.len() > MAX_STRING_CHARS * 4)
                    || row.release_date.as_ref().is_some_and(|day| day.len() > 10)
            })
        {
            return Err("Invalid episode artwork rows.".to_string());
        }
        let mut candidates = self.plan.candidates;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let source: Vec<_> = self
            .episodes
            .iter()
            .map(|row| ArtworkIdentity {
                special: row.season == 0,
                title: artwork_title(row.title.as_deref()),
                day: row.release_date.as_deref(),
            })
            .collect();
        let mut artwork = Vec::new();
        // Anime Cinemeta matches arrive with the playable coordinates.
        if !self.is_anime {
            if let Some(meta) = client
                .load_cinemeta_episode_artwork(&imdb_id, normalize)
                .await
            {
                let episodes = meta.episodes.as_deref().unwrap_or_default();
                let targets: Vec<_> = episodes.iter().map(ArtworkIdentity::episode).collect();
                let pairs = pair_episode_artwork(&source, &targets, 2);
                candidates.retain(|&index| {
                    let Some(thumbnail) =
                        pairs[index].and_then(|target| episodes[target].thumbnail.as_ref())
                    else {
                        return true;
                    };
                    artwork.push((index, thumbnail.clone()));
                    false
                });
            }
        }
        if !candidates.is_empty() {
            match fetch_tvmaze_episode_artwork(
                enrichment,
                &imdb_id,
                &source,
                &candidates,
                self.is_anime,
            )
            .await
            {
                Ok(additional) => artwork.extend(additional),
                Err(error) if artwork.is_empty() => return Err(error),
                Err(_) => {}
            }
        }
        Ok(artwork)
    }
}

async fn fetch_tvmaze_episode_artwork(
    enrichment: &super::enrichment::EnrichmentClient,
    imdb_id: &str,
    source: &[ArtworkIdentity<'_>],
    candidates: &[usize],
    is_anime: bool,
) -> Result<Vec<(usize, String)>, String> {
    use super::enrichment::Source;
    let Some(show_id) = super::tvmaze::load_tvmaze_show_id(enrichment, imdb_id).await? else {
        return Ok(Vec::new());
    };
    let url = format!(
        "{}/shows/{show_id}/episodes?specials=1",
        enrichment.base_url(Source::Tvmaze)
    );
    let mut rows = enrichment
        .load_compacted(
            &format!("tvmaze-episodes:v2:{show_id}"),
            Source::Tvmaze,
            enrichment.get(&url),
            4 * 1024 * 1024,
            Some(compact_tvmaze_episodes),
            decode_tvmaze_episodes,
        )
        .await?;
    let pairs = pair_episode_artwork(
        source,
        &rows
            .iter_mut()
            .map(|row| ArtworkIdentity {
                special: row.special,
                title: row.title.take(),
                day: row.airdate.as_deref(),
            })
            .collect::<Vec<_>>(),
        if is_anime { 3 } else { 2 },
    );
    Ok(candidates
        .iter()
        .filter_map(|&index| {
            let target = pairs[index]?;
            let image = normalize_image_url(rows[target].image.as_deref()?)?;
            Some((index, image))
        })
        .collect())
}

pub(crate) async fn enrich_missing_episode_artwork(
    enrichment: &super::enrichment::EnrichmentClient,
    details: &mut MediaDetails,
    cinemeta_matched: &[bool],
) {
    let Some(plan) = episode_artwork_plan(details, cinemeta_matched) else {
        return;
    };
    let episodes = details.episodes.as_deref_mut().unwrap_or_default();
    let source: Vec<_> = episodes.iter().map(ArtworkIdentity::episode).collect();
    if let Ok(artwork) = fetch_tvmaze_episode_artwork(
        enrichment,
        &plan.imdb_id,
        &source,
        &plan.candidates,
        details.is_anime,
    )
    .await
    {
        for (index, image) in artwork {
            episodes[index].thumbnail = Some(image);
        }
    }
}

async fn fetch_bounded_json(
    client: &reqwest::Result<Client>,
    url: &str,
    what: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, FetchFailure> {
    let request = client
        .as_ref()
        .map_err(|_| {
            FetchFailure::Fatal("Could not initialize the addon HTTP client.".to_string())
        })?
        .get(url)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(RESOURCE_TIMEOUT_SECS));
    super::fetch_policy::fetch_addon_body(
        request,
        max_bytes,
        |error| format!("Failed to reach addon {what}: {error}"),
        |status| format!("Addon {what} returned HTTP {}.", status.as_u16()),
        |declared| match declared {
            Some(bytes) => format!(
                "Addon {what} response exceeds the size limit ({bytes} bytes declared, {max_bytes} allowed)."
            ),
            None => format!("Addon {what} response exceeds the size limit (over {max_bytes} bytes)."),
        },
    )
    .await
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod trailer_name_tests {
    use super::*;

    #[test]
    fn trailer_names_collapse_whitespace_without_intermediate_word_storage() {
        assert_eq!(normalize_trailer_name(" \t\n "), None);
        assert_eq!(
            normalize_trailer_name("  Official\t \n Trailer\u{2003}HD  ").as_deref(),
            Some("Official Trailer HD")
        );
        assert_eq!(
            normalize_trailer_name("Already normalized").as_deref(),
            Some("Already normalized")
        );
    }

    #[test]
    fn trailer_names_bound_unicode_characters_and_trim_cut_separators() {
        let unicode = "語".repeat(MAX_TRAILER_NAME_CHARS + 1);
        assert_eq!(
            normalize_trailer_name(&unicode).unwrap(),
            "語".repeat(MAX_TRAILER_NAME_CHARS)
        );
        let prefix = "a".repeat(MAX_TRAILER_NAME_CHARS - 1);
        assert_eq!(
            normalize_trailer_name(&format!("{prefix} tail")).unwrap(),
            prefix
        );
    }
}
