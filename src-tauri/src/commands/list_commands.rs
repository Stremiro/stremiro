use super::list_helpers::{
    list_item_store_key, list_meta_key, load_list, load_lists_order, normalize_list_icon,
    normalize_list_id, normalize_list_name, ListError, ListErrorKind, ListItemIdentity, UserList,
    UserListSummary, UserListWithItems, LISTS_ORDER_KEY, LIST_ITEM_KEY_PREFIX, MAX_LISTS,
    MAX_LIST_ITEMS,
};
use super::resume_store::ResumeTitleIdentity;
use super::store_helpers::{merge_library_item, normalize_library_item, reorder_known_ids};
use super::{normalize_media_id, run_typed_store_op, with_store, DurableStore, LISTS_STORE_FILE};
use crate::providers::MediaItem;
use serde_json::json;
use std::collections::HashSet;
use tauri::{command, AppHandle};

fn require_list_id(list_id: &str) -> Result<String, String> {
    normalize_list_id(list_id).ok_or_else(|| "Invalid list id.".to_string())
}

#[command]
pub async fn create_list(
    app: AppHandle,
    name: String,
    icon: Option<String>,
) -> Result<UserList, ListError> {
    // Store file IO is blocking: run the read-modify-write off the async
    // worker, matching the library/history command pattern.
    with_store(app, LISTS_STORE_FILE, move |store| {
        let name = normalize_list_name(&name).ok_or_else(|| {
            ListError::new(ListErrorKind::ListNameRequired, "List name is required.")
        })?;
        let id = format!("list_{}", uuid::Uuid::new_v4().simple());

        let list = UserList {
            id: id.clone(),
            name,
            icon: normalize_list_icon(icon.as_deref()),
            item_ids: Vec::new(),
        };

        let mut order = load_lists_order(&store)?;
        if order.len() >= MAX_LISTS {
            return Err(ListError::new(
                ListErrorKind::TooManyLists,
                format!("Too many lists. Maximum is {}.", MAX_LISTS),
            ));
        }
        order.push(id.clone());

        store.set(list_meta_key(&id), json!(list));
        store.set(LISTS_ORDER_KEY, json!(order));
        store.save()?;

        Ok(list)
    })
    .await
}

#[command]
pub async fn delete_list(app: AppHandle, list_id: String) -> Result<(), ListError> {
    let list_id = require_list_id(&list_id)?;
    with_store(app, LISTS_STORE_FILE, move |store| {
        // Validate the order index before the first mutation — a corrupt header must
        // fail without leaving dirty deletes the exit flush would commit.
        let mut order = load_lists_order(&store)?;

        store.delete(list_meta_key(&list_id));

        // Prefix sweep, not meta enumeration — a corrupt meta has no readable
        // item_ids and partial writes leave unlisted item keys. The trailing `:`
        // keeps `list_a` from matching `list_ab`'s items.
        let item_prefix = format!("{LIST_ITEM_KEY_PREFIX}{list_id}:");
        store.delete_matching(|key| key.starts_with(&item_prefix));

        order.retain(|id| id != &list_id);
        store.set(LISTS_ORDER_KEY, json!(order));
        store.save()?;

        Ok(())
    })
    .await
}

#[command]
pub async fn rename_list(
    app: AppHandle,
    list_id: String,
    name: String,
    icon: Option<String>,
) -> Result<(), ListError> {
    let list_id = require_list_id(&list_id)?;
    with_store(app, LISTS_STORE_FILE, move |store| {
        let mut list = load_list(&store, &list_id)?;

        list.name = normalize_list_name(&name).ok_or_else(|| {
            ListError::new(ListErrorKind::ListNameRequired, "List name is required.")
        })?;
        if let Some(next_icon) = icon {
            list.icon = normalize_list_icon(Some(next_icon.as_str()));
        }

        store.set(list_meta_key(&list_id), json!(list));
        store.save()?;

        Ok(())
    })
    .await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AddListTitlesResult {
    summary: UserListSummary,
    added: usize,
    accepted_indices: Vec<usize>,
    failure: Option<ListError>,
}

fn append_list_titles(
    store: &DurableStore,
    list_id: String,
    items: Vec<MediaItem>,
) -> Result<AddListTitlesResult, ListError> {
    let mut list = load_list(store, &list_id)?;
    let initial_count = list.item_ids.len();
    let mut known =
        (items.len() > 1).then(|| list.item_ids.iter().cloned().collect::<HashSet<_>>());
    let mut accepted_indices = Vec::new();
    let mut failure = None;
    for (index, item) in items.into_iter().enumerate() {
        let Some(item) = normalize_library_item(item) else {
            failure.get_or_insert_with(|| {
                "Invalid media item. Missing required id, title, or type."
                    .to_string()
                    .into()
            });
            continue;
        };
        let saved = known.as_ref().map_or_else(
            || list.item_ids.contains(&item.id),
            |ids| ids.contains(&item.id),
        );
        if !saved {
            if list.item_ids.len() >= MAX_LIST_ITEMS {
                failure.get_or_insert_with(|| {
                    ListError::new(
                        ListErrorKind::ListFull,
                        format!("List is full. Maximum is {MAX_LIST_ITEMS} items."),
                    )
                });
                continue;
            }
            if let Some(known) = &mut known {
                known.insert(item.id.clone());
            }
            store.set(list_item_store_key(&list_id, &item.id), json!(item));
            list.item_ids.push(item.id);
        }
        accepted_indices.push(index);
    }
    let added = list.item_ids.len() - initial_count;
    if added > 0 {
        store.set(list_meta_key(&list_id), json!(list));
    }
    if !accepted_indices.is_empty() {
        store.save()?;
    }
    Ok(AddListTitlesResult {
        summary: UserListSummary {
            id: list_id,
            name: list.name,
            icon: list.icon,
            item_count: list.item_ids.len(),
            contains_item: !accepted_indices.is_empty(),
        },
        added,
        accepted_indices,
        failure,
    })
}

#[command]
pub(crate) async fn add_titles_to_list(
    app: AppHandle,
    list_id: String,
    items: Vec<MediaItem>,
) -> Result<AddListTitlesResult, ListError> {
    let list_id = require_list_id(&list_id)?;
    let limit = super::store_helpers::MAX_BULK_ITEMS;
    if items.len() > limit {
        return Err(format!("Too many titles. Maximum is {limit}.").into());
    }
    with_store(app, LISTS_STORE_FILE, move |store| {
        append_list_titles(&store, list_id, items)
    })
    .await
}

fn add_list_items(
    store: &DurableStore,
    list_id: &str,
    resolve_items: impl FnOnce() -> Result<Vec<MediaItem>, ListError>,
) -> Result<usize, ListError> {
    let mut list = load_list(store, list_id)?;
    let items = resolve_items()?;
    if items.is_empty() {
        return Ok(0);
    }
    let known: HashSet<&str> = list.item_ids.iter().map(String::as_str).collect();
    let new_ids: Vec<String> = items
        .iter()
        .filter(|item| !known.contains(item.id.as_str()))
        .map(|item| item.id.clone())
        .collect();
    if !new_ids.is_empty() && list.item_ids.len() + new_ids.len() > MAX_LIST_ITEMS {
        return Err(ListError::new(
            ListErrorKind::ListFull,
            format!("A custom list cannot exceed {} items", MAX_LIST_ITEMS),
        ));
    }
    drop(known);
    let added = new_ids.len();
    list.item_ids.extend(new_ids);
    // Library resolution already supplies unique, validated items.
    for item in items {
        let key = list_item_store_key(list_id, &item.id);
        let existing = store
            .get_typed(&key)
            .and_then(normalize_library_item)
            .filter(|existing| existing.id == item.id);
        let item = merge_library_item(existing.as_ref(), item);
        store.set(key, json!(item));
    }
    store.set(list_meta_key(list_id), json!(list));
    store.save()?;
    Ok(added)
}

#[command]
pub async fn bulk_add_to_list(
    app: AppHandle,
    list_id: String,
    item_ids: Vec<String>,
) -> Result<usize, ListError> {
    run_typed_store_op(move || {
        let list_id = require_list_id(&list_id)?;
        let store = super::open_store(&app, LISTS_STORE_FILE)?;
        add_list_items(&store, &list_id, || {
            let library = super::open_store(&app, super::LIBRARY_STORE_FILE)?;
            super::library_commands::resolve_library_items(&library, item_ids)
                .map_err(|error| String::from(error).into())
        })
    })
    .await
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct RemovedListItem {
    item: MediaItem,
    index: usize,
    /// Original predecessor id: Undo re-anchors beside it, so reorders made
    /// after the removal keep restored titles next to their old neighbour.
    #[serde(default)]
    after: Option<String>,
}

fn remove_list_items(
    store: &DurableStore,
    list_id: &str,
    item_ids: Vec<String>,
) -> Result<Vec<RemovedListItem>, ListError> {
    let mut list = load_list(store, list_id)?;
    let ids: HashSet<String> = super::store_helpers::normalize_bulk_ids(item_ids)?
        .into_iter()
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    // A missing or corrupt item record must not block removal; it just can't be restored.
    let removed = list
        .item_ids
        .iter()
        .enumerate()
        .filter(|(_, id)| ids.contains(*id))
        .filter_map(|(index, id)| {
            store
                .get_typed(list_item_store_key(list_id, id))
                .and_then(normalize_library_item)
                .filter(|item| item.id == *id)
                .map(|item| RemovedListItem {
                    item,
                    index,
                    after: index
                        .checked_sub(1)
                        .map(|before| list.item_ids[before].clone()),
                })
        })
        .collect::<Vec<_>>();
    list.item_ids.retain(|id| !ids.contains(id));
    for id in ids {
        store.delete(list_item_store_key(list_id, &id));
    }
    store.set(list_meta_key(list_id), json!(list));
    store.save()?;
    Ok(removed)
}

#[command]
pub async fn bulk_remove_from_list(
    app: AppHandle,
    list_id: String,
    item_ids: Vec<String>,
) -> Result<Vec<RemovedListItem>, ListError> {
    let list_id = require_list_id(&list_id)?;
    with_store(app, LISTS_STORE_FILE, move |store| {
        remove_list_items(&store, &list_id, item_ids)
    })
    .await
}

fn restore_list_entries(
    store: &DurableStore,
    list_id: &str,
    entries: Vec<RemovedListItem>,
) -> Result<(), ListError> {
    if entries.len() > super::store_helpers::MAX_BULK_ITEMS {
        return Err("Too many titles.".to_string().into());
    }
    let mut list = load_list(store, list_id)?;
    let known: HashSet<&str> = list.item_ids.iter().map(String::as_str).collect();
    let mut prepared = Vec::with_capacity(entries.len());
    let mut seen = HashSet::with_capacity(entries.len());
    for entry in entries {
        if entry.index >= MAX_LIST_ITEMS {
            return Err("Invalid list position.".to_string().into());
        }
        let item =
            normalize_library_item(entry.item).ok_or_else(|| "Invalid media item.".to_string())?;
        if !known.contains(item.id.as_str()) && seen.insert(item.id.clone()) {
            prepared.push(RemovedListItem {
                item,
                index: entry.index,
                after: entry.after,
            });
        }
    }
    if prepared.is_empty() {
        return Ok(());
    }
    if list.item_ids.len() + prepared.len() > MAX_LIST_ITEMS {
        return Err(ListError::new(ListErrorKind::ListFull, "List is full."));
    }
    drop(known);
    list.item_ids = restored_list_order(list.item_ids, &mut prepared);
    for entry in prepared {
        store.set(
            list_item_store_key(list_id, &entry.item.id),
            json!(entry.item),
        );
    }
    store.set(list_meta_key(list_id), json!(list));
    store.save()?;
    Ok(())
}

fn restored_list_order(mut order: Vec<String>, entries: &mut [RemovedListItem]) -> Vec<String> {
    entries.sort_by_key(|entry| entry.index);
    order.reserve(entries.len());
    let mut previous = None;
    for entry in entries {
        let anchor = match (entry.after.as_deref(), previous) {
            (Some(after), Some((id, position))) if after == id => Some(position),
            (Some(after), _) => order.iter().position(|id| id == after),
            (None, _) => None,
        };
        let position = anchor.map_or(entry.index.min(order.len()), |anchor| anchor + 1);
        order.insert(position, entry.item.id.clone());
        previous = Some((entry.item.id.as_str(), position));
    }
    order
}

#[command]
pub async fn restore_list_items(
    app: AppHandle,
    list_id: String,
    entries: Vec<RemovedListItem>,
) -> Result<(), ListError> {
    let list_id = require_list_id(&list_id)?;
    with_store(app, LISTS_STORE_FILE, move |store| {
        restore_list_entries(&store, &list_id, entries)
    })
    .await
}

#[command]
pub async fn remove_from_list(
    app: AppHandle,
    list_id: String,
    item_id: String,
) -> Result<(), ListError> {
    let list_id = require_list_id(&list_id)?;
    let item_id =
        normalize_media_id(&item_id).ok_or_else(|| "Invalid list item id.".to_string())?;
    with_store(app, LISTS_STORE_FILE, move |store| {
        remove_list_items(&store, &list_id, vec![item_id]).map(|_| ())
    })
    .await
}

#[command]
pub async fn get_lists(app: AppHandle) -> Result<Vec<UserListWithItems>, ListError> {
    super::with_store(app, LISTS_STORE_FILE, |store| Ok(read_lists(&store)?)).await
}

#[command]
pub async fn get_list_summaries(
    app: AppHandle,
    item_id: Option<String>,
) -> Result<Vec<UserListSummary>, ListError> {
    let item_id = item_id.as_deref().and_then(normalize_media_id);
    super::with_store(app, LISTS_STORE_FILE, move |store| {
        Ok(read_list_summaries(&store, item_id.as_deref())?)
    })
    .await
}

fn read_list_summaries(
    store: &DurableStore,
    item_id: Option<&str>,
) -> Result<Vec<UserListSummary>, String> {
    // The store gate serializes this scan with mutations. Only unchanged lists can skip item reads.
    let summary = |list: UserList| UserListSummary {
        item_count: list.item_ids.len(),
        contains_item: item_id.is_some_and(|id| list.item_ids.iter().any(|item| item == id)),
        id: list.id,
        name: list.name,
        icon: list.icon,
    };
    if store.list_index_validated() {
        return Ok(load_lists_order(store)?
            .into_iter()
            .filter_map(|id| store.get_typed(list_meta_key(&id)))
            .map(summary)
            .collect());
    }
    read_and_repair_lists_with(store, read_list_identity, |_| (), |list, _| summary(list))
}

fn read_list_identity(store: &DurableStore, key: &str) -> Option<MediaItem> {
    store.get_typed::<ListItemIdentity>(key)?.normalized_item()
}

fn read_list_item(store: &DurableStore, key: &str) -> Option<MediaItem> {
    normalize_library_item(store.get_typed(key)?)
}

pub(super) fn read_lists(store: &DurableStore) -> Result<Vec<UserListWithItems>, String> {
    read_and_repair_lists_with(
        store,
        read_list_item,
        std::convert::identity,
        |list, items| UserListWithItems {
            id: list.id,
            name: list.name,
            icon: list.icon,
            item_ids: list.item_ids,
            items,
        },
    )
}

pub(super) fn read_list_item_identities(
    store: &DurableStore,
) -> Result<Vec<ResumeTitleIdentity>, String> {
    read_and_repair_lists_with(
        store,
        read_list_identity,
        ResumeTitleIdentity::from,
        |_list, items| items,
    )
    .map(|lists| lists.into_iter().flatten().collect())
}

fn read_and_repair_lists_with<T, R>(
    store: &DurableStore,
    load: impl Fn(&DurableStore, &str) -> Option<MediaItem>,
    project: impl Fn(MediaItem) -> T,
    build: impl Fn(UserList, Vec<T>) -> R,
) -> Result<Vec<R>, String> {
    let order = load_lists_order(store)?;
    let mut result = Vec::with_capacity(order.len());
    let mut surviving_ids = Vec::with_capacity(order.len());
    let mut modified = false;

    for list_id in &order {
        let Some(mut list) = store.get_typed::<UserList>(list_meta_key(list_id)) else {
            continue;
        };
        surviving_ids.push(list_id);
        let mut seen = HashSet::with_capacity(list.item_ids.len());
        let items = list
            .item_ids
            .iter()
            .map(|id| {
                let item = load(store, &list_item_store_key(list_id, id))?;
                (item.id == *id && seen.insert(id.as_str())).then(|| project(item))
            })
            .collect::<Option<Vec<_>>>();
        drop(seen);
        let repaired = items.is_none();
        let items = items.unwrap_or_else(|| {
            // Read all originals before rewriting swapped keys. First valid claimant wins.
            let mut unique = HashSet::new();
            let rows: Vec<_> = list
                .item_ids
                .iter()
                .filter_map(|id| read_list_item(store, &list_item_store_key(list_id, id)))
                .filter(|item| unique.insert(item.id.clone()))
                .collect();
            for id in &list.item_ids {
                store.delete(list_item_store_key(list_id, id));
            }
            list.item_ids.clear();
            rows.into_iter()
                .map(|item| {
                    store.set(list_item_store_key(list_id, &item.id), json!(item));
                    list.item_ids.push(item.id.clone());
                    project(item)
                })
                .collect()
        });
        if repaired || list.id != *list_id {
            modified = true;
            list.id.clone_from(list_id);
            store.set(list_meta_key(list_id), json!(list));
        }
        result.push(build(list, items));
    }

    // Ghost order entries never surface in the result.
    if surviving_ids.len() != order.len() {
        modified = true;
        store.set(LISTS_ORDER_KEY, json!(surviving_ids));
    }
    if modified {
        store.save()?;
    }
    store.mark_list_index_validated();
    Ok(result)
}

#[command]
pub async fn reorder_list_items(
    app: AppHandle,
    list_id: String,
    item_ids: Vec<String>,
) -> Result<(), ListError> {
    let list_id = require_list_id(&list_id)?;
    // Payload bound before spawning: the merge is O(n+m) but still allocates
    // per payload element, so reject oversized payloads up front.
    if item_ids.len() > MAX_LIST_ITEMS {
        return Err(format!("Too many list items. Maximum is {}.", MAX_LIST_ITEMS).into());
    }
    with_store(app, LISTS_STORE_FILE, move |store| {
        let mut list = load_list(&store, &list_id)?;

        list.item_ids = reorder_known_ids(&list.item_ids, item_ids);

        store.set(list_meta_key(&list_id), json!(list));
        store.save()?;

        Ok(())
    })
    .await
}

#[command]
pub async fn reorder_lists(app: AppHandle, list_ids: Vec<String>) -> Result<(), ListError> {
    if list_ids.len() > MAX_LISTS {
        return Err(ListError::new(
            ListErrorKind::TooManyLists,
            format!("Too many lists. Maximum is {}.", MAX_LISTS),
        ));
    }
    with_store(app, LISTS_STORE_FILE, move |store| {
        let current_order = load_lists_order(&store)?;
        // Merge rule lives in `reorder_known_ids` — omitted ids append in current order.
        let new_order = reorder_known_ids(&current_order, list_ids);

        store.set(LISTS_ORDER_KEY, json!(new_order));
        store.save()?;

        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::super::library_commands::resolve_library_items;
    use super::super::store_helpers::library_item_key;
    use super::super::LIBRARY_INDEX_KEY;
    use super::*;
    use crate::test_helpers::{test_media_item, test_store};

    fn seed_list(store: &DurableStore, ids: Vec<String>) {
        store.set(
            list_meta_key("list_a"),
            json!(UserList {
                id: "list_a".into(),
                name: "List".into(),
                icon: "list".into(),
                item_ids: ids,
            }),
        );
        store.save().unwrap();
    }

    #[test]
    fn summaries_recheck_item_records_after_store_changes() {
        let fixture = test_store();
        let store = &fixture.store;
        store.set(LISTS_ORDER_KEY, json!(["list_a"]));
        for id in ["a", "b", "c"] {
            store.set(
                list_item_store_key("list_a", id),
                json!(test_media_item(id, "movie")),
            );
        }
        seed_list(store, vec!["a".into(), "b".into(), "c".into()]);
        let summary = |id| read_list_summaries(store, Some(id)).unwrap().remove(0);
        assert!(summary("a").contains_item);
        assert!(store.list_index_validated());
        assert!(!summary("missing").contains_item);
        store.set(list_item_store_key("list_a", "a"), json!(null));
        assert!(!summary("a").contains_item);
        store.delete(list_item_store_key("list_a", "b"));
        assert_eq!(summary("b").item_count, 1);
        store.delete_matching(|key| key.starts_with(LIST_ITEM_KEY_PREFIX));
        assert_eq!(summary("c").item_count, 0);
    }

    #[test]
    fn bulk_list_remove_returns_original_positions_and_undo_restores_order_once() {
        let fixture = test_store();
        let ids = ["a", "b", "c", "d"];
        for id in ids {
            fixture.store.set(
                list_item_store_key("list_a", id),
                json!(test_media_item(id, "movie")),
            );
        }
        seed_list(&fixture.store, ids.map(String::from).to_vec());
        let entries = remove_list_items(
            &fixture.store,
            "list_a",
            vec![" d ".into(), "b".into(), "b".into(), "missing".into()],
        )
        .unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.item.id.as_str(), entry.index))
                .collect::<Vec<_>>(),
            [("b", 1), ("d", 3)]
        );
        assert_eq!(
            load_list(&fixture.store, "list_a").unwrap().item_ids,
            ["a", "c"]
        );
        assert_eq!(fixture.store.save_count(), 2);
        let wire = serde_json::to_value(&entries).unwrap();
        restore_list_entries(&fixture.store, "list_a", entries).unwrap();
        assert_eq!(load_list(&fixture.store, "list_a").unwrap().item_ids, ids);
        assert_eq!(fixture.store.save_count(), 3);
        restore_list_entries(
            &fixture.store,
            "list_a",
            serde_json::from_value(wire).unwrap(),
        )
        .unwrap();
        assert_eq!(load_list(&fixture.store, "list_a").unwrap().item_ids, ids);
        assert_eq!(fixture.store.save_count(), 3);
    }

    #[test]
    fn list_undo_reanchors_after_reorder_and_falls_back_to_index() {
        let fixture = test_store();
        let ids = ["a", "b", "c", "d"];
        for id in ids {
            fixture.store.set(
                list_item_store_key("list_a", id),
                json!(test_media_item(id, "movie")),
            );
        }
        seed_list(&fixture.store, ids.map(String::from).to_vec());
        let entries =
            remove_list_items(&fixture.store, "list_a", vec!["c".into(), "b".into()]).unwrap();
        let wire = serde_json::to_value(&entries).unwrap();
        assert_eq!(wire[0]["after"], "a");
        assert_eq!(wire[1]["after"], "b");
        seed_list(&fixture.store, vec!["d".into(), "a".into()]);
        restore_list_entries(&fixture.store, "list_a", entries).unwrap();
        assert_eq!(
            load_list(&fixture.store, "list_a").unwrap().item_ids,
            ["d", "a", "b", "c"]
        );
        seed_list(&fixture.store, vec!["x".into(), "y".into()]);
        let legacy: Vec<RemovedListItem> = serde_json::from_value(serde_json::json!([
            { "item": test_media_item("z", "movie"), "index": 1 }
        ]))
        .unwrap();
        restore_list_entries(&fixture.store, "list_a", legacy).unwrap();
        assert_eq!(
            load_list(&fixture.store, "list_a").unwrap().item_ids,
            ["x", "z", "y"]
        );
    }

    #[test]
    fn list_remove_drops_ids_without_item_records_but_returns_only_restorable_entries() {
        let fixture = test_store();
        fixture.store.set(
            list_item_store_key("list_a", "a"),
            json!(test_media_item("a", "movie")),
        );
        seed_list(&fixture.store, vec!["ghost".into(), "a".into()]);
        let entries =
            remove_list_items(&fixture.store, "list_a", vec!["ghost".into(), "a".into()]).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.item.id.as_str(), entry.index))
                .collect::<Vec<_>>(),
            [("a", 1)]
        );
        assert!(load_list(&fixture.store, "list_a")
            .unwrap()
            .item_ids
            .is_empty());
    }

    #[test]
    fn bulk_list_remove_rejects_invalid_or_oversized_input_before_mutation() {
        let fixture = test_store();
        fixture.store.set(
            list_item_store_key("list_a", "a"),
            json!(test_media_item("a", "movie")),
        );
        seed_list(&fixture.store, vec!["a".into()]);
        let before = std::fs::read(&fixture.path).unwrap();
        assert!(remove_list_items(&fixture.store, "list_a", Vec::new())
            .unwrap()
            .is_empty());
        assert!(remove_list_items(&fixture.store, "list_a", vec!["a".into(), "".into()]).is_err());
        assert!(remove_list_items(
            &fixture.store,
            "list_a",
            vec!["a".into(); super::super::store_helpers::MAX_BULK_ITEMS + 1]
        )
        .is_err());
        assert_eq!(
            remove_list_items(&fixture.store, "list_missing", vec!["a".into()])
                .unwrap_err()
                .kind,
            ListErrorKind::ListNotFound
        );
        fixture.store.save().unwrap();
        assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
        assert_eq!(fixture.store.save_count(), 1);
    }

    #[test]
    fn list_undo_preserves_new_membership_and_rejects_invalid_positions_atomically() {
        let fixture = test_store();
        fixture.store.set(
            list_item_store_key("list_a", "a"),
            json!(test_media_item("a", "movie")),
        );
        seed_list(&fixture.store, vec!["a".into()]);
        let entry = |id, index| RemovedListItem {
            item: test_media_item(id, "movie"),
            index,
            after: None,
        };
        assert!(restore_list_entries(
            &fixture.store,
            "list_a",
            vec![entry("b", 0), entry("c", MAX_LIST_ITEMS)]
        )
        .is_err());
        assert!(fixture
            .store
            .get(list_item_store_key("list_a", "b"))
            .is_none());
        restore_list_entries(
            &fixture.store,
            "list_a",
            vec![entry("a", 1), entry("b", 0), entry("b", 0)],
        )
        .unwrap();
        assert_eq!(
            load_list(&fixture.store, "list_a").unwrap().item_ids,
            ["b", "a"]
        );
        assert_eq!(fixture.store.save_count(), 2);
        seed_list(
            &fixture.store,
            (0..MAX_LIST_ITEMS)
                .map(|index| format!("id{index}"))
                .collect(),
        );
        let before = std::fs::read(&fixture.path).unwrap();
        assert_eq!(
            restore_list_entries(&fixture.store, "list_a", vec![entry("new", 0)])
                .unwrap_err()
                .kind,
            ListErrorKind::ListFull
        );
        fixture.store.save().unwrap();
        assert_eq!(std::fs::read(&fixture.path).unwrap(), before);

        seed_list(
            &fixture.store,
            (0..MAX_LIST_ITEMS + 1)
                .map(|index| format!("id{index}"))
                .collect(),
        );
        let saves = fixture.store.save_count();
        restore_list_entries(&fixture.store, "list_a", vec![entry("id0", 0)]).unwrap();
        assert_eq!(fixture.store.save_count(), saves);
    }

    #[test]
    fn discovered_titles_keep_order_and_partial_success_in_one_save() {
        let fixture = test_store();
        seed_list(
            &fixture.store,
            (0..MAX_LIST_ITEMS - 2)
                .map(|id| format!("old{id}"))
                .collect(),
        );
        let result = append_list_titles(
            &fixture.store,
            "list_a".into(),
            ["second", "first", "full", "old0", " second "]
                .map(|id| test_media_item(id, "movie"))
                .to_vec(),
        )
        .unwrap();
        assert_eq!(result.added, 2);
        assert_eq!(result.summary.item_count, MAX_LIST_ITEMS);
        assert_eq!(result.accepted_indices, [0, 1, 3, 4]);
        assert_eq!(result.failure.unwrap().kind, ListErrorKind::ListFull);
        assert_eq!(fixture.store.save_count(), 2);
        let list = load_list(&fixture.store, "list_a").unwrap();
        assert_eq!(list.item_ids[MAX_LIST_ITEMS - 2..], ["second", "first"]);
    }

    #[test]
    fn bulk_list_add_merges_existing_appends_new_and_saves_once() {
        let fixture = test_store();
        let mut existing = test_media_item("a", "movie");
        existing.poster = Some("https://img.example/a.jpg".into());
        fixture
            .store
            .set(list_item_store_key("list_a", "a"), json!(existing));
        seed_list(&fixture.store, vec!["a".into()]);
        let library = test_store();
        let mut b = test_media_item("b", "movie");
        b.description = Some("Keep this description".into());
        b.title = "New title".into();
        library.store.set(LIBRARY_INDEX_KEY, json!(["a", "b", "c"]));
        for item in [
            test_media_item("a", "movie"),
            b,
            test_media_item("c", "series"),
        ] {
            library.store.set(library_item_key(&item.id), json!(item));
        }
        let items = resolve_library_items(
            &library.store,
            ["a", " b ", "c", "b"].map(str::to_string).to_vec(),
        )
        .unwrap();
        assert_eq!(
            add_list_items(&fixture.store, "list_a", || Ok(items)).unwrap(),
            2
        );
        assert_eq!(
            load_list(&fixture.store, "list_a").unwrap().item_ids,
            ["a", "b", "c"]
        );
        let a = fixture
            .store
            .get_typed::<MediaItem>(list_item_store_key("list_a", "a"))
            .unwrap();
        assert_eq!(a.poster.as_deref(), Some("https://img.example/a.jpg"));
        let b = fixture
            .store
            .get_typed::<MediaItem>(list_item_store_key("list_a", "b"))
            .unwrap();
        assert_eq!(b.title, "New title");
        assert_eq!(b.description.as_deref(), Some("Keep this description"));
        assert_eq!(fixture.store.save_count(), 2);
        let reopened = super::super::DurableStoreRegistry::default()
            .open_path(fixture.path.clone())
            .unwrap();
        assert_eq!(
            load_list(&reopened, "list_a").unwrap().item_ids,
            ["a", "b", "c"]
        );
    }

    #[test]
    fn bulk_list_capacity_failure_leaves_live_and_persisted_list_unchanged() {
        let fixture = test_store();
        seed_list(
            &fixture.store,
            (0..MAX_LIST_ITEMS)
                .map(|index| format!("id{index}"))
                .collect(),
        );
        let before = std::fs::read(&fixture.path).unwrap();
        let items = vec![
            test_media_item("id0", "movie"),
            test_media_item("new", "movie"),
        ];
        let error = add_list_items(&fixture.store, "list_a", || Ok(items)).unwrap_err();
        assert_eq!(error.kind, ListErrorKind::ListFull);
        assert_eq!(error.message, "A custom list cannot exceed 2000 items");
        fixture.store.save().unwrap();
        assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
        assert!(fixture
            .store
            .get(list_item_store_key("list_a", "id0"))
            .is_none());
        assert_eq!(fixture.store.save_count(), 1);
    }

    #[test]
    fn bulk_list_missing_fails_without_mutations() {
        let fixture = test_store();
        seed_list(&fixture.store, Vec::new());
        assert!(normalize_list_id("invalid:list").is_none());
        assert_eq!(
            add_list_items(&fixture.store, "list_a", || Ok(Vec::new())).unwrap(),
            0
        );
        assert_eq!(
            add_list_items(&fixture.store, "missing", || panic!(
                "missing lists must fail before library resolution"
            ))
            .unwrap_err()
            .kind,
            ListErrorKind::ListNotFound
        );
        fixture.store.save().unwrap();
        assert_eq!(fixture.store.save_count(), 1);
        assert!(load_list(&fixture.store, "list_a")
            .unwrap()
            .item_ids
            .is_empty());
    }
}
