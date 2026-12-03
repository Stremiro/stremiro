use super::anime_ids::{bounded_anime_id, parse_anime_id, resolve_anime_ids, AnimeId, AnimeIds};
use super::enrichment::{EnrichmentClient, Source};
use super::skip_times::resolve_imdb_id;
use serde::Serialize;

/// Credits payload crossing IPC; mirrors the frontend `TitleCredits` type.
/// Populated data only - a definitive provider miss yields the empty shape.
#[derive(Debug, Serialize, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TitleCredits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    pub people: Vec<TitlePerson>,
    pub facts: TitleFacts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_airing_episode: Option<NextAiringEpisode>,
    pub streaming_links: Vec<StreamingLink>,
}

#[derive(Debug, Serialize, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TitlePerson {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub character: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_actor: Option<String>,
}

#[derive(Debug, Serialize, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TitleFacts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub studio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_minutes: Option<u32>,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NextAiringEpisode {
    pub episode: u32,
    pub airing_at: u64,
}

#[derive(Debug, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StreamingLink {
    pub site: String,
    pub url: String,
}

const MAX_PEOPLE: usize = 24;
const MAX_STREAMING_SITES: usize = 4;
const MAX_NAME_CHARS: usize = 128;
const MAX_FACT_CHARS: usize = 256;
const MAX_LINK_URL_CHARS: usize = 2048;
const MAX_STUDIOS: usize = 3;
const ROW_SCAN_LIMIT: usize = 64;
const TVMAZE_CAST_MAX_BYTES: usize = 4 * 1024 * 1024;
const TRANSIENT_ERROR: &str = "Credits data is temporarily unavailable.";

const ANILIST_CREDITS_FIELDS: &str = "id idMal status format duration studios(isMain: true) { nodes { name } } characters(perPage: 12, sort: [ROLE, RELEVANCE, ID]) { edges { role node { name { full } image { large } } voiceActors(language: JAPANESE) { name { full } } } } nextAiringEpisode { episode airingAt } externalLinks { site url type isDisabled }";

/// AniList treats an explicit null variable as a filter: the request must
/// carry exactly one of `id`/`idMal`. `operation`, `argument`, and `fields`
/// are fixed literals, never user input.
pub(super) fn anilist_media_request_body(
    operation: &'static str,
    argument: &'static str,
    value: u32,
    fields: &'static str,
) -> Vec<u8> {
    let query = format!(
        "query {operation}(${argument}: Int!) {{ Media({argument}: ${argument}, type: ANIME) {{ {fields} }} }}"
    );
    serde_json::json!({"query": query, "variables": {argument: value}})
        .to_string()
        .into_bytes()
}

pub(super) fn decode_anilist_media(
    bytes: &[u8],
    argument: &str,
    expected_id: u32,
    invalid_message: &str,
) -> Result<Option<serde_json::Value>, String> {
    let mut value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| invalid_message.to_string())?;
    if value.is_null() {
        return Ok(None);
    }
    let object = value
        .as_object_mut()
        .ok_or_else(|| invalid_message.to_string())?;
    // GraphQL errors are failures even at HTTP 200; a wrong-typed field is too.
    if let Some(errors) = object.get("errors") {
        if !errors.as_array().is_some_and(Vec::is_empty) {
            return Err(invalid_message.to_string());
        }
    }
    let media = object
        .get_mut("data")
        .and_then(|data| data.get_mut("Media"))
        .ok_or_else(|| invalid_message.to_string())?;
    if media.is_null() {
        return Ok(None);
    }
    if bounded_anime_id(&media[argument]) != Some(expected_id)
        || bounded_anime_id(&media["id"]).is_none()
    {
        return Err(invalid_message.to_string());
    }
    Ok(Some(media.take()))
}

fn bound_text(value: Option<&serde_json::Value>, max: usize) -> Option<String> {
    value?
        .as_str()
        .and_then(|text| super::trim_to_max(text, max))
}

/// External http(s) link: bounded, no credentials, no non-routable host;
/// returns the normalized URL, not the raw bytes.
fn safe_link_url(value: Option<&serde_json::Value>) -> Option<String> {
    let raw = value?.as_str()?.trim();
    if raw.is_empty() || raw.chars().count() > MAX_LINK_URL_CHARS {
        return None;
    }
    super::addon_resource::parse_fetchable_http_url(raw).map(Into::into)
}

/// `get_title_credits` IPC entry point: movie returns empty without HTTP;
/// anime routes AniList, other series route TVmaze. No cross-source fallback.
pub(crate) async fn get_title_credits(
    client: &EnrichmentClient,
    media_type: &str,
    id: &str,
    imdb_id: Option<&str>,
) -> Result<TitleCredits, String> {
    let media_type = media_type.trim();
    if media_type.eq_ignore_ascii_case("movie") {
        return Ok(TitleCredits::default());
    }
    if media_type.eq_ignore_ascii_case("anime") || parse_anime_id(id).is_some() {
        return anilist_credits(client, id, imdb_id).await;
    }
    // Only a provable series shape reaches TVmaze; anything else is empty.
    if !media_type.eq_ignore_ascii_case("series") {
        return Ok(TitleCredits::default());
    }
    tvmaze_credits(client, id, imdb_id).await
}

/// Open only fixed attribution pages or links validated for this title.
pub(crate) async fn validate_title_link(
    client: &EnrichmentClient,
    media_type: &str,
    id: &str,
    imdb_id: Option<&str>,
    url: &str,
) -> Result<(), String> {
    if matches!(
        url,
        "https://www.tvmaze.com"
            | "https://anilist.co"
            | "https://creativecommons.org/licenses/by-sa/4.0/"
    ) {
        return Ok(());
    }
    let credits = get_title_credits(client, media_type, id, imdb_id).await?;
    if credits.streaming_links.iter().any(|link| link.url == url) {
        Ok(())
    } else {
        Err("This title link is unavailable.".to_string())
    }
}

/// A wholly empty payload serializes `source: None` so the wire shape
/// matches the definitive-miss shape (and its shorter frontend TTL).
fn with_source(source: &'static str, mut credits: TitleCredits) -> TitleCredits {
    if credits.people.is_empty()
        && credits.streaming_links.is_empty()
        && credits.facts == TitleFacts::default()
        && credits.next_airing_episode.is_none()
    {
        return TitleCredits::default();
    }
    credits.source = Some(source);
    credits
}

// --- TVmaze ---

pub(super) async fn load_tvmaze_show(
    client: &EnrichmentClient,
    imdb: &str,
) -> Result<Option<(u64, serde_json::Value)>, String> {
    let key = format!("tvmaze-lookup:{imdb}");
    let url = format!(
        "{}/lookup/shows?imdb={imdb}",
        client.base_url(Source::Tvmaze)
    );
    let Some(show) = client
        .load(&key, Source::Tvmaze, client.get(&url), decode_tvmaze_show)
        .await?
    else {
        return Ok(None);
    };
    let Some(show_id) = show["id"].as_u64().filter(|&id| id > 0) else {
        return Ok(None);
    };
    Ok(Some((show_id, show)))
}

async fn tvmaze_credits(
    client: &EnrichmentClient,
    id: &str,
    imdb_id: Option<&str>,
) -> Result<TitleCredits, String> {
    let Some(imdb) = resolve_imdb_id(id, imdb_id) else {
        return Ok(TitleCredits::default());
    };
    let Some((show_id, show)) = load_tvmaze_show(client, &imdb).await? else {
        return Ok(TitleCredits::default());
    };
    let cast_key = format!("tvmaze-cast:v2:{show_id}");
    let cast_url = format!("{}/shows/{show_id}/cast", client.base_url(Source::Tvmaze));
    // A cast miss still leaves the lookup facts usable.
    let people = client
        .load_compacted(
            &cast_key,
            Source::Tvmaze,
            client.get(&cast_url),
            TVMAZE_CAST_MAX_BYTES,
            Some(compact_tvmaze_cast),
            decode_tvmaze_cast,
        )
        .await?
        .unwrap_or_default();
    Ok(with_source(
        "tvmaze",
        TitleCredits {
            people,
            facts: tvmaze_facts(&show),
            ..TitleCredits::default()
        },
    ))
}

fn decode_tvmaze_show(bytes: &[u8]) -> Result<(Option<serde_json::Value>, bool), String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| TRANSIENT_ERROR.to_string())?;
    if value.is_null() {
        return Ok((None, true));
    }
    // A valid show carries a positive bounded numeric id.
    if bounded_anime_id(&value["id"]).is_some() {
        Ok((Some(value), false))
    } else {
        Err(TRANSIENT_ERROR.to_string())
    }
}

/// TVmaze cast is unpaged: long-running shows exceed the enrichment cache bound
/// (The Simpsons ~1 MB, South Park ~290 KB), so only the rows the decoder
/// scans are kept, verbatim. Short arrays, `null` and malformed bodies pass
/// through for the decoder to judge.
fn compact_tvmaze_cast(body: Vec<u8>) -> Result<Vec<u8>, String> {
    let compacted = serde_json::from_slice::<Vec<&serde_json::value::RawValue>>(&body)
        .ok()
        .filter(|rows| rows.len() > ROW_SCAN_LIMIT)
        .map(|rows| serde_json::to_vec(&rows[..ROW_SCAN_LIMIT]));
    match compacted {
        Some(bytes) => bytes.map_err(|_| TRANSIENT_ERROR.to_string()),
        None => Ok(body),
    }
}

fn decode_tvmaze_cast(bytes: &[u8]) -> Result<(Option<Vec<TitlePerson>>, bool), String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| TRANSIENT_ERROR.to_string())?;
    if value.is_null() {
        return Ok((None, true));
    }
    let rows = value
        .as_array()
        .ok_or_else(|| TRANSIENT_ERROR.to_string())?;
    let people = rows
        .iter()
        .take(ROW_SCAN_LIMIT)
        .filter_map(|row| {
            let person = row.get("person")?;
            let name = bound_text(person.get("name"), MAX_NAME_CHARS)?;
            Some(TitlePerson {
                name,
                image_url: super::addon_resource::sanitize_image_url(
                    person.get("image").and_then(|i| i.get("medium")),
                ),
                role: "Cast".to_string(),
                character: bound_text(
                    row.get("character").and_then(|c| c.get("name")),
                    MAX_NAME_CHARS,
                ),
                voice_actor: None,
            })
        })
        .take(MAX_PEOPLE)
        .collect::<Vec<_>>();
    let empty = people.is_empty();
    Ok((Some(people), empty))
}

fn tvmaze_facts(show: &serde_json::Value) -> TitleFacts {
    const WEEKDAYS: [&str; 7] = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    let status = bound_text(show.get("status"), MAX_FACT_CHARS);
    // Only a Running show may advertise its weekly schedule; a finished
    // show's stored row is stale air-time, not upcoming programming.
    let schedule = (status.as_deref() == Some("Running")).then(|| {
        let mut seen = std::collections::HashSet::new();
        let days: Vec<&str> = show["schedule"]["days"]
            .as_array()
            .into_iter()
            .flatten()
            .take(ROW_SCAN_LIMIT)
            .filter_map(serde_json::Value::as_str)
            .filter(|day| WEEKDAYS.contains(day) && seen.insert(*day))
            .take(7)
            .collect();
        let time = show["schedule"]["time"].as_str().filter(|time| {
            time.len() == 5
                && time.as_bytes()[2] == b':'
                && time[..2].bytes().all(|b| b.is_ascii_digit())
                && time[3..].bytes().all(|b| b.is_ascii_digit())
                && time[..2].parse::<u32>().is_ok_and(|h| h < 24)
                && time[3..].parse::<u32>().is_ok_and(|m| m < 60)
        });
        let timezone = show["network"]["country"]["timezone"]
            .as_str()
            .filter(|tz| !tz.is_empty() && tz.len() <= 64);
        if days.is_empty() {
            return None;
        }
        let mut text = days.join(", ");
        if let Some(time) = time {
            text.push_str(" at ");
            text.push_str(time);
        }
        if let Some(tz) = timezone {
            text.push_str(" (");
            text.push_str(tz);
            text.push(')');
        }
        Some(text.chars().take(MAX_FACT_CHARS).collect())
    });
    let runtime_minutes = show["runtime"]
        .as_u64()
        .filter(|mins| (1..=1440).contains(mins))
        .or_else(|| {
            show["averageRuntime"]
                .as_u64()
                .filter(|mins| (1..=1440).contains(mins))
        })
        .and_then(|mins| u32::try_from(mins).ok());
    TitleFacts {
        network: bound_text(show["network"].get("name"), MAX_FACT_CHARS)
            .or_else(|| bound_text(show["webChannel"].get("name"), MAX_FACT_CHARS)),
        status,
        schedule: schedule.flatten(),
        format: bound_text(show.get("type"), MAX_FACT_CHARS),
        runtime_minutes,
        ..TitleFacts::default()
    }
}

// --- AniList ---

async fn anilist_credits(
    client: &EnrichmentClient,
    id: &str,
    imdb_id: Option<&str>,
) -> Result<TitleCredits, String> {
    let Some((argument, value)) = anilist_lookup_ids(client, id, imdb_id).await? else {
        return Ok(TitleCredits::default());
    };
    let body = anilist_media_request_body("TitleCredits", argument, value, ANILIST_CREDITS_FIELDS);
    let key = format!("anilist-credits:v4:{argument}:{value}");
    let url = client.base_url(Source::AniList).to_string();
    client
        .load(
            &key,
            Source::AniList,
            client.post_json(&url, body),
            |bytes| decode_anilist_credits(bytes, argument, value),
        )
        .await
}

/// Pick the single AniList identifier: direct family ids need no bridge;
/// IMDb/kitsu resolve through the cached ARM rows with exactly-one season-1
/// agreement or exactly-one distinct mapping. Anything else is empty.
pub(crate) async fn anilist_lookup_ids(
    client: &EnrichmentClient,
    id: &str,
    imdb_id: Option<&str>,
) -> Result<Option<(&'static str, u32)>, String> {
    let rows = match parse_anime_id(id) {
        Some(AnimeId::Mal(mal)) => return Ok(Some(("idMal", mal))),
        Some(AnimeId::AniList(anilist)) => return Ok(Some(("id", anilist))),
        Some(AnimeId::Kitsu(_)) => resolve_anime_ids(client, id).await?,
        _ => match resolve_imdb_id(id, imdb_id) {
            Some(imdb) => resolve_anime_ids(client, &imdb).await?,
            None => return Ok(None),
        },
    };
    Ok(pick_bridge_pair(&rows))
}

/// Exactly-one rule: all-populated season fields agreeing on season 1 pick
/// the primary entry; failing that, a single distinct mapping total wins;
/// zero or ambiguous mappings yield nothing - never a first-row guess.
fn pick_bridge_pair(rows: &[AnimeIds]) -> Option<(&'static str, u32)> {
    fn preferred(row: &AnimeIds) -> Option<(&'static str, u32)> {
        // AniList id queries hit the primary endpoint; MAL is the fallback.
        row.anilist_id
            .map(|id| ("id", id))
            .or_else(|| row.mal_id.map(|id| ("idMal", id)))
    }
    fn distinct_pair(mut pairs: Vec<(&'static str, u32)>) -> Option<(&'static str, u32)> {
        pairs.sort_unstable();
        pairs.dedup();
        match pairs.as_slice() {
            [pair] => Some(*pair),
            _ => None,
        }
    }
    let season_one = rows
        .iter()
        .filter(|row| {
            [row.tvdb_season, row.tmdb_season]
                .into_iter()
                .flatten()
                .all(|field| field == 1)
                && (row.tvdb_season.is_some() || row.tmdb_season.is_some())
        })
        .filter_map(preferred)
        .collect();
    if let Some(pair) = distinct_pair(season_one) {
        return Some(pair);
    }
    distinct_pair(rows.iter().filter_map(preferred).collect())
}

fn decode_anilist_credits(
    bytes: &[u8],
    argument: &str,
    expected_id: u32,
) -> Result<(TitleCredits, bool), String> {
    const INVALID: &str = "Invalid credits response.";
    let Some(media) = decode_anilist_media(bytes, argument, expected_id, INVALID)? else {
        return Ok((TitleCredits::default(), true));
    };
    let credits = TitleCredits {
        people: anilist_people(&media),
        facts: TitleFacts {
            studio: media["studios"]["nodes"]
                .as_array()
                .map(|nodes| {
                    nodes
                        .iter()
                        .filter_map(|node| bound_text(node.get("name"), MAX_NAME_CHARS))
                        .take(MAX_STUDIOS)
                        .collect::<Vec<_>>()
                })
                .filter(|names| !names.is_empty())
                .map(|names| names.join(", ").chars().take(MAX_FACT_CHARS).collect()),
            status: media["status"].as_str().and_then(|status| {
                Some(
                    match status {
                        "FINISHED" => "Finished",
                        "RELEASING" => "Airing",
                        "NOT_YET_RELEASED" => "Not yet aired",
                        "CANCELLED" => "Cancelled",
                        "HIATUS" => "On hiatus",
                        _ => return None,
                    }
                    .to_string(),
                )
            }),
            format: bound_text(media.get("format"), MAX_FACT_CHARS),
            runtime_minutes: media["duration"]
                .as_u64()
                .filter(|mins| (1..=1440).contains(mins))
                .and_then(|mins| u32::try_from(mins).ok()),
            ..TitleFacts::default()
        },
        next_airing_episode: media["nextAiringEpisode"].as_object().and_then(|episode| {
            let number = episode.get("episode")?.as_u64().filter(|n| *n > 0)?;
            let airing_at = episode.get("airingAt")?.as_u64().filter(|t| *t > 0)?;
            // Unix seconds bounded to year 2100.
            (airing_at <= 4_102_444_800).then_some(NextAiringEpisode {
                episode: u32::try_from(number).ok()?,
                airing_at,
            })
        }),
        streaming_links: anilist_streaming(&media),
        ..TitleCredits::default()
    };
    let credits = with_source("anilist", credits);
    let empty = credits.source.is_none();
    Ok((credits, empty))
}

fn anilist_people(media: &serde_json::Value) -> Vec<TitlePerson> {
    media["characters"]["edges"]
        .as_array()
        .into_iter()
        .flatten()
        .take(ROW_SCAN_LIMIT)
        .filter_map(|edge| {
            let role = match edge["role"].as_str()? {
                "MAIN" => "Main",
                "SUPPORTING" => "Supporting",
                _ => return None,
            };
            let node = edge.get("node")?;
            Some(TitlePerson {
                name: bound_text(node["name"].get("full"), MAX_NAME_CHARS)?,
                image_url: super::addon_resource::sanitize_image_url(node["image"].get("large")),
                role: role.to_string(),
                character: None,
                voice_actor: edge["voiceActors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find_map(|actor| bound_text(actor["name"].get("full"), MAX_NAME_CHARS)),
            })
        })
        .take(MAX_PEOPLE)
        .collect()
}

fn anilist_streaming(media: &serde_json::Value) -> Vec<StreamingLink> {
    let mut seen = std::collections::HashSet::new();
    media["externalLinks"]
        .as_array()
        .into_iter()
        .flatten()
        .take(ROW_SCAN_LIMIT)
        .filter(|row| {
            row["type"].as_str() == Some("STREAMING") && row["isDisabled"].as_bool() == Some(false)
        })
        .filter_map(|row| {
            let site = bound_text(row.get("site"), MAX_NAME_CHARS)?;
            let url = safe_link_url(row.get("url"))?;
            seen.insert(site.to_lowercase())
                .then_some(StreamingLink { site, url })
        })
        .take(MAX_STREAMING_SITES)
        .collect()
}

#[cfg(test)]
mod tests;
