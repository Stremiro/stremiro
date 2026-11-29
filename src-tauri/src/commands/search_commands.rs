use super::{
    addon_registry::{
        catalog_dedup_key, catalog_page_hash, collect_with_deadline, interleave_catalog_items,
        BrowseCursorClaims, CatalogFetchPage, SearchSourceCursor, CATALOG_STRAGGLER_GRACE,
    },
    config_store::{strip_ascii_prefix_ignore_case, AddonConfig},
    normalize_non_empty, normalize_query,
    stream_commands::StreamRequestRegistry,
    MEDIA_ID_MAX_CHARS,
};
use crate::providers::{
    addon_resource::{AddonResourceClient, CatalogExtra},
    ttl_cache::hash_segment,
    MediaItem,
};
use futures_util::stream::{self, StreamExt};
use icu_normalizer::{
    properties::CanonicalCombiningClassMapBorrowed, DecomposingNormalizerBorrowed,
};
use serde::{Deserialize, Serialize};
use std::collections::{hash_map::Entry, HashMap, HashSet};
use tauri::{command, AppHandle, State};

const SEARCH_YEAR_MIN: u32 = 1889;
const SEARCH_YEAR_MAX: u32 = 2100;
const MAX_GENRE_FILTERS: usize = 6;
const CINEMETA_ANIME_GENRE: &str = "Animation";
const MAX_BROWSE_SOURCE_FETCHES: usize = 8;
const BROWSE_PAGE_TARGET: usize = 24;
const BROWSE_LOOKAHEAD_PAGES: usize = 4;
const BROWSE_SCAN_BUDGET: std::time::Duration = std::time::Duration::from_millis(500);
const MAX_CATALOG_SEEN_KEYS: usize = 10_000;
const SEARCH_GENRE_CONCURRENCY: usize = 4;
// Missing catalog tags must not turn a filtered search into an unbounded metadata scan.
const SEARCH_GENRE_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);
const MAX_SEARCH_SOURCE_CURSORS: usize =
    MAX_GENRE_FILTERS * super::addon_registry::MAX_CATALOG_SOURCES;
// Types have at most 2,048 chars (8,192 bytes): four length digits and two separators.
const MAX_CATALOG_SEEN_KEY_CHARS: usize = 2_048 + 6 + MEDIA_ID_MAX_CHARS;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchCatalogPage {
    pub items: Vec<MediaItem>,
    pub continuation: SearchCatalogContinuation,
    pub exhausted: bool,
    pub partial: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchCatalogContinuation {
    #[serde(skip_serializing_if = "Option::is_none")]
    skip: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    all_cursors: Option<AllBrowseCursors>,
    #[serde(skip_serializing_if = "Option::is_none")]
    search_cursors: Option<Vec<SearchSourceCursor>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_query: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_pages: Vec<String>,
    seen_keys: Vec<String>,
}

impl SearchCatalogContinuation {
    fn is_exhausted(&self) -> bool {
        if self.seen_keys.len() >= MAX_CATALOG_SEEN_KEYS {
            return true;
        }
        if let Some(cursors) = &self.search_cursors {
            return cursors.is_empty();
        }
        self.all_cursors.map_or_else(
            || self.skip.is_none(),
            |cursors| {
                cursors.movie.is_none() && cursors.series.is_none() && cursors.addon.is_none()
            },
        )
    }
}

#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub struct AllBrowseCursors {
    #[serde(skip_serializing_if = "Option::is_none")]
    movie: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    series: Option<u32>,
    // Addon catalog branch: only armed when a genre is selected on the all tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    addon: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchMediaType {
    Movie,
    Series,
    Anime,
}

impl SearchMediaType {
    fn parse(value: Option<&str>) -> Option<Self> {
        match value?.trim().to_ascii_lowercase().as_str() {
            "movie" => Some(Self::Movie),
            "series" => Some(Self::Series),
            "anime" => Some(Self::Anime),
            _ => None,
        }
    }

    /// Anime is an app-level Animation category, not an addon media type.
    fn catalog_type(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series | Self::Anime => "series",
        }
    }

    fn matches_type(self, type_: &str) -> bool {
        let type_ = super::js_trim(type_);
        match self {
            Self::Movie => type_.eq_ignore_ascii_case("movie"),
            Self::Series => type_.eq_ignore_ascii_case("series"),
            Self::Anime => {
                type_.eq_ignore_ascii_case("movie") || type_.eq_ignore_ascii_case("series")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchFeed {
    Popular,
    Featured,
}

impl SearchFeed {
    fn resolve(requested: Option<&str>) -> Self {
        if requested.is_some_and(|value| value.trim().eq_ignore_ascii_case("featured")) {
            Self::Featured
        } else {
            Self::Popular
        }
    }

    fn cinemeta_catalog(self) -> &'static str {
        match self {
            Self::Featured => "imdbRating",
            Self::Popular => "top",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SearchYearRange {
    year_from: Option<u32>,
    year_to: Option<u32>,
}

impl SearchYearRange {
    fn resolve(year_from: Option<u32>, year_to: Option<u32>) -> Self {
        let normalized_from =
            year_from.filter(|value| (SEARCH_YEAR_MIN..=SEARCH_YEAR_MAX).contains(value));
        let normalized_to =
            year_to.filter(|value| (SEARCH_YEAR_MIN..=SEARCH_YEAR_MAX).contains(value));

        match (normalized_from, normalized_to) {
            (Some(from), Some(to)) if from > to => Self {
                year_from: Some(to),
                year_to: Some(from),
            },
            _ => Self {
                year_from: normalized_from,
                year_to: normalized_to,
            },
        }
    }

    fn is_active(self) -> bool {
        self.year_from.is_some() || self.year_to.is_some()
    }

    /// A single pinned year can be served by a provider `year` catalog instead of
    /// client-filtering a feed page-by-page. Ranges stay on the feed path.
    fn single_year(self) -> Option<u32> {
        match (self.year_from, self.year_to) {
            (Some(from), Some(to)) if from == to => Some(from),
            _ => None,
        }
    }

    fn contains(self, year: u32) -> bool {
        self.year_from.is_none_or(|from| year >= from) && self.year_to.is_none_or(|to| year <= to)
    }
}

#[derive(Debug)]
struct SearchCatalogCriteria {
    query: Option<String>,
    media_type: Option<SearchMediaType>,
    feed: SearchFeed,
    genres: Vec<String>,
    year_range: SearchYearRange,
    continuation: SearchCatalogContinuation,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchCatalogRequest {
    query: Option<String>,
    media_type: Option<String>,
    feed: Option<String>,
    genres: Option<Vec<String>>,
    year_from: Option<u32>,
    year_to: Option<u32>,
    continuation: Option<SearchCatalogContinuation>,
    #[serde(default)]
    allow_partial_first_page: bool,
}

fn normalize_genres(genres: Option<Vec<String>>) -> Vec<String> {
    let mut seen = HashSet::new();
    genres
        .unwrap_or_default()
        .into_iter()
        .filter_map(|genre| normalize_query(&genre))
        .filter(|genre| seen.insert(genre.to_ascii_lowercase()))
        .take(MAX_GENRE_FILTERS)
        .collect()
}

fn build_search_criteria(request: SearchCatalogRequest) -> Result<SearchCatalogCriteria, String> {
    // Cinemeta's search is case-sensitive for some titles even though matching isn't.
    let normalized_query = request
        .query
        .as_deref()
        .and_then(normalize_query)
        .map(|mut query| {
            query.make_ascii_lowercase();
            query
        });
    if normalized_query
        .as_deref()
        .is_some_and(|query| super::js_trim(query).starts_with(super::app_links::APP_LINK_SCHEME))
    {
        return Err("Stremiro links cannot be sent to catalog search.".into());
    }
    let parsed_media_type = SearchMediaType::parse(request.media_type.as_deref());
    if request.media_type.is_some() && parsed_media_type.is_none() {
        return Err("Unsupported search media type.".into());
    }
    let is_hash =
        |value: &str| value.len() == 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit());

    let all_browse = normalized_query.is_none()
        && (request.media_type.is_none() || parsed_media_type == Some(SearchMediaType::Anime));
    let has_genres = request
        .genres
        .as_deref()
        .is_some_and(|genres| !genres.is_empty());
    let mut continuation = request.continuation.unwrap_or_else(|| {
        if all_browse {
            SearchCatalogContinuation {
                all_cursors: Some(AllBrowseCursors {
                    movie: Some(0),
                    series: Some(0),
                    // Custom-type catalogs need a genre to answer; unarmed otherwise.
                    addon: (request.media_type.is_none() && has_genres).then_some(0),
                }),
                ..Default::default()
            }
        } else {
            SearchCatalogContinuation {
                skip: Some(0),
                ..Default::default()
            }
        }
    });
    if continuation.all_cursors.is_some() && (!all_browse || continuation.skip.is_some()) {
        return Err(
            "Branch cursors require an All or Anime browse without a query or skip.".into(),
        );
    }
    if all_browse && continuation.all_cursors.is_none() {
        return Err("All-browse continuation requires branch cursors.".into());
    }
    if let Some(cursors) = &continuation.search_cursors {
        if normalized_query.is_none()
            || continuation.skip.is_some()
            || continuation.all_cursors.is_some()
        {
            return Err("Search cursors require a query without browse cursors or skip.".into());
        }
        let mut keys = HashSet::new();
        if cursors.len() > MAX_SEARCH_SOURCE_CURSORS
            || cursors.iter().any(|cursor| {
                !is_hash(&cursor.key)
                    || cursor
                        .page_hash
                        .as_deref()
                        .is_some_and(|hash| !is_hash(hash))
                    || !keys.insert(&cursor.key)
                    || (cursor.skip == 0 && !cursor.retry)
            })
        {
            return Err("Invalid catalog continuation search cursors.".into());
        }
    } else if normalized_query.is_some() && continuation.skip.is_some_and(|skip| skip > 0) {
        return Err("Search continuation requires source cursors.".into());
    }
    if let Some(sent_query) = continuation.sent_query.take() {
        let trimmed = sent_query.trim();
        if continuation.search_cursors.is_none()
            || trimmed.is_empty()
            || trimmed.chars().nth(super::MAX_SEARCH_QUERY_CHARS).is_some()
        {
            return Err("Invalid catalog continuation sent query.".into());
        }
        let Some(normalized) = normalize_query(&sent_query) else {
            return Err("Invalid catalog continuation sent query.".into());
        };
        if strip_ascii_prefix_ignore_case(
            super::js_trim(&normalized),
            super::app_links::APP_LINK_SCHEME,
        )
        .is_some()
        {
            return Err("Stremiro links cannot be sent to catalog search.".into());
        }
        continuation.sent_query = Some(normalized);
    }
    if continuation.source_pages.len() > MAX_CATALOG_SEEN_KEYS
        || continuation.source_pages.iter().any(|page| {
            !page
                .split_once(':')
                .is_some_and(|(source, page)| is_hash(source) && is_hash(page))
        })
    {
        return Err("Invalid catalog continuation source pages.".into());
    }
    if continuation.seen_keys.len() > MAX_CATALOG_SEEN_KEYS
        || continuation
            .seen_keys
            .iter()
            .any(|key| key.is_empty() || key.chars().nth(MAX_CATALOG_SEEN_KEY_CHARS).is_some())
    {
        return Err("Invalid catalog continuation seen keys.".into());
    }

    Ok(SearchCatalogCriteria {
        query: normalized_query,
        media_type: parsed_media_type,
        feed: SearchFeed::resolve(request.feed.as_deref()),
        genres: normalize_genres(request.genres),
        year_range: SearchYearRange::resolve(request.year_from, request.year_to),
        continuation,
    })
}

pub(crate) fn normalize_search_text(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut separator_pending = false;
    // NFD splits marks such as kana voicing off their letters; they must not split words.
    let combining_classes = CanonicalCombiningClassMapBorrowed::new();
    let lowercase = value.chars().flat_map(char::to_lowercase);
    for ch in DecomposingNormalizerBorrowed::new_nfd().normalize_iter(lowercase) {
        if matches!(ch, '\'' | '’' | '\u{0300}'..='\u{036f}') {
            continue;
        }
        if ch == '&' {
            if !normalized.is_empty() {
                normalized.push(' ');
            }
            normalized.push_str("and");
            separator_pending = true;
        } else if ch.is_alphanumeric() || combining_classes.get_u8(ch) != 0 {
            if separator_pending && !normalized.is_empty() {
                normalized.push(' ');
            }
            match ch {
                'ß' => normalized.push_str("ss"),
                'æ' => normalized.push_str("ae"),
                'œ' => normalized.push_str("oe"),
                'þ' => normalized.push_str("th"),
                'ø' => normalized.push('o'),
                'ł' => normalized.push('l'),
                'đ' | 'ð' => normalized.push('d'),
                'ı' => normalized.push('i'),
                'ς' => normalized.push('σ'),
                _ => normalized.push(ch),
            }
            separator_pending = false;
        } else {
            separator_pending = true;
        }
    }
    normalized
}

fn without_search_article(title: &str) -> &str {
    ["the ", "an ", "a "]
        .into_iter()
        .find_map(|article| title.strip_prefix(article))
        .unwrap_or(title)
}

const EXACT_TIER: u8 = 6;
const WHOLE_WORD_TIER: u8 = 4;
// Fan and parody uploads share franchise titles; they need an explicit ask.
const LOW_QUALITY_MARKERS: [&str; 8] = [
    "parody", "spoof", "fandub", "fanfilm", "fan film", "fanmade", "fan made", "abridged",
];

/// Best word-aligned occurrence: 5 whole words opening the title, 4 whole words
/// later, 3 and 2 the same ending mid-word ("up" in "Upgrade"). A trailing plural
/// or possessive "s" still counts as whole ("Aliens", "It's").
fn phrase_tier(title: &str, phrase: &str) -> u8 {
    std::iter::once(0)
        .chain(title.match_indices(' ').map(|(index, _)| index + 1))
        .filter_map(|start| {
            let rest = title[start..].strip_prefix(phrase)?;
            let whole = matches!(
                rest.strip_prefix('s').unwrap_or(rest).chars().next(),
                None | Some(' ')
            );
            Some(match (start == 0, whole) {
                (true, true) => 5,
                (false, true) => WHOLE_WORD_TIER,
                (true, false) => 3,
                (false, false) => 2,
            })
        })
        .max()
        .unwrap_or(0)
}

fn search_tier(title: &str, title_without_article: &str, query: &str) -> u8 {
    let query_without_article = without_search_article(query);
    if title.is_empty() {
        return 0;
    }
    if title == query || title_without_article == query_without_article {
        return EXACT_TIER;
    }
    let mut tier =
        phrase_tier(title, query).max(phrase_tier(title_without_article, query_without_article));
    if tier < 2
        && query_without_article
            .split_whitespace()
            .all(|token| title.split_whitespace().any(|word| word.starts_with(token)))
    {
        tier = 2;
    } else if tier == 0 && title.contains(query_without_article) {
        tier = 1;
    }
    if tier >= 5 {
        return tier;
    }
    // Space-insensitive match so "spiderman" finds "Spider-Man".
    let mut rest = title_without_article.chars().peekable();
    let compact_match = query_without_article
        .chars()
        .filter(|ch| *ch != ' ')
        .all(|ch| {
            while rest.next_if_eq(&' ').is_some() {}
            rest.next() == Some(ch)
        });
    if !compact_match {
        return tier;
    }
    tier.max(match rest.next() {
        None => EXACT_TIER,
        Some(' ') => 5,
        Some(_) => 3,
    })
}

fn split_search_year_query(normalized_query: &str) -> Option<(&str, u32)> {
    normalized_query.rsplit_once(' ').and_then(|(query, year)| {
        let parsed = year.parse().ok()?;
        (year.len() == 4 && (SEARCH_YEAR_MIN..=SEARCH_YEAR_MAX).contains(&parsed))
            .then_some((query, parsed))
    })
}

fn search_relevance_tier(
    title: &str,
    primary_year: Option<u32>,
    normalized_query: &str,
    year_query: Option<(&str, u32)>,
) -> u8 {
    let title_without_article = without_search_article(title);
    let mut tier = search_tier(title, title_without_article, normalized_query);
    if let Some((query, _)) = year_query.filter(|(_, year)| primary_year == Some(*year)) {
        tier = tier.max(search_tier(title, title_without_article, query));
    }
    tier
}

fn rank_search_results(
    query: &str,
    items: Vec<MediaItem>,
    year_range: SearchYearRange,
) -> Vec<MediaItem> {
    let normalized_query = normalize_search_text(query);
    let year_query = split_search_year_query(&normalized_query);
    let check_markers =
        LOW_QUALITY_MARKERS.map(|marker| phrase_tier(&normalized_query, marker) < WHOLE_WORD_TIER);
    let relevance_tier = |title: &str, primary_year: Option<u32>| {
        search_relevance_tier(title, primary_year, &normalized_query, year_query)
    };
    let mut positions = HashMap::new();
    let mut unique: Vec<(MediaItem, u8, bool)> = Vec::with_capacity(items.len());
    for mut item in items {
        if year_range.is_active()
            && !item
                .primary_year
                .is_some_and(|year| year_range.contains(year))
        {
            continue;
        }
        let title = if normalized_query.is_empty() {
            String::new()
        } else {
            normalize_search_text(&item.title)
        };
        let tier = relevance_tier(&title, item.primary_year);
        let title_allowed = !LOW_QUALITY_MARKERS
            .into_iter()
            .zip(check_markers)
            .any(|(marker, check)| check && phrase_tier(&title, marker) >= WHOLE_WORD_TIER);
        match positions.entry(catalog_dedup_key(&item.type_, &item.id)) {
            Entry::Occupied(entry) => {
                // Keep source order, but retain the best-matching row and missing previews.
                let (kept, kept_tier, kept_allowed) = &mut unique[*entry.get()];
                if (title_allowed, tier) > (*kept_allowed, *kept_tier) {
                    std::mem::swap(kept, &mut item);
                    *kept_tier = tier;
                    *kept_allowed = title_allowed;
                }
                kept.matches_search_credit |= item.matches_search_credit;
                kept.poster = kept.poster.take().or(item.poster);
                kept.backdrop = kept.backdrop.take().or(item.backdrop);
                kept.logo = kept.logo.take().or(item.logo);
                kept.description = kept.description.take().or(item.description);
                if kept.primary_year.is_none() && item.primary_year.is_some() {
                    kept.year = item.year;
                    kept.primary_year = item.primary_year;
                    kept.display_year = item.display_year;
                    if year_query.is_some_and(|(_, year)| kept.primary_year == Some(year)) {
                        *kept_tier =
                            relevance_tier(&normalize_search_text(&kept.title), kept.primary_year);
                    }
                }
                kept.genres = kept.genres.take().or(item.genres);
            }
            Entry::Vacant(entry) => {
                entry.insert(unique.len());
                unique.push((item, tier, title_allowed));
            }
        }
    }
    if normalized_query.is_empty() {
        return unique.into_iter().map(|(item, ..)| item).collect();
    }
    // Per-type catalog position preserves provider relevance across merged catalogs.
    let mut next_ranks = HashMap::<String, usize>::new();
    let mut ranked: Vec<_> = unique
        .into_iter()
        .filter_map(|(item, tier, title_allowed)| {
            let provider_rank = if let Some(next_rank) = next_ranks.get_mut(&item.type_) {
                let rank = *next_rank;
                *next_rank += 1;
                rank
            } else {
                next_ranks.insert(item.type_.clone(), 1);
                0
            };
            (title_allowed && (item.poster.is_some() || tier >= EXACT_TIER)).then_some((
                item,
                tier,
                provider_rank,
            ))
        })
        .collect();
    // Providers also match aliases and plots; once titles or credits match, the
    // rest is noise. Without any (typos, other languages) provider order stands.
    let is_match =
        |(item, tier, _): &(MediaItem, u8, usize)| *tier > 0 || item.matches_search_credit;
    if ranked.iter().any(is_match) {
        ranked.retain(is_match);
    }
    ranked.sort_by_key(|(item, tier, provider_rank)| {
        (
            std::cmp::Reverse(item.matches_search_credit),
            std::cmp::Reverse(*tier),
            *provider_rank,
            std::cmp::Reverse(item.primary_year.unwrap_or(0)),
        )
    });
    ranked.into_iter().map(|(item, ..)| item).collect()
}

fn search_page_has_match(query: &str, items: &[MediaItem]) -> bool {
    let normalized_query = normalize_search_text(query);
    if normalized_query.is_empty() {
        return false;
    }
    let year_query = split_search_year_query(&normalized_query);
    items.iter().any(|item| {
        item.matches_search_credit
            || search_relevance_tier(
                &normalize_search_text(&item.title),
                item.primary_year,
                &normalized_query,
                year_query,
            ) > 0
    })
}

fn relaxed_search_query(query: &str) -> Option<String> {
    let normalized = normalize_query(&normalize_search_text(query))?;
    if normalized != query {
        return Some(normalized);
    }
    // shortcut: half-prefix recovery misses middle-word typos, upgrade if metrics justify fuzzy matching.
    let last = normalized.split_whitespace().last()?;
    let keep = last.chars().count().div_ceil(2);
    if keep >= 3 {
        let prefix: String = last.chars().take(keep).collect();
        return Some(match normalized.rsplit_once(' ') {
            Some((head, _)) => format!("{head} {prefix}"),
            None => prefix,
        });
    }
    normalized
        .rsplit_once(' ')
        .map(|(head, _)| head.to_string())
}

fn item_has_genre(item: &MediaItem, genre: &str) -> bool {
    let genre = genre.trim();
    item.genres.as_ref().is_some_and(|genres| {
        genres.iter().any(|value| {
            value.trim().eq_ignore_ascii_case(genre)
                || value
                    .split(" & ")
                    .any(|part| part.trim().eq_ignore_ascii_case(genre))
        })
    })
}

/// Genres sent as Cinemeta `genre` extras. Anime plus extra filters fetches the
/// extras and keeps titles also declaring Animation, instead of unioning the full
/// Animation catalog with unrelated live-action catalogs.
fn catalog_fetch_genres(media_type: SearchMediaType, genres: &[String]) -> Vec<String> {
    match media_type {
        SearchMediaType::Anime => {
            let extras = genres
                .iter()
                .filter(|genre| !genre.eq_ignore_ascii_case(CINEMETA_ANIME_GENRE))
                .cloned()
                .collect::<Vec<_>>();
            if extras.is_empty() {
                vec![CINEMETA_ANIME_GENRE.to_string()]
            } else {
                extras
            }
        }
        SearchMediaType::Movie | SearchMediaType::Series => genres.to_vec(),
    }
}

fn apply_browse_filters(
    mut items: Vec<MediaItem>,
    media_type: SearchMediaType,
    fetch_genres: &[String],
    year_range: SearchYearRange,
) -> Vec<MediaItem> {
    let filter_year = year_range.is_active();
    // Anime's category marker stays local even when the provider filtered Animation.
    let require_animation = matches!(media_type, SearchMediaType::Anime);
    if !filter_year && fetch_genres.is_empty() && !require_animation {
        return items;
    }

    items.retain(|item| {
        (!filter_year
            || item
                .primary_year
                .is_some_and(|year| year_range.contains(year)))
            && fetch_genres.iter().all(|genre| {
                item.catalog_genre
                    .as_deref()
                    .is_some_and(|sent| sent.eq_ignore_ascii_case(genre))
                    || item_has_genre(item, genre)
            })
            && (!require_animation || item_has_genre(item, CINEMETA_ANIME_GENRE))
    });
    items
}

async fn fetch_query_results(
    app: &AppHandle,
    client: &AddonResourceClient,
    criteria: SearchCatalogCriteria,
) -> Result<SearchCatalogPage, String> {
    let snapshot = super::addon_registry::load_enabled_addons_snapshot(app).await?;
    fetch_query_results_from_snapshot(&snapshot, client, criteria).await
}

async fn fetch_query_results_from_snapshot(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    criteria: SearchCatalogCriteria,
) -> Result<SearchCatalogPage, String> {
    let query = criteria.query.as_deref().expect("text search criteria");
    let media_types: &[&str] = match criteria.media_type {
        Some(SearchMediaType::Movie) => &["movie"],
        Some(SearchMediaType::Series) => &["series"],
        Some(SearchMediaType::Anime) | None => &["movie", "series"],
    };
    let fetch_genres = criteria
        .media_type
        .map(|media_type| catalog_fetch_genres(media_type, &criteria.genres))
        .unwrap_or_else(|| criteria.genres.clone());
    let genre_extras: Vec<Option<String>> = if fetch_genres.is_empty() {
        vec![None]
    } else {
        fetch_genres.into_iter().map(Some).collect()
    };

    let cursors = criteria.continuation.search_cursors.as_deref();
    let first_page = cursors.is_none();
    let pinned_query = if first_page {
        query
    } else {
        criteria.continuation.sent_query.as_deref().unwrap_or(query)
    };
    let mut page = super::addon_registry::search_catalog_pages_for_genres(
        snapshot,
        client,
        pinned_query,
        media_types,
        &genre_extras,
        cursors,
        // All tab: reach addon-declared types' search catalogs too. Typed tabs
        // (movie/series/anime) keep their own type so results stay in-category.
        criteria.media_type.is_none(),
    )
    .await?;
    let rank_page = async |items| {
        let mut items = retain_titled_catalog_items(items);
        if !criteria.continuation.seen_keys.is_empty() {
            let seen: HashSet<_> = criteria.continuation.seen_keys.iter().collect();
            items.retain(|item| !seen.contains(&catalog_dedup_key(&item.type_, &item.id)));
        }
        if criteria.year_range.is_active() {
            items.retain(|item| {
                item.primary_year
                    .is_some_and(|year| criteria.year_range.contains(year))
            });
        }
        let needs_genres =
            !criteria.genres.is_empty() || criteria.media_type == Some(SearchMediaType::Anime);
        let unverified = if needs_genres && items.iter().any(|item| item.genres.is_none()) {
            resolve_search_genres_for_query(
                snapshot,
                client,
                &mut items,
                criteria.media_type,
                Some(query),
            )
            .await
        } else {
            false
        };
        let items = retain_matching_search_items(items, &criteria.genres, criteria.media_type);
        (
            rank_search_results(query, items, criteria.year_range),
            unverified,
        )
    };
    let (mut items, mut unverified) = rank_page(std::mem::take(&mut page.items)).await;
    let mut sent_query = pinned_query.to_string();
    let recovery = (first_page && !search_page_has_match(query, &items))
        .then(|| relaxed_search_query(query))
        .flatten()
        .filter(|relaxed| relaxed != query);
    if let Some(relaxed) = recovery {
        let recovered = super::addon_registry::search_catalog_pages_for_genres(
            snapshot,
            client,
            &relaxed,
            media_types,
            &genre_extras,
            None,
            criteria.media_type.is_none(),
        )
        .await;
        if let Ok(mut relaxed_page) = recovered {
            let (relaxed_items, relaxed_unverified) =
                rank_page(std::mem::take(&mut relaxed_page.items)).await;
            // Keep provider alias matches and their continuation when recovery yields no usable rows.
            if !relaxed_items.is_empty() {
                page = relaxed_page;
                sent_query = relaxed;
                items = relaxed_items;
                unverified = relaxed_unverified;
            } else if items.is_empty() {
                page.partial |= relaxed_page.partial || relaxed_unverified;
            }
        }
    }
    let mut result = finish_catalog_page(
        items,
        criteria.continuation,
        None,
        None,
        Some(page.cursors),
        HashMap::new(),
    );
    result.continuation.sent_query = (sent_query != query).then_some(sent_query);
    result.partial = page.partial || unverified;
    Ok(result)
}

fn retain_titled_catalog_items(mut items: Vec<MediaItem>) -> Vec<MediaItem> {
    items.retain(|item| !item.title.is_empty());
    items
}

#[cfg(test)]
async fn resolve_search_genres(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    items: &mut [MediaItem],
    media_type: Option<SearchMediaType>,
) -> bool {
    resolve_search_genres_for_query(snapshot, client, items, media_type, None).await
}

async fn resolve_search_genres_for_query(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    items: &mut [MediaItem],
    media_type: Option<SearchMediaType>,
    query: Option<&str>,
) -> bool {
    let needs_genres = |item: &MediaItem| {
        item.genres.is_none() && media_type.is_none_or(|type_| type_.matches_type(&item.type_))
    };
    let normalized_query = query.map(normalize_search_text).filter(|q| !q.is_empty());
    let year_query = normalized_query
        .as_deref()
        .and_then(split_search_year_query);
    let mut positions = HashMap::new();
    let mut groups = Vec::new();
    for item in items.iter_mut().filter(|item| needs_genres(item)) {
        let priority = normalized_query.as_deref().map_or((false, 0, false), |q| {
            let tier = search_relevance_tier(
                &normalize_search_text(&item.title),
                item.primary_year,
                q,
                year_query,
            );
            (item.matches_search_credit, tier, item.poster.is_some())
        });
        // Same fold as display dedup: one meta fetch serves every casing variant.
        let position = positions
            .entry(catalog_dedup_key(&item.type_, &item.id))
            .or_insert_with(|| {
                groups.push((
                    priority,
                    (item.type_.as_str(), item.id.as_str()),
                    Vec::new(),
                ));
                groups.len() - 1
            });
        if priority > groups[*position].0 {
            groups[*position].0 = priority;
        }
        groups[*position].2.push(&mut item.genres);
    }
    if normalized_query.is_some() {
        groups.sort_by_key(|(priority, ..)| std::cmp::Reverse(*priority));
    }
    let deadline = tokio::time::Instant::now() + SEARCH_GENRE_BUDGET;
    let work = stream::iter(groups).for_each_concurrent(
        SEARCH_GENRE_CONCURRENCY,
        |(_, (type_, id), genres)| async move {
            if let Ok(details) = super::addon_registry::fetch_meta_details_from_addons(
                client,
                snapshot,
                type_,
                id,
                Some(deadline),
            )
            .await
            {
                for genres in genres {
                    genres.clone_from(&details.genres);
                }
            }
        },
    );
    let _ = tokio::time::timeout_at(deadline, work).await;
    items.iter().any(needs_genres)
}

// Search providers can ignore type and genre extras; only verified rows satisfy a typed or filtered search.
fn retain_matching_search_items(
    mut items: Vec<MediaItem>,
    genres: &[String],
    media_type: Option<SearchMediaType>,
) -> Vec<MediaItem> {
    if genres.is_empty() && media_type.is_none() {
        return items;
    }
    items.retain(|item| {
        media_type.is_none_or(|media_type| {
            media_type.matches_type(&item.type_)
                && (media_type != SearchMediaType::Anime
                    || item_has_genre(item, CINEMETA_ANIME_GENRE))
        }) && genres.iter().all(|genre| item_has_genre(item, genre))
    });
    items
}

pub(super) fn catalog_browse_extras(genre: Option<&str>, skip: u32) -> Vec<CatalogExtra> {
    let mut extras = genre
        .and_then(normalize_non_empty)
        .map(|genre| CatalogExtra {
            name: "genre".to_string(),
            value: genre,
        })
        .into_iter()
        .collect::<Vec<_>>();

    if skip > 0 {
        extras.push(CatalogExtra {
            name: "skip".to_string(),
            value: skip.to_string(),
        });
    }

    extras
}

/// Provider year catalog (`genre=<year>` required extra) applies only to a single
/// pinned year on the default Popular feed with no genre filters — Featured keeps
/// feed ordering, anime keeps Animation routing, ranges stay on the feed path.
fn browse_year_catalog(
    feed: SearchFeed,
    media_type: SearchMediaType,
    fetch_genres: &[String],
    year_range: SearchYearRange,
) -> Option<u32> {
    match (feed, media_type, year_range.single_year()) {
        (SearchFeed::Popular, SearchMediaType::Movie | SearchMediaType::Series, Some(year))
            if fetch_genres.is_empty() =>
        {
            Some(year)
        }
        _ => None,
    }
}

async fn fetch_registry_browse_pages(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    media_type: SearchMediaType,
    catalog_id: &str,
    genres: &[Option<&str>],
    skips: &[u32],
    deadline: Option<tokio::time::Instant>,
) -> Vec<Result<CatalogFetchPage, String>> {
    let media_type = media_type.catalog_type();
    let groups = skips
        .iter()
        .flat_map(|skip| genres.iter().map(move |genre| (*skip, *genre)))
        .map(|(skip, genre)| {
            let extras = catalog_browse_extras(genre, skip);
            super::addon_registry::select_catalog_targets(snapshot, media_type, catalog_id, &extras)
                .map(|targets| (targets, extras))
        })
        .collect();
    super::addon_registry::fetch_catalog_pages_for_target_groups(client, groups, deadline).await
}

/// One first page per seed genre, sharing the captured registry and one fetch pool.
/// Keep pages separate: recommendation ranking uses each filtered page's positions.
pub(super) async fn fetch_genre_catalog_pages(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    media_type: &str,
    genres: Vec<String>,
) -> Result<Vec<Result<Vec<MediaItem>, String>>, String> {
    if genres.is_empty() {
        return Ok(Vec::new());
    }
    let media_type = SearchMediaType::parse(Some(media_type))
        .ok_or_else(|| "Media type is required to browse the search catalog.".to_string())?;
    let fetch_genres: Vec<_> = genres
        .into_iter()
        .map(|genre| catalog_fetch_genres(media_type, &normalize_genres(Some(vec![genre]))))
        .collect();
    // A single-genre request routes to one catalog, including anime's Animation fallback.
    let genres: Vec<_> = fetch_genres
        .iter()
        .map(|genres| genres.first().map(String::as_str))
        .collect();
    Ok(fetch_registry_browse_pages(
        snapshot,
        client,
        media_type,
        SearchFeed::Popular.cinemeta_catalog(),
        &genres,
        &[0],
        None,
    )
    .await
    .into_iter()
    .zip(fetch_genres)
    .map(|(page, fetch_genres)| {
        page.map(|page| {
            let mut items = apply_browse_filters(
                retain_titled_catalog_items(page.items),
                media_type,
                &fetch_genres,
                SearchYearRange::resolve(None, None),
            );
            let mut seen = HashSet::new();
            items.retain(|item| seen.insert(catalog_dedup_key(&item.type_, &item.id)));
            items
        })
    })
    .collect())
}

async fn fetch_registry_browse_batches(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    media_type: SearchMediaType,
    catalog_id: &str,
    genres: &[String],
    skips: &[u32],
    deadline: Option<tokio::time::Instant>,
) -> Vec<Result<CatalogFetchPage, String>> {
    let genre_groups: Vec<_> = genres
        .iter()
        .map(|genre| Some(genre.as_str()))
        .chain(genres.is_empty().then_some(None))
        .collect();
    let pages = fetch_registry_browse_pages(
        snapshot,
        client,
        media_type,
        catalog_id,
        &genre_groups,
        skips,
        deadline,
    )
    .await;
    let mut pages = pages.into_iter();
    skips
        .iter()
        .map(|_| {
            let pages: Vec<_> = pages.by_ref().take(genre_groups.len()).collect();
            if deadline.is_some() {
                if let Some(error) = pages.iter().find_map(|page| page.as_ref().err()) {
                    return Err(error.clone());
                }
            }
            super::addon_registry::merge_catalog_pages(pages, "Failed to load catalog.")
        })
        .collect()
}

async fn fetch_browse_page(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    criteria: &SearchCatalogCriteria,
    media_type: SearchMediaType,
    skip: u32,
) -> Result<(CatalogFetchPage, BrowseCursorClaims), String> {
    let feed = criteria.feed;
    // Extra anime genres intersect Animation, not the general-TV genre catalogs.
    let filter_type = criteria
        .media_type
        .filter(|kind| *kind == SearchMediaType::Anime)
        .unwrap_or(media_type);
    let fetch_genres = if filter_type == SearchMediaType::Anime {
        vec![CINEMETA_ANIME_GENRE.to_string()]
    } else {
        criteria.genres.clone()
    };
    // Prefer the provider `year` catalog for a single pinned year; when no enabled
    // addon declares it, use the feed path with a client-side filter. `skip` is a
    // cursor into one result space, so the space is decided once by capability —
    // a fetch outcome cannot flip it or the client resumes with a foreign cursor.
    let mut year_catalog =
        browse_year_catalog(feed, media_type, &fetch_genres, criteria.year_range);
    if let Some(year) = year_catalog {
        let servable = super::addon_registry::select_catalog_targets(
            snapshot,
            media_type.catalog_type(),
            "year",
            &catalog_browse_extras(Some(&year.to_string()), skip),
        )
        .is_ok();
        if !servable {
            year_catalog = None;
        }
    }
    let year_genres = year_catalog.map(|year| [year.to_string()]);
    let catalog_genres = year_genres
        .as_ref()
        .map_or(fetch_genres.as_slice(), |genres| genres.as_slice());
    let catalog_id = if year_catalog.is_some() {
        "year"
    } else {
        feed.cinemeta_catalog()
    };
    let mut fetches = 0;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut claims = HashMap::new();
    let mut next_skip = Some(skip);
    let mut skips = vec![skip];
    let mut deadline = None;
    let mut stride = 0;
    let mut partial = false;
    let filtered = filter_type == SearchMediaType::Anime
        || criteria.year_range.is_active()
        || !criteria.genres.is_empty();

    'scan: loop {
        fetches += skips.len();
        let pages = fetch_registry_browse_batches(
            snapshot,
            client,
            media_type,
            catalog_id,
            catalog_genres,
            &skips,
            deadline,
        )
        .await;
        for (skip, result) in skips.into_iter().zip(pages) {
            // Speculative offsets are consumed only along the confirmed cursor chain.
            if next_skip != Some(skip) {
                break;
            }
            let page = match result {
                Ok(page) => page,
                // Keep the catalog's cursor space on failure: fail an empty
                // browse, or serve gathered items with the last good next_skip.
                Err(error) if claims.is_empty() => return Err(error),
                Err(_) => {
                    partial = true;
                    break 'scan;
                }
            };
            partial |= page.partial;
            next_skip = page.next_skip;
            stride = next_skip
                .and_then(|next| next.checked_sub(skip))
                .unwrap_or(0);
            let previous_claim_count = claims.len();
            claims.extend(page.items.iter().map(|item| {
                (
                    catalog_dedup_key(&item.type_, &item.id),
                    1_u8 << usize::from(media_type != SearchMediaType::Movie),
                )
            }));
            // Replayed pages cannot fill the grid, even when every title is filtered out.
            if claims.len() == previous_claim_count {
                next_skip = None;
            }

            let batch = apply_browse_filters(
                retain_titled_catalog_items(page.items),
                filter_type,
                &criteria.genres,
                criteria.year_range,
            );
            for item in batch {
                let key = catalog_dedup_key(&item.type_, &item.id);
                if seen.insert(key) {
                    items.push(item);
                }
            }

            if next_skip.is_none()
                || stride == 0
                || (!items.is_empty() && (!filtered || stride < BROWSE_PAGE_TARGET as u32))
                || items.len() >= BROWSE_PAGE_TARGET
            {
                break 'scan;
            }
        }
        let deadline =
            *deadline.get_or_insert_with(|| tokio::time::Instant::now() + BROWSE_SCAN_BUDGET);
        if fetches >= MAX_BROWSE_SOURCE_FETCHES || tokio::time::Instant::now() >= deadline {
            break;
        }
        let Some(next) = next_skip else { break };
        let window = if stride >= BROWSE_PAGE_TARGET as u32 {
            BROWSE_LOOKAHEAD_PAGES
        } else {
            1
        };
        skips = (0..window.min(MAX_BROWSE_SOURCE_FETCHES - fetches))
            .filter_map(|index| {
                stride
                    .checked_mul(index as u32)
                    .and_then(|offset| next.checked_add(offset))
            })
            .collect();
    }

    Ok((
        CatalogFetchPage {
            items,
            next_skip,
            partial,
        },
        claims,
    ))
}

/// The all-tab addon branch: one page across every custom-type catalog that
/// accepts the selected genre. Claims carry bit `1 << 2` so the cursor only
/// advances on genuinely new items, like the typed branches.
async fn fetch_addon_browse_page(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    criteria: &SearchCatalogCriteria,
    skip: u32,
) -> Result<(CatalogFetchPage, BrowseCursorClaims), String> {
    let mut any_targets = false;
    let groups = criteria
        .genres
        .iter()
        .map(|genre| {
            let extras = catalog_browse_extras(Some(genre), skip);
            match super::addon_registry::select_addon_catalog_targets(snapshot, &extras) {
                Ok(targets) => {
                    any_targets = true;
                    Ok((targets, extras))
                }
                Err(error) => Err(error),
            }
        })
        .collect();
    // An empty source space is deterministic, not transient — exhaust the
    // branch instead of preserving a cursor that can never succeed.
    if !any_targets {
        return Ok((CatalogFetchPage::default(), HashMap::new()));
    }
    let page = super::addon_registry::merge_catalog_pages(
        super::addon_registry::fetch_catalog_pages_for_target_groups(client, groups, None).await,
        "Failed to load catalog.",
    )?;

    let claims = page
        .items
        .iter()
        .map(|item| (catalog_dedup_key(&item.type_, &item.id), 1_u8 << 2))
        .collect();
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for item in apply_browse_filters(
        retain_titled_catalog_items(page.items),
        SearchMediaType::Movie,
        &criteria.genres,
        criteria.year_range,
    ) {
        if seen.insert(catalog_dedup_key(&item.type_, &item.id)) {
            items.push(item);
        }
    }
    Ok((CatalogFetchPage { items, ..page }, claims))
}

fn merge_all_browse_pages(
    continuation: SearchCatalogContinuation,
    movie: Option<Result<(CatalogFetchPage, BrowseCursorClaims), String>>,
    series: Option<Result<(CatalogFetchPage, BrowseCursorClaims), String>>,
    addon: Option<Result<(CatalogFetchPage, BrowseCursorClaims), String>>,
) -> Result<SearchCatalogPage, String> {
    let cursors = continuation.all_cursors.unwrap_or_default();
    let mut next = AllBrowseCursors::default();
    let mut pages = [Vec::new(), Vec::new(), Vec::new()];
    let mut claims = HashMap::new();
    let mut succeeded = false;
    let mut partial = false;
    let mut first_error = None;
    for (index, skip, outcome) in [
        (0, cursors.movie, movie),
        (1, cursors.series, series),
        (2, cursors.addon, addon),
    ] {
        let Some(skip) = skip else { continue };
        let cursor = match index {
            0 => &mut next.movie,
            1 => &mut next.series,
            _ => &mut next.addon,
        };
        match outcome {
            Some(Ok((page, page_claims))) => {
                succeeded = true;
                partial |= page.partial;
                *cursor = page.next_skip.filter(|next_skip| *next_skip > skip);
                pages[index] = page.items;
                claims.reserve(page_claims.len());
                for (key, claimants) in page_claims {
                    *claims.entry(key).or_default() |= claimants;
                }
            }
            Some(Err(error)) => {
                *cursor = Some(skip);
                first_error.get_or_insert(error);
            }
            // The first page's grace deferred this branch to pagination.
            None => *cursor = Some(skip),
        }
    }
    if !succeeded {
        return Err(first_error.unwrap_or_else(|| "Failed to load catalog.".into()));
    }

    let items = interleave_catalog_items(pages);
    let mut page = finish_catalog_page(items, continuation, None, Some(next), None, claims);
    page.partial = partial || first_error.is_some();
    Ok(page)
}

pub(super) fn finish_catalog_page(
    mut items: Vec<MediaItem>,
    previous: SearchCatalogContinuation,
    next_skip: Option<u32>,
    all_cursors: Option<AllBrowseCursors>,
    search_cursors: Option<Vec<SearchSourceCursor>>,
    claims: BrowseCursorClaims,
) -> SearchCatalogPage {
    let sent_query = previous.sent_query;
    let mut seen: HashSet<String> = previous.seen_keys.into_iter().collect();
    let mut source_pages: HashSet<String> = previous.source_pages.into_iter().collect();
    // A fresh page can overlap titles already displayed by another branch.
    // Check each branch's unfiltered page identity before deduplicating cards.
    let [mut added_movie, mut added_series, mut added_addon] = std::array::from_fn(|index| {
        let keys: Vec<_> = claims
            .iter()
            .filter_map(|(key, branches)| (branches & (1 << index) != 0).then_some(key.as_str()))
            .collect();
        !keys.is_empty()
            && source_pages.len() < MAX_CATALOG_SEEN_KEYS
            && source_pages.insert(format!(
                "{}:{}",
                hash_segment(&("browse", index)),
                catalog_page_hash(keys)
            ))
    });
    items.retain(|item| {
        if seen.len() >= MAX_CATALOG_SEEN_KEYS
            || !seen.insert(catalog_dedup_key(&item.type_, &item.id))
        {
            return false;
        }
        let type_ = super::js_trim(&item.type_);
        let is_movie = type_.eq_ignore_ascii_case("movie");
        let is_series = type_.eq_ignore_ascii_case("series");
        added_movie |= is_movie;
        added_series |= is_series;
        added_addon |= !is_movie && !is_series;
        true
    });
    let continuation = SearchCatalogContinuation {
        skip: next_skip.filter(|next| {
            (!items.is_empty() || added_movie || added_series)
                && previous.skip.is_some_and(|skip| *next > skip)
        }),
        all_cursors: all_cursors.map(|cursors| {
            let previous = previous.all_cursors.unwrap_or_default();
            AllBrowseCursors {
                movie: cursors
                    .movie
                    .filter(|skip| Some(*skip) == previous.movie || added_movie),
                series: cursors
                    .series
                    .filter(|skip| Some(*skip) == previous.series || added_series),
                addon: cursors
                    .addon
                    .filter(|skip| Some(*skip) == previous.addon || added_addon),
            }
        }),
        // Display deduplication must not stop a different source's advancing pages.
        search_cursors: search_cursors.map(|cursors| {
            cursors
                .into_iter()
                .filter(|cursor| {
                    cursor.retry
                        || cursor.page_hash.as_ref().is_some_and(|hash| {
                            source_pages.len() < MAX_CATALOG_SEEN_KEYS
                                && source_pages.insert(format!("{}:{hash}", cursor.key))
                        })
                })
                .collect()
        }),
        sent_query,
        source_pages: source_pages.into_iter().collect(),
        seen_keys: seen.into_iter().collect(),
    };
    SearchCatalogPage {
        exhausted: continuation.is_exhausted(),
        items,
        continuation,
        partial: false,
    }
}

#[command]
pub async fn query_search_catalog(
    app: AppHandle,
    client: State<'_, AddonResourceClient>,
    registry: State<'_, StreamRequestRegistry>,
    request: SearchCatalogRequest,
    request_id: Option<String>,
) -> Result<SearchCatalogPage, super::addon_registry::AddonResourceError> {
    let work = query_search_catalog_for_request(&app, &client, request);
    let Some(request_id) = request_id else {
        return Ok(work.await?);
    };
    let (_guard, mut cancellation) = registry.register(request_id)?;
    tokio::select! {
        biased;
        _ = cancellation.wait_for(|cancelled| *cancelled) => Err("Catalog request cancelled.".to_string().into()),
        result = work => Ok(result?),
    }
}

async fn query_search_catalog_for_request(
    app: &AppHandle,
    client: &AddonResourceClient,
    request: SearchCatalogRequest,
) -> Result<SearchCatalogPage, String> {
    let allow_partial = request.allow_partial_first_page && request.continuation.is_none();
    let criteria = build_search_criteria(request)?;

    if criteria.continuation.is_exhausted() {
        return Ok(SearchCatalogPage {
            items: Vec::new(),
            continuation: criteria.continuation,
            exhausted: true,
            partial: false,
        });
    }

    if criteria.query.is_some() {
        return fetch_query_results(app, client, criteria).await;
    }

    let snapshot = super::addon_registry::load_enabled_addons_snapshot(app).await?;
    if let Some(cursors) = criteria.continuation.all_cursors {
        return fetch_all_browse_page(&snapshot, client, criteria, cursors, allow_partial).await;
    }

    let skip = criteria.continuation.skip.unwrap_or(0);
    let media_type = criteria
        .media_type
        .ok_or_else(|| "Media type is required to browse the search catalog.".to_string())?;
    let (page, claims) = fetch_browse_page(&snapshot, client, &criteria, media_type, skip).await?;
    let mut result = finish_catalog_page(
        page.items,
        criteria.continuation,
        page.next_skip,
        None,
        None,
        claims,
    );
    result.partial = page.partial;
    Ok(result)
}

async fn fetch_all_browse_page(
    snapshot: &[AddonConfig],
    client: &AddonResourceClient,
    mut criteria: SearchCatalogCriteria,
    cursors: AllBrowseCursors,
    allow_partial: bool,
) -> Result<SearchCatalogPage, String> {
    let addon_skip = cursors.addon.filter(|_| criteria.media_type.is_none());
    criteria.continuation.all_cursors = Some(AllBrowseCursors {
        addon: addon_skip,
        ..cursors
    });
    let skips = [cursors.movie, cursors.series, addon_skip];
    let active = skips
        .into_iter()
        .enumerate()
        .filter_map(|(branch, skip)| Some((branch, skip?)));
    let work = stream::iter(active)
        .map(|(branch, skip)| {
            let criteria = &criteria;
            async move {
                let page = match branch {
                    0 => {
                        fetch_browse_page(snapshot, client, criteria, SearchMediaType::Movie, skip)
                            .await
                    }
                    1 => {
                        fetch_browse_page(snapshot, client, criteria, SearchMediaType::Series, skip)
                            .await
                    }
                    _ => fetch_addon_browse_page(snapshot, client, criteria, skip).await,
                };
                (branch, page)
            }
        })
        .buffer_unordered(skips.len());
    let mut pages = [None, None, None];
    for (branch, page) in collect_with_deadline(work, CATALOG_STRAGGLER_GRACE, |(_, page)| {
        allow_partial && page.as_ref().is_ok_and(|(page, _)| !page.items.is_empty())
    })
    .await
    {
        pages[branch] = Some(page);
    }
    let [movie, series, addon] = pages;
    merge_all_browse_pages(criteria.continuation, movie, series, addon)
}

#[cfg(test)]
mod tests;
