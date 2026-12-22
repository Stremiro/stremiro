use super::config_store::AddonConfig;
use super::playback_preferences_commands::read_playback_language_preferences_from_store;
use super::playback_state::PlaybackStateService;
use super::probe_pool::{
    is_probeable_stream, StreamExclusions, BEST_STREAM_CANDIDATE_TIMEOUT_SECS,
};
use super::stream_coordinator::{
    rank_stream_by_recommendation, sort_streams_by_recommendation, StreamMatchContext,
    StreamRecommendationInputs, StreamSignalCache, DEFAULT_SOURCE_HEALTH_PRIORITY,
};
use super::streaming_helpers::{
    build_addon_source_priority_map, build_stream_query_ids, merge_unique_streams,
    normalize_source_id, normalize_source_key, prepare_addon_streams, push_bounded_error,
    stream_absolute_episode_targets,
};
use super::{
    normalize_media_id, normalize_stream_media_type, PlaybackLanguagePreferences,
    MEDIA_TITLE_MAX_CHARS,
};
use crate::operational_log::{field, log_warn};
use crate::providers::addons::{
    stream_conflicts_with_episode_targets, stream_conflicts_with_work_years, AddonStream,
    AddonTransport, StreamDeliveryKind, StreamResolution,
};
use crate::providers::trim_to_max;
use futures_util::stream::{self, Stream, StreamExt};
use serde::{Serialize, Serializer};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager};

// Bounded so one unhealthy source cannot dominate selector open time. Preempts the
// transport's longer request timeout, so the fetcher records the host cooldown itself.
const ADDON_STREAM_FETCH_TIMEOUT_SECS: u64 = 20;
// Fallbacks fail fast — the first ID already produced nothing usable.
const ADDON_STREAM_FALLBACK_QUERY_TIMEOUT_SECS: u64 = 5;
const DEGRADED_SOURCE_LATENCY_MS: u64 = 4_500;
const ADDON_STREAM_FETCH_CONCURRENCY_LIMIT: usize = 4;
const PROGRESSIVE_FAMILY_LOOKUP_TIMEOUT: Duration = Duration::from_millis(250);
// The selector has no caller deadline; a queued store gate must not hold the first
// snapshot for advisory ranking signals. Twice the per-arrival family budget.
const SELECTOR_STORE_INPUTS_TIMEOUT: Duration = Duration::from_millis(500);
/// Resolve/recovery callers race a frontend timeout — one hung addon cannot outlive
/// the caller. Past the deadline the merge runs on whatever landed.
const RESOLVE_FETCH_DEADLINE: Duration = Duration::from_secs(14);

fn resolve_fetch_deadline(
    now: tokio::time::Instant,
    request_deadline: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    (now + RESOLVE_FETCH_DEADLINE).min(resolve_ranking_deadline(now, request_deadline))
}

fn resolve_ranking_deadline(
    now: tokio::time::Instant,
    request_deadline: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    let ranking_budget = request_deadline.map_or(RESOLVE_FETCH_DEADLINE, |deadline| {
        let remaining = deadline.saturating_duration_since(now);
        let probe_reserve =
            Duration::from_secs(BEST_STREAM_CANDIDATE_TIMEOUT_SECS).min(remaining / 2);
        remaining.saturating_sub(probe_reserve)
    });
    now + ranking_budget
}

fn selector_metadata_deadline(
    now: tokio::time::Instant,
    fetch_deadline: Option<tokio::time::Instant>,
    deadline: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    [fetch_deadline, deadline].into_iter().flatten().fold(
        now + Duration::from_millis(2_500),
        |limit, deadline| {
            // Reserve most of the remaining budget for stream fetches and probing.
            limit.min(now + deadline.saturating_duration_since(now) / 4)
        },
    )
}

/// Resolve/recovery fan-out options (bounded by `RESOLVE_FETCH_DEADLINE`).
#[derive(Clone, Copy, Default)]
pub(crate) struct ResolveFetch<'a> {
    /// Prepared key of the stream the probe pool tries first — once an addon
    /// returns it, slower addons are not awaited.
    pub settle_on_stream_key: Option<&'a str>,
    pub settled_early: Option<&'a AtomicBool>,
    pub preferred_source_id: Option<&'a str>,
    /// Recovery's current failure overlays the snapshot even before async persistence lands.
    pub failed_source_id: Option<&'a str>,
    pub failed_stream_family: Option<&'a str>,
    pub exclusions: Option<&'a StreamExclusions<'a>>,
    pub not_before: Option<Instant>,
}

impl ResolveFetch<'_> {
    fn apply_source_failure(
        self,
        priorities: &mut HashMap<String, u8>,
        preferred_title_source_id: &mut Option<String>,
    ) {
        let Some(source_id) = self.failed_source_id.and_then(normalize_source_id) else {
            return;
        };
        // A first failure demotes, but must not lift an already active cooldown.
        priorities
            .entry(source_id.to_string())
            .and_modify(|priority| *priority = (*priority).min(1))
            .or_insert(1);
        if preferred_title_source_id.as_deref() == Some(source_id) {
            *preferred_title_source_id = None;
        }
    }

    fn initial_family_priorities(self) -> HashMap<String, u8> {
        // Families cool down on the first failure; seed before store-backed scores
        // are filled so a stale positive snapshot cannot overwrite this failure.
        self.failed_stream_family
            .and_then(normalize_source_key)
            .map(|family| (family, 0))
            .into_iter()
            .collect()
    }
}
const ACTIVE_SOURCE_COOLDOWN_PRIORITY: u8 = 0;
const SOURCE_COOLDOWN_ERROR_MESSAGE: &str =
    "Temporarily cooling down after recent playback failures.";
const ALL_SOURCES_COOLDOWN_FATAL_ERROR: &str =
    "All enabled stream sources are temporarily cooling down after recent playback failures.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum StreamSourceStatus {
    Healthy,
    #[serde(rename = "no_results")]
    NoResults,
    Degraded,
    Offline,
    /// Still in flight on a progressive snapshot — renders as searching, not offline.
    Pending,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StreamSourceSummary {
    pub id: String,
    pub name: String,
    pub status: StreamSourceStatus,
    pub stream_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct StreamSelectorData {
    pub has_enabled_addons: bool,
    pub streams: Vec<AddonStream>,
    pub source_summaries: Vec<StreamSourceSummary>,
    pub fatal_error_message: Option<String>,
}

#[derive(Default, Serialize)]
struct StreamResolutionCounts {
    #[serde(rename = "4k")]
    p2160: usize,
    #[serde(rename = "1080p")]
    p1080: usize,
    #[serde(rename = "720p")]
    p720: usize,
    sd: usize,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamSourceHealthSummary {
    returned: usize,
    degraded: usize,
    offline: usize,
    pending: usize,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamSelectorStats {
    res_counts: StreamResolutionCounts,
    playable_count: usize,
    p2p_count: usize,
    cached_count: usize,
    total_batch_count: usize,
    batch_count: usize,
    episode_like_count: usize,
    source_health: StreamSourceHealthSummary,
}

impl StreamSelectorStats {
    fn from_snapshot<'a>(
        streams: impl IntoIterator<Item = &'a AddonStream>,
        sources: impl IntoIterator<Item = &'a StreamSourceSummary>,
    ) -> Self {
        let mut stats = Self::default();
        for stream in streams {
            let presentation = &stream.presentation;
            stats.total_batch_count += usize::from(presentation.is_batch);
            if !presentation.is_instantly_playable {
                stats.p2p_count += 1;
                continue;
            }
            stats.playable_count += 1;
            match presentation.resolution {
                StreamResolution::P2160 => stats.res_counts.p2160 += 1,
                StreamResolution::P1080 => stats.res_counts.p1080 += 1,
                StreamResolution::P720 => stats.res_counts.p720 += 1,
                StreamResolution::Sd => stats.res_counts.sd += 1,
            }
            if presentation.delivery_kind == StreamDeliveryKind::Cached {
                stats.cached_count += 1;
            }
            if presentation.is_batch {
                stats.batch_count += 1;
            }
        }
        stats.episode_like_count = stats.playable_count - stats.batch_count;
        for source in sources {
            stats.source_health.returned += usize::from(source.stream_count > 0);
            match source.status {
                StreamSourceStatus::Degraded => stats.source_health.degraded += 1,
                StreamSourceStatus::Offline => stats.source_health.offline += 1,
                StreamSourceStatus::Pending => stats.source_health.pending += 1,
                StreamSourceStatus::Healthy | StreamSourceStatus::NoResults => {}
            }
        }
        stats
    }
}

impl Serialize for StreamSelectorData {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StreamSelectorSnapshot {
            has_enabled_addons: self.has_enabled_addons,
            streams: &self.streams,
            stats: StreamSelectorStats::from_snapshot(&self.streams, &self.source_summaries),
            source_summaries: &self.source_summaries,
            fatal_error_message: self.fatal_error_message.as_deref(),
        }
        .serialize(serializer)
    }
}

/// Borrowed serialize view of `StreamSelectorData` for progressive snapshots:
/// identical wire shape, zero clones. Lockstep pinned by `selector_snapshot_serializes_like_selector_data`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamSelectorSnapshot<'a, Streams, Sources> {
    has_enabled_addons: bool,
    streams: Streams,
    stats: StreamSelectorStats,
    source_summaries: Sources,
    #[serde(skip_serializing_if = "Option::is_none")]
    fatal_error_message: Option<&'a str>,
}

fn send_selector_snapshot<'a>(
    channel: &Channel,
    streams: Vec<&'a AddonStream>,
    source_summaries: Vec<&'a StreamSourceSummary>,
) {
    // Progressive snapshots never carry a fatal error — the settled result owns that field.
    // Straight to the wire string: a `serde_json::Value` detour builds and drops a full tree per snapshot.
    if let Ok(payload) = serde_json::to_string(&StreamSelectorSnapshot {
        has_enabled_addons: true,
        stats: StreamSelectorStats::from_snapshot(
            streams.iter().copied(),
            source_summaries.iter().copied(),
        ),
        streams,
        source_summaries,
        fatal_error_message: None,
    }) {
        let _ = channel.send(InvokeResponseBody::Json(payload));
    }
}

#[derive(Debug)]
struct AddonStreamFetchOutcome {
    id: String,
    name: String,
    streams: Vec<AddonStream>,
    latency_ms: u64,
    error_message: Option<String>,
}

fn source_health_priority_for_addon(
    addon: &AddonConfig,
    source_health: &HashMap<String, u8>,
) -> u8 {
    normalize_source_id(&addon.id)
        .and_then(|id| source_health.get(id).copied())
        .unwrap_or(DEFAULT_SOURCE_HEALTH_PRIORITY)
}

/// Summary for an addon with no fetch outcome to report.
fn summarize_unfetched_addon(
    addon: &AddonConfig,
    status: StreamSourceStatus,
    error_message: Option<String>,
) -> StreamSourceSummary {
    StreamSourceSummary {
        id: addon.id.clone(),
        name: addon.name.clone(),
        status,
        stream_count: 0,
        latency_ms: None,
        error_message,
    }
}

fn summarize_cooldown_skipped_addon(addon: &AddonConfig) -> StreamSourceSummary {
    summarize_unfetched_addon(
        addon,
        StreamSourceStatus::Offline,
        Some(SOURCE_COOLDOWN_ERROR_MESSAGE.to_string()),
    )
}

fn addon_can_serve_streams(addon: &AddonConfig) -> bool {
    addon.capabilities.as_ref().is_none_or(|manifest| {
        manifest.resources.iter().any(|resource| {
            resource.name.eq_ignore_ascii_case("stream") && !resource.types.is_empty()
        })
    })
}

fn addon_declares_stream(addon: &AddonConfig, media_type: &str, query_ids: &[String]) -> bool {
    query_ids.iter().any(|query_id| {
        super::addon_registry::resource_request_type(addon, "stream", media_type, query_id)
            .is_some()
    })
}

fn log_fetcher_error(action: &str, outcome: &str, error: &str) {
    log_warn("stream-fetcher", action, outcome, &[field("error", error)]);
}

fn logged_fallback<T>(action: &'static str, outcome: &'static str, error: &str, fallback: T) -> T {
    log_fetcher_error(action, outcome, error);
    fallback
}

fn load_effective_playback_language_preferences(
    defaults: PlaybackLanguagePreferences,
    app: &AppHandle,
    playback_state: &PlaybackStateService,
    media_id: &str,
    media_type: &str,
) -> PlaybackLanguagePreferences {
    playback_state
        .get_effective_playback_language_preferences(
            app,
            Some(media_id),
            Some(media_type),
            defaults.clone(),
        )
        .unwrap_or_else(|error| {
            logged_fallback(
                "load_effective_playback_language_preferences",
                "language-preferences-fallback",
                &error,
                defaults,
            )
        })
}

fn normalize_video_id(video_id: Option<&str>) -> Option<String> {
    video_id.and_then(|id| normalize_media_id(super::js_trim(id)))
}

fn video_episode_coordinates(id: &str) -> Option<(&str, u32, u32)> {
    let (base, episode) = id.rsplit_once(':')?;
    let (base, season) = base.rsplit_once(':')?;
    // kitsu:{title}:{episode} is flat, not season/episode numbering.
    if base.is_empty() || base == "kitsu" {
        return None;
    }
    Some((base, season.parse().ok()?, episode.parse().ok()?))
}

pub(crate) struct StreamQueryRequest<'a> {
    pub media_type: &'a str,
    pub id: &'a str,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub absolute_episode: Option<u32>,
}

impl StreamQueryRequest<'_> {
    fn query_ids(&self, video_id: Option<&str>) -> Vec<String> {
        let mut ids = build_stream_query_ids(
            self.media_type,
            self.id,
            self.season,
            self.episode,
            self.absolute_episode,
        );
        if matches!(self.media_type, "series" | "anime") && self.season.zip(self.episode).is_some()
        {
            if let Some(id) = normalize_video_id(video_id) {
                let absolute = video_episode_coordinates(&id)
                    .filter(|(base, season, episode)| {
                        base.starts_with("tt") && *season > 1 && Some(*episode) != self.episode
                    })
                    .map(|(base, _, episode)| format!("{base}:1:{episode}"));
                let index = match ids.iter().position(|query| *query == id) {
                    Some(index) => index,
                    None => {
                        // Keep the working primary, then try the addon's video.id before heuristic fallbacks.
                        ids.insert(1, id);
                        1
                    }
                };
                if let Some(absolute) = absolute.filter(|absolute| !ids.contains(absolute)) {
                    ids.insert(index + 1, absolute);
                }
            }
        }
        ids
    }

    fn episode_targets_with_video_id(
        &self,
        ranking: &StreamRankingScope,
        video_id: Option<&str>,
    ) -> Vec<(u32, u32)> {
        let mut targets = self.episode_targets(ranking);
        if matches!(self.media_type, "series" | "anime") {
            let target = normalize_video_id(video_id)
                .and_then(|id| video_episode_coordinates(&id).map(|(_, s, e)| (s, e)));
            if let Some(target) = target.filter(|target| !targets.contains(target)) {
                targets.push(target);
            }
        }
        targets
    }

    pub(crate) fn episode_targets(&self, ranking: &StreamRankingScope) -> Vec<(u32, u32)> {
        if !matches!(self.media_type, "series" | "anime") {
            return Vec::new();
        }
        let mut targets = Vec::new();
        for target in [
            self.season.zip(self.episode),
            ranking.season.zip(ranking.episode),
        ]
        .into_iter()
        .flatten()
        .chain(
            stream_absolute_episode_targets(
                self.media_type,
                self.id,
                self.season,
                self.episode,
                self.absolute_episode,
            )
            .into_iter()
            .flatten(),
        ) {
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        targets
    }
}

pub(crate) struct StreamRankingScope {
    pub media_type: String,
    pub media_id: String,
    pub title: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

/// Ranking overrides: the frontend can rank against a different title/id than the fetch query uses.
#[derive(Default)]
pub(crate) struct StreamRankingOverrides {
    pub media_type: Option<String>,
    pub media_id: Option<String>,
    pub title: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

pub(crate) fn resolve_stream_ranking_scope(
    query_media_type: &str,
    query_id: &str,
    fallback_season: Option<u32>,
    fallback_episode: Option<u32>,
    overrides: StreamRankingOverrides,
) -> Result<StreamRankingScope, String> {
    let media_id = match overrides.media_id.as_deref() {
        Some(value) => normalize_media_id(value)
            .ok_or_else(|| "Media ID is required for stream ranking.".to_string())?,
        None => query_id.to_string(),
    };
    let media_type = match overrides.media_type.as_deref() {
        Some(value) => normalize_stream_media_type(value, Some(media_id.as_str()))
            .ok_or_else(|| "Invalid media type for stream ranking.".to_string())?,
        None => query_media_type.to_string(),
    };

    Ok(StreamRankingScope {
        media_type,
        media_id,
        title: overrides
            .title
            .as_deref()
            .and_then(|title| trim_to_max(title, MEDIA_TITLE_MAX_CHARS)),
        season: overrides.season.or(fallback_season),
        episode: overrides.episode.or(fallback_episode),
    })
}

#[derive(Clone, Copy)]
struct EpisodeEligibility<'a> {
    targets: &'a [(u32, u32)],
    accepted_years: &'a [u16],
    reference_title: Option<&'a str>,
    resolve: bool,
    final_season: Option<u32>,
    exclusions: Option<&'a StreamExclusions<'a>>,
}

async fn fetch_prepared_streams_for_addon(
    provider: &AddonTransport,
    media_type: &str,
    query_ids: &[String],
    addon: &AddonConfig,
    episode_eligibility: Option<EpisodeEligibility<'_>>,
    not_before: Option<Instant>,
    wanted_stream_key: Option<&str>,
) -> Result<Vec<AddonStream>, String> {
    let source_name = addon.name.as_str();
    let resolve = episode_eligibility.is_some_and(|eligibility| eligibility.resolve);
    let mut last_error: Option<String> = None;
    let mut any_succeeded = false;
    let mut unprobeable = None;
    let mut first_attempt = true;
    let matches_episode = |stream: &AddonStream| {
        episode_eligibility.is_none_or(|eligibility| {
            let texts = stream.match_texts();
            (!resolve
                || !stream_conflicts_with_episode_targets(
                    texts,
                    eligibility.targets,
                    eligibility.final_season,
                ))
                && !stream_conflicts_with_work_years(
                    texts,
                    eligibility.accepted_years,
                    eligibility.reference_title,
                    eligibility.targets,
                )
        })
    };

    for (index, query_id) in query_ids.iter().enumerate() {
        let Some(request_type) =
            super::addon_registry::resource_request_type(addon, "stream", media_type, query_id)
        else {
            continue;
        };
        let primary_attempt = first_attempt;
        first_attempt = false;
        let timeout_secs = if primary_attempt {
            ADDON_STREAM_FETCH_TIMEOUT_SECS
        } else {
            ADDON_STREAM_FALLBACK_QUERY_TIMEOUT_SECS
        };

        // Snapshot before spawning: a `clear_cache` landing mid-flight revokes this attempt's cooldown right.
        let generation = provider.cache_generation();
        let attempt = tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            provider.get_streams_fresh(
                request_type,
                query_id,
                &addon.url,
                (source_name, &addon.id),
                not_before,
                prepare_addon_streams,
            ),
        )
        .await;

        let warn = |outcome: &str, detail: (&'static str, String)| {
            log_warn(
                "stream-fetcher",
                "fetch_addon_streams",
                outcome,
                &[
                    field("source", source_name),
                    field("media_type", request_type),
                    field("query_index", index + 1),
                    field("query_id", query_id),
                    detail,
                ],
            );
        };
        match attempt {
            Ok(Ok(cached)) => {
                any_succeeded = true;
                let matching = cached
                    .iter()
                    .filter(|stream| wanted_stream_key.is_none_or(|key| stream.stream_key == key));
                if !resolve {
                    let rows: Vec<_> = matching
                        .filter(|stream| matches_episode(stream))
                        .cloned()
                        .collect();
                    if !rows.is_empty() {
                        return Ok(rows);
                    }
                    continue;
                }
                let mut eligible: Vec<_> = matching.collect();
                if let Some(exclusions) = episode_eligibility.and_then(|e| e.exclusions) {
                    // Recovery learns request aliases before discarding wrong-episode rows.
                    exclusions.retain(&mut eligible);
                }
                eligible.retain(|stream| matches_episode(stream));
                let Some(&first) = eligible.first() else {
                    continue;
                };
                eligible.retain(|stream| stream.presentation.is_instantly_playable);
                if eligible.iter().any(|stream| is_probeable_stream(stream)) {
                    return Ok(eligible.into_iter().cloned().collect());
                }
                // Keep one row to distinguish P2P-only results from an empty pool.
                unprobeable.get_or_insert_with(|| first.clone());
            }
            Ok(Err(error)) => {
                warn("addon-query-failed", field("error", &error));
                last_error = Some(format!("{}: {}", source_name, error));
            }
            Err(_) => {
                let error = format!("{} timed out after {}s", source_name, timeout_secs);
                // The dropped get_streams future can't record its own failure — a hung
                // host would re-pay the timeout on every selector open. Only the primary
                // attempt may cool the host: a fallback id's timeout proves nothing.
                if primary_attempt {
                    provider.note_fetch_failure_for_url(&addon.url, generation);
                }
                warn("addon-query-timeout", field("timeout_secs", timeout_secs));
                if primary_attempt {
                    // The recorded cooldown would reject remaining ids and mask the
                    // timeout error — return the real failure.
                    return Err(error);
                }
                last_error = Some(error);
            }
        }
    }

    match last_error {
        Some(error) if !any_succeeded => Err(error),
        _ => Ok(unprobeable.into_iter().collect()),
    }
}

pub(crate) async fn fetch_stream_for_link(
    app: &AppHandle,
    provider: &AddonTransport,
    query: &StreamQueryRequest<'_>,
    ranking: &StreamRankingScope,
    stream_key: &str,
    source_id: Option<&str>,
) -> Result<Option<AddonStream>, String> {
    let playback_state = app.state::<PlaybackStateService>();
    let (video_id, addons) = tokio::join!(
        cached_episode_video_id(app, &playback_state, ranking),
        super::addon_registry::load_enabled_addons_snapshot(app)
    );
    let addons = addons?;
    let query_ids = query.query_ids(video_id.as_deref());
    let stream_addons = addons
        .iter()
        .filter(|addon| addon_declares_stream(addon, query.media_type, &query_ids))
        .collect();
    fetch_stream_for_link_from_addons(
        provider,
        query.media_type,
        &query_ids,
        stream_addons,
        stream_key,
        source_id,
    )
    .await
}

async fn fetch_stream_for_link_from_addons(
    provider: &AddonTransport,
    effective_type: &str,
    query_ids: &[String],
    mut stream_addons: Vec<&AddonConfig>,
    stream_key: &str,
    source_id: Option<&str>,
) -> Result<Option<AddonStream>, String> {
    // The hint can only select an enabled, stream-capable addon from this snapshot.
    let hinted = if let Some(index) =
        source_id.and_then(|id| stream_addons.iter().position(|addon| addon.id == id))
    {
        let addon = stream_addons.remove(index);
        Some(
            fetch_prepared_streams_for_addon(
                provider,
                effective_type,
                query_ids,
                addon,
                None,
                None,
                Some(stream_key),
            )
            .await,
        )
    } else {
        None
    };
    let remaining = stream::iter((0..stream_addons.len()).map(|index| {
        fetch_prepared_streams_for_addon(
            provider,
            effective_type,
            query_ids,
            stream_addons[index],
            None,
            None,
            Some(stream_key),
        )
    }))
    .buffer_unordered(ADDON_STREAM_FETCH_CONCURRENCY_LIMIT);
    let mut pending = stream::iter(hinted).chain(remaining);
    let mut first_error = None;
    while let Some(result) = pending.next().await {
        match result {
            // Each per-addon fetch already kept only rows with `stream_key`.
            Ok(streams) => {
                if let Some(stream) = streams.into_iter().next() {
                    return Ok(Some(stream));
                }
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(None), Err)
}

/// `(media_type, media_id, season, episode)` of the cached addon `video.id`; episodes only.
fn episode_video_key(ranking: &StreamRankingScope) -> Option<(String, String, u32, u32)> {
    if ranking.media_type == "movie" {
        return None;
    }
    let (season, episode) = ranking.season.zip(ranking.episode)?;
    Some((
        ranking.media_type.clone(),
        ranking.media_id.clone(),
        season,
        episode,
    ))
}

fn episode_video_id_fallback(error: String) -> Option<String> {
    logged_fallback(
        "cached_episode_video_id",
        "episode-video-id-fallback",
        &error,
        None,
    )
}

async fn selector_episode_video_id(
    client: &crate::providers::addon_resource::AddonResourceClient,
    details: &crate::providers::MediaDetails,
    ranking: &StreamRankingScope,
    deadline: tokio::time::Instant,
) -> Option<String> {
    use super::episode_navigation::{
        additional_episode_video_id, build_source_episode_coordinates,
    };
    let (season, episode) = ranking.season.zip(ranking.episode)?;
    let (index, ep) = details
        .episodes
        .as_deref()?
        .iter()
        .enumerate()
        .find(|(_, ep)| ep.season == season && ep.episode == episode)?;
    let artwork = if details.is_anime && season != 1 && ep.release_date.is_some() {
        tokio::time::timeout_at(
            deadline,
            client
                .cinemeta_artwork_for(details, super::media_normalization::normalize_media_details),
        )
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    let raw_id = artwork
        .as_deref()
        .and_then(|meta| crate::providers::addon_resource::cinemeta_video_id(details, meta, index))
        .or(ep.alternate_video_id.as_deref())
        .unwrap_or(&ep.id);
    let source = build_source_episode_coordinates(
        ep,
        details.imdb_id.as_deref().unwrap_or(&ranking.media_id),
    );
    additional_episode_video_id(raw_id, &source)
}

async fn cached_episode_video_id(
    app: &AppHandle,
    playback_state: &PlaybackStateService,
    ranking: &StreamRankingScope,
) -> Option<String> {
    let (media_type, media_id, season, episode) = episode_video_key(ranking)?;
    playback_state
        .run_store_op(app, move |service, app| {
            service.get_episode_video_id(app, &media_type, &media_id, season, episode)
        })
        .await
        .unwrap_or_else(episode_video_id_fallback)
}

#[derive(Default)]
struct SelectorStoreInputs {
    video_id: Option<String>,
    accepted_years: Vec<u16>,
    source_health_priorities: HashMap<String, u8>,
    preferred_title_source_id: Option<String>,
    language_preferences: PlaybackLanguagePreferences,
    is_final_season: bool,
}

struct SelectorStoreRead {
    app: AppHandle,
    service: PlaybackStateService,
    media_id: String,
    media_type: String,
    season: Option<u32>,
    video_key: Option<(String, String, u32, u32)>,
    addon_source_ids: Vec<String>,
}

impl SelectorStoreRead {
    /// Inputs that shape the queries and episode matching, not just their order.
    fn essentials(&self) -> Result<SelectorStoreInputs, String> {
        let store = super::open_store(&self.app, super::SETTINGS_STORE_FILE)?;
        Ok(SelectorStoreInputs {
            accepted_years: self.service.accepted_work_years(
                &self.app,
                &self.media_type,
                &self.media_id,
                self.season,
            ),
            video_id: self.video_key.as_ref().and_then(
                |(media_type, media_id, season, episode)| {
                    self.service
                        .get_episode_video_id(&self.app, media_type, media_id, *season, *episode)
                        .unwrap_or_else(episode_video_id_fallback)
                },
            ),
            language_preferences: load_effective_playback_language_preferences(
                read_playback_language_preferences_from_store(&store),
                &self.app,
                &self.service,
                &self.media_id,
                &self.media_type,
            ),
            is_final_season: self.service.episode_is_final_season(
                &self.app,
                &self.media_type,
                &self.media_id,
                self.season,
            ),
            ..SelectorStoreInputs::default()
        })
    }

    fn advisories(&self) -> (HashMap<String, u8>, Option<String>) {
        (
            self.service.source_health_priorities_for_ids(
                &self.app,
                self.addon_source_ids.iter().map(|id| Some(id.as_str())),
            ),
            self.service
                .preferred_title_source_id(&self.app, &self.media_id, &self.media_type),
        )
    }
}

fn selector_inputs_fallback<T: Default>(error: String) -> T {
    logged_fallback(
        "snapshot_selector_inputs",
        "selector-inputs-fallback",
        &error,
        T::default(),
    )
}

/// Store reads before the fan-out: the episode video id plus the fixed ranking inputs
/// the progressive snapshots reuse. Health covers every enabled addon because the
/// stream-capable subset depends on the video id read here. Family priorities depend
/// on the streams and are fetched incrementally per addon. A busy or slow store gate
/// costs inputs, never the fan-out itself.
async fn snapshot_selector_inputs(
    app: &AppHandle,
    playback_state: &PlaybackStateService,
    ranking: &StreamRankingScope,
    addons: &[AddonConfig],
    deadline: Option<tokio::time::Instant>,
) -> Result<SelectorStoreInputs, String> {
    let now = tokio::time::Instant::now();
    if deadline.is_some_and(|deadline| deadline <= now) {
        return Ok(SelectorStoreInputs::default());
    }
    let read = SelectorStoreRead {
        app: app.clone(),
        service: playback_state.clone(),
        media_id: ranking.media_id.clone(),
        media_type: ranking.media_type.clone(),
        season: ranking.season,
        video_key: episode_video_key(ranking),
        addon_source_ids: addons.iter().map(|addon| addon.id.clone()).collect(),
    };
    if let Some(deadline) = deadline {
        let limit = deadline.min(now + super::BLOCKING_OP_TIMEOUT);
        return super::run_store_op_at::<_, String, _>(limit, move || {
            Ok(read.essentials().map(|mut inputs| {
                (
                    inputs.source_health_priorities,
                    inputs.preferred_title_source_id,
                ) = read.advisories();
                inputs
            }))
        })
        .await
        .unwrap_or_else(|error| Ok(selector_inputs_fallback(error)));
    }
    let read = std::sync::Arc::new(read);
    let essentials = std::sync::Arc::clone(&read);
    let mut inputs = super::run_blocking_store_op(move || Ok(essentials.essentials()))
        .await
        .unwrap_or_else(|error| Ok(selector_inputs_fallback(error)))?;
    (
        inputs.source_health_priorities,
        inputs.preferred_title_source_id,
    ) = super::run_store_op_at::<_, String, _>(
        tokio::time::Instant::now() + SELECTOR_STORE_INPUTS_TIMEOUT,
        move || Ok(read.advisories()),
    )
    .await
    .unwrap_or_else(selector_inputs_fallback);
    Ok(inputs)
}

/// Fixed ranking inputs snapshot once per fetch — previews and the settled merge
/// rank against the same maps so the two orderings can't drift.
struct SelectorFetchContext<'a> {
    app: &'a AppHandle,
    playback_state: &'a PlaybackStateService,
    provider: &'a AddonTransport,
    query: &'a StreamQueryRequest<'a>,
    ranking: &'a StreamRankingScope,
    episode_targets: Vec<(u32, u32)>,
    accepted_years: Vec<u16>,
    reference_title: Option<String>,
    addon_source_priorities: HashMap<String, u32>,
    source_health_priorities: HashMap<String, u8>,
    preferred_title_source_id: Option<String>,
    language_preferences: PlaybackLanguagePreferences,
    is_final_season: bool,
    fetch_deadline: Option<tokio::time::Instant>,
    deadline: Option<tokio::time::Instant>,
}

impl SelectorFetchContext<'_> {
    fn recommendation_inputs<'a>(
        &'a self,
        stream_family_priorities: &'a HashMap<String, u8>,
        resolve_only: bool,
    ) -> StreamRecommendationInputs<'a> {
        StreamRecommendationInputs {
            resolve_only,
            addon_source_priorities: &self.addon_source_priorities,
            source_health_priorities: &self.source_health_priorities,
            stream_family_priorities,
            preferred_title_source_id: self.preferred_title_source_id.as_deref(),
            match_context: StreamMatchContext {
                media_type: &self.ranking.media_type,
                title: self.reference_title.as_deref(),
                accepted_years: &self.accepted_years,
                episode_targets: &self.episode_targets,
                canonical_season: self.ranking.season,
                is_final_season: self.is_final_season,
            },
            preferred_audio_language: self
                .language_preferences
                .preferred_audio_language
                .as_deref(),
            preferred_subtitle_language: self
                .language_preferences
                .preferred_subtitle_language
                .as_deref(),
        }
    }
}

async fn fetch_addon_stream_outcome(
    provider: &AddonTransport,
    effective_type: &str,
    query_ids: &[String],
    addon: &AddonConfig,
    episode_eligibility: Option<EpisodeEligibility<'_>>,
    not_before: Option<Instant>,
) -> AddonStreamFetchOutcome {
    let started_at = Instant::now();
    let result = fetch_prepared_streams_for_addon(
        provider,
        effective_type,
        query_ids,
        addon,
        episode_eligibility,
        not_before,
        None,
    )
    .await;
    // Exact cast: `min` caps the u128 at u64::MAX, so `as` cannot wrap.
    let latency_ms = started_at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

    let (streams, error_message) = match result {
        Ok(streams) => (streams, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    AddonStreamFetchOutcome {
        id: addon.id.clone(),
        name: addon.name.clone(),
        streams,
        latency_ms,
        error_message,
    }
}

/// Index iteration keeps this borrowed future factory Send without boxing.
fn fetch_addon_outcomes<'a>(
    addons: &'a [(usize, &'a AddonConfig)],
    provider: &'a AddonTransport,
    effective_type: &'a str,
    query_ids: &'a [String],
    episode_eligibility: Option<EpisodeEligibility<'a>>,
    not_before: Option<Instant>,
) -> impl Stream<Item = (usize, AddonStreamFetchOutcome)> + 'a {
    stream::iter((0..addons.len()).map(move |position| async move {
        let (index, addon) = addons[position];
        (
            index,
            fetch_addon_stream_outcome(
                provider,
                effective_type,
                query_ids,
                addon,
                episode_eligibility,
                not_before,
            )
            .await,
        )
    }))
    .buffer_unordered(ADDON_STREAM_FETCH_CONCURRENCY_LIMIT)
}

fn summarize_addon_outcome(outcome: &AddonStreamFetchOutcome) -> StreamSourceSummary {
    let status = if outcome.error_message.is_some() {
        StreamSourceStatus::Offline
    } else if outcome.streams.is_empty() {
        StreamSourceStatus::NoResults
    } else if outcome.latency_ms > DEGRADED_SOURCE_LATENCY_MS {
        StreamSourceStatus::Degraded
    } else {
        StreamSourceStatus::Healthy
    };

    StreamSourceSummary {
        id: outcome.id.clone(),
        name: outcome.name.clone(),
        status,
        stream_count: outcome.streams.len(),
        latency_ms: outcome
            .error_message
            .is_none()
            .then_some(outcome.latency_ms),
        error_message: outcome.error_message.clone(),
    }
}

/// Fetch priority scores for stream families not yet in `priorities`. Called per addon
/// arrival — most calls find every family already scored and skip the store read.
async fn ensure_stream_family_priorities<'a>(
    app: &AppHandle,
    playback_state: &PlaybackStateService,
    ranking: &StreamRankingScope,
    merged: impl IntoIterator<Item = &'a AddonStream>,
    priorities: &mut HashMap<String, u8>,
    deadline: Option<tokio::time::Instant>,
) -> Result<(), String> {
    let missing: HashSet<&str> = merged
        .into_iter()
        .filter_map(|stream| stream.stream_family.as_deref())
        .filter(|family| !priorities.contains_key(*family))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    if deadline.is_some_and(|deadline| deadline <= tokio::time::Instant::now()) {
        return Err(super::PERSISTENCE_TIMEOUT_MESSAGE.to_string());
    }

    let missing: Vec<String> = missing.into_iter().map(str::to_string).collect();
    let app_owned = app.clone();
    let service = playback_state.clone();
    let media_id_owned = ranking.media_id.clone();
    let media_type_owned = ranking.media_type.clone();
    let season_owned = ranking.season;
    let episode_owned = ranking.episode;
    let limit = tokio::time::Instant::now() + super::BLOCKING_OP_TIMEOUT;
    let fetched = super::run_store_op_at::<_, String, _>(
        deadline.map_or(limit, |deadline| deadline.min(limit)),
        move || {
            Ok(service.stream_family_priorities_for_names(
                &app_owned,
                &media_id_owned,
                &media_type_owned,
                season_owned,
                episode_owned,
                missing.iter().map(String::as_str),
            ))
        },
    )
    .await?;
    priorities.extend(fetched);
    Ok(())
}

async fn await_family_priorities(
    lookup: impl std::future::Future<Output = Result<(), String>>,
    pending: &mut (impl Stream<Item = (usize, AddonStreamFetchOutcome)> + Unpin),
    ready: &mut VecDeque<(usize, AddonStreamFetchOutcome)>,
) -> Result<(), String> {
    tokio::pin!(lookup);
    loop {
        tokio::select! {
            biased;
            result = &mut lookup => return result,
            Some(outcome) = pending.next() => ready.push_back(outcome),
        }
    }
}

fn family_priority_deadline(
    now: tokio::time::Instant,
    request_deadline: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    request_deadline.map_or(now + PROGRESSIVE_FAMILY_LOOKUP_TIMEOUT, |deadline| {
        resolve_ranking_deadline(now, Some(deadline))
    })
}

/// `resolve` bounds the fan-out for resolve/recovery.
#[expect(clippy::too_many_arguments)]
pub(crate) async fn fetch_stream_selector_data(
    app: &AppHandle,
    playback_state: &PlaybackStateService,
    provider: &AddonTransport,
    query: &StreamQueryRequest<'_>,
    ranking: &StreamRankingScope,
    progress: Option<&Channel>,
    resolve: Option<ResolveFetch<'_>>,
    deadline: Option<tokio::time::Instant>,
) -> Result<StreamSelectorData, String> {
    let fetch_deadline =
        resolve.map(|_| resolve_fetch_deadline(tokio::time::Instant::now(), deadline));

    let snapshot = super::addon_registry::load_enabled_addons_snapshot(app);
    let enabled_addons = match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, snapshot)
            .await
            .map_err(|_| "Stream resolution timed out.".to_string())??,
        None => snapshot.await?,
    };
    if !enabled_addons.iter().any(addon_can_serve_streams) {
        return Ok(StreamSelectorData {
            has_enabled_addons: !enabled_addons.is_empty(),
            streams: Vec::new(),
            source_summaries: Vec::new(),
            fatal_error_message: None,
        });
    }
    super::player_mpv_commands::warm_mpv_in_background(app);

    let SelectorStoreInputs {
        mut video_id,
        mut source_health_priorities,
        mut preferred_title_source_id,
        language_preferences,
        mut is_final_season,
        mut accepted_years,
    } = snapshot_selector_inputs(app, playback_state, ranking, &enabled_addons, deadline).await?;
    if let Some(resolve) = resolve {
        resolve.apply_source_failure(
            &mut source_health_priorities,
            &mut preferred_title_source_id,
        );
    }

    let mut reference_title = ranking.title.clone();
    if accepted_years.is_empty() {
        if let Some(client) =
            app.try_state::<crate::providers::addon_resource::AddonResourceClient>()
        {
            let now = tokio::time::Instant::now();
            let metadata_deadline = selector_metadata_deadline(now, fetch_deadline, deadline);
            if let Ok(Ok(details)) = tokio::time::timeout_at(
                metadata_deadline,
                super::media_commands::fetch_media_details_shared_inner(
                    app,
                    &client,
                    &ranking.media_type,
                    &ranking.media_id,
                    super::addon_registry::MetaPreference::FirstValid,
                ),
            )
            .await
            {
                let details = details.as_ref();
                accepted_years =
                    PlaybackStateService::accepted_work_years_from_details(details, ranking.season);
                if !is_final_season {
                    is_final_season = PlaybackStateService::episode_is_final_season_from_details(
                        details,
                        ranking.season,
                    );
                }
                if reference_title.is_none() && !details.title.is_empty() {
                    reference_title = Some(details.title.clone());
                }
                if video_id.is_none() {
                    video_id =
                        selector_episode_video_id(&client, details, ranking, metadata_deadline)
                            .await;
                }
            }
        }
    }
    let query_ids = query.query_ids(video_id.as_deref());
    let stream_addons: Vec<(usize, &AddonConfig, u8)> = enabled_addons
        .iter()
        .enumerate()
        .filter(|(_, addon)| addon_declares_stream(addon, query.media_type, &query_ids))
        .map(|(index, addon)| {
            let priority = source_health_priority_for_addon(addon, &source_health_priorities);
            if priority == ACTIVE_SOURCE_COOLDOWN_PRIORITY {
                log_warn(
                    "stream-fetcher",
                    "fetch_stream_selector_data",
                    "addon-query-skipped-cooldown",
                    &[
                        field("source", &addon.name),
                        field("media_type", query.media_type),
                        field("media_id", query.id),
                    ],
                );
            }
            (index, addon, priority)
        })
        .collect();

    // One "can query" view — fetch targets and the source-priority map both derive from it.
    let mut active_stream_addons: Vec<(usize, &AddonConfig)> = stream_addons
        .iter()
        .filter(|(_, _, priority)| *priority > ACTIVE_SOURCE_COOLDOWN_PRIORITY)
        .map(|(index, addon, _)| (*index, *addon))
        .collect();

    if active_stream_addons.is_empty() {
        // Metadata-only addons (e.g. pinned Cinemeta) are not stream sources — listing
        // them "offline" is noise. No stream addons = empty streams, no fatal error.
        return Ok(StreamSelectorData {
            has_enabled_addons: true,
            streams: Vec::new(),
            source_summaries: stream_addons
                .iter()
                .map(|(_, addon, _)| summarize_cooldown_skipped_addon(addon))
                .collect(),
            fatal_error_message: (!stream_addons.is_empty())
                .then(|| ALL_SOURCES_COOLDOWN_FATAL_ERROR.to_string()),
        });
    }

    let ctx = SelectorFetchContext {
        app,
        playback_state,
        provider,
        query,
        ranking,
        episode_targets: query.episode_targets_with_video_id(ranking, video_id.as_deref()),
        accepted_years,
        reference_title,
        addon_source_priorities: build_addon_source_priority_map(
            active_stream_addons.iter().map(|(_, addon)| *addon),
        ),
        source_health_priorities,
        preferred_title_source_id,
        language_preferences,
        is_final_season,
        fetch_deadline,
        deadline,
    };

    if let Some(index) = resolve
        .and_then(|resolve| resolve.preferred_source_id)
        .and_then(|id| {
            active_stream_addons
                .iter()
                .position(|(_, addon)| addon.id == id)
        })
    {
        active_stream_addons[..=index].rotate_right(1);
    }

    let (outcomes, stream_family_priorities, signal_cache) = run_progressive_fetch(
        &ctx,
        &stream_addons,
        &active_stream_addons,
        &query_ids,
        query.media_type,
        progress,
        resolve,
    )
    .await;

    let data = merge_selector_outcomes(
        &ctx,
        &stream_addons,
        outcomes,
        stream_family_priorities,
        signal_cache,
        resolve.is_some(),
    )
    .await;
    Ok(data)
}

/// Fans out to prioritized addons (bounded concurrency); with a progress channel,
/// emits a merged+ranked snapshot per addon landing. Preview merges arrive in
/// completion order; the final merge walks declaration order — deterministic.
async fn run_progressive_fetch(
    ctx: &SelectorFetchContext<'_>,
    stream_addons: &[(usize, &AddonConfig, u8)],
    prioritized_addons: &[(usize, &AddonConfig)],
    query_ids: &[String],
    effective_type: &str,
    progress: Option<&Channel>,
    resolve: Option<ResolveFetch<'_>>,
) -> (
    BTreeMap<usize, AddonStreamFetchOutcome>,
    HashMap<String, u8>,
    StreamSignalCache,
) {
    // Outcomes own the rows; preview ordering never changes their declaration ordinals.
    let mut preview_rows = Vec::new();
    // Preview buffers exist only for channel callers — resolve/recovery passes no channel.
    let mut preview_summaries: BTreeMap<usize, StreamSourceSummary> = if progress.is_some() {
        stream_addons
            .iter()
            .map(|(index, addon, priority)| {
                let summary = if *priority == ACTIVE_SOURCE_COOLDOWN_PRIORITY {
                    summarize_cooldown_skipped_addon(addon)
                } else {
                    summarize_unfetched_addon(addon, StreamSourceStatus::Pending, None)
                };
                (*index, summary)
            })
            .collect()
    } else {
        BTreeMap::new()
    };
    let mut stream_family_priorities = resolve
        .map(ResolveFetch::initial_family_priorities)
        .unwrap_or_default();
    let mut signal_cache = StreamSignalCache::default();
    let mut family_priorities_incomplete = false;
    let mut outcomes: BTreeMap<usize, AddonStreamFetchOutcome> = BTreeMap::new();

    if let Some(channel) = progress {
        // Ship the declared-source roster first: the selector's "searching N sources"
        // count and filter ids come from these summaries, not per-addon responses.
        send_selector_snapshot(channel, Vec::new(), preview_summaries.values().collect());
    }

    let provider = ctx.provider;
    let final_season = ctx.ranking.season.filter(|_| ctx.is_final_season);
    let episode_eligibility = Some(EpisodeEligibility {
        targets: &ctx.episode_targets,
        accepted_years: &ctx.accepted_years,
        reference_title: ctx.reference_title.as_deref(),
        resolve: resolve.is_some(),
        final_season,
        exclusions: resolve.and_then(|resolve| resolve.exclusions),
    });
    let not_before = resolve.and_then(|resolve| resolve.not_before);
    let mut pending = fetch_addon_outcomes(
        prioritized_addons,
        provider,
        effective_type,
        query_ids,
        episode_eligibility,
        not_before,
    );
    let mut ready = VecDeque::new();

    // No deadline keeps the full selector wait; resolve/recovery bounds the fan-out.
    let fetch_deadline = ctx.fetch_deadline;
    let settle_on_stream_key = resolve.and_then(|resolve| resolve.settle_on_stream_key);

    loop {
        let next = if let Some(next) = ready.pop_front() {
            Some(next)
        } else {
            match fetch_deadline {
                Some(deadline) => match tokio::time::timeout_at(deadline, pending.next()).await {
                    Ok(next) => next,
                    Err(_) => {
                        log_warn(
                            "stream-fetcher",
                            "fetch_stream_selector_data",
                            "resolve-fetch-deadline-reached",
                            &[
                                field("media_type", ctx.query.media_type),
                                field("media_id", ctx.query.id),
                            ],
                        );
                        break;
                    }
                },
                None => pending.next().await,
            }
        };
        let Some((index, outcome)) = next else {
            break;
        };
        outcomes.insert(index, outcome);
        let outcome = &outcomes[&index];
        let settled = settle_on_stream_key.is_some_and(|key| {
            outcome
                .streams
                .iter()
                .any(|stream| stream.stream_key == key && is_probeable_stream(stream))
        });
        // Skip the final arrival's preview snapshot: `merge_selector_outcomes` returns the settled result immediately after.
        if let Some(channel) = progress.filter(|_| outcomes.len() < prioritized_addons.len()) {
            // A slow or failed store read must not stall the fan-out: it only costs this
            // snapshot its family signal, and the next arrival retries every missing family.
            let retry_all = family_priorities_incomplete;
            let lookup = ensure_stream_family_priorities(
                ctx.app,
                ctx.playback_state,
                ctx.ranking,
                outcomes
                    .iter()
                    .filter(|(arrived, _)| retry_all || **arrived == index)
                    .flat_map(|(_, outcome)| &outcome.streams),
                &mut stream_family_priorities,
                Some(family_priority_deadline(tokio::time::Instant::now(), None)),
            );
            let lookup = await_family_priorities(lookup, &mut pending, &mut ready).await;
            family_priorities_incomplete = lookup.is_err();
            if let Err(error) = lookup {
                log_fetcher_error(
                    "fetch_stream_selector_data",
                    "family-priority-fetch-failed",
                    &error,
                );
            }
            let rescore = retry_all && !family_priorities_incomplete;

            let has_streams = !outcome.streams.is_empty();
            preview_summaries.insert(index, summarize_addon_outcome(outcome));

            if has_streams || rescore {
                let inputs = ctx.recommendation_inputs(&stream_family_priorities, false);
                // Only a retry that filled earlier rows' family scores can change their order.
                if rescore {
                    for (key, index, row) in &mut preview_rows {
                        let stream = &mut outcomes
                            .get_mut(index)
                            .expect("preview addon outcome")
                            .streams[*row];
                        *key = rank_stream_by_recommendation(stream, inputs, &mut signal_cache)
                            .sort_key(stream.presentation.is_instantly_playable);
                    }
                }
                let outcome = outcomes.get_mut(&index).expect("arriving addon outcome");
                for (row, stream) in outcome.streams.iter_mut().enumerate() {
                    if let Some(key) = signal_cache.rank_new_preview(stream, inputs) {
                        preview_rows.push((
                            key.sort_key(stream.presentation.is_instantly_playable),
                            index,
                            row,
                        ));
                    }
                }
                // Declaration and row ordinals break ties exactly as in the final merge.
                preview_rows.sort_unstable();
            }
            send_selector_snapshot(
                channel,
                preview_rows
                    .iter()
                    .map(|(_, index, row)| &outcomes[index].streams[*row])
                    .collect(),
                preview_summaries.values().collect(),
            );
        }
        if settled {
            if let Some(settled_early) = resolve.and_then(|resolve| resolve.settled_early) {
                settled_early.store(outcomes.len() < prioritized_addons.len(), Ordering::Relaxed);
            }
            break;
        }
    }

    drop(pending);
    if let Some(exclusions) = resolve.and_then(|resolve| resolve.exclusions) {
        loop {
            let retries =
                recovery_addons_needing_fallback(&mut outcomes, prioritized_addons, exclusions);
            if retries.is_empty()
                || fetch_deadline.is_some_and(|deadline| deadline <= tokio::time::Instant::now())
            {
                break;
            }
            let mut pending = fetch_addon_outcomes(
                &retries,
                provider,
                effective_type,
                query_ids,
                episode_eligibility,
                not_before,
            );
            loop {
                let next = match fetch_deadline {
                    Some(deadline) => tokio::time::timeout_at(deadline, pending.next())
                        .await
                        .unwrap_or(None),
                    None => pending.next().await,
                };
                let Some((index, outcome)) = next else {
                    break;
                };
                outcomes.insert(index, outcome);
            }
        }
    }

    (outcomes, stream_family_priorities, signal_cache)
}

fn recovery_addons_needing_fallback<'a>(
    outcomes: &mut BTreeMap<usize, AddonStreamFetchOutcome>,
    addons: &[(usize, &'a AddonConfig)],
    exclusions: &StreamExclusions<'_>,
) -> Vec<(usize, &'a AddonConfig)> {
    addons
        .iter()
        .filter_map(|&(index, addon)| {
            let outcome = outcomes.get_mut(&index)?;
            let previous_len = outcome.streams.len();
            exclusions.retain(&mut outcome.streams);
            // Another addon may have identified this batch as an excluded request after it settled.
            (outcome.streams.len() < previous_len
                && !outcome.streams.iter().any(is_probeable_stream))
            .then_some((index, addon))
        })
        .collect()
}

/// Merge per-addon outcomes in declaration order, rank once against the
/// fixed inputs, and build the settled payload.
async fn merge_selector_outcomes(
    ctx: &SelectorFetchContext<'_>,
    stream_addons: &[(usize, &AddonConfig, u8)],
    mut outcomes: BTreeMap<usize, AddonStreamFetchOutcome>,
    mut stream_family_priorities: HashMap<String, u8>,
    mut signal_cache: StreamSignalCache,
    resolve_only: bool,
) -> StreamSelectorData {
    let mut merged: Vec<AddonStream> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut source_summaries = Vec::new();
    let mut fatal_errors = Vec::new();

    for (index, addon, priority) in stream_addons {
        if *priority == ACTIVE_SOURCE_COOLDOWN_PRIORITY {
            if !resolve_only {
                source_summaries.push(summarize_cooldown_skipped_addon(addon));
            }
            continue;
        }

        let Some(outcome) = outcomes.remove(index) else {
            let error_message = format!("{} did not respond in time.", addon.name);
            push_bounded_error(&mut fatal_errors, error_message.as_str());
            if !resolve_only {
                source_summaries.push(summarize_unfetched_addon(
                    addon,
                    StreamSourceStatus::Offline,
                    Some(error_message),
                ));
            }
            continue;
        };

        if !resolve_only {
            source_summaries.push(summarize_addon_outcome(&outcome));
        }
        if let Some(error_message) = outcome.error_message.as_deref() {
            push_bounded_error(&mut fatal_errors, error_message);
        }

        merge_unique_streams(&mut merged, &mut seen, outcome.streams);
    }

    drop(seen);
    if retain_rankable_streams(&mut merged, resolve_only) {
        // Progressive-pass scores are reused; a non-channel caller finds them all
        // missing and pays the same store read. A wedged store costs the family
        // signal, not the pool — unscored families rank on the default.
        let ranking_deadline = Some(family_priority_deadline(
            tokio::time::Instant::now(),
            ctx.deadline,
        ));
        if let Err(error) = ensure_stream_family_priorities(
            ctx.app,
            ctx.playback_state,
            ctx.ranking,
            &merged,
            &mut stream_family_priorities,
            ranking_deadline,
        )
        .await
        {
            log_fetcher_error(
                "fetch_stream_selector_data",
                "family-priority-fetch-failed",
                &error,
            );
        }
        sort_streams_by_recommendation(
            &mut merged,
            ctx.recommendation_inputs(&stream_family_priorities, resolve_only),
            &mut signal_cache,
        );
    }

    StreamSelectorData {
        has_enabled_addons: true,
        fatal_error_message: (merged.is_empty() && !fatal_errors.is_empty())
            .then(|| fatal_errors.join(" | ")),
        source_summaries,
        streams: merged,
    }
}

fn retain_rankable_streams(streams: &mut Vec<AddonStream>, resolve_only: bool) -> bool {
    if !resolve_only {
        return !streams.is_empty();
    }
    if !streams.iter().any(is_probeable_stream) {
        return false;
    }
    streams.retain(is_probeable_stream);
    true
}

#[cfg(test)]
mod tests;
