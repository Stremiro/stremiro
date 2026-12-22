use super::{
    addon_registry::{MetaPreference, SourcedAddonSubtitle},
    episode_navigation::build_source_episode_coordinates,
    js_trim,
    media_normalization::{normalize_media_details, with_requested_media_id},
    normalize_media_id, normalize_stream_media_type,
    playback_state::{PlaybackEpisodeMappingSnapshot, PlaybackStateService},
    streaming_helpers::build_stream_query_ids,
    watch_history_commands::{
        build_title_watch_progress_with_priorities, load_entries_with_source_health,
        TitleWatchProgress,
    },
    JS_WHITESPACE,
};
use crate::providers::{
    addon_resource::{
        episode_artwork_plan, meta_for_shape, AddonResourceClient, EpisodeArtworkRequest,
    },
    Episode, MediaDetails,
};
use regex::Regex;
use serde::Deserialize;
use std::sync::{Arc, LazyLock};
use tauri::{command, AppHandle, Manager, State};

const EPISODE_SEARCH_MAX_EPISODES: usize = 2_000;
const EPISODE_SEARCH_MAX_CHARS: usize = 4_096;
static EPISODE_SEARCH_COORDINATES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"^(?:s([0-9]+)[{space}]*e([0-9]+)|([0-9]+)[{space}]*x[{space}]*([0-9]+)|(?:e|ep|episode)[{space}]*([0-9]+))\z",
        space = JS_WHITESPACE,
    ))
    .expect("valid episode search regex")
});

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EpisodeSearchFields {
    season: u32,
    episode: u32,
    title: Option<String>,
    overview: Option<String>,
}

#[command(async)]
pub fn search_episodes(
    query: String,
    episodes: Vec<EpisodeSearchFields>,
) -> Result<Vec<u32>, String> {
    if episodes.len() > EPISODE_SEARCH_MAX_EPISODES {
        return Err("Too many episodes.".to_string());
    }
    if query.chars().nth(EPISODE_SEARCH_MAX_CHARS).is_some() {
        return Err("Episode search query is too long.".to_string());
    }
    let query = js_trim(&query).to_lowercase();
    if query.is_empty() {
        return Ok((0..episodes.len() as u32).collect());
    }
    let coordinates = EPISODE_SEARCH_COORDINATES
        .captures(&query)
        .and_then(|captures| {
            if let Some(episode) = captures.get(5) {
                return episode
                    .as_str()
                    .parse::<u32>()
                    .ok()
                    .map(|episode| (None, episode));
            }
            let season = captures
                .get(1)
                .or_else(|| captures.get(3))?
                .as_str()
                .parse::<u32>()
                .ok()?;
            let episode = captures
                .get(2)
                .or_else(|| captures.get(4))?
                .as_str()
                .parse::<u32>()
                .ok()?;
            Some((Some(season), episode))
        });
    let numeric_query = query.bytes().all(|byte| byte.is_ascii_digit());
    let mut digits = String::new();
    let mut digits_match = |episode: u32| {
        if !numeric_query {
            return false;
        }
        use std::fmt::Write as _;
        digits.clear();
        let _ = write!(digits, "{episode}");
        digits.contains(&query)
    };
    Ok(episodes
        .into_iter()
        .enumerate()
        .filter_map(|(index, mut episode)| {
            (coordinates.is_some_and(|(season, number)| {
                episode.episode == number && season.is_none_or(|season| episode.season == season)
            }) || digits_match(episode.episode)
                || episode
                    .title
                    .iter_mut()
                    .chain(&mut episode.overview)
                    .any(|text| {
                        super::lowercase_search_text(text);
                        text.contains(&query)
                    }))
            .then_some(index as u32)
        })
        .collect())
}

fn enrich_episode_targets(
    mut episodes: Vec<Episode>,
    fallback_lookup_id: &str,
    snapshots: Result<Option<Vec<PlaybackEpisodeMappingSnapshot>>, String>,
) -> Vec<Episode> {
    let snapshots = snapshots.unwrap_or_else(|error| {
        crate::operational_log::log_warn(
            "media-details",
            "cache-episode-mappings",
            "degraded",
            &[crate::operational_log::field("error", error)],
        );
        None
    });
    match snapshots.filter(|rows| rows.len() == episodes.len()) {
        Some(snapshots) => {
            for (episode, snapshot) in episodes.iter_mut().zip(snapshots) {
                episode.stream_lookup_id = Some(snapshot.source_lookup_id);
                episode.stream_season = Some(snapshot.source_season);
                episode.stream_episode = Some(snapshot.source_episode);
            }
        }
        None => {
            for episode in episodes.iter_mut() {
                let source = build_source_episode_coordinates(episode, fallback_lookup_id);
                let (season, number) = (source.season, source.episode);
                episode.stream_lookup_id = Some(source.lookup_id.to_owned());
                episode.stream_season = Some(season);
                episode.stream_episode = Some(number);
            }
        }
    }
    episodes
}

pub(super) async fn fetch_media_details_shared_inner(
    app: &AppHandle,
    client: &AddonResourceClient,
    media_type: &str,
    id: &str,
    preference: MetaPreference,
) -> Result<Arc<MediaDetails>, String> {
    // Keep addon-facing types intact; the registry chooses series fallbacks per source.
    let media_type = normalize_stream_media_type(media_type, None)
        .ok_or_else(|| "Invalid media type for details lookup.".to_string())?;
    super::addon_registry::fetch_meta_details(app, client, &media_type, id, preference).await
}

pub(crate) async fn fetch_media_details_inner(
    app: &AppHandle,
    client: &AddonResourceClient,
    media_type: &str,
    id: &str,
    include_episodes: bool,
) -> Result<MediaDetails, String> {
    let preference = if include_episodes && matches!(media_type, "series" | "anime") {
        MetaPreference::PreferEpisodes
    } else {
        MetaPreference::FirstValid
    };
    let details = fetch_media_details_shared_inner(app, client, media_type, id, preference).await?;
    Ok(with_requested_media_id(
        meta_for_shape(&details, include_episodes),
        id,
    ))
}

/// Shared id+type normalization for details/subtitle/mapping lookups; `context`
/// names the lookup in the type error ("details lookup", "subtitle lookup").
fn normalize_lookup_id_type(
    media_type: &str,
    id: &str,
    context: &str,
) -> Result<(String, String), String> {
    let id = normalize_media_id(id).ok_or_else(|| "Media ID is required.".to_string())?;
    let media_type = normalize_stream_media_type(media_type, Some(&id))
        .ok_or_else(|| format!("Invalid media type for {context}."))?;
    Ok((media_type, id))
}

#[command]
pub async fn get_media_details(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    client: State<'_, AddonResourceClient>,
    media_type: String,
    id: String,
    include_episodes: Option<bool>,
    defer_episode_artwork: Option<bool>,
) -> Result<MediaDetails, super::addon_registry::AddonResourceError> {
    let (media_type, id) = normalize_lookup_id_type(&media_type, &id, "details lookup")?;
    let include_episodes = include_episodes.unwrap_or(true);

    let mut details =
        fetch_media_details_inner(&app, &client, &media_type, &id, include_episodes).await?;
    if details.episodes.is_none() {
        return Ok(details);
    }

    let defer_episode_artwork = defer_episode_artwork.unwrap_or(false);
    let matched = if details.is_anime || !defer_episode_artwork {
        client
            .repair_episode_artwork(&mut details, normalize_media_details)
            .await
    } else {
        Vec::new()
    };
    if defer_episode_artwork {
        details.episode_artwork = episode_artwork_plan(&details, &matched);
    } else if let Some(enrichment) =
        app.try_state::<crate::providers::enrichment::EnrichmentClient>()
    {
        crate::providers::addon_resource::enrich_missing_episode_artwork(
            &enrichment,
            &mut details,
            &matched,
        )
        .await;
    }

    let work_years = PlaybackStateService::work_years_from_details(&details);
    if let Some(episodes) = details.episodes.take() {
        let fallback_lookup_id = details.imdb_id.as_deref().unwrap_or(id.as_str());
        // Mapping reads are gated to series|anime — writes for other types are
        // dead rows competing with live entries, so enrich off the fallback only.
        let (episodes, snapshots) = if matches!(media_type.as_str(), "series" | "anime") {
            let cache_id = id.clone();
            let fallback_owned = fallback_lookup_id.to_string();
            // Retain the payload across a failed hop without deep-cloning it on success.
            let episodes = Arc::new(episodes);
            let cache_episodes = Arc::clone(&episodes);
            let snapshots = playback_state
                .run_store_op(&app, move |service, app| {
                    service.cache_episode_mappings(
                        app,
                        &media_type,
                        &cache_id,
                        Some(fallback_owned.as_str()),
                        &cache_episodes,
                        work_years,
                    )
                })
                .await;
            (Arc::unwrap_or_clone(episodes), snapshots)
        } else {
            (episodes, Ok(None))
        };
        details.episodes = Some(enrich_episode_targets(
            episodes,
            fallback_lookup_id,
            snapshots,
        ));
    }

    Ok(details)
}

#[command]
pub async fn get_episode_artwork(
    client: State<'_, AddonResourceClient>,
    enrichment: State<'_, crate::providers::enrichment::EnrichmentClient>,
    requests: State<'_, super::stream_commands::StreamRequestRegistry>,
    request: EpisodeArtworkRequest,
    request_id: Option<String>,
) -> Result<Vec<(usize, String)>, String> {
    requests
        .run_cancellable(
            request_id,
            || "Episode artwork request cancelled.".to_string(),
            request.fetch(&client, &enrichment, normalize_media_details),
        )
        .await
}

/// Title credits: AniList for anime, TVmaze for other
/// series; movies return empty without a request. Lazy single query - the
/// details prefetch bundle does not include it.
#[command]
pub async fn get_title_credits(
    enrichment: State<'_, crate::providers::enrichment::EnrichmentClient>,
    media_type: String,
    id: String,
    imdb_id: Option<String>,
) -> Result<crate::providers::title_credits::TitleCredits, String> {
    crate::providers::title_credits::get_title_credits(
        &enrichment,
        &media_type,
        &id,
        imdb_id.as_deref(),
    )
    .await
}

/// The two reads the details-route prefetch fires per hover/focus, in one IPC.
/// A details failure degrades to `None`; a store error still fails the bundle.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailsPrefetchBundle {
    pub details: Option<MediaDetails>,
    pub progress: TitleWatchProgress,
}

#[command]
pub async fn get_details_prefetch_bundle(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    client: State<'_, AddonResourceClient>,
    media_type: String,
    id: String,
) -> Result<DetailsPrefetchBundle, String> {
    let (media_type, id) = normalize_lookup_id_type(&media_type, &id, "details lookup")?;

    // The card shape never carries episodes, so details skips the episode-enrichment
    // hop; the resume read joins the meta fetch with the same source-health join
    // `get_title_watch_progress` performs so donor merge scores identically.
    let progress_id = id.clone();
    let (details, loaded) = tokio::join!(
        fetch_media_details_inner(&app, &client, &media_type, &id, false),
        load_entries_with_source_health(&app, playback_state.inner(), move |service, app| {
            service.with_resume_store(app, |store| {
                store.load_entries_for_media_ids(&[&progress_id])
            })
        })
    );
    let (items, source_health_priorities) = loaded?;

    Ok(DetailsPrefetchBundle {
        details: details.ok(),
        progress: build_title_watch_progress_with_priorities(
            items,
            Some(&source_health_priorities),
        ),
    })
}

#[command]
pub async fn get_addon_subtitles(
    app: AppHandle,
    client: State<'_, AddonResourceClient>,
    media_type: String,
    id: String,
    season: Option<u32>,
    episode: Option<u32>,
    absolute_episode: Option<u32>,
) -> Result<Vec<SourcedAddonSubtitle>, String> {
    let (media_type, query_ids) =
        subtitle_lookup_ids(&media_type, &id, season, episode, absolute_episode)?;

    super::addon_registry::fetch_addon_subtitles(&app, &client, &media_type, &query_ids).await
}

fn subtitle_lookup_ids(
    media_type: &str,
    id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    absolute_episode: Option<u32>,
) -> Result<(String, Vec<String>), String> {
    let (media_type, id) =
        normalize_lookup_id_type(js_trim(media_type), js_trim(id), "subtitle lookup")?;
    // A single colon can be a namespace (kitsu:48316); only two numeric
    // trailing fields identify an already-scoped episode lookup.
    let episode_scoped = id.rsplit_once(':').is_some_and(|(prefix, episode)| {
        prefix.rsplit_once(':').is_some_and(|(_, season)| {
            [season, episode]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
    });
    let query_ids = if media_type == "movie" || episode_scoped {
        vec![id]
    } else {
        build_stream_query_ids(&media_type, &id, season, episode, absolute_episode)
    };
    Ok((media_type, query_ids))
}

pub(crate) async fn resolve_episode_stream_mapping_inner(
    app: AppHandle,
    playback_state: &PlaybackStateService,
    client: &AddonResourceClient,
    media_type: &str,
    id: &str,
    canonical_season: u32,
    canonical_episode: u32,
) -> Result<Option<PlaybackEpisodeMappingSnapshot>, String> {
    let (media_type, id) = normalize_lookup_id_type(media_type, id, "episode mapping lookup")?;

    if !matches!(media_type.as_str(), "series" | "anime") {
        return Ok(None);
    }

    // Single point read off the async worker.
    let cached = {
        let media_type_owned = media_type.clone();
        let id_owned = id.clone();
        playback_state
            .run_store_op(&app, move |service, app| {
                service.get_episode_mapping(
                    app,
                    &media_type_owned,
                    &id_owned,
                    canonical_season,
                    canonical_episode,
                )
            })
            .await?
    };
    if let Some(mapping) = cached {
        return Ok(Some(mapping));
    }

    let mut details = fetch_media_details_shared_inner(
        &app,
        client,
        &media_type,
        &id,
        MetaPreference::PreferEpisodes,
    )
    .await?;
    if details.is_anime {
        if let Some(artwork) = client
            .cinemeta_artwork_for(&details, normalize_media_details)
            .await
        {
            crate::providers::addon_resource::merge_cinemeta_artwork(
                Arc::make_mut(&mut details),
                &artwork,
            );
        }
    }

    if details.episodes.is_some() {
        let id_owned = id.clone();
        let snapshots = playback_state
            .run_store_op(&app, move |service, app| {
                service.cache_episode_mappings(
                    app,
                    &media_type,
                    &id_owned,
                    Some(details.imdb_id.as_deref().unwrap_or(id_owned.as_str())),
                    details.episodes.as_deref().unwrap_or_default(),
                    PlaybackStateService::work_years_from_details(&details),
                )
            })
            .await?;
        if let Some(mapping) = snapshots.and_then(|snapshots| {
            snapshots.into_iter().find(|snapshot| {
                snapshot.canonical_season == canonical_season
                    && snapshot.canonical_episode == canonical_episode
            })
        }) {
            return Ok(Some(mapping));
        }
    }

    // The persisted mapping was checked pre-fetch and `cache_episode_mappings` covered
    // every current episode — nothing between the two can have produced this row.
    Ok(None)
}

#[cfg(test)]
mod tests;
