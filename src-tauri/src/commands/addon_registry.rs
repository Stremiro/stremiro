use super::addon_settings::schedule_capability_classification;
use super::config_store::{
    addon_configs_generation, is_default_cinemeta_url, load_addon_configs, AddonConfig,
};
use super::media_normalization::{normalize_media_details, normalize_media_item};
use super::{js_trim, SETTINGS_STORE_FILE};
use crate::providers::addon_manifest::{snapshot_request_type, AddonCatalogCapability};
use crate::providers::addon_resource::{
    catalog_declares_extra, catalog_request_extras, declared_catalog, validate_catalog_extras,
    AddonResourceClient, AddonSubtitle, CatalogExtra, CatalogPage,
};
use crate::providers::ttl_cache::hash_segment;
use crate::providers::{lock_or_recover, MediaDetails, MediaItem};
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::AppHandle;

const ADDON_RESOURCE_CONCURRENCY: usize = 4;
pub(crate) const MAX_CATALOG_SOURCES: usize = 8;
const MAX_METADATA_SOURCES: usize = 8;
const MAX_SUBTITLE_SOURCES: usize = 8;
const MAX_SUBTITLES_TOTAL: usize = 200;
/// First-capable-source hedge for meta fetches: a routine details open is
/// answered by the highest-priority meta addon, so the rest of the registry
/// only joins after the primary stalls past this window or fails.
const META_HEDGE_DELAY: Duration = Duration::from_millis(400);
/// A ready lower-priority meta result waits this long for a still-pending
/// higher-priority source; past the grace the ready result wins, so a dead
/// primary holds a live fallback for at most this window instead of its full
/// request timeout.
const META_FALLBACK_GRACE: Duration = Duration::from_millis(2_500);
pub(super) const CATALOG_STRAGGLER_GRACE: Duration = Duration::from_millis(1_500);
const SEARCH_CATALOG_RETRY_BUDGET: Duration = Duration::from_secs(5);
const SUBTITLE_STRAGGLER_GRACE: Duration = Duration::from_secs(10);
/// Parsed enabled-registry memo, tagged with the addon-config generation.
/// `save_addon_configs_to_store` bumps the generation on every write, so a
/// memo entry tagged with a superseded generation is never served.
static ENABLED_ADDONS_MEMO: Mutex<Option<(u64, Arc<Vec<AddonConfig>>)>> = Mutex::new(None);

/// Every "no enabled addon serves this" registry error starts with this, so
/// command boundaries can tag it without the UI parsing messages.
const NO_CAPABLE_ADDON_PREFIX: &str = "No enabled addon provides ";

fn no_capable_addon_error(provides: &str, addon_kind: &str) -> String {
    format!("{NO_CAPABLE_ADDON_PREFIX}{provides}. Add or enable a {addon_kind} addon in Settings → Addons.")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonResourceErrorKind {
    NoCapableAddon,
    Failed,
}

/// A capability gap directs the UI to Settings instead of offering a retry.
pub type AddonResourceError = super::CommandError<AddonResourceErrorKind>;

impl From<String> for AddonResourceError {
    fn from(message: String) -> Self {
        let kind = if message.starts_with(NO_CAPABLE_ADDON_PREFIX) {
            AddonResourceErrorKind::NoCapableAddon
        } else {
            AddonResourceErrorKind::Failed
        };
        Self::new(kind, message)
    }
}

fn cached_enabled_addons(generation: u64) -> Option<Arc<Vec<AddonConfig>>> {
    lock_or_recover(&ENABLED_ADDONS_MEMO)
        .as_ref()
        .filter(|(cached_generation, _)| *cached_generation == generation)
        .map(|(_, addons)| addons.clone())
}

fn load_enabled_addons(app: &AppHandle) -> Result<Arc<Vec<AddonConfig>>, String> {
    // Blocking store/file IO: async fetch paths must use
    // `load_enabled_addons_snapshot` below, never this directly.
    //
    // Capture the generation before touching the store: a write that lands
    // between the read and the memo update then caches fresh data under a
    // stale tag and self-heals on the next call, rather than serving a stale
    // registry under a fresh tag forever.
    let generation = addon_configs_generation();
    if let Some(addons) = cached_enabled_addons(generation) {
        return Ok(addons);
    }

    let store = super::open_store(app, SETTINGS_STORE_FILE)?;

    // `load_addon_configs` already normalizes URLs and dedupes by url + id —
    // the enabled view is a pure filter over that result.
    let addons = Arc::new(
        load_addon_configs(&store)
            .into_iter()
            .filter(|addon| addon.enabled)
            .collect::<Vec<_>>(),
    );
    *lock_or_recover(&ENABLED_ADDONS_MEMO) = Some((generation, addons.clone()));
    Ok(addons)
}

/// Blocking-safe snapshot for async fetch paths. The memo is consulted on
/// the async worker first so per-item fan-out (e.g. media schedules) skips
/// even the blocking-pool dispatch once the registry is warm; the store read
/// itself still runs on the dedicated pool when it does happen.
pub(super) async fn load_enabled_addons_snapshot(
    app: &AppHandle,
) -> Result<Arc<Vec<AddonConfig>>, String> {
    let addons = match cached_enabled_addons(addon_configs_generation()) {
        Some(addons) => addons,
        None => {
            let app = app.clone();
            super::run_blocking_store_op(move || load_enabled_addons(&app)).await?
        }
    };
    // Reclassify missing snapshots after outages so fail-open routing stays temporary.
    if addons.iter().any(AddonConfig::needs_classification) {
        schedule_capability_classification(app, |_| {});
    }
    Ok(addons)
}

fn searchable_catalogs<'a>(
    addon: &'a AddonConfig,
    type_: &'a str,
) -> impl Iterator<Item = (&'a str, &'a str, Option<&'a AddonCatalogCapability>)> + 'a {
    let (fallback, catalogs) = match addon.capabilities.as_ref() {
        None => (Some((type_, "top", None)), &[][..]),
        Some(snapshot) => (None, snapshot.catalogs.as_slice()),
    };
    fallback.into_iter().chain(
        catalogs
            .iter()
            .filter(move |catalog| {
                catalog.type_.eq_ignore_ascii_case(type_)
                    && catalog_declares_extra(catalog, "search")
            })
            .map(|catalog| (catalog.type_.as_str(), catalog.id.as_str(), Some(catalog))),
    )
}

#[derive(Debug, Clone, Default)]
pub struct CatalogFetchPage {
    pub items: Vec<MediaItem>,
    pub next_skip: Option<u32>,
    pub partial: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchSourceCursor {
    pub key: String,
    pub skip: u32,
    #[serde(default)]
    pub retry: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_hash: Option<String>,
}

/// Dedup key -> browse branches that returned it before local filtering.
pub(crate) type BrowseCursorClaims = HashMap<String, u8>;

#[derive(Debug)]
pub(crate) struct SearchCatalogFetchPage {
    pub items: Vec<MediaItem>,
    pub cursors: Vec<SearchSourceCursor>,
    pub partial: bool,
}

/// Stable identity shared by source merging and cross-page catalog deduplication.
pub(crate) fn catalog_dedup_key(type_: &str, id: &str) -> String {
    let type_ = js_trim(type_);
    let mut key = format!("{}:{type_}:{}", type_.len(), js_trim(id));
    key.make_ascii_lowercase();
    key
}

/// Continuation follows the addon catalog contract, not the `hasMore`
/// hint: live Cinemeta pages (e.g. series `top` page 1) return full pages
/// with `hasMore: false` while deeper `skip` pages still hold titles, and
/// `hasMore: true` is set on later pages of the same catalog. The only
/// reliable end signal is an empty page, so any non-empty page offers the
/// next cursor.
fn catalog_page_next_skip(skip: u32, item_count: usize) -> Option<u32> {
    if item_count > 0 {
        let count = u32::try_from(item_count).unwrap_or(u32::MAX);
        Some(skip.saturating_add(count))
    } else {
        None
    }
}

#[cfg(test)]
fn catalog_fetch_page_from_source(page: &CatalogPage, skip: u32) -> CatalogFetchPage {
    CatalogFetchPage {
        next_skip: catalog_page_next_skip(skip, page.source_item_count),
        items: page.items.clone(),
        partial: false,
    }
}

pub(crate) fn merge_catalog_pages(
    results: impl IntoIterator<Item = Result<CatalogFetchPage, String>>,
    empty_error: &str,
) -> Result<CatalogFetchPage, String> {
    let mut pages = Vec::new();
    let mut had_success = false;
    let mut last_error: Option<String> = None;
    let mut next_skip: Option<u32> = None;
    let mut partial = false;

    for result in results {
        match result {
            Ok(page) => {
                had_success = true;
                partial |= page.partial;
                next_skip = match (next_skip, page.next_skip) {
                    (Some(left), Some(right)) => Some(left.min(right)),
                    (None, Some(right)) => Some(right),
                    (left, None) => left,
                };
                if !page.items.is_empty() {
                    pages.push(page.items);
                }
            }
            Err(error) => last_error = Some(error),
        }
    }

    if !had_success || (pages.is_empty() && last_error.is_some()) {
        return Err(last_error.unwrap_or_else(|| empty_error.to_string()));
    }

    Ok(CatalogFetchPage {
        items: if pages.len() <= 1 {
            pages.pop().unwrap_or_default()
        } else {
            interleave_catalog_items(pages.into_iter().map(Vec::into_iter))
        },
        next_skip,
        partial: partial || last_error.is_some(),
    })
}

/// What a catalog fetch needs from a selected addon — never the whole config
/// with its capability snapshot.
pub(crate) struct CatalogTarget {
    url: String,
    media_type: String,
    catalog_id: String,
    catalog_genre: Option<Arc<str>>,
    extras: Vec<CatalogExtra>,
    supports_skip: bool,
}

pub(crate) fn select_catalog_targets(
    snapshot: &[AddonConfig],
    type_: &str,
    catalog_id: &str,
    extras: &[CatalogExtra],
) -> Result<Vec<CatalogTarget>, String> {
    let targets: Vec<CatalogTarget> = snapshot
        .iter()
        .filter_map(|addon| {
            let catalog = match addon.capabilities.as_ref() {
                Some(snapshot) => Some(declared_catalog(snapshot, type_, catalog_id)?),
                None => None,
            };
            let mut extras = extras.to_vec();
            if let Some(catalog) = catalog {
                extras = catalog_request_extras(catalog, extras);
                validate_catalog_extras(catalog, &extras).ok()?;
            }
            let supports_skip =
                catalog.is_none_or(|catalog| catalog_declares_extra(catalog, "skip"));
            Some(CatalogTarget {
                url: addon.url.clone(),
                media_type: catalog
                    .map_or_else(|| type_.to_string(), |catalog| catalog.type_.clone()),
                // Use the manifest's canonical id even for a case-insensitive match.
                catalog_id: catalog
                    .map_or(catalog_id, |catalog| catalog.id.as_str())
                    .to_string(),
                catalog_genre: catalog.and_then(|_| {
                    extras
                        .iter()
                        .find(|extra| extra.name.eq_ignore_ascii_case("genre"))
                        .map(|sent| Arc::from(sent.value.as_str()))
                }),
                extras,
                supports_skip,
            })
        })
        .take(MAX_CATALOG_SOURCES)
        .collect();

    if targets.is_empty() {
        return Err(no_capable_addon_error(
            &format!("the {type_}/{catalog_id} catalog"),
            "catalog",
        ));
    }

    Ok(targets)
}

/// Addon browse source space: every non-movie/series catalog that declares a
/// `genre` extra accepting the sent genre and passes the usual capability
/// checks (a required `search` extra still excludes it). Bound shared with the
/// typed selector.
pub(crate) fn select_addon_catalog_targets(
    snapshot: &[AddonConfig],
    extras: &[CatalogExtra],
) -> Result<Vec<CatalogTarget>, String> {
    let targets: Vec<CatalogTarget> = snapshot
        .iter()
        .filter_map(|addon| {
            addon
                .capabilities
                .as_ref()
                .map(|snapshot| (&addon.url, snapshot))
        })
        .flat_map(|(url, snapshot)| {
            snapshot.catalogs.iter().filter_map(move |catalog| {
                let supports_skip = catalog_declares_extra(catalog, "skip");
                if matches!(
                    catalog.type_.trim().to_ascii_lowercase().as_str(),
                    "movie" | "series"
                ) {
                    return None;
                }
                let extras = catalog_request_extras(catalog, extras.to_vec());
                let genre = extras.iter().find(|extra| extra.name == "genre")?;
                validate_catalog_extras(catalog, &extras).ok()?;
                Some(CatalogTarget {
                    url: url.clone(),
                    media_type: catalog.type_.clone(),
                    catalog_id: catalog.id.clone(),
                    catalog_genre: Some(Arc::from(genre.value.as_str())),
                    extras,
                    supports_skip,
                })
            })
        })
        .take(MAX_CATALOG_SOURCES)
        .collect();

    if targets.is_empty() {
        return Err(no_capable_addon_error(
            "a catalog for the selected genre",
            "catalog",
        ));
    }

    Ok(targets)
}

/// A target-selection result and its requested offset, in caller order.
type CatalogGroupSelection = Result<(Vec<CatalogTarget>, u32), String>;

/// One unit of catalog work in a shared pool: `(group, order)` regroups
/// interleaved results back into per-group, per-source order.
struct CatalogWorkItem {
    group: usize,
    order: usize,
    addon_url: String,
    media_type: String,
    catalog_id: String,
    extras: Vec<CatalogExtra>,
}

/// Arm once usable outcomes exist for the request. Fast errors or cached
/// results in an unrelated group must not cancel its first valid answer.
pub(super) async fn collect_with_deadline<S, T>(
    mut outcomes: S,
    grace: Duration,
    mut ready: impl FnMut(&T) -> bool,
) -> Vec<T>
where
    S: stream::Stream<Item = T> + Unpin,
{
    let mut collected = Vec::new();
    let mut armed = false;
    let straggler_deadline = tokio::time::sleep(grace);
    tokio::pin!(straggler_deadline);
    loop {
        tokio::select! {
            biased;
            _ = &mut straggler_deadline, if armed => break,
            next = outcomes.next() => {
                let Some(item) = next else { break };
                if !armed && ready(&item) {
                    armed = true;
                    straggler_deadline
                        .as_mut()
                        .reset(tokio::time::Instant::now() + grace);
                }
                collected.push(item);
            }
        }
    }
    collected
}

enum CatalogGraceStart {
    FirstResults,
    AllGroupsReady,
    AfterSearchRetries(HashSet<(usize, usize)>),
}

/// Speculative offsets share both their deadline and the normal catalog fan-out limit.
pub(crate) struct CatalogFetchWindow {
    deadline: tokio::time::Instant,
    permits: tokio::sync::Semaphore,
}

impl CatalogFetchWindow {
    pub(crate) fn new(budget: Duration) -> Self {
        Self {
            deadline: tokio::time::Instant::now() + budget,
            permits: tokio::sync::Semaphore::new(ADDON_RESOURCE_CONCURRENCY),
        }
    }

    pub(crate) fn expired(&self) -> bool {
        tokio::time::Instant::now() >= self.deadline
    }
}

type CatalogGroupOutcomes = Vec<(usize, Result<Arc<CatalogPage>, String>)>;

async fn collect_catalog_outcomes<S>(
    outcomes: S,
    mut remaining: Vec<usize>,
    grace: Duration,
    mut grace_start: CatalogGraceStart,
) -> Vec<(usize, usize, Result<Arc<CatalogPage>, String>)>
where
    S: stream::Stream<Item = (usize, usize, Result<Arc<CatalogPage>, String>)> + Unpin,
{
    let mut succeeded = vec![false; remaining.len()];
    collect_with_deadline(outcomes, grace, |(group, order, result)| {
        let usable = result.as_ref().is_ok_and(|page| !page.items.is_empty());
        if matches!(grace_start, CatalogGraceStart::FirstResults) {
            return usable;
        }
        remaining[*group] -= 1;
        succeeded[*group] |= usable;
        if let CatalogGraceStart::AfterSearchRetries(retries) = &mut grace_start {
            retries.remove(&(*group, *order));
            if !retries.is_empty() {
                return false;
            }
        }
        remaining
            .iter()
            .zip(&succeeded)
            .all(|(count, success)| *count == 0 || *success)
    })
    .await
}

/// Runs every work item through one `buffer_unordered` pool so a multi-group
/// request (e.g. a search or browse fan-out across genres) stays inside
/// `ADDON_RESOURCE_CONCURRENCY` instead of multiplying the cap per group.
/// Returns each group's results in source order.
async fn run_catalog_work_pool(
    client: &AddonResourceClient,
    mut work: Vec<CatalogWorkItem>,
    group_count: usize,
    window: Option<&CatalogFetchWindow>,
    grace_start: CatalogGraceStart,
) -> Vec<CatalogGroupOutcomes> {
    let mut remaining = vec![0; group_count];
    for item in &work {
        remaining[item.group] += 1;
    }
    // Give retry work the head start; otherwise run each group's primary first.
    work.sort_by_key(|item| {
        let is_retry = matches!(
            &grace_start,
            CatalogGraceStart::AfterSearchRetries(retries)
                if retries.contains(&(item.group, item.order))
        );
        (!is_retry, item.order, item.group)
    });
    let outcomes = collect_catalog_outcomes(
        stream::iter(work.into_iter().map(|item| async move {
            let fetch = client.fetch_catalog(
                &item.addon_url,
                &item.media_type,
                &item.catalog_id,
                &item.extras,
                normalize_media_item,
            );
            let result = match window {
                Some(window) => tokio::time::timeout_at(window.deadline, async {
                    let _permit = window
                        .permits
                        .acquire()
                        .await
                        .expect("catalog window stays open");
                    fetch.await
                })
                .await
                .unwrap_or_else(|_| Err("Catalog scan time budget reached.".into())),
                None => fetch.await,
            };
            (item.group, item.order, result)
        }))
        .buffer_unordered(ADDON_RESOURCE_CONCURRENCY),
        remaining,
        CATALOG_STRAGGLER_GRACE,
        grace_start,
    )
    .await;

    let mut grouped: Vec<CatalogGroupOutcomes> = (0..group_count).map(|_| Vec::new()).collect();
    for (group, order, result) in outcomes {
        grouped[group].push((order, result));
    }
    for bucket in &mut grouped {
        bucket.sort_by_key(|(order, _)| *order);
    }
    grouped
}

/// Multi-group catalog fetch: one bounded pool
/// serves every (group × source) fetch, merged back per group in target
/// order so per-group failures stay isolated for the caller's own merge.
pub(crate) async fn fetch_catalog_pages_for_target_groups(
    client: &AddonResourceClient,
    groups: Vec<CatalogGroupSelection>,
    window: Option<&CatalogFetchWindow>,
) -> Vec<Result<CatalogFetchPage, String>> {
    let group_count = groups.len();
    let mut work = Vec::new();
    let group_states: Vec<Result<_, String>> = groups
        .into_iter()
        .enumerate()
        .map(|(group, entry)| {
            let (targets, skip) = entry?;
            let targets = targets
                .into_iter()
                .filter(|target| skip == 0 || target.supports_skip);
            let mut target_meta = Vec::new();
            for (order, target) in targets.enumerate() {
                target_meta.push((target.supports_skip, target.catalog_genre));
                work.push(CatalogWorkItem {
                    group,
                    order,
                    addon_url: target.url,
                    media_type: target.media_type,
                    catalog_id: target.catalog_id,
                    extras: target.extras,
                });
            }
            Ok((skip, target_meta))
        })
        .collect();

    run_catalog_work_pool(
        client,
        work,
        group_count,
        window,
        CatalogGraceStart::AllGroupsReady,
    )
    .await
    .into_iter()
    .zip(group_states)
    .map(|(bucket, group)| {
        let (skip, target_meta) = group?;
        if target_meta.is_empty() {
            return Ok(CatalogFetchPage::default());
        }
        // Dropped stragglers have no outcome to carry the partial flag.
        let incomplete = bucket.len() != target_meta.len();
        if window.is_some() && (incomplete || bucket.iter().any(|(_, result)| result.is_err())) {
            return Err("Catalog scan incomplete.".into());
        }
        let total_items: usize = bucket
            .iter()
            .filter_map(|(_, result)| result.as_ref().ok())
            .map(|page| page.items.len())
            .sum();
        let mut items = Vec::with_capacity(total_items);
        let mut had_success = false;
        let mut last_error: Option<String> = None;
        let mut next_skip: Option<u32> = None;
        for (order, result) in bucket {
            match result {
                Ok(page) => {
                    had_success = true;
                    let (supports_skip, ref catalog_genre) = target_meta[order];
                    let page_next_skip = supports_skip
                        .then(|| catalog_page_next_skip(skip, page.source_item_count))
                        .flatten();
                    next_skip = match (next_skip, page_next_skip) {
                        (Some(left), Some(right)) => Some(left.min(right)),
                        (None, Some(right)) => Some(right),
                        (left, None) => left,
                    };
                    if let Some(genre) = catalog_genre {
                        items.extend(page.items.iter().cloned().map(|mut media_item| {
                            media_item.catalog_genre = Some(Arc::clone(genre));
                            media_item
                        }));
                    } else {
                        items.extend(page.items.iter().cloned());
                    }
                }
                Err(error) => last_error = Some(error),
            }
        }
        if !had_success || (items.is_empty() && last_error.is_some()) {
            return Err(last_error.unwrap_or_else(|| "Failed to load catalog.".into()));
        }
        Ok(CatalogFetchPage {
            items,
            next_skip,
            partial: incomplete || last_error.is_some(),
        })
    })
    .collect()
}

struct SearchCatalogSource {
    cursor: SearchSourceCursor,
    supports_skip: bool,
}

fn search_source_key(
    genre: Option<&str>,
    addon_url: &str,
    media_type: &str,
    catalog_id: &str,
) -> String {
    hash_segment(&(genre, addon_url, media_type, catalog_id))
}

/// The request's fixed catalog types plus, when allowed, every custom type in
/// which the addon itself declares a `search` catalog. Unclassified addons keep
/// only the fixed types — their `top` fallback must not fan out per extra type.
fn addon_search_types<'a>(
    addon: &'a AddonConfig,
    media_types: &'a [&'a str],
    include_custom_types: bool,
) -> Cow<'a, [&'a str]> {
    let mut types = Cow::Borrowed(media_types);
    let Some(snapshot) = addon.capabilities.as_ref() else {
        return types;
    };
    if include_custom_types {
        for catalog in &snapshot.catalogs {
            if catalog_declares_extra(catalog, "search")
                && !types
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(&catalog.type_))
            {
                types.to_mut().push(catalog.type_.as_str());
            }
        }
    }
    types
}

fn select_search_catalog_work(
    snapshot: &[AddonConfig],
    query: &str,
    media_types: &[&str],
    genres: &[Option<String>],
    cursors: Option<&[SearchSourceCursor]>,
    include_custom_types: bool,
) -> (Vec<CatalogWorkItem>, Vec<Vec<SearchCatalogSource>>) {
    let cursors = cursors.map(|cursors| {
        cursors
            .iter()
            .map(|cursor| (cursor.key.as_str(), cursor))
            .collect::<HashMap<_, _>>()
    });
    let mut work = Vec::new();
    let mut sources = Vec::with_capacity(genres.len());
    let mut selected_keys = HashSet::new();

    for (group, genre) in genres.iter().enumerate() {
        let mut group_sources = Vec::new();
        'addons: for addon in snapshot {
            let cinemeta = is_default_cinemeta_url(&addon.url);
            for &media_type in addon_search_types(addon, media_types, include_custom_types).iter() {
                for (catalog_type, catalog_id, catalog) in searchable_catalogs(addon, media_type) {
                    // Cinemeta's top text search ignores genre. Rust verifies genre after merging.
                    let genre = if cinemeta && catalog_id == "top" {
                        None
                    } else {
                        genre.as_deref()
                    };
                    let mut extras = catalog_search_extras(query, genre);
                    if let Some(catalog) = catalog {
                        extras = catalog_request_extras(catalog, extras);
                    }
                    let supports_skip =
                        catalog.is_some_and(|catalog| catalog_declares_extra(catalog, "skip"));
                    let sent_genre = extras
                        .iter()
                        .find(|extra| extra.name == "genre")
                        .map(|extra| extra.value.as_str());
                    let key = search_source_key(sent_genre, &addon.url, catalog_type, catalog_id);
                    let cursor = if let Some(cursors) = &cursors {
                        let Some(cursor) = cursors
                            .get(key.as_str())
                            .filter(|cursor| supports_skip || (cursor.retry && cursor.skip == 0))
                        else {
                            continue;
                        };
                        (*cursor).clone()
                    } else {
                        SearchSourceCursor {
                            key,
                            skip: 0,
                            retry: false,
                            page_hash: None,
                        }
                    };
                    if cursor.skip > 0 {
                        extras.retain(|extra| extra.name != "skip");
                        extras.extend(super::search_commands::catalog_browse_extras(
                            None,
                            cursor.skip,
                        ));
                    }
                    if catalog
                        .is_some_and(|catalog| validate_catalog_extras(catalog, &extras).is_err())
                        || !selected_keys.insert(cursor.key.clone())
                    {
                        continue;
                    }
                    work.push(CatalogWorkItem {
                        group,
                        order: group_sources.len(),
                        addon_url: addon.url.clone(),
                        media_type: catalog_type.to_string(),
                        catalog_id: catalog_id.to_string(),
                        extras,
                    });
                    group_sources.push(SearchCatalogSource {
                        cursor,
                        supports_skip,
                    });
                    if group_sources.len() == MAX_CATALOG_SOURCES {
                        break 'addons;
                    }
                }
            }
        }
        sources.push(group_sources);
    }
    (work, sources)
}

/// One shared pool for every genre/source, with independent provider offsets.
/// `include_custom_types` adds each addon's own search-capable catalog types to
/// the fixed `media_types` — the All tab searches addon-declared types too.
pub(crate) async fn search_catalog_pages_for_genres(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    query: &str,
    media_types: &[&str],
    genres: &[Option<String>],
    cursors: Option<&[SearchSourceCursor]>,
    include_custom_types: bool,
) -> Result<SearchCatalogFetchPage, String> {
    let (work, sources) = select_search_catalog_work(
        snapshot,
        query,
        media_types,
        genres,
        cursors,
        include_custom_types,
    );
    if work.is_empty() && cursors.is_none() {
        return Err(no_capable_addon_error(
            "a searchable catalog for this type",
            "catalog",
        ));
    }
    // Each missed source gets one real retry while the settled page stays visible.
    let retries: HashSet<_> = sources
        .iter()
        .enumerate()
        .flat_map(|(group, sources)| {
            sources
                .iter()
                .enumerate()
                .filter_map(move |(order, source)| source.cursor.retry.then_some((group, order)))
        })
        .collect();
    let (window, grace_start) = if retries.is_empty() {
        (None, CatalogGraceStart::FirstResults)
    } else {
        (
            Some(CatalogFetchWindow::new(SEARCH_CATALOG_RETRY_BUDGET)),
            CatalogGraceStart::AfterSearchRetries(retries),
        )
    };
    merge_search_catalog_pages(
        sources,
        run_catalog_work_pool(client, work, genres.len(), window.as_ref(), grace_start).await,
        cursors.is_none(),
    )
}

fn catalog_search_extras(query: &str, genre: Option<&str>) -> Vec<CatalogExtra> {
    let mut extras = vec![CatalogExtra {
        name: "search".to_string(),
        value: query.to_string(),
    }];
    extras.extend(super::search_commands::catalog_browse_extras(genre, 0));
    extras
}

fn merge_search_catalog_pages(
    sources: Vec<Vec<SearchCatalogSource>>,
    outcomes: Vec<CatalogGroupOutcomes>,
    first_page: bool,
) -> Result<SearchCatalogFetchPage, String> {
    let mut pages = Vec::new();
    let mut cursors = Vec::new();
    let mut partial = false;
    let mut succeeded = false;
    let mut first_error = None;
    for (sources, bucket) in sources.into_iter().zip(outcomes) {
        let mut bucket = bucket.into_iter().peekable();
        for (order, source) in sources.into_iter().enumerate() {
            let outcome = if bucket.peek().is_some_and(|(index, _)| *index == order) {
                bucket.next().expect("peeked source outcome").1
            } else {
                Err("Search catalog source timed out.".into())
            };
            let mut cursor = source.cursor;
            match outcome {
                Ok(page) => {
                    succeeded = true;
                    if let Some(skip) = catalog_page_next_skip(cursor.skip, page.source_item_count)
                        .filter(|skip| source.supports_skip && *skip > cursor.skip)
                    {
                        let keys = page
                            .items
                            .iter()
                            .map(|item| catalog_dedup_key(&item.type_, &item.id))
                            .collect();
                        cursor.page_hash = Some(catalog_page_hash(keys));
                        cursor.skip = skip;
                        cursor.retry = false;
                        cursors.push(cursor);
                    }
                    if !page.items.is_empty() {
                        pages.push(page);
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                    if !cursor.retry {
                        cursor.retry = true;
                        cursors.push(cursor);
                    } else {
                        partial = true;
                    }
                }
            }
        }
    }
    if first_page && !succeeded {
        return Err(first_error.unwrap_or_else(|| "Failed to search catalog.".into()));
    }
    // A healthy empty response can still seed query recovery. Failed sources keep retry cursors.
    partial |= first_page && pages.is_empty() && first_error.is_some();
    Ok(SearchCatalogFetchPage {
        items: interleave_catalog_items(pages.iter().map(|page| page.items.iter().cloned())),
        cursors,
        partial,
    })
}

pub(super) fn catalog_page_hash(mut keys: Vec<impl Ord + std::hash::Hash>) -> String {
    keys.sort_unstable();
    keys.dedup();
    hash_segment(&keys)
}

pub(super) fn interleave_catalog_items(
    pages: impl IntoIterator<Item = impl ExactSizeIterator<Item = MediaItem>>,
) -> Vec<MediaItem> {
    let mut pages: VecDeque<_> = pages.into_iter().collect();
    let mut items = Vec::with_capacity(pages.iter().map(ExactSizeIterator::len).sum());
    while let Some(mut page) = pages.pop_front() {
        items.extend(page.next());
        if page.len() > 0 {
            pages.push_back(page);
        }
    }
    items
}

pub(super) async fn fetch_meta_details(
    app: &AppHandle,
    client: &AddonResourceClient,
    type_: &str,
    id: &str,
    preference: MetaPreference,
) -> Result<Arc<MediaDetails>, String> {
    let snapshot = load_enabled_addons_snapshot(app).await?;
    fetch_meta_details_from_addons(client, &snapshot, type_, id, preference).await
}

async fn fetch_ranked_meta(
    client: &AddonResourceClient,
    url: &str,
    type_: &str,
    id: &str,
    rank: usize,
) -> (usize, Result<Arc<MediaDetails>, String>) {
    (
        rank,
        client
            .fetch_meta(url, type_, id, normalize_media_details)
            .await,
    )
}

pub(super) enum MetaPreference {
    FirstValid,
    GenresBy(tokio::time::Instant),
    PreferEpisodes,
}

pub(super) async fn fetch_meta_details_from_addons(
    client: &AddonResourceClient,
    snapshot: &[AddonConfig],
    type_: &str,
    id: &str,
    preference: MetaPreference,
) -> Result<Arc<MediaDetails>, String> {
    let genres_deadline = match preference {
        MetaPreference::GenresBy(deadline) => Some(deadline),
        _ => None,
    };
    let preferred = |details: &MediaDetails| match preference {
        MetaPreference::FirstValid => true,
        MetaPreference::GenresBy(_) => details.genres.is_some(),
        MetaPreference::PreferEpisodes => details
            .episodes
            .as_ref()
            .is_some_and(|episodes| !episodes.is_empty()),
    };
    let targets: Vec<_> = snapshot
        .iter()
        .filter_map(|addon| {
            resource_request_type(addon, "meta", type_, id).map(|type_| (addon, type_))
        })
        .take(MAX_METADATA_SOURCES)
        .collect();

    let Some((first, first_type)) = targets.first() else {
        return Err(no_capable_addon_error(
            &format!("metadata for {type_}/{id}"),
            "metadata",
        ));
    };

    // A lone source has no fallback to race. Genre verification keeps its own deadline.
    if targets.len() == 1 && genres_deadline.is_none() {
        return client
            .fetch_meta(&first.url, first_type, id, normalize_media_details)
            .await;
    }

    let generation = client.cache_generation();
    let first_recent_straggler = client.meta_is_recent_straggler(&first.url, first_type, id);
    if first_recent_straggler {
        // A cached fallback can win without reopening the same stalled endpoint.
        // Stop at the first healthy source so cold higher-priority sources still get a turn.
        for (addon, request_type) in &targets {
            if let Some(details) = client.cached_meta(&addon.url, request_type, id) {
                if preferred(&details) {
                    return Ok(details);
                }
            }
            if !client.meta_missed_grace(&addon.url, request_type, id) {
                break;
            }
        }
    }
    let mut first_fetch = Box::pin(fetch_ranked_meta(client, &first.url, first_type, id, 0));
    let hedge = tokio::time::sleep(if first_recent_straggler {
        Duration::ZERO
    } else {
        META_HEDGE_DELAY
    });
    tokio::pin!(hedge);

    // Hedged start: the first capable source runs alone until it settles or
    // the hedge window expires, then the rest of the registry joins. A recently
    // stalled source still gets polled first, but cannot hold a ready fallback.
    let mut best_error = None;
    let mut best_summary = None;
    let mut grace_deadline = None;
    let hedged = tokio::select! {
        biased;
        (_, result) = &mut first_fetch => match result {
            Ok(details) if preferred(&details) => return Ok(details),
            Ok(details) if matches!(preference, MetaPreference::PreferEpisodes) => {
                best_summary = Some((0, details));
                grace_deadline = Some(tokio::time::Instant::now() + META_FALLBACK_GRACE);
                false
            }
            Ok(_) => false,
            Err(error) => {
                best_error = Some((0, error));
                false
            }
        },
        _ = &mut hedge => true,
    };

    // Sources race in completion order, tagged by registry rank. The first
    // success wins once nothing better-ranked is still pending; while a
    // better-ranked source is pending, a ready result waits out one
    // META_FALLBACK_GRACE window — a dead primary holds a live fallback for
    // the grace, not its full request timeout.
    let mut outcomes = futures_util::stream::FuturesUnordered::new();
    let mut waiting_for_preferred = [false; MAX_METADATA_SOURCES];
    if hedged {
        // Still in flight: it keeps its rank-0 slot so a slow-but-valid
        // primary is preferred over a faster secondary inside the grace.
        waiting_for_preferred[0] = !first_recent_straggler;
        outcomes.push(first_fetch);
    }
    for (index, (addon, request_type)) in targets.iter().enumerate().skip(1) {
        waiting_for_preferred[index] =
            !client.meta_is_recent_straggler(&addon.url, request_type, id);
        outcomes.push(Box::pin(fetch_ranked_meta(
            client,
            &addon.url,
            request_type,
            id,
            index,
        )));
    }

    let mut best_ok: Option<(usize, Arc<MediaDetails>)> = None;
    let mut grace_expired = false;

    while !outcomes.is_empty() {
        // Copy for the async-move branch so the select handler can re-arm; the
        // genre budget binds the pre-result wait too, not just the post-ready grace.
        let deadline = match (grace_deadline, genres_deadline) {
            (Some(grace), Some(genres)) => Some(grace.min(genres)),
            (grace, genres) => grace.or(genres),
        };
        tokio::select! {
            // A result landing as the grace expires must win: the deadline
            // only matters when nothing better is ready.
            biased;
            next = outcomes.next() => {
                let Some((index, result)) = next else { break };
                waiting_for_preferred[index] = false;
                match result {
                    Ok(details) if preferred(&details) => {
                        let is_better = best_ok
                            .as_ref()
                            .is_none_or(|(best_index, _)| index < *best_index);
                        if is_better {
                            best_ok = Some((index, details));
                            grace_deadline.get_or_insert_with(|| {
                                tokio::time::Instant::now() + META_FALLBACK_GRACE
                            });
                        }
                    }
                    Ok(details) if matches!(preference, MetaPreference::PreferEpisodes)
                        && best_summary.as_ref().is_none_or(|(rank, _)| index < *rank) =>
                    {
                        best_summary = Some((index, details));
                        grace_deadline.get_or_insert_with(|| {
                            tokio::time::Instant::now() + META_FALLBACK_GRACE
                        });
                    }
                    Err(error) if best_error.as_ref().is_none_or(|(rank, _)| index < *rank) => {
                        best_error = Some((index, error));
                    }
                    _ => {}
                }
                if best_ok.as_ref().is_some_and(|(best_index, _)| {
                    !waiting_for_preferred[..*best_index].contains(&true)
                }) {
                    break;
                }
            }
            _ = async move {
                match deadline {
                    Some(instant) => tokio::time::sleep_until(instant).await,
                    None => std::future::pending().await,
                }
            } => {
                grace_expired = grace_deadline
                    .is_some_and(|deadline| tokio::time::Instant::now() >= deadline);
                break;
            },
        }
    }

    if let Some((best_index, details)) = best_ok {
        if grace_expired {
            for (index, (addon, request_type)) in targets.iter().take(best_index).enumerate() {
                if waiting_for_preferred[index] {
                    client.note_meta_straggler(&addon.url, request_type, id, generation);
                }
            }
        }
        return Ok(details);
    }
    if let Some((_, summary)) = best_summary {
        return Ok(summary);
    }

    Err(best_error.map_or_else(|| "Metadata not found.".to_string(), |(_, error)| error))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcedAddonSubtitle {
    pub id: String,
    pub selection_key: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub mpv_title: String,
    pub source_id: String,
    pub source_name: String,
}

/// Fetch subtitles from every enabled addon declaring `subtitles` support for
/// the requested type/id. Failures are isolated per addon: one offline or
/// malformed source never discards another addon's results.
pub(super) async fn fetch_addon_subtitles(
    app: &AppHandle,
    client: &AddonResourceClient,
    type_: &str,
    query_ids: &[String],
) -> Result<Vec<SourcedAddonSubtitle>, String> {
    let snapshot = load_enabled_addons_snapshot(app).await?;
    fetch_subtitles_from_addons(
        client,
        &snapshot,
        type_,
        query_ids,
        SUBTITLE_STRAGGLER_GRACE,
    )
    .await
}

async fn fetch_subtitles_from_addons(
    client: &AddonResourceClient,
    addons: &[AddonConfig],
    type_: &str,
    query_ids: &[String],
    grace: Duration,
) -> Result<Vec<SourcedAddonSubtitle>, String> {
    let requests: Vec<_> = addons
        .iter()
        .filter(|addon| {
            query_ids
                .iter()
                .any(|id| resource_request_type(addon, "subtitles", type_, id).is_some())
        })
        .take(MAX_SUBTITLE_SOURCES)
        .enumerate()
        .map(|(index, addon)| async move {
            let result = fetch_subtitles_for_addon(client, type_, query_ids, addon).await;
            (index, addon, result)
        })
        .collect();

    if requests.is_empty() {
        let id = query_ids.first().map(String::as_str).unwrap_or_default();
        return Err(no_capable_addon_error(
            &format!("subtitles for {type_}/{id}"),
            "subtitle",
        ));
    }

    let mut outcomes = collect_with_deadline(
        stream::iter(requests).buffer_unordered(ADDON_RESOURCE_CONCURRENCY),
        grace,
        |(_, _, result)| result.as_ref().is_ok_and(|items| !items.is_empty()),
    )
    .await;
    outcomes.sort_by_key(|(index, _, _)| *index);

    let mut subtitles = Vec::new();
    let mut had_success = false;
    let mut last_error: Option<String> = None;

    for (_, addon, result) in outcomes {
        match result {
            Ok(items) => {
                had_success = true;
                // One deduplicated response per unique addon id, including disk hits.
                subtitles.extend(
                    items
                        .iter()
                        .take(MAX_SUBTITLES_TOTAL - subtitles.len())
                        .map(|item| sourced_subtitle(addon, item)),
                );
            }
            Err(error) => last_error = Some(error),
        }
        if subtitles.len() >= MAX_SUBTITLES_TOTAL {
            break;
        }
    }

    if !had_success {
        return Err(last_error.unwrap_or_else(|| "Failed to load subtitles.".to_string()));
    }

    Ok(subtitles)
}

pub(super) fn resource_request_type<'a>(
    addon: &'a AddonConfig,
    resource: &str,
    type_: &'a str,
    id: &str,
) -> Option<&'a str> {
    let fallback = super::media_type::addon_episode_lookup_type(type_);
    let Some(manifest) = addon.capabilities.as_ref() else {
        return Some(fallback);
    };
    snapshot_request_type(manifest, resource, type_, id).or_else(|| {
        (fallback != type_)
            .then(|| snapshot_request_type(manifest, resource, fallback, id))
            .flatten()
    })
}

async fn fetch_subtitles_for_addon(
    client: &AddonResourceClient,
    type_: &str,
    query_ids: &[String],
    addon: &AddonConfig,
) -> Result<Arc<[AddonSubtitle]>, String> {
    let mut had_success = false;
    let mut last_error = None;
    for (request_type, id) in query_ids.iter().filter_map(|id| {
        resource_request_type(addon, "subtitles", type_, id).map(|type_| (type_, id))
    }) {
        match client.fetch_subtitles(&addon.url, request_type, id).await {
            Ok(items) => {
                had_success = true;
                if !items.is_empty() {
                    return Ok(items);
                }
            }
            Err(error) => last_error = Some(error),
        }
    }
    if !had_success {
        if let Some(error) = last_error {
            return Err(error);
        }
    }
    Ok(Arc::default())
}

fn sourced_subtitle(addon: &AddonConfig, item: &AddonSubtitle) -> SourcedAddonSubtitle {
    let (id, url, lang) = item.dedup_identity();
    let selection_key = serde_json::to_string(&(&addon.id, id, url, lang))
        .expect("subtitle identity contains only strings");

    let label = item.label.as_deref().map(js_trim);
    SourcedAddonSubtitle {
        detail: label
            .map(|label| {
                let detail = label
                    .rsplit_once('.')
                    .filter(|(_, extension)| {
                        ["srt", "ass", "ssa", "vtt", "sub", "idx", "smi", "txt"]
                            .iter()
                            .any(|candidate| extension.eq_ignore_ascii_case(candidate))
                    })
                    .map_or(label, |(name, _)| name);
                js_trim(detail)
            })
            .filter(|detail| !detail.is_empty())
            .map(str::to_string),
        mpv_title: label
            .filter(|label| !label.is_empty())
            .unwrap_or(&item.id)
            .to_string(),
        id: item.id.clone(),
        selection_key,
        url: item.url.clone(),
        lang: item.lang.clone(),
        label: item.label.clone(),
        source_id: addon.id.clone(),
        source_name: addon.name.clone(),
    }
}

#[cfg(test)]
mod tests;
