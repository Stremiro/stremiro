use super::media_normalization::normalize_media_item;
use super::resume_store::ResumeTitleIdentity;
use super::{
    normalize_media_id, normalize_watch_progress_type, DurableStore, LIBRARY_INDEX_KEY,
    LIBRARY_ITEM_PREFIX, LIBRARY_STATUS_ADDED_KEY, WATCH_STATUS_INDEX_KEY,
    WATCH_STATUS_ITEM_PREFIX,
};
use crate::providers::{extract_primary_year, MediaItem};
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub(super) const MAX_BULK_ITEMS: usize = 5_000;

pub(super) fn normalize_bulk_ids(ids: Vec<String>) -> Result<Vec<String>, String> {
    if ids.len() > MAX_BULK_ITEMS {
        return Err(format!("Too many titles. Maximum is {MAX_BULK_ITEMS}."));
    }
    let mut seen = HashSet::with_capacity(ids.len());
    ids.iter()
        .filter(|id| seen.insert(id.trim()))
        .map(|id| normalize_media_id(id).ok_or_else(|| "Invalid media id.".to_string()))
        .collect()
}

pub(super) fn normalize_library_item(mut item: MediaItem) -> Option<MediaItem> {
    // The id is a store key: reject rather than truncate so two hostile ids
    // can't collide onto one key.
    item.id = super::normalize_owned_media_id(item.id)?;
    item.type_ = normalize_watch_progress_type(&item.type_)?;
    // Field bounds + year normalization live in the shared media normalizer;
    // the library adds one rule — a titleless item can't render a row.
    let item = normalize_media_item(item);
    (!item.title.is_empty()).then_some(item)
}

pub(super) fn merge_library_item(existing: Option<&MediaItem>, mut item: MediaItem) -> MediaItem {
    if let Some(existing) = existing {
        item.poster = item.poster.or_else(|| existing.poster.clone());
        item.backdrop = item.backdrop.or_else(|| existing.backdrop.clone());
        item.logo = item.logo.or_else(|| existing.logo.clone());
        item.description = item.description.or_else(|| existing.description.clone());
        item.year = item.year.or_else(|| existing.year.clone());
        item.genres = item.genres.or_else(|| existing.genres.clone());
    }
    // Derived fields must follow the chosen year, including a replacement such as "TBA".
    if item.primary_year.is_none() {
        item.primary_year = extract_primary_year(item.year.as_deref());
        item.display_year = item.primary_year.map(|year| year.to_string());
    }
    item
}

pub(super) fn library_item_key(item_id: &str) -> String {
    format!("{}{}", LIBRARY_ITEM_PREFIX, item_id)
}

/// The two coordinates of an index+item store domain — bundled so the generic
/// index ops below can't mix domains' keys.
#[derive(Clone, Copy)]
pub(super) struct IndexStoreLayout {
    pub index_key: &'static str,
    pub item_key: fn(&str) -> String,
}

pub(super) const LIBRARY_LAYOUT: IndexStoreLayout = IndexStoreLayout {
    index_key: LIBRARY_INDEX_KEY,
    item_key: library_item_key,
};

/// Single write path for index+item stores: drop items absent from `map`,
/// write every entry, persist the sorted index, save once.
pub(super) fn persist_index_map<T: serde::Serialize>(
    store: &DurableStore,
    layout: IndexStoreLayout,
    previous_index: &[String],
    map: &HashMap<String, T>,
) -> Result<(), String> {
    for stale_id in previous_index {
        if !map.contains_key(stale_id) {
            store.delete((layout.item_key)(stale_id));
        }
    }

    let mut index: Vec<&str> = map.keys().map(String::as_str).collect();
    index.sort();
    for (item_id, item) in map {
        store.set((layout.item_key)(item_id), json!(item));
    }
    store.set(layout.index_key, json!(index));
    if layout.index_key == LIBRARY_INDEX_KEY {
        retain_status_added_ids(store, |id| map.contains_key(id));
    }
    store.save()
}

pub(super) fn raw_media_item_id(value: &serde_json::Value) -> Option<&str> {
    value.get("id").or_else(|| value.get(0))?.as_str()
}

/// Targeted removal for index+item domains: deletes the item rows of `ids` and
/// drops them from the index without rewriting the rest of the domain. Stages
/// only; returns how many distinct requested titles had item rows deleted.
pub(super) fn remove_index_ids(
    store: &DurableStore,
    layout: IndexStoreLayout,
    mut index: Vec<String>,
    ids: &HashSet<&str>,
) -> usize {
    let indexed: HashSet<&str> = index.iter().map(String::as_str).collect();
    let mut deleted = HashSet::with_capacity(ids.len());
    for id in ids {
        if !indexed.contains(id) && store.delete((layout.item_key)(id)) {
            deleted.insert((*id).to_owned());
        }
    }
    drop(indexed);
    let len = index.len();
    let is_library = layout.index_key == LIBRARY_INDEX_KEY;
    let mut kept = HashSet::with_capacity(if is_library { len } else { 0 });
    index.retain(|stored_id| {
        // Snapshot reads follow row identity, so removal must also handle aliases and swapped keys.
        let identity = if is_library {
            store.with_value((layout.item_key)(stored_id), |value| {
                normalize_media_id(raw_media_item_id(value?)?)
            })
        } else {
            normalize_media_id(stored_id)
        };
        let id = identity.unwrap_or_else(|| stored_id.clone());
        if ids.contains(id.as_str()) {
            if store.delete((layout.item_key)(stored_id)) {
                deleted.insert(id);
            }
            false
        } else {
            if is_library {
                kept.insert(id);
            }
            true
        }
    });
    if !deleted.is_empty() || index.len() != len {
        store.set(layout.index_key, json!(index));
    }
    if is_library {
        retain_status_added_ids(store, |id| kept.contains(id));
    }
    deleted.len()
}

/// Shared prefix-sweep clear for index/item domains: deletes every key under
/// `prefixes`, resets index/order keys, saves once. Prefix sweep, not index-driven
/// enumeration — a corrupt index parses as empty and would orphan item rows.
pub(super) fn clear_index_domain(
    store: &DurableStore,
    prefixes: &[&str],
    index_keys: &[&str],
) -> Result<(), String> {
    store.delete_matching(|key| prefixes.iter().any(|prefix| key.starts_with(prefix)));
    for index_key in index_keys {
        store.set(*index_key, json!(Vec::<String>::new()));
    }
    store.save()
}

/// Index/order arrays decode member-by-member — one corrupt entry must not
/// orphan every item row behind an empty index.
pub(crate) fn decode_string_list(value: &serde_json::Value) -> Option<Vec<String>> {
    value.as_array().map(|members| {
        members
            .iter()
            .filter_map(|member| member.as_str().map(str::to_owned))
            .collect()
    })
}

/// Index read: absent is an empty domain; a stored non-array or a non-empty array
/// decoding to zero strings is corrupt — erroring keeps a later save from silently
/// overwriting the corrupt index.
pub(super) fn load_index(store: &DurableStore, index_key: &str) -> Result<Vec<String>, String> {
    store.with_value(index_key, |value| {
        let Some(value) = value else {
            return Ok(Vec::new());
        };
        let member_count = value.as_array().map_or(0, Vec::len);
        decode_string_list(value)
            .filter(|index| member_count == 0 || !index.is_empty())
            .ok_or_else(|| format!("Invalid {index_key} index."))
    })
}

pub(super) struct IndexStoreSnapshot<T> {
    pub items: HashMap<String, T>,
    pub index: Vec<String>,
    modified: bool,
}

/// Read-only snapshot: bulk commands must finish capacity checks before even
/// read-repair mutates a live store (dirty data could later flush on exit).
fn read_index_map<T, N, M>(
    store: &DurableStore,
    layout: IndexStoreLayout,
    normalize: N,
    merge: M,
) -> Result<IndexStoreSnapshot<T>, String>
where
    T: serde::de::DeserializeOwned + serde::Serialize,
    N: Fn(&str, T) -> Option<(String, T)>,
    M: Fn(&T, T) -> T,
{
    let index = load_index(store, layout.index_key)?;
    let mut map: HashMap<String, T> = HashMap::with_capacity(index.len());
    let mut modified = false;

    for item_id in &index {
        let Some((key, normalized)) = store
            .get_typed::<T>((layout.item_key)(item_id))
            .and_then(|parsed| normalize(item_id, parsed))
        else {
            modified = true;
            continue;
        };

        if key != *item_id {
            modified = true;
        }

        match map.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                modified = true;
                let merged = merge(entry.get(), normalized);
                entry.insert(merged);
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(normalized);
            }
        }
    }

    Ok(IndexStoreSnapshot {
        items: map,
        index,
        modified,
    })
}

fn load_snapshot<T: serde::Serialize>(
    store: &DurableStore,
    layout: IndexStoreLayout,
    snapshot: IndexStoreSnapshot<T>,
) -> Result<HashMap<String, T>, String> {
    if snapshot.modified {
        persist_index_map(store, layout, &snapshot.index, &snapshot.items)?;
    }
    Ok(snapshot.items)
}

pub(super) fn load_library_index(store: &DurableStore) -> Result<Vec<String>, String> {
    load_index(store, LIBRARY_LAYOUT.index_key).map(unique_sorted)
}

pub(super) fn load_library_map(store: &DurableStore) -> Result<HashMap<String, MediaItem>, String> {
    load_snapshot(store, LIBRARY_LAYOUT, read_library_snapshot(store)?)
}

pub(super) fn load_library_ids(store: &DurableStore) -> Result<Vec<String>, String> {
    let index = load_index(store, LIBRARY_LAYOUT.index_key)?;
    let count = index.len();
    let index = unique_sorted(index);
    if index.len() != count || index.iter().any(|id| library_identity(store, id).is_none()) {
        return Ok(load_library_map(store)?.into_keys().collect());
    }
    Ok(index)
}

fn library_identity(store: &DurableStore, id: &str) -> Option<MediaItem> {
    store
        .get_typed::<super::list_helpers::ListItemIdentity>(library_item_key(id))?
        .normalized_item()
        .filter(|item| item.id == id)
}

impl From<MediaItem> for ResumeTitleIdentity {
    fn from(item: MediaItem) -> Self {
        Self {
            id: item.id,
            type_: item.type_,
        }
    }
}

pub(super) fn load_library_item_identities(
    store: &DurableStore,
    index: Vec<String>,
) -> Result<Vec<ResumeTitleIdentity>, String> {
    let mut items = Vec::with_capacity(index.len());
    for id in index {
        match library_identity(store, &id) {
            Some(item) => items.push(item.into()),
            // Keep full snapshots and donor metadata intact when the index needs repair.
            None => {
                return load_library_map(store)
                    .map(|items| items.into_values().map(Into::into).collect())
            }
        }
    }
    Ok(items)
}

pub(super) fn read_library_snapshot(
    store: &DurableStore,
) -> Result<IndexStoreSnapshot<MediaItem>, String> {
    read_index_map(
        store,
        LIBRARY_LAYOUT,
        |_item_id, item| normalize_library_item(item).map(|item| (item.id.clone(), item)),
        |existing, incoming| merge_library_item(Some(existing), incoming),
    )
}

pub(super) fn load_status_added_ids(store: &DurableStore) -> Vec<String> {
    store
        .with_value(LIBRARY_STATUS_ADDED_KEY, |value| {
            value.and_then(decode_string_list)
        })
        .unwrap_or_default()
}

pub(super) fn mark_status_added(store: &DurableStore, id: &str) {
    let mut ids = load_status_added_ids(store);
    if !ids.iter().any(|entry| entry == id) {
        ids.push(id.to_string());
        store.set(LIBRARY_STATUS_ADDED_KEY, json!(ids));
    }
}

/// Stages the pruned marker without saving; returns whether it changed.
pub(super) fn retain_status_added_ids(store: &DurableStore, keep: impl Fn(&str) -> bool) -> bool {
    let mut ids = load_status_added_ids(store);
    let len = ids.len();
    ids.retain(|id| keep(id));
    let changed = ids.len() != len;
    if changed {
        store.set(LIBRARY_STATUS_ADDED_KEY, json!(ids));
    }
    changed
}

pub(super) fn watch_status_item_key(item_id: &str) -> String {
    format!("{}{}", WATCH_STATUS_ITEM_PREFIX, item_id)
}

pub(super) const WATCH_STATUS_LAYOUT: IndexStoreLayout = IndexStoreLayout {
    index_key: WATCH_STATUS_INDEX_KEY,
    item_key: watch_status_item_key,
};

/// Rust is the single authority for watch-status values (`watching`/`watched`/
/// `plan_to_watch`/`dropped`) — IPC, legacy stores, and backups funnel through
/// here so arbitrary strings never persist.
pub(crate) fn normalize_watch_status(value: &str) -> Option<String> {
    match value.trim() {
        status if status.eq_ignore_ascii_case("watching") => Some("watching".to_string()),
        status if status.eq_ignore_ascii_case("watched") => Some("watched".to_string()),
        status
            if status.eq_ignore_ascii_case("plan_to_watch")
                || status.eq_ignore_ascii_case("plan to watch") =>
        {
            Some("plan_to_watch".to_string())
        }
        status if status.eq_ignore_ascii_case("dropped") => Some("dropped".to_string()),
        _ => None,
    }
}

pub(super) fn load_watch_status_index(store: &DurableStore) -> Result<Vec<String>, String> {
    load_index(store, WATCH_STATUS_LAYOUT.index_key).map(unique_sorted)
}

/// Set indexes are stored sorted. A duplicate entry must not inflate a capacity
/// check or count the same title twice; reads do not rewrite the file.
fn unique_sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort_unstable();
    ids.dedup();
    ids
}

pub(super) fn load_watch_statuses_map(
    store: &DurableStore,
) -> Result<HashMap<String, String>, String> {
    load_snapshot(
        store,
        WATCH_STATUS_LAYOUT,
        read_watch_status_snapshot(store)?,
    )
}

pub(super) fn read_watch_status_snapshot(
    store: &DurableStore,
) -> Result<IndexStoreSnapshot<String>, String> {
    read_index_map(
        store,
        WATCH_STATUS_LAYOUT,
        |item_id, status: String| {
            let item_id = normalize_media_id(item_id)?;
            normalize_watch_status(&status).map(|status| (item_id, status))
        },
        |_existing, incoming| incoming,
    )
}

/// Order known IDs, then append omitted IDs in their current order so a stale
/// reorder cannot discard newer entries.
pub(super) fn reorder_known_ids(current: &[String], requested: Vec<String>) -> Vec<String> {
    let mut remaining: HashSet<&str> = current.iter().map(String::as_str).collect();
    let mut merged: Vec<String> = Vec::with_capacity(current.len());

    for id in requested {
        if remaining.remove(id.as_str()) {
            merged.push(id);
        }
    }
    for id in current {
        if remaining.remove(id.as_str()) {
            merged.push(id.clone());
        }
    }

    merged
}

#[cfg(test)]
mod tests {
    use super::super::library_commands::resolve_library_items;
    use super::*;
    use crate::test_helpers::{test_media_item, test_store};

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn library_ids_repair_duplicates_while_calendar_identity_reads_project_metadata() {
        let fixture = test_store();
        let store = &fixture.store;
        let item = MediaItem {
            description: Some("Keep this description".into()),
            ..test_media_item("a", "movie")
        };
        store.set(library_item_key("a"), json!(item));
        store.set(LIBRARY_INDEX_KEY, json!(["a", "a"]));
        let projected =
            load_library_item_identities(store, load_library_index(store).unwrap()).unwrap();
        assert_eq!(projected[0].id, "a");
        assert_eq!(projected[0].type_, "movie");
        assert_eq!(load_index(store, LIBRARY_INDEX_KEY).unwrap(), ["a", "a"]);
        assert_eq!(load_library_ids(store).unwrap(), ["a"]);
        assert_eq!(load_index(store, LIBRARY_INDEX_KEY).unwrap(), ["a"]);
        assert_eq!(load_library_ids(store).unwrap(), ["a"]);
        assert_eq!(store.get(library_item_key("a")), Some(json!(item)));
        store.set(LIBRARY_INDEX_KEY, json!(["a", "missing"]));
        assert_eq!(load_library_ids(store).unwrap(), ["a"]);
        assert_eq!(load_index(store, LIBRARY_INDEX_KEY).unwrap(), ["a"]);
    }

    #[test]
    fn reorder_known_ids_appends_omissions_and_deduplicates() {
        for (current, request, expected) in [
            // Omitted ids keep their items, appended in current order — a stale
            // snapshot payload must not drop entries added after it was captured.
            (
                ids(&["a", "b", "c"]),
                ids(&["c", "a"]),
                ids(&["c", "a", "b"]),
            ),
            // Unknown and duplicate requested ids are ignored.
            (
                ids(&["a", "b", "c"]),
                ids(&["ghost", "b", "b", "a"]),
                ids(&["b", "a", "c"]),
            ),
            // An empty request preserves current order.
            (ids(&["a", "b"]), Vec::new(), ids(&["a", "b"])),
            // Corrupt repeated current ids dedupe; an empty request cannot resurrect one.
            (ids(&["a", "b", "a"]), ids(&["b", "a"]), ids(&["b", "a"])),
            (ids(&["a", "b", "a"]), Vec::new(), ids(&["a", "b"])),
        ] {
            assert_eq!(reorder_known_ids(&current, request), expected);
        }
    }

    #[test]
    fn bulk_library_resolution_is_bounded_deduplicated_and_read_only() {
        let fixture = test_store();
        let item = test_media_item("a", "movie");
        fixture.store.set(LIBRARY_INDEX_KEY, json!(["a"]));
        fixture.store.set(library_item_key("a"), json!(item));
        fixture.store.save().unwrap();
        let before = std::fs::read(&fixture.path).unwrap();
        let items = resolve_library_items(&fixture.store, vec![" a ".into(), "a".into()]).unwrap();
        assert_eq!(serde_json::to_value(items).unwrap(), json!([item]));
        assert!(resolve_library_items(&fixture.store, Vec::new())
            .unwrap()
            .is_empty());
        assert_eq!(
            serde_json::to_value(
                resolve_library_items(&fixture.store, vec!["missing".into(), "a".into()]).unwrap()
            )
            .unwrap(),
            json!([item])
        );
        assert!(resolve_library_items(&fixture.store, vec!["missing".into()]).is_err());
        assert!(normalize_bulk_ids(vec!["a".into(), "".into()]).is_err());
        assert!(normalize_bulk_ids(vec!["a".into(); MAX_BULK_ITEMS]).is_ok());
        assert!(normalize_bulk_ids(vec!["a".into(); MAX_BULK_ITEMS + 1]).is_err());
        fixture.store.save().unwrap();
        assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
        assert_eq!(fixture.store.save_count(), 1);
    }

    #[test]
    fn borrowed_library_merge_preserves_missing_metadata_without_mutating_existing() {
        let mut existing = test_media_item("a", "movie");
        existing.poster = Some("https://img.example/old.jpg".into());
        existing.backdrop = Some("https://img.example/backdrop.jpg".into());
        existing.logo = Some("https://img.example/logo.png".into());
        existing.description = Some("Existing description".into());
        existing.year = Some("2024".into());
        existing.primary_year = Some(2024);
        existing.display_year = Some("2024".into());
        existing.genres = Some(vec!["Drama".into()]);
        let before = json!(existing);
        let mut incoming = test_media_item("a", "movie");
        incoming.title = "New title".into();
        incoming.poster = Some("https://img.example/new.jpg".into());
        let merged = merge_library_item(Some(&existing), incoming);
        assert_eq!(merged.title, "New title");
        assert_eq!(
            merged.poster.as_deref(),
            Some("https://img.example/new.jpg")
        );
        assert_eq!(merged.backdrop, existing.backdrop);
        assert_eq!(merged.logo, existing.logo);
        assert_eq!(merged.description, existing.description);
        assert_eq!(merged.year, existing.year);
        assert_eq!(merged.primary_year, Some(2024));
        assert_eq!(merged.display_year, existing.display_year);
        assert_eq!(merged.genres, existing.genres);
        assert_eq!(json!(existing), before);

        let mut revised = test_media_item("a", "movie");
        revised.year = Some("TBA".into());
        let merged = merge_library_item(Some(&existing), normalize_library_item(revised).unwrap());
        assert_eq!(merged.year.as_deref(), Some("TBA"));
        assert_eq!(merged.primary_year, None);
        assert_eq!(merged.display_year, None);
    }

    #[test]
    fn new_library_merge_derives_year_fields_without_an_existing_item() {
        let mut item = test_media_item("a", "movie");
        item.year = Some("2023-2024".into());
        let merged = merge_library_item(None, item);
        assert_eq!(merged.primary_year, Some(2023));
        assert_eq!(merged.display_year.as_deref(), Some("2023"));
    }

    #[test]
    fn watch_status_read_normalizes_ids_and_repairs_collisions() {
        let test = crate::test_helpers::test_store();
        let overlong = "a".repeat(super::super::MEDIA_ID_MAX_CHARS + 1);
        let rows = [
            (" tt123 ", " WATCHED "),
            ("tt123", "watching"),
            (" tt456 ", "invalid"),
            ("tt456", "plan to watch"),
            (" ", "watched"),
            ("null", "watched"),
            ("undefined", "watched"),
            (overlong.as_str(), "watched"),
        ];
        for (id, status) in rows {
            test.store.set(watch_status_item_key(id), json!(status));
        }
        test.store
            .set(WATCH_STATUS_INDEX_KEY, json!(rows.map(|(id, _status)| id)));

        let snapshot = read_watch_status_snapshot(&test.store).unwrap();
        let expected = HashMap::from([
            ("tt123".to_string(), "watching".to_string()),
            ("tt456".to_string(), "plan_to_watch".to_string()),
        ]);
        assert_eq!(snapshot.items, expected);
        assert!(snapshot.modified);
        assert_eq!(test.store.save_count(), 0);
        assert!(test.store.get(watch_status_item_key(" tt123 ")).is_some());
        assert_eq!(load_watch_statuses_map(&test.store).unwrap(), expected);
        assert_eq!(test.store.save_count(), 1);
        assert_eq!(
            load_watch_status_index(&test.store).unwrap(),
            ["tt123", "tt456"]
        );
        for (id, _status) in rows {
            if !expected.contains_key(id) {
                assert!(test.store.get(watch_status_item_key(id)).is_none());
            }
        }
        assert_eq!(load_watch_statuses_map(&test.store).unwrap(), expected);
        assert_eq!(test.store.save_count(), 1);
    }
}
