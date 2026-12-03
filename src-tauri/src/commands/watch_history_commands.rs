use super::history_helpers::{
    build_history_key, choose_entry, choose_up_next_source, compare_continue_watching,
    continue_watching_candidates, hydrate_watch_progress_lookup_id, is_series_like_watch_progress,
    merge_watch_progress_donors, normalize_episode_coordinate, playable_resume_start_time,
    prepare_live_watch_progress, resume_rows, sanitize_watch_progress,
    should_skip_watch_progress_save, watch_progress_absolute_episode,
    watch_progress_absolute_season, with_progress_annotations, HistoryEntryQuery,
};
use super::playback_state::PlaybackStateService;
use super::resume_store::{HistoryMergeError, MAX_RESUME_TOTAL_ENTRIES};
use super::store_helpers::{load_watch_status_index, load_watch_statuses_map};
use super::{normalize_media_id, normalize_watch_progress_type, now_unix_millis, WatchProgress};
use crate::providers::MediaItem;
use std::collections::{HashMap, HashSet};
use tauri::{command, AppHandle, State};

/// Loads rows and source-health priorities in one store operation.
pub(super) async fn load_entries_with_source_health<F>(
    app: &AppHandle,
    playback_state: &PlaybackStateService,
    load: F,
) -> Result<(Vec<WatchProgress>, HashMap<String, u8>), String>
where
    F: FnOnce(&PlaybackStateService, &AppHandle) -> Result<Vec<(String, WatchProgress)>, String>
        + Send
        + 'static,
{
    playback_state
        .run_store_op(app, move |service, app| {
            let entries = load(service, app)?;
            Ok(entries_with_source_health(app, service, entries))
        })
        .await
}

fn entries_with_source_health(
    app: &AppHandle,
    service: &PlaybackStateService,
    entries: Vec<(String, WatchProgress)>,
) -> (Vec<WatchProgress>, HashMap<String, u8>) {
    let items = resume_rows(entries);
    let priorities = service.source_health_priorities_for_ids(
        app,
        items
            .iter()
            .filter(|item| is_series_like_watch_progress(item))
            .map(|item| item.source_id.as_deref()),
    );
    (items, priorities)
}

/// Preserves first-seen title order so stable sorts retain loader recency ties.
fn group_watch_progress_by_title(items: Vec<WatchProgress>) -> Vec<Vec<WatchProgress>> {
    let mut positions: HashMap<(&str, &str), usize> = HashMap::new();
    let group_indices: Vec<usize> = items
        .iter()
        .map(|item| {
            let next = positions.len();
            *positions
                .entry((item.type_.as_str(), item.id.as_str()))
                .or_insert(next)
        })
        .collect();
    let mut grouped: Vec<Vec<WatchProgress>> = (0..positions.len()).map(|_| Vec::new()).collect();
    for (item, index) in items.into_iter().zip(group_indices) {
        grouped[index].push(item);
    }
    grouped
}

fn build_unique_watch_history_entries(
    items: Vec<WatchProgress>,
    source_health_priorities: &HashMap<String, u8>,
) -> Vec<WatchProgress> {
    let mut list: Vec<WatchProgress> = group_watch_progress_by_title(items)
        .into_iter()
        .filter_map(|items| {
            choose_entry(
                items,
                HistoryEntryQuery::Latest,
                Some(source_health_priorities),
            )
        })
        .collect();
    list.sort_by_key(|item| std::cmp::Reverse(item.last_watched));
    list
}

/// Returns every hydrated episode row, newest first.
pub(crate) fn build_title_watch_history_rows(items: Vec<WatchProgress>) -> Vec<WatchProgress> {
    let mut items = items;
    for item in &mut items {
        hydrate_watch_progress_lookup_id(item);
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.last_watched));
    items
}

/// Borrows the rows and copies only the selected resume entries.
pub(super) fn build_continue_watching_entries(items: &[WatchProgress]) -> Vec<WatchProgress> {
    let mut winners: HashMap<_, &WatchProgress> = HashMap::new();
    for row in continue_watching_candidates(items.iter()) {
        winners
            .entry((row.type_.as_str(), row.id.as_str()))
            .and_modify(|winner| {
                if compare_continue_watching(row, winner).is_lt() {
                    *winner = row;
                }
            })
            .or_insert(row);
    }
    let mut list = Vec::with_capacity(winners.len());
    // Ties follow each title's first history row, even if that row cannot resume.
    for row in items {
        if winners.is_empty() {
            break;
        }
        if let Some(winner) = winners.remove(&(row.type_.as_str(), row.id.as_str())) {
            let mut winner = winner.clone();
            hydrate_watch_progress_lookup_id(&mut winner);
            list.push(winner);
        }
    }
    list.sort_by(compare_continue_watching);
    list
}

const UP_NEXT_MAX_TITLES: usize = 12;
const UP_NEXT_LOOKBACK_MS: u64 = 1000 * 60 * 60 * 24 * 90;

pub(crate) fn build_up_next_sources(
    mut items: Vec<WatchProgress>,
    statuses: &HashMap<String, String>,
    source_health_priorities: &HashMap<String, u8>,
    now: u64,
) -> Vec<WatchProgress> {
    items.retain(|row| {
        is_series_like_watch_progress(row)
            && statuses
                .get(&row.id)
                .is_none_or(|status| status != "dropped")
    });
    let mut sources: Vec<_> = group_watch_progress_by_title(items)
        .into_iter()
        .filter(|items| {
            items
                .iter()
                .any(|row| now.saturating_sub(row.last_watched) <= UP_NEXT_LOOKBACK_MS)
        })
        .filter_map(|items| choose_up_next_source(items.iter(), source_health_priorities))
        .collect();
    sources.sort_by_key(|source| std::cmp::Reverse(source.last_watched));
    sources.truncate(UP_NEXT_MAX_TITLES);
    sources
}

pub(crate) fn annotate_watch_progress_list(items: Vec<WatchProgress>) -> Vec<WatchProgress> {
    items.into_iter().map(with_progress_annotations).collect()
}

/// Season/episode params build store keys; out-of-range coordinates are malformed input.
fn require_episode_coordinates(
    season: Option<u32>,
    episode: Option<u32>,
) -> Result<(Option<u32>, Option<u32>), String> {
    if normalize_episode_coordinate(season) != season
        || normalize_episode_coordinate(episode) != episode
    {
        return Err("Invalid episode coordinates.".to_string());
    }
    Ok((season, episode))
}

#[derive(serde::Deserialize)]
pub(crate) struct SaveWatchProgress {
    #[serde(flatten)]
    pub(crate) progress: WatchProgress,
    #[serde(default)]
    pub(crate) completed: bool,
}

#[command]
pub async fn save_watch_progress(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    progress: SaveWatchProgress,
) -> Result<(), String> {
    let start_generation = playback_state.history_generation();
    let Some(mut progress) = prepare_live_watch_progress(progress.progress, progress.completed)?
    else {
        return Ok(());
    };
    if progress.last_watched == 0 {
        progress.last_watched = now_unix_millis();
    }

    let key = build_history_key(
        &progress.type_,
        &progress.id,
        progress.season,
        progress.episode,
    );
    // Cheap in-memory coalescing first; only a surviving write pays a blocking SQLite round-trip.
    if playback_state.cached_history_write_decision(&key, &progress) == Some(true) {
        return Ok(());
    }

    // One blocking round-trip for read-check-write; the SQL recency guard keeps it safe.
    playback_state
        .run_store_op(&app, move |service, app| {
            // Drop writes that raced a clear/remove — else an in-flight save can resurrect history.
            if service.history_generation() != start_generation {
                return Ok(());
            }
            let skip = match service.cached_history_write_decision(&key, &progress) {
                Some(skip) => skip,
                None => {
                    let persisted =
                        service.with_resume_store(app, |store| store.get_entry(&key))?;
                    persisted
                        .as_ref()
                        .is_some_and(|row| should_skip_watch_progress_save(row, &progress))
                }
            };
            if skip {
                return Ok(());
            }
            // Re-checks this generation under the resume lock and marks the coalescing cache there.
            service.track_progress_guarded(app, key, progress, start_generation)
        })
        .await
}

/// Bounds Undo restores before sanitizing or merging rows.
pub(super) fn validate_history_batch<'a>(
    rows: impl ExactSizeIterator<Item = &'a WatchProgress>,
) -> Result<(), String> {
    if rows.len() > MAX_RESUME_TOTAL_ENTRIES as usize {
        return Err("Watch progress batch exceeds the maximum row count.".to_string());
    }
    Ok(())
}

#[command]
pub async fn save_watch_progress_batch(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    rows: Vec<WatchProgress>,
) -> Result<(), String> {
    let start_epoch = playback_state.history_reset_epoch();
    validate_history_batch(rows.iter())?;

    let mut prepared: Vec<(String, WatchProgress)> = Vec::with_capacity(rows.len());
    for row in rows {
        // Same contract as single-row save: an unsanitizable row fails the batch.
        let mut progress = sanitize_watch_progress(row)
            .ok_or_else(|| "Invalid media id or type for watch progress.".to_string())?;
        if progress.last_watched == 0 {
            progress.last_watched = now_unix_millis();
        }
        let key = build_history_key(
            &progress.type_,
            &progress.id,
            progress.season,
            progress.episode,
        );
        prepared.push((key, progress));
    }

    // Cheap in-memory coalescing first; only surviving rows pay the write.
    prepared.retain(|(key, progress)| {
        playback_state.cached_history_write_decision(key, progress) != Some(true)
    });
    if prepared.is_empty() {
        return Ok(());
    }

    // Unrelated history edits must not cancel explicit Undo restores.
    playback_state
        .run_store_op(&app, move |service, app| {
            if service.history_reset_epoch() != start_epoch {
                return Ok(());
            }
            service
                .merge_history_entries(app, prepared, false, Vec::new())
                .map(|_| ())
                .map_err(String::from)
        })
        .await
}

#[command]
pub async fn get_watch_history(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
) -> Result<Vec<WatchProgress>, String> {
    let (items, source_health_priorities) =
        load_entries_with_source_health(&app, playback_state.inner(), |service, app| {
            service.with_resume_store(app, |store| store.load_entries())
        })
        .await?;

    Ok(annotate_watch_progress_list(
        build_unique_watch_history_entries(items, &source_health_priorities),
    ))
}

/// Per-title resume snapshot for details pages and card hover: one indexed `media_id`
/// read instead of full-table scans. Resume picks use the global grouping chooser;
/// episode rows and selected history heads avoid duplicating full lists on the wire.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleWatchProgress {
    /// Per-episode rows keyed `id:season:episode`, shared by the details/player/selector progress lookups.
    pub episode_progress: HashMap<String, WatchProgress>,
    /// Furthest canonical episode per season for spoiler masking — highest started
    /// episode, seeded by the latest series row's resume-target coordinates.
    pub watched_episode_ceiling: HashMap<u32, u32>,
    /// Per-kind resumable picks, folded once (`is_series_like` = series|anime).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_resume_entry: Option<WatchProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub movie_resume_entry: Option<WatchProgress>,
    /// Home's Up Next anchor: set only when nothing is resumable, with the
    /// furthest watched episode's coordinates (the successor is picked from the schedule).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up_next_source: Option<WatchProgress>,
    /// Latest per-kind history heads (`last_watched` DESC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_series_entry: Option<WatchProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_movie_entry: Option<WatchProgress>,
}

type TitleEpisodeKey<'a> = (&'a str, u32, u32);

/// Group canonical coordinates once for both wire rows and internal watch flags.
pub(super) fn title_episode_progress_rows<'a>(
    history: &'a [WatchProgress],
    source_health_priorities: Option<&'a HashMap<String, u8>>,
) -> impl Iterator<Item = (TitleEpisodeKey<'a>, WatchProgress)> {
    let mut claimants: HashMap<TitleEpisodeKey<'_>, Vec<&WatchProgress>> = HashMap::new();
    for row in history.iter().filter(|row| row.type_ == "series") {
        if let Some((season, episode)) =
            watch_progress_absolute_season(row).zip(watch_progress_absolute_episode(row))
        {
            claimants
                .entry((&row.id, season, episode))
                .or_default()
                .push(row);
        }
    }
    claimants.into_iter().map(move |(key, rows)| {
        // History is newest-first; merge only the same canonical episode's donors.
        let merged = merge_watch_progress_donors(rows[0].clone(), rows, source_health_priorities);
        (key, with_progress_annotations(merged))
    })
}

pub(super) fn build_watched_episode_ceiling(history: &[WatchProgress]) -> HashMap<u32, u32> {
    let mut ceiling = HashMap::new();
    for row in history.iter().filter(|row| row.has_started_watching).chain(
        history
            .iter()
            .find(|row| is_series_like_watch_progress(row)),
    ) {
        if let (Some(season), Some(episode)) = (
            watch_progress_absolute_season(row),
            watch_progress_absolute_episode(row),
        ) {
            ceiling
                .entry(season)
                .and_modify(|max: &mut u32| *max = (*max).max(episode))
                .or_insert(episode);
        }
    }
    ceiling
}

/// Title command paths join source-health priorities up front; tests pass `None` —
/// the donor merge still runs, only its source-priority weights default.
pub(super) fn build_title_watch_progress_with_priorities(
    items: Vec<WatchProgress>,
    source_health_priorities: Option<&HashMap<String, u8>>,
) -> TitleWatchProgress {
    let continue_watching = annotate_watch_progress_list(build_continue_watching_entries(&items));
    let history = annotate_watch_progress_list(build_title_watch_history_rows(items));
    // Keep only the per-kind picks; full lists are internal to this fold.
    let mut series_resume_entry = None;
    let mut movie_resume_entry = None;
    for row in continue_watching {
        if series_resume_entry.is_none() && is_series_like_watch_progress(&row) {
            series_resume_entry = Some(row);
        } else if movie_resume_entry.is_none() && !is_series_like_watch_progress(&row) {
            movie_resume_entry = Some(row);
        }
    }
    let latest_series_entry = history
        .iter()
        .find(|row| is_series_like_watch_progress(row))
        .cloned();
    let latest_movie_entry = history
        .iter()
        .find(|row| !is_series_like_watch_progress(row))
        .cloned();
    let up_next_source = if series_resume_entry.is_none() {
        choose_up_next_source(
            history
                .iter()
                .filter(|row| is_series_like_watch_progress(row)),
            source_health_priorities.unwrap_or(&HashMap::new()),
        )
    } else {
        None
    };
    TitleWatchProgress {
        episode_progress: title_episode_progress_rows(&history, source_health_priorities)
            .map(|((id, season, episode), row)| (format!("{id}:{season}:{episode}"), row))
            .collect(),
        watched_episode_ceiling: build_watched_episode_ceiling(&history),
        series_resume_entry,
        movie_resume_entry,
        up_next_source,
        latest_series_entry,
        latest_movie_entry,
    }
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
pub struct WatchedEpisode {
    pub season: u32,
    pub episode: u32,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeWatchStatusChange {
    previous_status: Option<String>,
    status: String,
}

fn episode_watch_status<'a>(
    id: &'a str,
    title_episodes: Option<&[WatchedEpisode]>,
    mut was_watched: impl FnMut(TitleEpisodeKey<'a>) -> bool,
    targets: &[WatchedEpisode],
    watched: bool,
    previous_status: Option<&str>,
) -> Option<&'static str> {
    if !watched && previous_status != Some("watched") {
        return None;
    }
    // A history-card action has no full episode list and cannot prove completion.
    if title_episodes.is_none() && watched && previous_status == Some("watched") {
        return None;
    }
    let targets: HashSet<_> = targets.iter().map(|ep| (ep.season, ep.episode)).collect();
    let mut regular = title_episodes
        .unwrap_or_default()
        .iter()
        .filter(|ep| ep.season > 0)
        .peekable();
    let complete = regular.peek().is_some()
        && regular.all(|ep| {
            if targets.contains(&(ep.season, ep.episode)) {
                watched
            } else {
                was_watched((id, ep.season, ep.episode))
            }
        });
    Some(if complete { "watched" } else { "watching" })
}

type EpisodeWatchChanges = (
    Vec<(String, WatchProgress)>,
    Vec<String>,
    Vec<WatchProgress>,
);

/// Canonical coordinates select rows; the original key and raw coordinates
/// remain their storage identity, including remapped addon episodes.
pub(super) fn prepare_episode_watch_changes(
    item: &MediaItem,
    episodes: &[WatchedEpisode],
    existing: Vec<(String, WatchProgress)>,
    watched: bool,
    now: u64,
) -> Result<EpisodeWatchChanges, String> {
    // Only requested episodes need buckets. Taking each bucket also deduplicates targets.
    let mut by_episode: HashMap<_, Vec<_>> = episodes
        .iter()
        .map(|episode| ((episode.season, episode.episode), Vec::new()))
        .collect();
    let mut occupied_keys = HashSet::with_capacity(if watched { existing.len() } else { 0 });
    let mut stamp = now;
    for (key, row) in existing {
        stamp = stamp.max(row.last_watched);
        if watched {
            occupied_keys.insert(key.clone());
        }
        if let (Some(season), Some(episode)) = (
            watch_progress_absolute_season(&row),
            watch_progress_absolute_episode(&row),
        ) {
            if let Some(matches) = by_episode.get_mut(&(season, episode)) {
                matches.push((key, row));
            }
        }
    }
    let mut writes = Vec::new();
    let mut deletes = Vec::new();
    let mut previous_rows = Vec::new();
    for episode in episodes {
        let Some(mut matches) = by_episode.remove(&(episode.season, episode.episode)) else {
            continue;
        };
        if !watched {
            for (key, row) in matches {
                deletes.push(key);
                previous_rows.push(row);
            }
            continue;
        }
        previous_rows.extend(matches.iter().map(|(_, row)| row.clone()));
        stamp = stamp.saturating_add(1);
        if matches.is_empty() {
            let key = build_history_key(
                &item.type_,
                &item.id,
                Some(episode.season),
                Some(episode.episode),
            );
            // A remapped row can own the raw key of a different canonical episode.
            if occupied_keys.contains(&key) {
                return Err(
                    "Some episodes couldn't be marked because of a conflicting saved episode."
                        .to_string(),
                );
            }
            let row = WatchProgress {
                id: item.id.clone(),
                type_: item.type_.clone(),
                season: Some(episode.season),
                episode: Some(episode.episode),
                absolute_season: Some(episode.season),
                absolute_episode: Some(episode.episode),
                last_watched: stamp,
                ..WatchProgress::default()
            };
            matches.push((key, row));
        }
        for (key, mut row) in matches {
            // Unknown runtime falls back to the max(position, 1s) completion convention.
            row.duration = if row.duration > 0.0 {
                row.duration
            } else {
                row.position.max(1.0)
            };
            row.position = row.duration;
            row.last_watched = stamp;
            row.title = item.title.clone();
            row.poster = item.poster.clone();
            row.backdrop = item.backdrop.clone();
            row.resume_start_time = None;
            writes.push((key, row));
        }
    }
    Ok((writes, deletes, previous_rows))
}

#[command]
pub async fn set_episodes_watched(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    item: MediaItem,
    episodes: Vec<WatchedEpisode>,
    watched: bool,
    title_episodes: Option<Vec<WatchedEpisode>>,
) -> Result<
    (
        TitleWatchProgress,
        Vec<WatchProgress>,
        Option<EpisodeWatchStatusChange>,
    ),
    String,
> {
    let start_epoch = playback_state.history_reset_epoch();
    let item = super::store_helpers::normalize_library_item(item)
        .filter(|item| item.type_ == "series")
        .ok_or_else(|| "Invalid series item for watch history.".to_string())?;
    if episodes.len() > MAX_RESUME_TOTAL_ENTRIES as usize
        || title_episodes
            .as_ref()
            .is_some_and(|episodes| episodes.len() > MAX_RESUME_TOTAL_ENTRIES as usize)
    {
        return Err("Episode list exceeds the maximum row count.".to_string());
    }
    for episode in episodes.iter().chain(title_episodes.iter().flatten()) {
        require_episode_coordinates(Some(episode.season), Some(episode.episode))?;
    }
    playback_state
        .run_store_op(&app, move |service, app| {
            let mut previous_rows = Vec::new();
            let mut status_change = None;
            if !episodes.is_empty() && (!watched || service.history_reset_epoch() == start_epoch) {
            let existing = service.with_resume_store(app, |store| {
                store.load_entries_for_title(&item.type_, &item.id)
            })?;
            let status_store = super::open_store(app, super::WATCH_STATUS_STORE_FILE)?;
            let library_store = super::open_store(app, super::LIBRARY_STORE_FILE)?;
            let mut statuses = load_watch_statuses_map(&status_store)?;
            let previous_status = statuses.remove(&item.id);
            let mut watched_episodes = None;
            let status = episode_watch_status(
                &item.id,
                title_episodes.as_deref(),
                |(id, season, episode)| {
                    watched_episodes
                        .get_or_insert_with(|| {
                            let history = build_title_watch_history_rows(
                                existing.iter().map(|(_, row)| row.clone()).collect(),
                            );
                            title_episode_progress_rows(&history, None)
                                .filter_map(|((row_id, season, episode), row)| {
                                    (row_id == id && row.is_watched).then_some((season, episode))
                                })
                                .collect::<HashSet<_>>()
                        })
                        .contains(&(season, episode))
                },
                &episodes,
                watched,
                previous_status.as_deref(),
            );
            if let Some(status) = status {
                // Capacity/corruption errors must reject before changing episode history.
                super::library_commands::prepare_library_write(&library_store, item.clone())
                    .map_err(String::from)?;
                let index = load_watch_status_index(&status_store)?;
                if !index.contains(&item.id)
                    && index.len() >= super::watch_status_commands::MAX_WATCH_STATUS_ITEMS
                {
                    return Err("Watch status list is full.".to_string());
                }
                // Undo's inverse unwatch can change status even when this mark didn't.
                status_change = Some(EpisodeWatchStatusChange {
                    previous_status,
                    status: status.to_string(),
                });
            }
            let (writes, deletes, previous) =
                prepare_episode_watch_changes(&item, &episodes, existing, watched, now_unix_millis())?;
            if watched {
                service
                    .merge_history_entries(app, writes, false, Vec::new())
                    .map_err(|error| match error {
                        HistoryMergeError::CapacityExceeded(_) => format!(
                            "Watch history is full ({MAX_RESUME_TOTAL_ENTRIES} entries). Remove some entries to mark more episodes watched."
                        ),
                        error => String::from(error),
                    })?;
            } else {
                service.remove_keys(app, &deletes)?;
            }
            if let Some(change) = &status_change {
                super::watch_status_commands::write_watch_status(
                    &status_store,
                    &library_store,
                    item.clone(),
                    Some(change.status.clone()),
                )
                .map_err(|error| {
                    format!(
                        "Episodes updated, but the library couldn't be updated: {}",
                        error.message,
                    )
                })?;
                if change.status == "watching"
                    && super::watch_status_commands::hides_from_continue_watching(
                        change.previous_status.as_deref(),
                    )
                {
                    super::watch_status_commands::set_continue_watching_dismissed_targets(
                        service,
                        app,
                        &[(item.type_.clone(), item.id.clone())],
                        false,
                    );
                }
            }
            previous_rows = previous;
        }
        let (rows, source_health_priorities) = entries_with_source_health(
            app,
            service,
            service.with_resume_store(app, |store| store.load_entries_for_media_ids(&[&item.id]))?,
        );
        Ok((
            build_title_watch_progress_with_priorities(rows, Some(&source_health_priorities)),
            previous_rows,
            status_change,
        ))
        })
        .await
}

#[command]
pub async fn get_title_watch_progress(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    id: String,
) -> Result<TitleWatchProgress, String> {
    let id = normalize_media_id(&id)
        .ok_or_else(|| "Invalid media id for watch progress.".to_string())?;

    let (items, source_health_priorities) =
        load_entries_with_source_health(&app, playback_state.inner(), move |service, app| {
            service.with_resume_store(app, |store| store.load_entries_for_media_ids(&[&id]))
        })
        .await?;

    Ok(build_title_watch_progress_with_priorities(
        items,
        Some(&source_health_priorities),
    ))
}

#[command]
pub async fn get_resume_position(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    id: String,
    type_: String,
    season: Option<u32>,
    episode: Option<u32>,
) -> Result<Option<f64>, String> {
    let normalized_type =
        normalize_watch_progress_type(&type_).ok_or_else(|| "Invalid media type.".to_string())?;
    let id = normalize_media_id(&id)
        .ok_or_else(|| "Invalid media id for watch progress.".to_string())?;
    let (season, episode) = require_episode_coordinates(season, episode)?;

    let title_media_id = id.clone();
    // Movie rows are never series-like, so their health lookup returns before opening the store.
    let (items, source_health_priorities) =
        load_entries_with_source_health(&app, playback_state.inner(), move |service, app| {
            service.with_resume_store(app, |store| {
                store.load_entries_for_scope(&normalized_type, &title_media_id, season, episode)
            })
        })
        .await?;

    Ok(choose_entry(
        items,
        HistoryEntryQuery::Exact {
            media_id: &id,
            media_type: &type_,
            season,
            episode,
        },
        Some(&source_health_priorities),
    )
    .as_ref()
    .and_then(playable_resume_start_time))
}

/// Sums saved progress across canonical episodes in SQL — collapsed title history would omit episodes.
#[command]
pub async fn get_total_watch_time_secs(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
) -> Result<u64, String> {
    playback_state
        .run_store_op(&app, |service, app| {
            service.with_resume_store(app, |store| store.total_watch_time_secs())
        })
        .await
}

#[derive(serde::Deserialize)]
pub struct HistoryRemovalItem {
    pub id: String,
    #[serde(rename = "type")]
    pub type_: String,
}

pub(super) fn normalize_history_removals(
    items: Vec<HistoryRemovalItem>,
) -> Result<HashMap<String, u8>, String> {
    if items.len() > MAX_RESUME_TOTAL_ENTRIES as usize {
        return Err("Too many history titles.".to_string());
    }
    let mut targets = HashMap::with_capacity(items.len());
    for item in items {
        let id = normalize_media_id(&item.id)
            .ok_or_else(|| "Invalid media id for watch history.".to_string())?;
        let media_type = normalize_watch_progress_type(&item.type_)
            .ok_or_else(|| "Invalid media type.".to_string())?;
        *targets.entry(id).or_default() |= if media_type == "series" { 2 } else { 1 };
    }
    Ok(targets)
}

pub(super) fn select_history_removals(
    rows: Vec<(String, WatchProgress)>,
    targets: &HashMap<String, u8>,
) -> (Vec<String>, Vec<WatchProgress>) {
    rows.into_iter()
        .filter(|(key, row)| {
            let Some(kinds) = targets.get(&row.id) else {
                return false;
            };
            // Must match the `build_history_key` movie and series formats.
            let series_coordinates = key
                .strip_prefix("series:")
                .and_then(|rest| rest.strip_prefix(row.id.as_str()))
                .and_then(|rest| rest.strip_prefix(':'));
            (kinds & 1 != 0
                && (key.strip_prefix("movie:") == Some(row.id.as_str())
                    || series_coordinates == Some("0:0")))
                || (kinds & 2 != 0 && series_coordinates.is_some())
        })
        .unzip()
}

async fn remove_history_items(
    app: AppHandle,
    service: PlaybackStateService,
    items: Vec<HistoryRemovalItem>,
) -> Result<Vec<WatchProgress>, String> {
    let targets = normalize_history_removals(items)?;
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    service
        .run_store_op(&app, move |service, app| {
            let ids: Vec<_> = targets.keys().map(String::as_str).collect();
            let rows =
                service.with_resume_store(app, |store| store.load_entries_for_media_ids(&ids))?;
            let (keys, removed) = select_history_removals(rows, &targets);
            // remove_keys fences periodic saves without advancing the clear/import reset epoch.
            service.remove_keys(app, &keys)?;
            Ok(removed)
        })
        .await
}

#[command]
pub async fn bulk_remove_from_watch_history(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    items: Vec<HistoryRemovalItem>,
) -> Result<Vec<WatchProgress>, String> {
    remove_history_items(app, playback_state.inner().clone(), items).await
}

#[command]
pub async fn remove_all_from_watch_history(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    id: String,
    type_: String,
) -> Result<Vec<WatchProgress>, String> {
    remove_history_items(
        app,
        playback_state.inner().clone(),
        vec![HistoryRemovalItem { id, type_ }],
    )
    .await
}

/// Hides a title from the home rail (or reverses that for Undo) without deleting history.
#[command]
pub async fn set_continue_watching_dismissed(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    id: String,
    type_: String,
    dismissed: bool,
) -> Result<(), String> {
    let id =
        normalize_media_id(&id).ok_or_else(|| "Invalid media id for watch history.".to_string())?;
    let media_type =
        normalize_watch_progress_type(&type_).ok_or_else(|| "Invalid media type.".to_string())?;
    playback_state
        .run_store_op(&app, move |service, app| {
            service.with_resume_store(app, |store| {
                if dismissed {
                    store.dismiss_continue_watching(&media_type, &id)
                } else {
                    store.restore_continue_watching(&media_type, &id)
                }
            })
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_completion_uses_all_regular_episodes_and_canonical_progress() {
        let regular = [
            WatchedEpisode {
                season: 1,
                episode: 1,
            },
            WatchedEpisode {
                season: 1,
                episode: 2,
            },
        ];
        let special = WatchedEpisode {
            season: 0,
            episode: 1,
        };
        let later = WatchedEpisode {
            season: 2,
            episode: 1,
        };
        let all = [special, regular[0], regular[1]];
        let no_history = |_| panic!("these targets already determine the result");
        assert_eq!(
            episode_watch_status("show", Some(&all), no_history, &regular, true, None),
            Some("watched")
        );
        assert_eq!(
            episode_watch_status(
                "show",
                Some(&all),
                no_history,
                &regular,
                true,
                Some("watched")
            ),
            Some("watched")
        );
        assert_eq!(
            episode_watch_status(
                "show",
                Some(&[regular[0], regular[1], later]),
                |_| false,
                &regular,
                true,
                None
            ),
            Some("watching")
        );
        assert_eq!(
            episode_watch_status("show", Some(&[]), no_history, &[special], true, None),
            Some("watching")
        );
        assert_eq!(
            episode_watch_status("show", None, no_history, &regular, true, Some("watched")),
            None
        );
        let progress = |key| key == ("show", 1, 1);
        assert_eq!(
            episode_watch_status(
                "show",
                Some(&all),
                progress,
                &regular[1..],
                true,
                Some("watching")
            ),
            Some("watched")
        );
        assert_eq!(
            episode_watch_status("other", Some(&all), progress, &regular[1..], true, None),
            Some("watching")
        );
        assert_eq!(
            episode_watch_status(
                "show",
                Some(&all),
                no_history,
                &regular,
                false,
                Some("watched")
            ),
            Some("watching")
        );
        for previous in [
            None,
            Some("watching"),
            Some("plan_to_watch"),
            Some("dropped"),
        ] {
            assert_eq!(
                episode_watch_status("show", Some(&all), no_history, &regular, false, previous),
                None
            );
        }
    }
}
