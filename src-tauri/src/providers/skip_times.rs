use super::ttl_cache::{FetchFailure, InFlight, TtlCache};
use super::{encode_uri_component, fetch_policy::retry_after_delay, lock_or_recover};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// One skippable segment (intro/recap/outro/preview); SkipDB decodes via `SkipDbSegmentEntry`.
#[derive(Debug, Serialize, Clone, PartialEq)]
pub(crate) struct SkipSegment {
    #[serde(rename = "type")]
    pub type_: &'static str,
    pub start_time: f64,
    pub end_time: f64,
    /// Edge-anchored from an out-of-range cut: offered as a manual skip, never auto-skipped.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub uncertain: bool,
}

/// SkipDB lookup payload: the submitted segments for the title or episode.
#[derive(Debug, Serialize, Clone, Default, PartialEq)]
pub(crate) struct SkipTimesResult {
    pub segments: Vec<SkipSegment>,
    /// Seconds a manual "skip intro ~Xs" jumps when this episode has no usable intro;
    /// `None` once an intro is known or confirmed absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intro_estimate_secs: Option<f64>,
}

const MIN_SKIP_SEGMENT_DURATION_SECS: f64 = 1.0;
/// SkipDB's segment bounds: at least 5 s, intros at most 5 min.
const MIN_INTRO_ESTIMATE_SECS: f64 = 5.0;
const MAX_INTRO_SECS: f64 = 300.0;
/// The press lands a moment into the intro; stopping short never skips story.
const INTRO_ESTIMATE_LEAD_SECS: f64 = 3.0;
/// An opening segment this close to 0 is pinned to the stream start, whatever the cut length.
const OUT_OF_RANGE_START_ANCHOR_MS: f64 = 5_000.0;
/// SkipDB's own outro snap: an end this close to the stored duration runs to the stream end.
const OUT_OF_RANGE_END_ANCHOR_MS: f64 = 10_000.0;

fn normalize_skip_time(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }

    let rounded = (value.max(0.0) * 1000.0).round() / 1000.0;
    rounded.is_finite().then_some(rounded)
}

fn normalize_skip_segment(segment: &mut SkipSegment, duration_secs: Option<f64>) -> bool {
    let Some((start_time, end_time)) =
        normalize_skip_time(segment.start_time).zip(normalize_skip_time(segment.end_time))
    else {
        return false;
    };
    let end_time = duration_secs.map_or(end_time, |duration| end_time.min(duration));
    if end_time - start_time < MIN_SKIP_SEGMENT_DURATION_SECS {
        return false;
    }
    segment.start_time = start_time;
    segment.end_time = end_time;
    true
}

fn normalize_skip_segments(
    mut segments: Vec<SkipSegment>,
    duration_secs: Option<f64>,
) -> Vec<SkipSegment> {
    segments.retain_mut(|segment| normalize_skip_segment(segment, duration_secs));
    // Only four slots. An edge estimate must never trim or hide a matched cut.
    for i in (0..segments.len()).rev() {
        let estimate = &segments[i];
        if estimate.uncertain
            && segments.iter().any(|cut| {
                !cut.uncertain
                    && cut.start_time < estimate.end_time
                    && estimate.start_time < cut.end_time
            })
        {
            segments.remove(i);
        }
    }
    segments.sort_by(|left, right| {
        left.start_time
            .total_cmp(&right.start_time)
            .then(left.end_time.total_cmp(&right.end_time))
            .then_with(|| left.type_.cmp(right.type_))
    });

    let mut previous_end = 0.0;
    segments.retain_mut(|segment| {
        segment.start_time = segment.start_time.max(previous_end);
        if segment.end_time - segment.start_time < MIN_SKIP_SEGMENT_DURATION_SECS {
            return false;
        }
        previous_end = segment.end_time;
        true
    });
    segments
}

pub(crate) struct SkipTimesProvider {
    client: LazyLock<reqwest::Result<Client>>,
    cache: TtlCache<SkipTimesResult>,
    in_flight: InFlight,
    retry_at: Mutex<Instant>,
    #[cfg(test)]
    segments_url: String,
}

const SKIP_TIMES_CACHE_ENTRIES: usize = 256;
const SKIP_TIMES_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const SKIP_TIMES_EMPTY_TTL: Duration = Duration::from_secs(60 * 60);

/// Bound crowdsourced JSON before allocation — a compromised endpoint must not OOM the app.
const SKIP_TIMES_MAX_BYTES: usize = 256 * 1024;

const SKIPDB_SEGMENTS_URL: &str = "https://api.skipdb.tv/api/segments";
const TRANSIENT_ERROR: &str = "Skip times are temporarily unavailable.";

fn skip_times_fetch_failure(error: FetchFailure) -> Result<SkipTimesResult, String> {
    match error {
        FetchFailure::Retryable(_) | FetchFailure::Deferred(_) => Err(TRANSIENT_ERROR.to_string()),
        FetchFailure::Fatal(_) => Ok(SkipTimesResult::default()),
    }
}

fn skip_times_http_failure(status: reqwest::StatusCode) -> Result<SkipTimesResult, String> {
    if status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
    {
        Err(TRANSIENT_ERROR.to_string())
    } else {
        Ok(SkipTimesResult::default())
    }
}

impl SkipTimesProvider {
    pub(crate) fn new() -> Self {
        Self {
            client: LazyLock::new(|| {
                super::provider_http_builder()
                    .connect_timeout(Duration::from_secs(8))
                    .timeout(Duration::from_secs(15))
                    .pool_idle_timeout(Duration::from_secs(60))
                    .build()
            }),
            cache: TtlCache::new(
                SKIP_TIMES_CACHE_ENTRIES,
                SKIP_TIMES_TTL,
                SKIP_TIMES_EMPTY_TTL,
            ),
            in_flight: InFlight::default(),
            retry_at: Mutex::new(Instant::now()),
            #[cfg(test)]
            segments_url: SKIPDB_SEGMENTS_URL.to_string(),
        }
    }

    pub(crate) fn purge_expired_caches(&self) {
        self.cache.purge_expired();
    }

    #[cfg(test)]
    pub(crate) fn set_segments_url(&mut self, url: String) {
        self.segments_url = url;
    }

    /// Cached, single-flight SkipDB lookup keyed by the normalized request:
    /// definitive answers (including "no data") cache, transient errors do not.
    pub(crate) async fn get_segments(
        &self,
        imdb_id: &str,
        season: Option<u32>,
        episode: Option<u32>,
        duration_secs: Option<f64>,
    ) -> Result<SkipTimesResult, String> {
        let key = format!("{imdb_id}:{season:?}:{episode:?}:{duration_secs:?}");
        if let Some(cached) = self.cache.get(&key) {
            return Ok(cached);
        }
        let key_lock = self.in_flight.claim(&key);
        let _fetch_permit = key_lock.lock().await;
        if let Some(cached) = self.cache.get(&key) {
            return Ok(cached);
        }
        if *lock_or_recover(&self.retry_at) > Instant::now() {
            return Err(TRANSIENT_ERROR.to_string());
        }
        let result = self
            .fetch_segments(imdb_id, season, episode, duration_secs)
            .await?;
        self.cache
            .put(&key, result.clone(), result.segments.is_empty(), || true);
        Ok(result)
    }

    /// Fetch skippable segments from SkipDB (`GET /api/segments`).
    /// `season`/`episode` are sent together or omitted together; `duration_secs`
    /// enables duration matching (`adjust=conservative` only shifts earlier — a
    /// skip can't land past the content). Definitive answers (data, other 4xx, bad
    /// payload) are `Ok` — missing skip data is a normal crowdsourced condition.
    /// Transient failures (transport, 408, 429, 5xx) are `Err` so the caller neither
    /// caches them as "no data" nor skips its retry.
    async fn fetch_segments(
        &self,
        imdb_id: &str,
        season: Option<u32>,
        episode: Option<u32>,
        duration_secs: Option<f64>,
    ) -> Result<SkipTimesResult, String> {
        use std::fmt::Write as _;

        #[cfg(test)]
        let base = self.segments_url.as_str();
        #[cfg(not(test))]
        let base = SKIPDB_SEGMENTS_URL;
        let mut url = format!("{}?imdb_id={}", base, encode_uri_component(imdb_id));
        if let (Some(season), Some(episode)) = (season, episode) {
            let _ = write!(url, "&season={season}&episode={episode}");
        }
        if let Some(duration_secs) = duration_secs {
            let _ = write!(url, "&duration={duration_secs}&adjust=conservative");
        }

        let client = self
            .client
            .as_ref()
            .map_err(|_| TRANSIENT_ERROR.to_string())?;
        let res = match client.get(&url).send().await {
            Ok(response) => response,
            Err(error) => {
                return skip_times_fetch_failure(FetchFailure::from_send_error(
                    &error,
                    TRANSIENT_ERROR.to_string(),
                ));
            }
        };

        let status = res.status();
        if !status.is_success() {
            if let Some(delay) = retry_after_delay(&res, Duration::from_secs(30)) {
                let mut retry_at = lock_or_recover(&self.retry_at);
                *retry_at = (*retry_at).max(Instant::now() + delay);
            }
            return skip_times_http_failure(status);
        }

        let bytes = match super::read_bounded_body(res, SKIP_TIMES_MAX_BYTES, |_| {
            "Skip-times response too large.".to_string()
        })
        .await
        {
            Ok(bytes) => bytes,
            Err(error) => return skip_times_fetch_failure(error.into()),
        };
        let Ok(body) = serde_json::from_slice::<SkipDbSegmentsResponse>(&bytes) else {
            return Ok(SkipTimesResult::default());
        };

        if body.imdb_id.as_deref().is_some_and(|id| id != imdb_id)
            || body.season.is_some_and(|s| Some(s) != season)
            || body.episode.is_some_and(|e| Some(e) != episode)
        {
            return Err(TRANSIENT_ERROR.to_string());
        }
        Ok(collect_skip_db_segments(body, duration_secs))
    }
}

/// Per-entry parse isolation: one bad crowdsourced row must not sink the siblings.
fn collect_skip_db_segments(
    body: SkipDbSegmentsResponse,
    duration_secs: Option<f64>,
) -> SkipTimesResult {
    let SkipDbSegmentsResponse {
        segments,
        intro_length_estimate_ms,
        ..
    } = body;
    let mut intro_length_secs = intro_length_estimate_ms
        .as_ref()
        .and_then(serde_json::Value::as_f64)
        .map(|ms| ms / 1000.0);
    let mut collected = Vec::with_capacity(4);
    for (segment_type, entry) in [
        ("intro", segments.intro),
        ("recap", segments.recap),
        ("outro", segments.outro),
        ("preview", segments.preview),
    ] {
        let Some(entry) =
            entry.and_then(|value| serde_json::from_value::<SkipDbSegmentEntry>(value).ok())
        else {
            continue;
        };
        // This episode's own intro outranks the season median: its length survives an
        // out-of-range cut, and the 0/0 "confirmed none" sentinel measures zero.
        if segment_type == "intro" {
            if let Some(end_ms) = entry
                .end_ms
                .filter(|end| entry.start_ms >= 0.0 && *end >= entry.start_ms)
            {
                intro_length_secs = Some((end_ms - entry.start_ms) / 1000.0);
            }
        }
        if let Some(segment) = entry.into_segment(segment_type, duration_secs) {
            collected.push(segment);
        }
    }
    let segments = normalize_skip_segments(collected, duration_secs);
    let intro_estimate_secs = intro_length_secs
        .filter(|length| *length <= MAX_INTRO_SECS)
        .map(|length| (length - INTRO_ESTIMATE_LEAD_SECS).floor())
        .filter(|secs| *secs >= MIN_INTRO_ESTIMATE_SECS)
        .filter(|secs| duration_secs.is_none_or(|duration| *secs < duration))
        .filter(|_| !segments.iter().any(|segment| segment.type_ == "intro"));
    SkipTimesResult {
        segments,
        intro_estimate_secs,
    }
}

impl Default for SkipTimesProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize)]
struct SkipDbSegmentsResponse {
    imdb_id: Option<String>,
    season: Option<u32>,
    episode: Option<u32>,
    #[serde(default)]
    segments: SkipDbSegments,
    /// Season median intro length; raw so a malformed value can't sink the segments.
    #[serde(default)]
    intro_length_estimate_ms: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
struct SkipDbSegments {
    // Raw `Value` slots: a malformed entry fails its own parse, not the whole decode.
    intro: Option<serde_json::Value>,
    recap: Option<serde_json::Value>,
    outro: Option<serde_json::Value>,
    preview: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct SkipDbSegmentEntry {
    start_ms: f64,
    /// May be omitted on outros: they then run to the end of the stream.
    end_ms: Option<f64>,
    /// `exact|shifted|agnostic|out-of-range`; absent on legacy rows — treat missing as usable.
    #[serde(default, rename = "match")]
    match_: Option<String>,
    /// Requested minus stored duration; locates the stored cut's end for an out-of-range match.
    #[serde(default)]
    offset_ms: Option<f64>,
}

impl SkipDbSegmentEntry {
    fn into_segment(self, type_: &'static str, duration_secs: Option<f64>) -> Option<SkipSegment> {
        if self.start_ms < 0.0 {
            return None;
        }
        match self.match_.as_deref() {
            Some("out-of-range") => return self.into_edge_anchored_segment(type_, duration_secs?),
            None | Some("exact" | "shifted" | "agnostic") => {}
            Some(_) => return None,
        }
        let end_time = match self.end_ms {
            Some(end_ms) => end_ms / 1000.0,
            None if type_ == "outro" => duration_secs?,
            None => return None,
        };
        Some(SkipSegment {
            type_,
            start_time: self.start_ms / 1000.0,
            end_time,
            uncertain: false,
        })
    }

    /// An out-of-range cut differs too much to shift, so its mid-stream timestamps would land on
    /// the wrong scene. Segments pinned to a stream edge survive the length difference: openings
    /// at 0 stay put, and closings that end the stored cut re-anchor to this stream's end.
    fn into_edge_anchored_segment(
        self,
        type_: &'static str,
        duration_secs: f64,
    ) -> Option<SkipSegment> {
        let (start_ms, end_ms) = match type_ {
            "intro" | "recap" if (0.0..=OUT_OF_RANGE_START_ANCHOR_MS).contains(&self.start_ms) => {
                let end_ms = self.end_ms.filter(|end| *end < duration_secs * 1000.0)?;
                (self.start_ms, end_ms)
            }
            "outro" | "preview" => {
                let offset_ms = self.offset_ms.filter(|offset| offset.is_finite())?;
                let stored_end_ms = duration_secs * 1000.0 - offset_ms;
                let end_ms = self.end_ms.unwrap_or(stored_end_ms);
                if !(self.start_ms >= 0.0
                    && end_ms > self.start_ms
                    && (stored_end_ms - end_ms).abs() <= OUT_OF_RANGE_END_ANCHOR_MS)
                {
                    return None;
                }
                let shifted_start_ms = self.start_ms + offset_ms;
                if shifted_start_ms <= 0.0 {
                    return None;
                }
                (shifted_start_ms, duration_secs * 1000.0)
            }
            _ => return None,
        };
        Some(SkipSegment {
            type_,
            start_time: start_ms / 1000.0,
            end_time: end_ms / 1000.0,
            uncertain: true,
        })
    }
}

#[cfg(test)]
mod tests;
