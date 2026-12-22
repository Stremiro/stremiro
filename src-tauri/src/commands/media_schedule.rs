use super::media_commands::fetch_media_details_shared_inner;
use super::streaming_helpers::push_bounded_error;
use super::{normalize_owned_media_id, normalize_stream_media_type};
use crate::operational_log::{field, log_warn};
use crate::providers::{addon_resource::AddonResourceClient, push_unique, MediaDetails};
use futures_util::stream::{self, StreamExt};
use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;
use tauri::{AppHandle, Manager};

const FETCH_CONCURRENCY: usize = 6;
const FETCH_DEADLINE: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MediaScheduleEpisode {
    pub id: String,
    pub title: Option<String>,
    pub season: u32,
    pub episode: u32,
    // Up Next needs undated episodes so it does not skip past them.
    pub release_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MediaSchedule {
    pub id: String,
    pub type_: String,
    pub title: String,
    pub poster: Option<String>,
    pub release_date: Option<String>,
    pub episodes: Vec<MediaScheduleEpisode>,
}

#[derive(Debug)]
pub(super) struct MediaScheduleRequest {
    pub media_type: String,
    pub id: String,
}

pub(super) enum ScheduleDelivery<'a> {
    Progress(&'a mut (dyn FnMut(Vec<MediaSchedule>) + Send)),
    WarmUntil(Duration),
}

#[derive(Clone, Copy)]
pub(super) enum ScheduleKind {
    Movie,
    Calendar,
    UpNext,
}

pub(super) fn build_media_schedule(
    details: &MediaDetails,
    requested_id: &str,
    kind: ScheduleKind,
) -> MediaSchedule {
    let mut episodes = details
        .episodes
        .as_deref()
        .filter(|_| !matches!(kind, ScheduleKind::Movie))
        .into_iter()
        .flatten()
        .filter(|episode| episode.release_date.is_some() || matches!(kind, ScheduleKind::UpNext))
        .map(|episode| MediaScheduleEpisode {
            release_date: episode.release_date.clone(),
            id: episode.id.clone(),
            title: episode.title.clone(),
            season: episode.season,
            episode: episode.episode,
        })
        .collect::<Vec<_>>();

    // A dated episode wins when two entries claim the same id.
    episodes.sort_by(|left, right| {
        (left.release_date.is_none(), &left.release_date)
            .cmp(&(right.release_date.is_none(), &right.release_date))
            .then_with(|| left.season.cmp(&right.season))
            .then_with(|| left.episode.cmp(&right.episode))
            .then_with(|| left.id.cmp(&right.id))
    });

    MediaSchedule {
        id: requested_id.to_string(),
        type_: details.type_.clone(),
        title: details.title.clone(),
        poster: details.poster.clone(),
        release_date: details.release_date.clone(),
        episodes,
    }
}

async fn fetch_schedule(
    app: &AppHandle,
    client: &AddonResourceClient,
    media_type: &str,
    id: &str,
    kind: ScheduleKind,
) -> Result<MediaSchedule, String> {
    let kind = match media_type {
        "series" | "anime" => kind,
        _ => ScheduleKind::Movie,
    };
    let preference = match kind {
        ScheduleKind::Movie => super::addon_registry::MetaPreference::FirstValid,
        _ => super::addon_registry::MetaPreference::PreferEpisodes,
    };
    let details = fetch_media_details_shared_inner(app, client, media_type, id, preference).await?;
    Ok(build_media_schedule(&details, id, kind))
}

pub(super) async fn fetch_media_schedules(
    app: &AppHandle,
    client: &AddonResourceClient,
    items: Vec<MediaScheduleRequest>,
    delivery: ScheduleDelivery<'_>,
) -> Result<Vec<MediaSchedule>, String> {
    let mut fetch_index_by_key: HashMap<String, usize> = HashMap::with_capacity(items.len());
    let mut requests: Vec<(Vec<String>, String, String)> = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = normalize_owned_media_id(item.id) else {
            continue;
        };
        let Some(media_type) = normalize_stream_media_type(&item.media_type, Some(&id)) else {
            continue;
        };
        let key = format!("{media_type}:{id}");
        let trimmed_type = item.media_type.trim();
        let request_type = if trimmed_type.len() == item.media_type.len() {
            item.media_type
        } else {
            trimmed_type.to_string()
        };
        // Calendar and Up Next look up the result using the original request type.
        let index = *fetch_index_by_key.entry(key).or_insert(requests.len());
        if let Some((request_types, _, _)) = requests.get_mut(index) {
            push_unique(request_types, &request_type);
        } else {
            requests.push((vec![request_type], media_type, id));
        }
    }
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    drop(fetch_index_by_key);

    let keep_warming = matches!(delivery, ScheduleDelivery::WarmUntil(_));
    let jobs = requests.into_iter().enumerate().map(
        |(index, (request_types, media_type, id))| async move {
            let outcome = if keep_warming {
                // Started Up Next jobs outlive its response cutoff to warm the metadata cache.
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let client = app.state::<AddonResourceClient>();
                    tokio::time::timeout(
                        FETCH_DEADLINE,
                        fetch_schedule(
                            &app,
                            client.inner(),
                            &media_type,
                            &id,
                            ScheduleKind::UpNext,
                        ),
                    )
                    .await
                    .unwrap_or_else(|_| Err("Schedule metadata request timed out.".to_string()))
                })
                .await
                .unwrap_or_else(|error| {
                    log_warn(
                        "media-schedule",
                        "fetch_media_schedules",
                        "task-failed",
                        &[field("error", error)],
                    );
                    Err("Schedule metadata task failed.".to_string())
                })
            } else {
                fetch_schedule(app, client, &media_type, &id, ScheduleKind::Calendar).await
            };
            (index, request_types, outcome)
        },
    );
    collect_schedules(jobs, delivery).await
}

type ScheduleOutcome = (usize, Vec<String>, Result<MediaSchedule, String>);

fn project_schedules(
    outcomes: Vec<ScheduleOutcome>,
    errors: &mut Vec<String>,
) -> Vec<MediaSchedule> {
    let mut schedules = Vec::with_capacity(outcomes.len());
    for (_, mut request_types, outcome) in outcomes {
        match outcome {
            Ok(mut schedule) => {
                if let Some(last_type) = request_types.pop() {
                    for request_type in request_types {
                        schedules.push(MediaSchedule {
                            type_: request_type,
                            ..schedule.clone()
                        });
                    }
                    schedule.type_ = last_type;
                    schedules.push(schedule);
                }
            }
            Err(error) => push_bounded_error(errors, error),
        }
    }
    schedules
}

async fn collect_schedules(
    jobs: impl Iterator<Item = impl Future<Output = ScheduleOutcome>>,
    mut delivery: ScheduleDelivery<'_>,
) -> Result<Vec<MediaSchedule>, String> {
    let timeout = match delivery {
        ScheduleDelivery::Progress(_) => FETCH_DEADLINE,
        ScheduleDelivery::WarmUntil(timeout) => timeout,
    };
    let deadline = tokio::time::sleep(timeout);
    let pending = stream::iter(jobs)
        .buffer_unordered(FETCH_CONCURRENCY)
        .ready_chunks(FETCH_CONCURRENCY);
    tokio::pin!(deadline, pending);
    let mut completed = Vec::new();
    let mut errors = Vec::new();
    let mut published = false;
    while let Some(batch) = tokio::select! {
        biased;
        _ = &mut deadline => {
            push_bounded_error(&mut errors, "Schedule metadata requests timed out. Please try again.");
            None
        },
        batch = pending.next() => batch,
    } {
        match &mut delivery {
            ScheduleDelivery::Progress(publish) => {
                let schedules = project_schedules(batch, &mut errors);
                if !schedules.is_empty() {
                    published = true;
                    publish(schedules);
                }
            }
            ScheduleDelivery::WarmUntil(_) => completed.extend(batch),
        }
    }
    completed.sort_unstable_by_key(|(index, _, _)| *index);
    let schedules = project_schedules(completed, &mut errors);
    if !published && schedules.is_empty() && !errors.is_empty() {
        return Err(errors.join(" | "));
    }
    Ok(schedules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::test_details;

    #[tokio::test(start_paused = true)]
    async fn stalled_fetch_does_not_block_later_requests_at_the_old_burst_boundary() {
        let jobs = (0..201).map(|index| async move {
            match index {
                0 => tokio::time::sleep(Duration::from_secs(5)).await,
                1 => tokio::time::sleep(Duration::from_millis(100)).await,
                _ => {}
            }
            let id = index.to_string();
            let schedule =
                build_media_schedule(&test_details(&id, "anime"), &id, ScheduleKind::Calendar);
            let mut types = vec!["anime".to_string()];
            if index == 200 {
                types.push("series".to_string());
            }
            (index, types, Ok(schedule))
        });
        let schedules =
            collect_schedules(jobs, ScheduleDelivery::WarmUntil(Duration::from_secs(1)))
                .await
                .unwrap();
        assert_eq!(schedules.len(), 201);
        for (index, schedule) in schedules[..200].iter().enumerate() {
            assert_eq!(schedule.id, (index + 1).to_string());
        }
        assert_eq!(
            (&schedules[200].id[..], &schedules[200].type_[..]),
            ("200", "series")
        );
    }
}
