use super::{
    insert_sorted_unique, load_advisory_index, merge_sorted_unique, playback_title_scope_key,
    prune_index_to_cap, PlaybackStateService,
};
use crate::commands::language::normalize_language_token;
use crate::commands::{DurableStore, PlaybackLanguagePreferences};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use tauri::AppHandle;

pub(super) const PLAYBACK_LANGUAGE_PREFERENCES_INDEX_KEY: &str =
    "playback_language_preferences_index";
pub(super) const PLAYBACK_LANGUAGE_PREFERENCES_ITEM_PREFIX: &str =
    "playback_language_preferences_item:";
/// Hard bound for per-title language-preference overrides: one entry per
/// title ever played would otherwise grow the index without limit.
pub(super) const PLAYBACK_LANGUAGE_PREFERENCES_MAX_ENTRIES: usize = 2_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaybackLanguagePreferencesSnapshot {
    pub preferred_audio_language: Option<String>,
    pub preferred_subtitle_language: Option<String>,
    pub updated_at: u64,
}

pub(super) fn playback_language_preferences_item_key(key: &str) -> String {
    format!("{}{}", PLAYBACK_LANGUAGE_PREFERENCES_ITEM_PREFIX, key)
}

pub(super) fn load_playback_language_preferences_snapshot(
    store: &DurableStore,
    key: &str,
) -> Option<PlaybackLanguagePreferencesSnapshot> {
    store.get_typed(playback_language_preferences_item_key(key))
}

fn prune_language_preferences_index(store: &DurableStore, index: &mut Vec<String>) {
    prune_index_to_cap(
        store,
        index,
        PLAYBACK_LANGUAGE_PREFERENCES_MAX_ENTRIES,
        |store, key| {
            load_playback_language_preferences_snapshot(store, key)
                .map(|snapshot| snapshot.updated_at)
                .unwrap_or(0)
        },
        playback_language_preferences_item_key,
    );
}

pub(super) fn merge_playback_language_preferences(
    defaults: PlaybackLanguagePreferences,
    scoped: Option<&PlaybackLanguagePreferencesSnapshot>,
) -> PlaybackLanguagePreferences {
    let PlaybackLanguagePreferences {
        preferred_audio_language,
        preferred_subtitle_language,
    } = defaults;

    // Explicit globals win; the scoped snapshot only fills fields the defaults
    // leave unset. Both sides can bypass the write-path sanitizer if the store
    // was hand-edited or corrupt — re-sanitize on merge so a raw token can never
    // surface as an effective preference.
    PlaybackLanguagePreferences {
        preferred_audio_language: normalize_language_token(
            preferred_audio_language.as_deref(),
            false,
        )
        .or_else(|| {
            scoped.and_then(|snapshot| {
                normalize_language_token(snapshot.preferred_audio_language.as_deref(), false)
            })
        }),
        preferred_subtitle_language: normalize_language_token(
            preferred_subtitle_language.as_deref(),
            true,
        )
        .or_else(|| {
            scoped.and_then(|snapshot| {
                normalize_language_token(snapshot.preferred_subtitle_language.as_deref(), true)
            })
        }),
    }
}

impl PlaybackStateService {
    pub(crate) fn get_effective_playback_language_preferences(
        &self,
        app: &AppHandle,
        media_id: Option<&str>,
        media_type: Option<&str>,
        defaults: PlaybackLanguagePreferences,
    ) -> Result<PlaybackLanguagePreferences, String> {
        let defaults = merge_playback_language_preferences(defaults, None);
        if defaults.preferred_audio_language.is_some()
            && defaults.preferred_subtitle_language.is_some()
        {
            return Ok(defaults);
        }
        let Some(scope_key) = playback_title_scope_key(media_type, media_id) else {
            return Ok(defaults);
        };

        let store = self.open_state_store(app)?;
        let snapshot = load_playback_language_preferences_snapshot(&store, &scope_key);

        Ok(merge_playback_language_preferences(
            defaults,
            snapshot.as_ref(),
        ))
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn record_playback_language_preference_outcome(
        &self,
        app: &AppHandle,
        media_id: &str,
        media_type: &str,
        preferred_audio_language: Option<String>,
        preferred_subtitle_language: Option<String>,
        timestamp_ms: u64,
        expected_generation: u64,
    ) -> Result<(), String> {
        let Some(scope_key) = playback_title_scope_key(Some(media_type), Some(media_id)) else {
            return Ok(());
        };

        let store = self.open_state_store(app)?;
        // `off` is only a subtitle value; the audio sanitize must match the
        // global-preferences path or a stray "off" would persist as a pref.
        let preferred_audio_language =
            normalize_language_token(preferred_audio_language.as_deref(), false);
        let preferred_subtitle_language =
            normalize_language_token(preferred_subtitle_language.as_deref(), true);

        let _state_file_guard = self.lock_state_file_write();
        // Same resurrection hazard as `record_stream_outcome`: a history clear
        // racing this write, even before the worker starts, must not leave a stale preference.
        if self.history_generation() != expected_generation {
            return Ok(());
        }
        // The index load must live inside the critical section like every sibling
        // writer: a pre-lock load can be preempted by another outcome write, and the
        // write-back below would drop that sibling's entry — orphaning an item
        // `clear` only reaches via the index.
        let mut preferences_index =
            load_advisory_index(&store, PLAYBACK_LANGUAGE_PREFERENCES_INDEX_KEY);

        if preferred_audio_language.is_none() && preferred_subtitle_language.is_none() {
            // Nothing stored for this title: clearing is already a no-op, so
            // skip the whole-file save.
            if preferences_index.binary_search(&scope_key).is_err() {
                return Ok(());
            }
            store.delete(playback_language_preferences_item_key(&scope_key));
            preferences_index.retain(|entry| entry != &scope_key);
        } else {
            insert_sorted_unique(&mut preferences_index, &scope_key);

            // Item written before pruning: a new key ranks `updated_at = 0`, so pruning
            // first would evict the pick being recorded and orphan its item.
            store.set(
                playback_language_preferences_item_key(&scope_key),
                json!(PlaybackLanguagePreferencesSnapshot {
                    preferred_audio_language,
                    preferred_subtitle_language,
                    updated_at: timestamp_ms,
                }),
            );

            // `prune_index_to_cap` early-returns under the cap; the item write
            // above must still land first so the new pick can't evict itself.
            prune_language_preferences_index(&store, &mut preferences_index);
        }

        store.set(
            PLAYBACK_LANGUAGE_PREFERENCES_INDEX_KEY,
            json!(preferences_index),
        );
        // Debounced like the sibling outcome writer — a track-cycling burst must not pay a whole-file save per selection.
        self.schedule_state_file_save(app);

        Ok(())
    }

    /// Learned per-title language picks keyed by title scope (`type:id`).
    pub(crate) fn export_title_language_preferences(
        &self,
        app: &AppHandle,
    ) -> Result<BTreeMap<String, PlaybackLanguagePreferencesSnapshot>, String> {
        let store = self.open_state_store(app)?;
        Ok(
            load_advisory_index(&store, PLAYBACK_LANGUAGE_PREFERENCES_INDEX_KEY)
                .into_iter()
                .filter_map(|key| {
                    let snapshot = load_playback_language_preferences_snapshot(&store, &key)?;
                    Some((key, snapshot))
                })
                .collect(),
        )
    }

    /// Backup restore: fills titles with no learned preference yet — a pick made on
    /// this device always wins. Keys and values re-derive through the live
    /// normalizers so a hostile backup can't plant what the write path rejects.
    pub(crate) fn import_title_language_preferences(
        &self,
        app: &AppHandle,
        entries: HashMap<String, Value>,
    ) -> Result<usize, String> {
        if entries.is_empty() {
            return Ok(0);
        }
        let store = self.open_state_store(app)?;
        let _state_file_guard = self.lock_state_file_write();
        restore_title_language_preferences(&store, entries)
    }
}

fn restore_title_language_preferences(
    store: &DurableStore,
    entries: HashMap<String, Value>,
) -> Result<usize, String> {
    let mut preferences_index = load_advisory_index(store, PLAYBACK_LANGUAGE_PREFERENCES_INDEX_KEY);
    let free_slots =
        PLAYBACK_LANGUAGE_PREFERENCES_MAX_ENTRIES.saturating_sub(preferences_index.len());
    let now = crate::commands::now_unix_millis();
    let mut accepted = HashMap::new();

    let mut entries: Vec<_> = entries
        .into_iter()
        .filter_map(|(key, value)| {
            let (media_type, media_id) = key.split_once(':')?;
            let scope_key = playback_title_scope_key(Some(media_type), Some(media_id))?;
            Some((key != scope_key, key, scope_key, value))
        })
        .collect();
    entries.sort_unstable_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));

    for (_, _, scope_key, value) in entries {
        let indexed = preferences_index.binary_search(&scope_key).is_ok();
        if (!indexed && free_slots == 0) || accepted.contains_key(&scope_key) {
            continue;
        }
        let Ok(snapshot) = serde_json::from_value::<PlaybackLanguagePreferencesSnapshot>(value)
        else {
            continue;
        };
        let preferred_audio_language =
            normalize_language_token(snapshot.preferred_audio_language.as_deref(), false);
        let preferred_subtitle_language =
            normalize_language_token(snapshot.preferred_subtitle_language.as_deref(), true);
        if preferred_audio_language.is_none() && preferred_subtitle_language.is_none() {
            continue;
        }
        if load_playback_language_preferences_snapshot(store, &scope_key).is_some_and(|local| {
            normalize_language_token(local.preferred_audio_language.as_deref(), false).is_some()
                || normalize_language_token(local.preferred_subtitle_language.as_deref(), true)
                    .is_some()
        }) {
            continue;
        }
        accepted.insert(
            scope_key,
            (
                indexed,
                PlaybackLanguagePreferencesSnapshot {
                    preferred_audio_language,
                    preferred_subtitle_language,
                    updated_at: snapshot.updated_at.min(now),
                },
            ),
        );
    }

    if accepted.is_empty() {
        return Ok(0);
    }
    // Repairs of existing keys use no slots. New keys compete only with other imports.
    let limit = free_slots + accepted.values().filter(|(indexed, _)| *indexed).count();
    let mut accepted: Vec<_> = accepted.into_iter().collect();
    if limit < accepted.len() {
        accepted.select_nth_unstable_by(
            limit,
            |(left_key, (left_indexed, left)), (right_key, (right_indexed, right))| {
                (right_indexed, right.updated_at, right_key).cmp(&(
                    left_indexed,
                    left.updated_at,
                    left_key,
                ))
            },
        );
        accepted.truncate(limit);
    }
    let imported = accepted.len();
    let keys = accepted.into_iter().map(|(key, (_, snapshot))| {
        store.set(
            playback_language_preferences_item_key(&key),
            json!(snapshot),
        );
        key
    });
    merge_sorted_unique(&mut preferences_index, keys.collect());
    store.set(
        PLAYBACK_LANGUAGE_PREFERENCES_INDEX_KEY,
        json!(preferences_index),
    );
    store.save()?;
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restoring_language_preferences_fills_capacity_without_evicting_local_choices() {
        let fixture = crate::test_helpers::test_store();
        let store = &fixture.store;
        let preference =
            |updated_at| json!({ "preferredAudioLanguage": "en", "updatedAt": updated_at });
        let local: Vec<_> = (0..PLAYBACK_LANGUAGE_PREFERENCES_MAX_ENTRIES - 1)
            .map(|number| format!("series:local-{number}"))
            .collect();
        for key in &local {
            store.set(playback_language_preferences_item_key(key), preference(1));
        }
        store.set(PLAYBACK_LANGUAGE_PREFERENCES_INDEX_KEY, json!(local));

        let imported = restore_title_language_preferences(
            store,
            HashMap::from([
                ("series:older-backup".into(), preference(2)),
                ("series:newer-backup".into(), preference(3)),
            ]),
        )
        .unwrap();
        assert_eq!(imported, 1);
        assert!(local
            .iter()
            .all(|key| load_playback_language_preferences_snapshot(store, key).is_some()));
        assert!(
            load_playback_language_preferences_snapshot(store, "series:older-backup").is_none()
        );
        assert!(
            load_playback_language_preferences_snapshot(store, "series:newer-backup").is_some()
        );

        store.set(
            playback_language_preferences_item_key(&local[0]),
            Value::Null,
        );
        assert_eq!(
            restore_title_language_preferences(
                store,
                HashMap::from([
                    (local[0].clone(), preference(2)),
                    ("series:too-many".into(), preference(4)),
                ])
            )
            .unwrap(),
            1
        );
        assert!(load_playback_language_preferences_snapshot(store, &local[0]).is_some());
        assert!(load_playback_language_preferences_snapshot(store, "series:too-many").is_none());
    }
}
