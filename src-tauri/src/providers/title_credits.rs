use super::anilist::{anilist_lookup_ids, anilist_media_request_body, decode_anilist_media};
use super::anime_ids::parse_anime_id;
use super::enrichment::{EnrichmentClient, Source};
use super::resolve_imdb_id;
use super::tvmaze::load_tvmaze_show_id;
use serde::Serialize;

/// Credits payload crossing IPC; mirrors the frontend `TitleCredits` type.
/// Populated data only - a definitive provider miss yields the empty shape.
#[derive(Debug, Serialize, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TitleCredits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'static str>,
    pub people: Vec<TitlePerson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_airing_episode: Option<NextAiringEpisode>,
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

#[derive(Debug, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NextAiringEpisode {
    pub episode: u32,
    pub airing_at: u64,
}
const MAX_PEOPLE: usize = 24;
const MAX_NAME_CHARS: usize = 128;

const ROW_SCAN_LIMIT: usize = 64;
const TVMAZE_CAST_MAX_BYTES: usize = 4 * 1024 * 1024;
const TRANSIENT_ERROR: &str = "Credits data is temporarily unavailable.";

const ANILIST_CREDITS_FIELDS: &str = "id idMal characters(perPage: 12, sort: [ROLE, RELEVANCE, ID]) { edges { role node { name { full } image { large } } voiceActors(language: JAPANESE) { name { full } } } } nextAiringEpisode { episode airingAt }";

fn bound_text(value: Option<&serde_json::Value>, max: usize) -> Option<String> {
    value?
        .as_str()
        .and_then(|text| super::trim_to_max(text, max))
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

/// A wholly empty payload serializes `source: None` so the wire shape
/// matches the definitive-miss shape (and its shorter frontend TTL).
fn with_source(source: &'static str, mut credits: TitleCredits) -> TitleCredits {
    if !credits.people.is_empty() || credits.next_airing_episode.is_some() {
        credits.source = Some(source);
    }
    credits
}

// --- TVmaze ---

async fn tvmaze_credits(
    client: &EnrichmentClient,
    id: &str,
    imdb_id: Option<&str>,
) -> Result<TitleCredits, String> {
    let Some(imdb) = resolve_imdb_id(id, imdb_id) else {
        return Ok(TitleCredits::default());
    };
    let Some(show_id) = load_tvmaze_show_id(client, &imdb).await? else {
        return Ok(TitleCredits::default());
    };
    let cast_key = format!("tvmaze-cast:v2:{show_id}");
    let cast_url = format!("{}/shows/{show_id}/cast", client.base_url(Source::Tvmaze));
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
            ..TitleCredits::default()
        },
    ))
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

// --- AniList ---

async fn anilist_credits(
    client: &EnrichmentClient,
    id: &str,
    imdb_id: Option<&str>,
) -> Result<TitleCredits, String> {
    let Some((argument, value)) = anilist_lookup_ids(client, id, imdb_id).await? else {
        return Ok(TitleCredits::default());
    };
    let key = format!("anilist-credits:v4:{argument}:{value}");
    let url = client.base_url(Source::AniList);
    client
        .load(
            &key,
            Source::AniList,
            client.post_json(url, || {
                anilist_media_request_body("TitleCredits", argument, value, ANILIST_CREDITS_FIELDS)
            }),
            |bytes| decode_anilist_credits(bytes, argument, value),
        )
        .await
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
        next_airing_episode: media["nextAiringEpisode"].as_object().and_then(|episode| {
            let number = episode.get("episode")?.as_u64().filter(|n| *n > 0)?;
            let airing_at = episode.get("airingAt")?.as_u64().filter(|t| *t > 0)?;
            // Unix seconds bounded to year 2100.
            (airing_at <= 4_102_444_800).then_some(NextAiringEpisode {
                episode: u32::try_from(number).ok()?,
                airing_at,
            })
        }),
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

#[cfg(test)]
mod tests;
