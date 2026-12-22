use super::addon_registry::load_enabled_addons_snapshot;
use super::browse_genre_commands::build_browse_genres;
use super::js_trim;
use super::media_normalization::normalize_media_item;
use super::media_type::normalize_watch_progress_type;
use super::playback_state::PLAYBACK_RESUME_STORE_FILE;
use super::resume_store::ResumeStore;
use super::search_commands::fetch_genre_catalog_pages;
use super::store_helpers::{load_watch_statuses_map, normalize_library_item};
use crate::operational_log::{field, log_warn};
use crate::providers::anime_ids::{parse_anime_id, AnimeId};
use crate::providers::anime_recommendations::{anime_recommendations, AnimeRecommendation};
use crate::providers::enrichment::EnrichmentClient;
use crate::providers::{
    addon_resource::AddonResourceClient, first_ascii_year_run, MediaDetails, MediaItem,
};
use futures_util::stream::{FuturesOrdered, StreamExt};
use std::collections::{hash_map::Entry, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;
use tauri::{command, AppHandle, State};

const MAX_SIMILAR_TITLES: usize = 20;
const MAX_SEED_GENRES: usize = 3;
const WATCHED_TITLES_TIMEOUT: Duration = Duration::from_secs(1);
const ANIME_RECOMMENDATIONS_TIMEOUT: Duration = Duration::from_secs(4);
const YEAR_SPAN: f64 = 25.0;
const RANK_SPAN: usize = 50;
const STOPWORDS: &[&str] = &[
    "about", "after", "all", "also", "and", "are", "been", "before", "being", "but", "can",
    "during", "for", "from", "had", "has", "have", "her", "hers", "him", "his", "how", "into",
    "its", "more", "not", "one", "only", "other", "our", "out", "part", "she", "some", "than",
    "that", "the", "their", "them", "then", "there", "these", "they", "this", "those", "through",
    "two", "was", "were", "what", "when", "where", "which", "who", "will", "with", "would", "you",
    "your",
];

fn lower_genres(item: &MediaItem) -> BTreeSet<String> {
    item.genres
        .iter()
        .flatten()
        .map(|genre| js_trim(genre).to_lowercase())
        .filter(|genre| !genre.is_empty())
        .collect()
}

/// Anime-database metadata (Kitsu, MAL, AniList) rarely tags `Animation` itself.
fn is_animated(id: &str, genres: &BTreeSet<String>) -> bool {
    genres.contains("animation") || genres.contains("anime") || parse_anime_id(id).is_some()
}

fn tokens(value: &str) -> BTreeSet<String> {
    value
        .to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3 && STOPWORDS.binary_search(word).is_err())
        .map(str::to_string)
        .collect()
}

struct IdfWeights<'a> {
    weights: HashMap<&'a str, f64>,
    unseen: f64,
}

impl<'a> IdfWeights<'a> {
    fn new(documents: impl Iterator<Item = (&'a str, &'a BTreeSet<String>)>) -> Self {
        let mut ids = HashSet::new();
        let mut seen = HashSet::new();
        let mut frequencies = HashMap::<&str, usize>::new();
        for (id, terms) in documents {
            ids.insert(id);
            for term in terms {
                // Overlapping seed pages must not make a title count as several documents.
                if seen.insert((id, term.as_str())) {
                    *frequencies.entry(term.as_str()).or_default() += 1;
                }
            }
        }
        let count = ids.len() as f64;
        Self {
            weights: frequencies
                .into_iter()
                .map(|(term, frequency)| (term, (1.0 + count / (1.0 + frequency as f64)).ln()))
                .collect(),
            unseen: (1.0 + count).ln(),
        }
    }

    fn weight(&self, term: &str) -> f64 {
        self.weights.get(term).copied().unwrap_or(self.unseen)
    }
}

fn weighted_jaccard(
    source: &BTreeSet<String>,
    candidate: &BTreeSet<String>,
    weights: &IdfWeights<'_>,
) -> f64 {
    let shared: f64 = source
        .intersection(candidate)
        .map(|term| weights.weight(term))
        .sum();
    let union: f64 = source
        .union(candidate)
        .map(|term| weights.weight(term))
        .sum();
    shared / union
}

fn weighted_norm_squared(terms: &BTreeSet<String>, weights: &IdfWeights<'_>) -> f64 {
    terms.iter().map(|term| weights.weight(term).powi(2)).sum()
}

fn cosine_similarity(
    source: &BTreeSet<String>,
    candidate: &BTreeSet<String>,
    weights: &IdfWeights<'_>,
    source_norm_squared: f64,
) -> Option<f64> {
    if source.is_empty() || candidate.is_empty() {
        return None;
    }
    let shared: f64 = source
        .intersection(candidate)
        .map(|term| weights.weight(term).powi(2))
        .sum();
    if shared == 0.0 {
        return Some(0.0);
    }
    Some(
        (shared / (source_norm_squared * weighted_norm_squared(candidate, weights)).sqrt())
            .clamp(0.0, 1.0),
    )
}

fn primary_year(item: &MediaItem) -> Option<u32> {
    // Preserve the recommendation policy's first four-digit year, including
    // historical dates outside the search catalog's narrower year bounds.
    item.year.as_deref().and_then(first_ascii_year_run)
}

fn recommendation_title_key(title: &str) -> String {
    title
        .to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

struct Candidate {
    item: Option<MediaItem>,
    genres: BTreeSet<String>,
    description: BTreeSet<String>,
    title: BTreeSet<String>,
    catalog_index: usize,
    recommendation_rank: usize,
}

impl Candidate {
    fn item(&self) -> &MediaItem {
        self.item.as_ref().expect("candidate has not been consumed")
    }
}

struct RankedTitle {
    candidate_index: usize,
    score: f64,
    watched: bool,
}

fn rank_similar_titles(
    source: &MediaItem,
    lists: Vec<Vec<MediaItem>>,
    watched: &HashSet<String>,
    recommendations: &[AnimeRecommendation],
) -> Vec<MediaItem> {
    let source_genres = lower_genres(source);
    if source_genres.is_empty() {
        return Vec::new();
    }
    let source_year = primary_year(source);
    let source_type = normalize_watch_progress_type(&source.type_);
    let source_animated = is_animated(&source.id, &source_genres);
    let require_shared_theme = source_animated
        && source_type.as_deref() == Some("series")
        && source_genres
            .iter()
            .any(|genre| !matches!(genre.as_str(), "animation" | "anime"));
    let source_description = tokens(source.description.as_deref().unwrap_or_default());
    let source_title = tokens(&source.title);
    let mut aliases = HashMap::<String, Option<usize>>::new();
    for (rank, recommendation) in recommendations.iter().enumerate() {
        for title in &recommendation.titles {
            let key = recommendation_title_key(title);
            if !key.is_empty() {
                aliases
                    .entry(key)
                    .and_modify(|existing| {
                        if *existing != Some(rank) {
                            *existing = None;
                        }
                    })
                    .or_insert(Some(rank));
            }
        }
    }
    // A title alias cannot choose between two distinct addon identities.
    if !aliases.is_empty() {
        let mut ids = HashMap::<String, &str>::new();
        for item in lists.iter().flatten() {
            let key = recommendation_title_key(&item.title);
            let Some(rank) = aliases.get_mut(&key) else {
                continue;
            };
            if rank.is_some() && ids.insert(key, &item.id).is_some_and(|id| id != item.id) {
                *rank = None;
            }
        }
    }
    let mut candidates = Vec::new();
    for list in lists {
        for (index, candidate) in list.into_iter().enumerate() {
            let Some(candidate_type) = normalize_watch_progress_type(&candidate.type_) else {
                continue;
            };
            if candidate.id == source.id || Some(candidate_type) != source_type {
                continue;
            }
            let direct_rank = if recommendations.is_empty() {
                None
            } else {
                let candidate_anime_id = parse_anime_id(&candidate.id);
                recommendations
                    .iter()
                    .position(|recommendation| match candidate_anime_id {
                        Some(AnimeId::AniList(id)) => id == recommendation.anilist_id,
                        Some(AnimeId::Mal(id)) => Some(id) == recommendation.mal_id,
                        _ => false,
                    })
            };
            let genres = lower_genres(&candidate);
            if direct_rank.is_none()
                && (is_animated(&candidate.id, &genres) != source_animated
                    || genres.is_disjoint(&source_genres))
            {
                continue;
            }
            let recommendation_rank = direct_rank
                .or_else(|| {
                    if aliases.is_empty() {
                        return None;
                    }
                    aliases
                        .get(&recommendation_title_key(&candidate.title))
                        .copied()
                        .flatten()
                })
                .unwrap_or(recommendations.len());
            if require_shared_theme
                && recommendation_rank == recommendations.len()
                && !source_genres
                    .intersection(&genres)
                    .any(|genre| !matches!(genre.as_str(), "animation" | "anime"))
            {
                continue;
            }
            candidates.push(Candidate {
                recommendation_rank,
                description: tokens(candidate.description.as_deref().unwrap_or_default()),
                title: tokens(&candidate.title),
                genres,
                catalog_index: index,
                item: Some(candidate),
            });
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let weights = |terms: fn(&Candidate) -> &BTreeSet<String>| {
        IdfWeights::new(
            candidates
                .iter()
                .map(|candidate| (candidate.item().id.as_str(), terms(candidate))),
        )
    };
    let genre_weights = weights(|candidate| &candidate.genres);
    let description_weights = weights(|candidate| &candidate.description);
    let title_weights = weights(|candidate| &candidate.title);
    // Keep the squared norms so the denominator's floating-point evaluation
    // remains identical while the invariant source work happens only once.
    let source_description_norm_squared =
        weighted_norm_squared(&source_description, &description_weights);
    let source_title_norm_squared = weighted_norm_squared(&source_title, &title_weights);
    let mut indices = HashMap::<&str, usize>::new();
    let mut ranked = Vec::<RankedTitle>::new();
    for (candidate_index, candidate) in candidates.iter().enumerate() {
        let item = candidate.item();
        let genre_score = weighted_jaccard(&source_genres, &candidate.genres, &genre_weights);
        let content_score = cosine_similarity(
            &source_description,
            &candidate.description,
            &description_weights,
            source_description_norm_squared,
        );
        let title_score = cosine_similarity(
            &source_title,
            &candidate.title,
            &title_weights,
            source_title_norm_squared,
        )
        .unwrap_or(0.0);
        let year_score = match (source_year, primary_year(item)) {
            (Some(source_year), Some(year)) => {
                1.0 - f64::from(source_year.abs_diff(year)).min(YEAR_SPAN) / YEAR_SPAN
            }
            _ => 0.5,
        };
        let rank_score = 1.0 - candidate.catalog_index.min(RANK_SPAN) as f64 / RANK_SPAN as f64;
        let base_score =
            genre_score * 0.40 + title_score * 0.10 + year_score * 0.15 + rank_score * 0.10;
        // Missing descriptions leave the known signals' relative weights unchanged.
        let score = content_score.map_or(base_score / 0.75, |content| base_score + content * 0.25);
        let entry = RankedTitle {
            candidate_index,
            score,
            watched: watched.contains(&item.id),
        };
        match indices.entry(item.id.as_str()) {
            Entry::Occupied(index) => {
                let existing = &mut ranked[*index.get()];
                let existing_rank = candidates[existing.candidate_index].recommendation_rank;
                if candidate.recommendation_rank < existing_rank
                    || (candidate.recommendation_rank == existing_rank && score > existing.score)
                {
                    *existing = entry;
                }
            }
            Entry::Vacant(index) => {
                index.insert(ranked.len());
                ranked.push(entry);
            }
        }
    }

    // Stable ties retain first appearance across seed pages, including when
    // a later page supplies a better copy of the same title.
    ranked.sort_by(|a, b| {
        a.watched
            .cmp(&b.watched)
            .then_with(|| {
                candidates[a.candidate_index]
                    .recommendation_rank
                    .cmp(&candidates[b.candidate_index].recommendation_rank)
            })
            .then_with(|| b.score.total_cmp(&a.score))
    });
    ranked
        .into_iter()
        .take(MAX_SIMILAR_TITLES)
        .map(|entry| {
            candidates[entry.candidate_index]
                .item
                .take()
                .expect("ranked candidate is unique")
        })
        .collect()
}

fn ranked_catalog_pages(
    source: &MediaItem,
    pages: Vec<Result<Vec<MediaItem>, String>>,
    watched: &HashSet<String>,
    recommendations: &[AnimeRecommendation],
) -> Result<Vec<MediaItem>, String> {
    let mut lists = Vec::new();
    let mut first_error = None;
    for page in pages {
        match page {
            Ok(page) => lists.push(page),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if lists.is_empty() {
        if let Some(error) = first_error {
            return Err(error);
        }
    }
    Ok(rank_similar_titles(source, lists, watched, recommendations))
}

/// Animated series browse the anime catalog so recommendations stay animated.
fn similar_titles_media_type(source: &MediaItem, source_genres: &BTreeSet<String>) -> &'static str {
    if normalize_watch_progress_type(&source.type_).as_deref() == Some("movie") {
        "movie"
    } else if is_animated(&source.id, source_genres) {
        "anime"
    } else {
        "series"
    }
}

fn similar_titles_seed_genres(source: &MediaItem, supported: &[String]) -> Vec<String> {
    let anime = similar_titles_media_type(source, &lower_genres(source)) == "anime";
    let supported: HashMap<String, &str> = supported
        .iter()
        .filter_map(|genre| {
            let trimmed = js_trim(genre);
            (!anime || !trimmed.eq_ignore_ascii_case("animation"))
                .then(|| (trimmed.to_lowercase(), trimmed))
        })
        .collect();
    let mut seeds: Vec<String> = Vec::with_capacity(MAX_SEED_GENRES);
    for genre in source.genres.iter().flatten() {
        if let Some(&declared) = supported.get(&js_trim(genre).to_lowercase()) {
            if !seeds.iter().any(|seed| seed == declared) {
                seeds.push(declared.to_string());
            }
        }
    }
    // Broad genres return near-identical pages; spend the fetch budget on
    // specific ones first (stable sort keeps the source order otherwise).
    seeds.sort_by_key(|genre| {
        genre.eq_ignore_ascii_case("drama") || genre.eq_ignore_ascii_case("comedy")
    });
    seeds.truncate(MAX_SEED_GENRES - usize::from(anime));
    if anime {
        // Ordinary genre pages can contain no animated titles in their first page.
        seeds.push("Animation".to_string());
    }
    seeds
}

fn watch_seed(details: &MediaDetails, requested_id: &str) -> Option<MediaItem> {
    let seed = normalize_media_item(MediaItem {
        id: requested_id.to_owned(),
        type_: details.type_.clone(),
        title: details.title.clone(),
        year: details.year.clone(),
        genres: details.genres.clone(),
        poster: details.poster.clone(),
        backdrop: None,
        logo: None,
        description: details.description.clone(),
        primary_year: None,
        display_year: None,
        matches_search_credit: false,
        catalog_genre: None,
    });
    (!seed.title.is_empty()
        && seed
            .genres
            .as_ref()
            .is_some_and(|genres| !genres.is_empty()))
    .then_some(seed)
}

#[command]
pub async fn get_recent_watch_seed(
    app: AppHandle,
    client: State<'_, AddonResourceClient>,
) -> Result<Option<MediaItem>, String> {
    let resume_path = super::resolve_store_path(&app, PLAYBACK_RESUME_STORE_FILE)?;
    let titles = super::run_blocking_op(
        tokio::time::Instant::now() + super::BLOCKING_OP_TIMEOUT,
        "Recent watch history read timed out.",
        move || ResumeStore::load_recent_titles(&resume_path),
    )
    .await?;
    let mut candidates: FuturesOrdered<_> = titles
        .iter()
        .map(|(media_type, id)| {
            let details = super::media_commands::fetch_media_details_shared_inner(
                &app,
                &client,
                media_type,
                id,
                super::addon_registry::MetaPreference::FirstValid,
            );
            async move { (id, details.await) }
        })
        .collect();
    let mut first_error = None;
    let mut loaded_any = false;
    while let Some((id, result)) = candidates.next().await {
        match result {
            Ok(details) => {
                if let Some(seed) = watch_seed(&details, id) {
                    return Ok(Some(seed));
                }
                loaded_any = true;
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    // Only a total metadata outage is an error; titles without genres mean "nothing to seed".
    match first_error {
        Some(error) if !loaded_any => Err(error),
        _ => Ok(None),
    }
}

fn watched_title_ids(
    resume_path: &Path,
    media_type: &str,
    status_store: &super::DurableStore,
) -> Result<HashSet<String>, String> {
    let mut watched = match normalize_watch_progress_type(media_type) {
        Some(media_type) => ResumeStore::load_watched_title_ids(resume_path, &media_type)?,
        None => HashSet::new(),
    };
    watched.extend(
        load_watch_statuses_map(status_store)?
            .into_iter()
            .filter_map(|(id, status)| (status == "watched").then_some(id)),
    );
    Ok(watched)
}

/// Fetch and rank inside Rust: seed selection reads the same manifest snapshot the
/// catalog fetch uses; only the bounded recommendation rail crosses IPC.
#[command]
pub async fn query_similar_titles(
    app: AppHandle,
    client: State<'_, AddonResourceClient>,
    enrichment: State<'_, EnrichmentClient>,
    source: MediaItem,
) -> Result<Vec<MediaItem>, String> {
    let source = normalize_library_item(source)
        .ok_or_else(|| "Invalid media item for similar titles.".to_string())?;
    let source_genres = lower_genres(&source);
    let media_type = similar_titles_media_type(&source, &source_genres);
    let addons = load_enabled_addons_snapshot(&app).await?;
    let browse_genres = build_browse_genres(&addons);
    let supported = if media_type == "movie" {
        &browse_genres.movie
    } else {
        &browse_genres.series
    };
    let seed_genres = similar_titles_seed_genres(&source, supported);
    if seed_genres.is_empty() {
        return Ok(Vec::new());
    }
    let resume_path = super::resolve_store_path(&app, PLAYBACK_RESUME_STORE_FILE);
    let source_type = source.type_.clone();
    let mut watched = std::pin::pin!(super::with_store(
        app.clone(),
        super::WATCH_STATUS_STORE_FILE,
        move |status_store| watched_title_ids(&resume_path?, &source_type, &status_store),
    ));
    let (pages, watched) = {
        let fetch_pages = fetch_genre_catalog_pages(&addons, &client, media_type, seed_genres);
        let fetch_recommendations = async {
            if !is_animated(&source.id, &source_genres) {
                return Vec::new();
            }
            tokio::time::timeout(
                ANIME_RECOMMENDATIONS_TIMEOUT,
                anime_recommendations(&enrichment, &source.id),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
        };
        let mut pages = std::pin::pin!(async { tokio::join!(fetch_pages, fetch_recommendations) });
        // Watched demotion is advisory: a busy store gate gets only a short window
        // past the catalogs instead of its full budget.
        tokio::select! {
            watched = &mut watched => (pages.await, watched),
            pages = &mut pages => {
                let watched = tokio::time::timeout(WATCHED_TITLES_TIMEOUT, watched)
                    .await
                    .unwrap_or_else(|_| Err("Watched titles read timed out.".to_string()));
                (pages, watched)
            }
        }
    };
    let watched = watched.unwrap_or_else(|error| {
        log_warn(
            "similar-titles",
            "query_similar_titles",
            "watched-titles-fallback",
            &[field("error", &error)],
        );
        HashSet::new()
    });
    let (pages, recommendations) = pages;
    let pages = pages?;
    tokio::task::spawn_blocking(move || {
        ranked_catalog_pages(&source, pages, &watched, &recommendations)
    })
    .await
    .map_err(|error| {
        log_warn(
            "similar-titles",
            "query_similar_titles",
            "ranking-task-failed",
            &[field("error", error)],
        );
        "Similar titles ranking task failed.".to_string()
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{
        test_addon, test_media_item, test_progress, test_store, TestHttpServer,
    };

    fn item(id: &str, genres: &[&str], year: Option<&str>) -> MediaItem {
        MediaItem {
            genres: Some(genres.iter().map(|genre| (*genre).to_string()).collect()),
            year: year.map(str::to_string),
            ..test_media_item(id, "series")
        }
    }

    fn described_item(id: &str, genres: &[&str], description: &str) -> MediaItem {
        MediaItem {
            description: Some(description.to_string()),
            ..item(id, genres, None)
        }
    }

    #[test]
    fn anilist_votes_prioritize_playable_matches_before_truncation_and_keep_watched_demotion() {
        let source = item("source", &["Animation", "Adventure"], None);
        let mut candidates: Vec<_> = (0..25)
            .map(|index| MediaItem {
                title: format!("Catalog {index}"),
                ..item(&format!("tt{index}"), &["Animation", "Adventure"], None)
            })
            .collect();
        candidates.extend([
            MediaItem {
                title: "Hunter x Hunter (2011)".into(),
                ..item("kitsu:7205", &["Animation", "Adventure"], None)
            },
            MediaItem {
                title: "Different provider title".into(),
                ..item("mal:20", &["Anime"], None)
            },
            MediaItem {
                title: "Hunter x Hunter (1999)".into(),
                ..item("kitsu:10", &["Animation", "Adventure"], None)
            },
        ]);
        let recommendations = [
            AnimeRecommendation {
                anilist_id: 11061,
                mal_id: Some(11061),
                titles: vec!["Hunter x Hunter (2011)".into()],
            },
            AnimeRecommendation {
                anilist_id: 20,
                mal_id: Some(20),
                titles: vec!["Naruto".into()],
            },
        ];
        let unwatched = rank_similar_titles(
            &source,
            vec![candidates.clone()],
            &HashSet::new(),
            &recommendations,
        );
        assert_eq!(unwatched[0].id, "kitsu:7205");
        assert_eq!(unwatched[1].id, "mal:20");
        let watched = HashSet::from(["kitsu:7205".to_string()]);
        let ranked = rank_similar_titles(&source, vec![candidates], &watched, &recommendations);
        assert_eq!(ranked.len(), MAX_SIMILAR_TITLES);
        assert_eq!(ranked[0].id, "mal:20");
        assert!(!ranked.iter().any(|item| item.id == "kitsu:7205"));
        assert!(!ranked.iter().any(|item| item.id == "kitsu:10"));
    }

    #[test]
    fn duplicate_catalog_copies_keep_the_verified_anilist_match() {
        let source = MediaItem {
            title: "Close local match".into(),
            ..item(
                "source",
                &["Animation", "Adventure", "Mystery"],
                Some("2024"),
            )
        };
        let recommended = MediaItem {
            title: "Community recommendation".into(),
            ..item("kitsu:20", &["Animation"], Some("1990"))
        };
        let local_match = MediaItem {
            title: source.title.clone(),
            ..item(
                "kitsu:20",
                &["Animation", "Adventure", "Mystery"],
                Some("2024"),
            )
        };
        let recommendations = [AnimeRecommendation {
            anilist_id: 20,
            mal_id: Some(20),
            titles: vec![recommended.title.clone()],
        }];
        for copies in [
            vec![recommended.clone(), local_match.clone()],
            vec![local_match, recommended],
        ] {
            let ranked =
                rank_similar_titles(&source, vec![copies], &HashSet::new(), &recommendations);
            assert_eq!(ranked.len(), 1);
            assert_eq!(ranked[0].title, "Community recommendation");
        }
    }

    #[test]
    fn anime_aliases_do_not_guess_between_remakes_or_live_action_titles() {
        let source = item("source", &["Animation", "Adventure"], None);
        let make = |id: &str, title: &str, genres: &[&str]| MediaItem {
            title: title.into(),
            ..item(id, genres, None)
        };
        let recommendations = [AnimeRecommendation {
            anilist_id: 20,
            mal_id: Some(20),
            titles: vec!["Naruto".into()],
        }];
        let ranked = rank_similar_titles(
            &source,
            vec![vec![
                make("base", "A different title", &["Animation", "Adventure"]),
                make("remake", "Naruto", &["Animation", "Adventure"]),
                make("original", "Naruto", &["Animation", "Adventure"]),
                make("live", "Naruto", &["Adventure"]),
            ]],
            &HashSet::new(),
            &recommendations,
        );
        assert_eq!(ranked[0].id, "base");
        assert_eq!(ranked.len(), 3);
        let ranked = rank_similar_titles(
            &source,
            vec![
                vec![
                    make("base", "A different title", &["Animation", "Adventure"]),
                    make("playable", "NARUTO", &["Animation", "Adventure"]),
                ],
                vec![MediaItem {
                    type_: "movie".into(),
                    ..make("movie", "Naruto", &["Animation", "Adventure"])
                }],
            ],
            &HashSet::new(),
            &recommendations,
        );
        assert_eq!(ranked[0].id, "base");
        assert_eq!(ranked.len(), 2);
        let ranked = rank_similar_titles(
            &source,
            vec![vec![
                make("base", "A different title", &["Animation", "Adventure"]),
                make("playable", "NARUTO", &["Animation", "Adventure"]),
            ]],
            &HashSet::new(),
            &recommendations,
        );
        assert_eq!(ranked[0].id, "playable");
    }

    #[test]
    fn anime_database_sources_stay_animated_without_an_animation_genre() {
        let source = item("kitsu:1376", &["Action", "Adventure"], None);
        assert_eq!(
            similar_titles_media_type(&source, &lower_genres(&source)),
            "anime"
        );
        let ranked = rank_similar_titles(
            &source,
            vec![vec![
                item("live", &["Action", "Adventure"], None),
                item("animated", &["Animation", "Action"], None),
                item("kitsu:12", &["Adventure"], None),
            ]],
            &HashSet::new(),
            &[],
        );
        let mut ids: Vec<_> = ranked.iter().map(|item| item.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["animated", "kitsu:12"]);
    }

    #[test]
    fn stopwords_stay_sorted_for_binary_search() {
        assert!(STOPWORDS.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[tokio::test]
    async fn genre_pages_keep_anime_filters_and_per_genre_ranking_positions() {
        let body = r#"{"metas":[
            {"id":"live","name":"Match","type":"series","genres":["Mystery","Thriller"]},
            {"id":"untitled","name":" ","type":"series","genres":["Animation","Mystery"]},
            {"id":"m0","name":"Match","type":"series","genres":["Animation","Mystery"]},
            {"id":"m1","name":"Match","type":"series","genres":["Animation","Mystery"]},
            {"id":"t0","name":"Match","type":"series","genres":["Animation","Thriller"]},
            {"id":"t1","name":"Match","type":"series","genres":["Animation","Thriller"]},
            {"id":"unrelated","name":"Match","type":"series","genres":["Animation","Comedy"]}
        ]}"#;
        let server = TestHttpServer::new(vec![(200, body, None); 4]);
        let snapshot = [super::super::config_store::AddonConfig {
            url: server.url.clone(),
            ..test_addon("catalog", "Catalog")
        }];
        let client = AddonResourceClient::new();
        let pages = fetch_genre_catalog_pages(
            &snapshot,
            &client,
            "anime",
            ["Mystery", "Thriller", "Crime"]
                .map(str::to_string)
                .to_vec(),
        )
        .await
        .unwrap();
        let ids: Vec<Vec<_>> = pages
            .iter()
            .map(|page| {
                page.as_ref()
                    .unwrap()
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect()
            })
            .collect();
        assert_eq!(ids, [vec!["m0", "m1"], vec!["t0", "t1"], vec![]]);
        let source = MediaItem {
            title: "Match".into(),
            ..item("source", &["Animation", "Mystery", "Thriller"], None)
        };
        let ranked = ranked_catalog_pages(&source, pages, &HashSet::new(), &[]).unwrap();
        assert_eq!(
            ranked
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["m0", "t0", "m1", "t1"]
        );
        let animation =
            fetch_genre_catalog_pages(&snapshot, &client, "anime", vec!["Animation".into()])
                .await
                .unwrap();
        assert_eq!(
            animation[0]
                .as_ref()
                .unwrap()
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["m0", "m1", "t0", "t1", "unrelated"]
        );
        let ranked = ranked_catalog_pages(&source, animation, &HashSet::new(), &[]).unwrap();
        assert_eq!(ranked.len(), 4);
        let mut paths = server.finish();
        paths.sort();
        assert_eq!(
            paths,
            ["Animation", "Crime", "Mystery", "Thriller"]
                .map(|genre| format!("/catalog/series/top/genre={genre}.json"))
        );
    }

    #[test]
    fn similar_titles_use_canonical_types_and_keep_animation_browse_policy() {
        for (source_type, candidate_type, genres, browse_type, matches) in [
            (" Movie ", "MOVIE", &["Drama"][..], "movie", true),
            ("Movie", "movie", &["Animation"][..], "movie", true),
            ("anime", "Series", &["Animation"][..], "anime", true),
            ("SERIES", " Anime ", &["Animation"][..], "anime", true),
            ("Anime", "series", &["Drama"][..], "series", true),
            ("series", "movie", &["Drama"][..], "series", false),
            ("series", "unsupported", &["Drama"][..], "series", false),
            // Arbitrary addon catalog types are valid and match their own kind.
            ("unsupported", "unsupported", &["Drama"][..], "series", true),
            (" ", "movie", &["Drama"][..], "series", false),
            ("unsupported", "series", &["Animation"][..], "anime", false),
        ] {
            let mut source = item("source", genres, None);
            source.type_ = source_type.into();
            let mut candidate = item("candidate", genres, None);
            candidate.type_ = candidate_type.into();
            assert_eq!(
                similar_titles_media_type(&source, &lower_genres(&source)),
                browse_type,
                "{source_type}"
            );
            let ranked = rank_similar_titles(&source, vec![vec![candidate]], &HashSet::new(), &[]);
            assert_eq!(
                ranked.len(),
                usize::from(matches),
                "{source_type}/{candidate_type}"
            );
            if matches {
                assert_eq!(ranked[0].id, "candidate");
            }
        }
    }

    #[test]
    fn ranking_preserves_hard_filters_best_duplicate_and_stable_ties() {
        let source = item(
            "source",
            &["\u{feff} Drama \u{feff}", "Mystery"],
            Some("2024–"),
        );
        assert!(lower_genres(&item("newline", &["\u{85}Drama\u{85}"], None))
            .contains("\u{85}drama\u{85}"));
        let mut wrong_type = item("wrong-type", &["Drama", "Mystery"], Some("2024"));
        wrong_type.type_ = "movie".to_string();
        let ranked = rank_similar_titles(
            &source,
            vec![
                vec![
                    source.clone(),
                    item("partial", &["Drama"], Some("2024")),
                    item("duplicate", &["Drama"], None),
                    item("animated", &["Drama", "Mystery", "Animation"], Some("2024")),
                    wrong_type,
                    item("unrelated", &["Comedy"], Some("2024")),
                    item("first-tie", &["Mystery", "DRAMA"], Some("1980")),
                ],
                vec![
                    item("duplicate", &["Drama", "Mystery"], Some("2024")),
                    item("second-tie", &["Drama", "Mystery"], Some("1980")),
                ],
            ],
            &HashSet::new(),
            &[],
        );
        let ids: Vec<_> = ranked.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["duplicate", "second-tie", "first-tie", "partial"]);
        assert_eq!(ranked[0].genres.as_ref().unwrap().len(), 2);

        let ties = rank_similar_titles(
            &source,
            vec![
                vec![item("first", &["Drama"], None)],
                vec![item("second", &["Drama"], None)],
            ],
            &HashSet::new(),
            &[],
        );
        assert_eq!(ties[0].id, "first");
        assert_eq!(ties[1].id, "second");

        assert!(rank_similar_titles(
            &item("empty", &[], None),
            vec![vec![item("candidate", &["Drama"], None)]],
            &HashSet::new(),
            &[],
        )
        .is_empty());
    }

    #[test]
    fn rare_shared_genres_outrank_ubiquitous_drama() {
        let source = item("source", &["Drama", "Mystery"], None);
        let mut candidates: Vec<_> = (0..12)
            .map(|index| item(&format!("drama-{index}"), &["Drama"], None))
            .collect();
        candidates.push(item("rare", &["Mystery"], None));
        let ranked = rank_similar_titles(&source, vec![candidates], &HashSet::new(), &[]);
        assert_eq!(ranked[0].id, "rare");
    }

    #[test]
    fn content_can_outweigh_greater_genre_overlap_and_select_the_best_copy() {
        let description = "Astronaut explores distant planets aboard spaceship";
        let source = described_item("source", &["Drama", "Mystery"], description);
        let unrelated = described_item(
            "unrelated",
            &["Drama", "Mystery"],
            "Lawyer defends innocent family during courtroom trial",
        );
        let relevant = described_item("duplicate", &["Mystery"], description);
        let ranked = rank_similar_titles(
            &source,
            vec![
                vec![
                    unrelated,
                    described_item("duplicate", &["Drama", "Mystery"], "Courtroom trial"),
                ],
                vec![relevant],
            ],
            &HashSet::new(),
            &[],
        );
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].id, "duplicate");
        assert_eq!(ranked[0].description.as_deref(), Some(description));
        assert_eq!(ranked[0].genres.as_ref().unwrap(), &["Mystery"]);
    }

    #[test]
    fn distinctive_description_tokens_and_franchise_titles_lift_matches() {
        let source = described_item(
            "source",
            &["Drama"],
            "Family investigates cryptographic conspiracy",
        );
        let mut candidates: Vec<_> = (0..12)
            .map(|index| described_item(&format!("family-{index}"), &["Drama"], "Family"))
            .collect();
        candidates.push(described_item(
            "rare",
            &["Drama"],
            "Cryptographic conspiracy",
        ));
        let ranked = rank_similar_titles(&source, vec![candidates], &HashSet::new(), &[]);
        assert_eq!(ranked[0].id, "rare");

        let source = MediaItem {
            title: "Dune".into(),
            ..item("source", &["Sci-Fi"], None)
        };
        let sequel = MediaItem {
            title: "DUNE: Part Two".into(),
            ..item("sequel", &["Sci-Fi"], None)
        };
        let ranked = rank_similar_titles(
            &source,
            vec![vec![item("adventure", &["Sci-Fi"], None), sequel]],
            &HashSet::new(),
            &[],
        );
        assert_eq!(ranked[0].id, "sequel");
        assert_eq!(
            tokens("THE café, x 42 123. DUNE dune Part TWO with"),
            ["123", "café", "dune"]
                .map(str::to_string)
                .into_iter()
                .collect()
        );
    }

    #[test]
    fn missing_descriptions_reweight_known_signals_without_losing_candidates() {
        let description = "Astronaut explores distant planets";
        let mut source = described_item("source", &["Sci-Fi"], description);
        let candidates = vec![
            item("missing", &["Sci-Fi"], None),
            described_item("matched", &["Sci-Fi"], description),
            described_item("unrelated", &["Sci-Fi"], "Detective solves murder"),
        ];
        let ranked = rank_similar_titles(&source, vec![candidates.clone()], &HashSet::new(), &[]);
        assert_eq!(
            ranked
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["matched", "missing", "unrelated"]
        );
        source.description = Some("The and with".into());
        let ranked = rank_similar_titles(&source, vec![candidates], &HashSet::new(), &[]);
        assert_eq!(
            ranked
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["missing", "matched", "unrelated"]
        );
    }

    #[test]
    fn document_frequency_counts_duplicate_titles_only_once() {
        let first = tokens("common rare");
        let second = tokens("common");
        let original = IdfWeights::new([("first", &first), ("second", &second)].into_iter());
        let repeated = IdfWeights::new(
            [("first", &first), ("second", &second), ("first", &first)].into_iter(),
        );
        assert_eq!(original.weight("common"), repeated.weight("common"));
        assert_eq!(original.weight("rare"), repeated.weight("rare"));
        assert!(original.weight("rare") > original.weight("common"));
    }

    #[test]
    fn watched_titles_follow_unwatched_without_being_removed() {
        let source = item("source", &["Drama", "Mystery"], Some("2024"));
        let ranked = rank_similar_titles(
            &source,
            vec![vec![
                item("watched", &["Drama", "Mystery"], Some("2024")),
                item("unwatched", &["Drama"], Some("1980")),
            ]],
            &HashSet::from(["watched".into()]),
            &[],
        );
        assert_eq!(
            ranked
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["unwatched", "watched"]
        );
    }

    #[test]
    fn explicit_watched_statuses_demote_titles_without_creating_history() {
        use super::super::store_helpers::watch_status_item_key;
        use serde_json::json;

        let fixture = test_store();
        let resume_path = fixture.path.with_extension("sqlite3");
        let statuses = [
            (" explicit ", " WATCHED "),
            ("watching", "watching"),
            ("planned", "plan_to_watch"),
            ("dropped", "dropped"),
        ];
        fixture.store.set(
            super::super::WATCH_STATUS_INDEX_KEY,
            json!(statuses.iter().map(|(id, _)| *id).collect::<Vec<_>>()),
        );
        for (id, status) in statuses {
            fixture.store.set(watch_status_item_key(id), json!(status));
        }
        fixture.store.save().unwrap();
        assert_eq!(
            watched_title_ids(&resume_path, "series", &fixture.store).unwrap(),
            HashSet::from(["explicit".into()])
        );
        assert!(!resume_path.exists());

        let mut history = ResumeStore::open(&resume_path).unwrap();
        for (id, media_type) in [("history", "series"), ("other-type", "movie")] {
            history
                .upsert_progress(
                    id,
                    &super::super::WatchProgress {
                        id: id.into(),
                        type_: media_type.into(),
                        ..test_progress()
                    },
                )
                .unwrap();
        }
        let watched = watched_title_ids(&resume_path, "series", &fixture.store).unwrap();
        for media_type in ["Series", " Anime "] {
            assert_eq!(
                watched_title_ids(&resume_path, media_type, &fixture.store).unwrap(),
                watched
            );
        }
        assert_eq!(
            watched_title_ids(&resume_path, "unsupported", &fixture.store).unwrap(),
            HashSet::from(["explicit".into()])
        );
        assert!(watched_title_ids(&resume_path, " Movie ", &fixture.store)
            .unwrap()
            .contains("other-type"));
        assert_eq!(
            watched,
            HashSet::from(["history".into(), "explicit".into()])
        );
        let ranked = rank_similar_titles(
            &item("source", &["Drama", "Mystery"], Some("2024")),
            vec![vec![
                item("explicit", &["Drama", "Mystery"], Some("2024")),
                item("unwatched", &["Drama"], Some("1980")),
            ]],
            &watched,
            &[],
        );
        assert_eq!(
            ranked
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["unwatched", "explicit"]
        );
        assert_eq!(history.counts().unwrap().0, 2);
        assert_eq!(
            ResumeStore::load_recent_titles(&resume_path).unwrap().len(),
            2
        );
        drop(history);
        std::fs::remove_file(resume_path).unwrap();
    }

    #[test]
    fn seeds_defer_broad_genres_use_declared_spelling_and_cap_fetches() {
        let source = item(
            "s",
            &[
                " drama", "Comedy", "Mystery", "DRAMA", "Thriller", "Unknown", "Sci-Fi",
            ],
            None,
        );
        let supported = ["Drama", "Comedy", "Thriller", " Mystery ", "Sci-Fi"].map(str::to_string);
        assert_eq!(
            similar_titles_seed_genres(&source, &supported),
            ["Mystery", "Thriller", "Sci-Fi"]
        );
        assert_eq!(
            similar_titles_seed_genres(&source, &["Drama", " Mystery "].map(str::to_string)),
            ["Mystery", "Drama"]
        );
        assert_eq!(
            similar_titles_seed_genres(
                &item("broad", &["Comedy", "Drama"], None),
                &["Drama", "Comedy"].map(str::to_string),
            ),
            ["Comedy", "Drama"]
        );

        assert_eq!(
            similar_titles_media_type(&source, &lower_genres(&source)),
            "series"
        );
        let animated = item("a", &["Animation", "Drama"], None);
        assert_eq!(
            similar_titles_media_type(&animated, &lower_genres(&animated)),
            "anime"
        );
        let mut movie = item("m", &["Animation"], None);
        movie.type_ = "movie".to_string();
        assert_eq!(
            similar_titles_media_type(&movie, &lower_genres(&movie)),
            "movie"
        );
    }

    #[test]
    fn anime_seeds_reserve_an_animation_page_within_the_fetch_cap() {
        let genres = build_browse_genres(&[]);
        let supported = genres.anime.as_slice();
        assert!(!supported.iter().any(|genre| genre == "Animation"));
        for source_genres in [
            vec!["Animation"],
            vec!["\u{feff} aNiMaTiOn \u{feff}", "Unknown"],
        ] {
            let source = item("source", &source_genres, None);
            assert_eq!(
                similar_titles_seed_genres(&source, supported),
                ["Animation"]
            );
        }
        assert_eq!(
            similar_titles_seed_genres(
                &item(
                    "specific",
                    &["Animation", "Drama", "Mystery", "Thriller"],
                    None
                ),
                supported,
            ),
            ["Mystery", "Thriller", "Animation"],
        );
        assert!(
            similar_titles_seed_genres(&item("unknown", &["Unknown"], None), supported).is_empty()
        );
        let movie = MediaItem {
            type_: "movie".into(),
            ..item("movie", &["Animation"], None)
        };
        assert!(similar_titles_seed_genres(&movie, supported).is_empty());
    }

    #[test]
    fn ranking_caps_results_and_preserves_first_ascii_year_policy() {
        let source = item("source", &["Animation"], Some("1870"));
        assert_eq!(
            primary_year(&item("year", &[], Some("１２００ 1870–2025"))),
            Some(1870)
        );
        let candidates = (0..40)
            .map(|index| item(&index.to_string(), &["Animation"], None))
            .collect();
        let ranked = rank_similar_titles(&source, vec![candidates], &HashSet::new(), &[]);
        assert_eq!(ranked.len(), MAX_SIMILAR_TITLES);
        assert_eq!(ranked[0].id, "0");
        assert_eq!(ranked[19].id, "19");

        let candidates = (0..40)
            .map(|index| item(&index.to_string(), &["Animation"], None))
            .chain([item("not-animated", &["Drama"], None)])
            .collect();
        let watched = (0..25).map(|index| index.to_string()).collect();
        let ranked = rank_similar_titles(&source, vec![candidates], &watched, &[]);
        assert_eq!(ranked.len(), MAX_SIMILAR_TITLES);
        assert_eq!(ranked[0].id, "25");
        assert_eq!(ranked[14].id, "39");
        assert_eq!(ranked[15].id, "0");
        assert_eq!(ranked[19].id, "4");
    }

    #[test]
    fn watch_seed_requires_usable_genres_and_preserves_bounded_description() {
        let mut details = MediaDetails {
            title: "Source".into(),
            genres: Some(vec![" ".into()]),
            description: Some("x".repeat(5_000)),
            ..crate::test_helpers::test_details("source", "series")
        };
        assert!(watch_seed(&details, "requested").is_none());
        details.genres = Some(vec!["Mystery".into()]);
        let seed = watch_seed(&details, "requested").unwrap();
        assert_eq!(seed.id, "requested");
        assert_eq!(seed.description.unwrap().chars().count(), 4_096);
        assert_eq!(seed.genres.unwrap(), ["Mystery"]);
        details.title = " ".into();
        assert!(watch_seed(&details, "requested").is_none());
    }

    #[test]
    fn page_failures_keep_successful_pages_and_propagate_first_error_only_when_all_fail() {
        let source = item("source", &["Drama"], None);
        assert!(ranked_catalog_pages(
            &source,
            vec![Err("first".into()), Ok(vec![])],
            &HashSet::new(),
            &[]
        )
        .unwrap()
        .is_empty());
        assert_eq!(
            ranked_catalog_pages(
                &source,
                vec![Err("first".into()), Err("second".into())],
                &HashSet::new(),
                &[]
            )
            .unwrap_err(),
            "first"
        );
        let ranked = ranked_catalog_pages(
            &source,
            vec![
                Err("first".into()),
                Ok(vec![item("result", &["Drama"], None)]),
            ],
            &HashSet::new(),
            &[],
        )
        .unwrap();
        assert_eq!(ranked[0].id, "result");
    }
}
