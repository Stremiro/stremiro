use super::enrichment::{EnrichmentClient, Source};
use serde::Deserialize;

const MAX_SHOW_ID: u64 = 50_000_000;

pub(super) async fn load_tvmaze_show_id(
    client: &EnrichmentClient,
    imdb: &str,
) -> Result<Option<u64>, String> {
    let key = format!("tvmaze-lookup:{imdb}");
    let url = format!(
        "{}/lookup/shows?imdb={imdb}",
        client.base_url(Source::Tvmaze)
    );
    client
        .load(
            &key,
            Source::Tvmaze,
            client.get(&url),
            decode_tvmaze_show_id,
        )
        .await
}

fn decode_tvmaze_show_id(bytes: &[u8]) -> Result<(Option<u64>, bool), String> {
    #[derive(Deserialize)]
    struct Show {
        id: u64,
    }

    match serde_json::from_slice::<Option<Show>>(bytes) {
        Ok(Some(Show { id })) if (1..=MAX_SHOW_ID).contains(&id) => Ok((Some(id), false)),
        Ok(None) => Ok((None, true)),
        _ => Err("Credits data is temporarily unavailable.".to_string()),
    }
}
