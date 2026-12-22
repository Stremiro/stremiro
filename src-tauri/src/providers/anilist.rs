use super::anime_ids::{bounded_anime_id, parse_anime_id, resolve_anime_ids, AnimeId, AnimeIds};
use super::enrichment::EnrichmentClient;
use super::resolve_imdb_id;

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

/// Pick the single AniList identifier: direct family ids need no bridge;
/// IMDb/kitsu resolve through the cached ARM rows with exactly-one season-1
/// agreement or exactly-one distinct mapping. Anything else is empty.
pub(super) async fn anilist_lookup_ids(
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
    fn distinct_pair(
        mut pairs: impl Iterator<Item = (&'static str, u32)>,
    ) -> Option<(&'static str, u32)> {
        let first = pairs.next()?;
        pairs.all(|pair| pair == first).then_some(first)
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
        .filter_map(preferred);
    distinct_pair(season_one).or_else(|| distinct_pair(rows.iter().filter_map(preferred)))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_prefers_one_primary_identity_and_rejects_ambiguity() {
        let primary = AnimeIds {
            anilist_id: Some(1),
            mal_id: Some(10),
            tvdb_season: Some(1),
            ..AnimeIds::default()
        };
        let secondary = AnimeIds {
            mal_id: Some(20),
            tvdb_season: Some(2),
            ..AnimeIds::default()
        };
        assert_eq!(
            pick_bridge_pair(&[secondary.clone(), primary.clone(), primary.clone()]),
            Some(("id", 1))
        );
        assert_eq!(
            pick_bridge_pair(std::slice::from_ref(&secondary)),
            Some(("idMal", 20))
        );
        let conflicting = AnimeIds {
            tmdb_season: Some(1),
            ..secondary
        };
        assert_eq!(pick_bridge_pair(&[primary, conflicting]), Some(("id", 1)));
        let ambiguous = AnimeIds {
            mal_id: Some(20),
            tmdb_season: Some(1),
            ..AnimeIds::default()
        };
        let another = AnimeIds {
            anilist_id: Some(1),
            tvdb_season: Some(1),
            ..AnimeIds::default()
        };
        assert_eq!(pick_bridge_pair(&[ambiguous, another]), None);
        assert_eq!(pick_bridge_pair(&[]), None);
    }
}
