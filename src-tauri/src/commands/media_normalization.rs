use super::{normalize_media_image_url, MEDIA_ID_MAX_CHARS, MEDIA_TITLE_MAX_CHARS};
use crate::providers::{bound_optional, extract_primary_year, Episode, MediaDetails, MediaItem};
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

/// Untrusted addon/backup field bounds shared by the catalog, details, and
/// store normalization paths — one definition for one policy.
const MEDIA_DESCRIPTION_MAX_CHARS: usize = 4_096;
const MEDIA_YEAR_MAX_CHARS: usize = 32;
const MEDIA_GENRES_MAX: usize = 16;
const MEDIA_GENRE_MAX_CHARS: usize = 64;
/// Details-only bounds for pathological meta payloads — response-size caps already
/// keep them unreachable for honest addons, so they bound hostile input only.
const MEDIA_DETAILS_RATING_MAX_CHARS: usize = 64;
const MEDIA_DETAILS_COUNTRY_MAX_CHARS: usize = 128;
const MEDIA_DETAILS_AWARDS_MAX_CHARS: usize = 256;
const EPISODE_ID_MAX_CHARS: usize = 256;
const EPISODE_TITLE_MAX_CHARS: usize = 512;
const EPISODE_RELEASED_MAX_CHARS: usize = 64;
const EPISODE_OVERVIEW_MAX_CHARS: usize = 4_096;

// A nondigit terminator also accepts the 'T' in a full ISO timestamp.
static RELEASE_DATE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(\d{4})-(\d{2})-(\d{2})(?:[^\d]|$)").expect("valid release date regex")
});

static RUNTIME_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:([0-9]+)\s*h(?:ours?|rs?)?(?:\s*([0-9]+)\s*m(?:in(?:ute)?s?)?)?|([0-9]+)\s*(?:m(?:in(?:ute)?s?)?)?)$")
        .expect("valid runtime regex")
});

fn normalize_runtime(value: Option<String>) -> Option<String> {
    let value = value?;
    let value = value.trim();
    if value.len() > 64 {
        return None;
    }
    let captures = RUNTIME_REGEX.captures(value)?;
    let minutes = if let Some(hours) = captures.get(1) {
        let hours = hours.as_str().parse::<u32>().ok()?;
        let minutes = captures
            .get(2)
            .map(|minutes| minutes.as_str().parse::<u32>())
            .transpose()
            .ok()?
            .unwrap_or(0);
        if minutes >= 60 {
            return None;
        }
        hours.checked_mul(60)?.checked_add(minutes)?
    } else {
        captures.get(3)?.as_str().parse::<u32>().ok()?
    };
    if !(1..=1440).contains(&minutes) {
        return None;
    }
    Some(match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes}m"),
        (hours, 0) => format!("{hours}h"),
        (hours, minutes) => format!("{hours}h {minutes}m"),
    })
}

fn normalize_rating(value: Option<String>) -> Option<(String, u8)> {
    let value = value?;
    let trimmed = value.trim();
    if trimmed.len() > MEDIA_DETAILS_RATING_MAX_CHARS {
        return None;
    }
    let rating = trimmed.parse::<f64>().ok()?;
    if !(0.0..=10.0).contains(&rating) {
        return None;
    }
    let value = if trimmed.len() == value.len() {
        value
    } else {
        trimmed.to_string()
    };
    Some((value, (rating * 10.0).round() as u8))
}

pub(crate) fn build_display_year(value: Option<&str>) -> Option<String> {
    extract_primary_year(value).map(|year| year.to_string())
}

/// Trim + char-bound a required field; the field stays present even when the
/// payload collapses to empty (callers that need a title reject separately).
fn bound_required(value: String, max_chars: usize) -> String {
    bound_optional(Some(value), max_chars).unwrap_or_default()
}

fn is_clean_title(value: &str, max_chars: usize) -> bool {
    let mut length = 0usize;
    let mut previous_space = false;
    for ch in value.chars() {
        length += 1;
        if length > max_chars || ch.is_control() || ch == '\u{feff}' {
            return false;
        }
        if ch.is_whitespace() {
            if ch != ' ' || length == 1 || previous_space {
                return false;
            }
            previous_space = true;
        } else {
            previous_space = false;
        }
    }
    !previous_space
}

// Display text only: preserve punctuation, language and emoji sequences.
fn normalize_title(value: &str, max_chars: usize) -> String {
    let mut title = String::with_capacity(value.len().min(max_chars));
    let mut length = 0;
    let mut pending_space = false;
    for character in value.chars() {
        if length == max_chars {
            break;
        }
        if character.is_whitespace() {
            pending_space = !title.is_empty();
            continue;
        }
        if character.is_control() || character == '\u{feff}' {
            continue;
        }
        if pending_space {
            if length + 1 == max_chars {
                break;
            }
            title.push(' ');
            length += 1;
            pending_space = false;
        }
        title.push(character);
        length += 1;
    }
    title
}

fn normalize_title_owned(value: String, max_chars: usize) -> String {
    if is_clean_title(&value, max_chars) {
        value
    } else {
        normalize_title(&value, max_chars)
    }
}

fn bound_string_list(
    values: Option<Vec<String>>,
    max_items: usize,
    max_chars: usize,
) -> Option<Vec<String>> {
    let values = values?;
    if values.is_empty() || max_items == 0 {
        return None;
    }
    let use_hash_set = values.len() > 16;
    let mut seen = if use_hash_set {
        HashSet::with_capacity(values.len().min(max_items))
    } else {
        HashSet::new()
    };
    let mut bounded = Vec::with_capacity(values.len().min(max_items));
    for raw in values {
        let Some(value) = bound_optional(Some(raw), max_chars) else {
            continue;
        };
        // ASCII fold: the same equivalence genre filters and menus match with.
        let is_new = if use_hash_set {
            seen.insert(value.to_ascii_lowercase())
        } else {
            !bounded
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&value))
        };
        if is_new {
            bounded.push(value);
            if bounded.len() == max_items {
                break;
            }
        }
    }
    (!bounded.is_empty()).then_some(bounded)
}

fn normalize_episode_metadata(mut episode: Episode) -> Episode {
    episode.id = bound_required(episode.id, EPISODE_ID_MAX_CHARS);
    episode.title = episode
        .title
        .map(|title| normalize_title_owned(title, EPISODE_TITLE_MAX_CHARS))
        .filter(|title| !title.is_empty());
    episode.released = bound_optional(episode.released, EPISODE_RELEASED_MAX_CHARS);
    episode.release_date = build_release_date(episode.released.as_deref());
    episode.overview = bound_optional(episode.overview, EPISODE_OVERVIEW_MAX_CHARS);
    episode.thumbnail = episode
        .thumbnail
        .and_then(|url| normalize_media_image_url(&url));
    episode
}

/// One-based Gregorian day. Month offsets include the end of December for validation.
pub(crate) fn day_of_year(year: u32, month: u32, day: u32) -> Option<u32> {
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let offsets = if leap {
        &[0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335, 366]
    } else {
        &[0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365]
    };
    if !(1..=12).contains(&month) {
        return None;
    }
    let month = month as usize;
    let start = offsets[month - 1];
    let end = offsets[month];
    (1..=end - start).contains(&day).then(|| start + day)
}

fn parse_release_date(value: Option<&str>) -> (Option<String>, bool) {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return (None, false);
    };

    // Invalid full dates must not fall through to the year-only fallback.
    if let Some(captures) = RELEASE_DATE_REGEX.captures(value) {
        let (_, [year, month, day]) = captures.extract();
        let (Ok(year), Ok(month), Ok(day)) = (year.parse(), month.parse(), day.parse()) else {
            return (None, false);
        };
        let valid = (1889..=2100).contains(&year) && day_of_year(year, month, day).is_some();
        return (
            valid.then(|| format!("{year:04}-{month:02}-{day:02}")),
            valid && captures.get(0).is_some_and(|matched| matched.start() == 0),
        );
    }

    (
        extract_primary_year(Some(value)).map(|year| format!("{year:04}-01-01")),
        false,
    )
}

pub(crate) fn build_release_date(value: Option<&str>) -> Option<String> {
    parse_release_date(value).0
}

pub(crate) fn normalize_media_item(mut item: MediaItem) -> MediaItem {
    item.title = normalize_title_owned(item.title, MEDIA_TITLE_MAX_CHARS);
    item.poster = item.poster.and_then(|s| normalize_media_image_url(&s));
    item.backdrop = item.backdrop.and_then(|s| normalize_media_image_url(&s));
    item.logo = item.logo.and_then(|s| normalize_media_image_url(&s));
    item.description = bound_optional(item.description, MEDIA_DESCRIPTION_MAX_CHARS);
    item.year = bound_optional(item.year, MEDIA_YEAR_MAX_CHARS);
    item.genres = bound_string_list(item.genres, MEDIA_GENRES_MAX, MEDIA_GENRE_MAX_CHARS);
    let primary_year = extract_primary_year(item.year.as_deref());
    item.display_year = primary_year.map(|year| year.to_string());
    item.primary_year = primary_year;
    item
}

/// Anime classification is derived, never trusted from the payload: explicit
/// anime types and anime-database ids always qualify; the generic `Animation`
/// genre only does when Japan is the primary (first-listed) `country`, so
/// Western co-productions like `United States, France, Japan` stay non-anime.
/// Titles are never matched — Japanese live action and US animation stay non-anime.
fn is_anime_details(details: &MediaDetails) -> bool {
    if details.type_.trim().eq_ignore_ascii_case("anime") {
        return true;
    }
    if crate::providers::anime_ids::parse_anime_id(&details.id).is_some() {
        return true;
    }
    let genres = details.genres.as_deref().unwrap_or_default();
    let has_genre = |name: &str| {
        genres
            .iter()
            .any(|genre| genre.trim().eq_ignore_ascii_case(name))
    };
    if has_genre("Anime") {
        return true;
    }
    has_genre("Animation")
        && details.country.as_deref().is_some_and(|country| {
            country
                .split([',', ';', '/'])
                .map(str::trim)
                .find(|token| !token.is_empty())
                .is_some_and(|token| token.eq_ignore_ascii_case("japan"))
        })
}

pub(crate) fn with_requested_media_id(
    mut details: MediaDetails,
    requested_id: &str,
) -> MediaDetails {
    // Addons may return an alias; persistence and navigation use the requested identity.
    if details.id != requested_id {
        details.id = requested_id.to_string();
        details.is_anime |= crate::providers::anime_ids::parse_anime_id(requested_id).is_some();
    }
    details
}

pub(crate) fn normalize_media_details(mut details: MediaDetails) -> MediaDetails {
    let trimmed_type = details.type_.trim();
    if trimmed_type.len() == details.type_.len() {
        details.type_.make_ascii_lowercase();
    } else {
        details.type_ = trimmed_type.to_ascii_lowercase();
    }
    details.title = normalize_title_owned(details.title, MEDIA_TITLE_MAX_CHARS);
    details.imdb_id = bound_optional(details.imdb_id, MEDIA_ID_MAX_CHARS);
    details.poster = details.poster.and_then(|s| normalize_media_image_url(&s));
    details.backdrop = details.backdrop.and_then(|s| normalize_media_image_url(&s));
    details.logo = details.logo.and_then(|s| normalize_media_image_url(&s));
    details.description = bound_optional(details.description, MEDIA_DESCRIPTION_MAX_CHARS);
    (details.rating, details.rating_percent) = normalize_rating(details.rating).unzip();
    details.runtime = normalize_runtime(details.runtime);
    details.year = bound_optional(details.year, MEDIA_YEAR_MAX_CHARS);
    details.genres = bound_string_list(details.genres, MEDIA_GENRES_MAX, MEDIA_GENRE_MAX_CHARS);
    details.country = bound_optional(details.country, MEDIA_DETAILS_COUNTRY_MAX_CHARS);
    details.awards = bound_optional(details.awards, MEDIA_DETAILS_AWARDS_MAX_CHARS);
    details.is_anime = is_anime_details(&details);
    // Trailers need no bounding here: `parse_trailers` is the only producer
    // and already caps the list and admits strict 11-char YouTube ids only.
    let (release_date, matched_at_start) = parse_release_date(details.release_date.as_deref());
    details.display_year = build_display_year(details.year.as_deref()).or_else(|| {
        matched_at_start
            .then(|| release_date.as_ref().map(|date| date[..4].to_string()))
            .flatten()
    });
    // A parsed meta `released` (full ISO date) wins over the year-only
    // fallback so calendar movie events land on the real day, not Jan 1.
    details.release_date = release_date.or_else(|| build_release_date(details.year.as_deref()));
    details.episodes = details.episodes.take().map(|episodes| {
        episodes
            .into_iter()
            .map(normalize_episode_metadata)
            .collect()
    });
    details
}

#[cfg(test)]
mod tests;
