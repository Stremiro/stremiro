use super::addon_settings::{
    clear_addon_caches, prepare_imported_addon_configs, PreparedAddonImport,
};
use super::config_store::{
    load_app_ui_preferences, load_profile_preferences, load_stream_selector_preferences_state,
    parse_app_ui_preferences, parse_profile_preferences, parse_stream_selector_preferences,
    save_addon_configs_to_store, save_app_ui_preferences_to_store,
    save_profile_preferences_to_store, save_stream_selector_preferences_to_store, AddonConfig,
    AppUiPreferences, ProfilePreferences, StreamSelectorPreferences,
};
use super::history_helpers::{history_storage_key, resume_rows, sanitize_watch_progress};
use super::language::normalize_language_token;
use super::library_commands::MAX_LIBRARY_ITEMS;
use super::list_helpers::{
    list_item_store_key, list_meta_key, load_list, load_lists_order, normalize_list_icon,
    normalize_list_id, normalize_list_name, UserList, UserListWithItems, LISTS_ORDER_KEY,
    MAX_LISTS, MAX_LIST_ITEMS,
};
use super::playback_preferences_commands::{
    read_playback_language_preferences_from_store, write_playback_language_preferences,
};
use super::playback_state::{PlaybackLanguagePreferencesSnapshot, PlaybackStateService};
use super::resume_store::{
    ContinueWatchingDismissal, DismissalSource, HistoryMergeError, MAX_CONTINUE_WATCHING_DISMISSALS,
};
use super::store_helpers::{
    load_library_map, load_status_added_ids, load_watch_statuses_map, normalize_library_item,
    normalize_watch_status, persist_index_map, read_library_snapshot, read_watch_status_snapshot,
    LIBRARY_LAYOUT, WATCH_STATUS_LAYOUT,
};
use super::watch_status_commands::MAX_WATCH_STATUS_ITEMS;
use super::{
    normalize_media_id, normalize_non_empty, now_unix_millis, run_blocking_op, run_store_op_at,
    PlaybackLanguagePreferences, WatchProgress, BLOCKING_OP_TIMEOUT, LIBRARY_STATUS_ADDED_KEY,
    LIBRARY_STORE_FILE, LISTS_STORE_FILE, PERSISTENCE_TIMEOUT_MESSAGE, PROFILE_AVATAR_STORE_FILE,
    SETTINGS_STORE_FILE, WATCH_STATUS_STORE_FILE,
};
use crate::operational_log::{field, log_warn};
use crate::providers::{usize_to_u64_saturating, MediaItem};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use tauri::{command, AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

/// Reject oversized backups before parsing.
pub(super) const MAX_IMPORT_BYTES: usize = 5 * 1024 * 1024;
const MAX_IMPORT_HISTORY: usize = 10_000;
const MAX_IMPORT_LIBRARY: usize = 10_000;
const MAX_IMPORT_LISTS: usize = 500;
const MAX_IMPORT_STATUSES: usize = 10_000;
const MAX_IMPORT_TITLE_LANGUAGES: usize = 10_000;
/// Native dialog selections must still be bounded, absolute `.json` paths.
pub(super) const MAX_BACKUP_PATH_LEN: usize = 1024;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupErrorKind {
    InvalidBackup,
    UnsupportedVersion,
    TooLarge,
    CapacityExceeded,
    #[default]
    Failed,
}

pub type BackupError = super::CommandError<BackupErrorKind>;

impl From<HistoryMergeError> for BackupError {
    fn from(error: HistoryMergeError) -> Self {
        match error {
            HistoryMergeError::CapacityExceeded(message) => {
                Self::new(BackupErrorKind::CapacityExceeded, message)
            }
            HistoryMergeError::Failed(message) => message.into(),
        }
    }
}

fn has_json_extension(bytes: &[u8]) -> bool {
    // Byte-level suffix check — `str` indexing could land mid-codepoint.
    bytes
        .last_chunk::<5>()
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".json"))
}

pub(super) fn normalize_backup_path(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_BACKUP_PATH_LEN
        || trimmed.contains('\0')
        || !std::path::Path::new(trimmed).is_absolute()
        || !has_json_extension(trimmed.as_bytes())
    {
        return None;
    }
    Some(trimmed.to_string())
}

pub(super) fn validate_backup_export_path(
    target: &std::path::Path,
    store_path: &std::path::Path,
) -> Result<(), String> {
    let target_parent = target
        .parent()
        .ok_or_else(|| "Export path has no parent directory.".to_string())?;
    let target_parent = std::fs::canonicalize(target_parent).map_err(|error| error.to_string())?;
    let store_parent = store_path
        .parent()
        .ok_or_else(|| "App store path has no parent directory.".to_string())?;
    let store_parent = match std::fs::canonicalize(store_parent) {
        Ok(parent) => parent,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let inside_store = target_parent.ancestors().any(|parent| {
        parent
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&store_parent.as_os_str().to_string_lossy())
    });
    if inside_store {
        return Err("Backup export cannot write inside the app data directory.".to_string());
    }
    Ok(())
}

/// Single size bound for backup payloads in both directions — what export writes
/// must be what import accepts.
pub(super) fn validate_backup_size(len: usize) -> Result<(), BackupError> {
    if len > MAX_IMPORT_BYTES {
        return Err(BackupError::new(
            BackupErrorKind::TooLarge,
            format!(
                "Backup file is too large ({} bytes). Maximum is {} bytes.",
                len, MAX_IMPORT_BYTES
            ),
        ));
    }
    Ok(())
}

#[derive(Default)]
struct BackupWriter {
    bytes: Vec<u8>,
    len: usize,
}

impl std::io::Write for BackupWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.len = self.bytes.len().saturating_add(bytes.len());
        if self.len > MAX_IMPORT_BYTES {
            return Err(std::io::Error::other("Backup file is too large."));
        }
        if self.len > self.bytes.capacity() {
            let capacity = self
                .len
                .max(self.bytes.capacity().saturating_mul(2))
                .min(MAX_IMPORT_BYTES);
            self.bytes.reserve_exact(capacity - self.bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialize_backup(export: &impl Serialize) -> Result<Vec<u8>, BackupError> {
    let mut writer = BackupWriter::default();
    let mut result = serde_json::to_writer_pretty(&mut writer, export);
    if writer.len > MAX_IMPORT_BYTES {
        // Reuse the bounded buffer when indentation alone may exceed the import limit.
        writer.bytes.clear();
        writer.len = 0;
        result = serde_json::to_writer(&mut writer, export);
    }
    if let Err(error) = result {
        validate_backup_size(writer.len)?;
        return Err(error.to_string().into());
    }
    Ok(writer.bytes)
}

/// Full data snapshot used for backup export.
#[derive(Debug, Serialize)]
pub struct AppDataExport {
    /// Schema version (`1`); settings and ownership/dismissal markers are additive.
    pub version: u32,
    /// Unix timestamp (milliseconds) when the backup was created.
    pub exported_at: u64,
    pub history: Vec<WatchProgress>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) continue_watching_dismissals: Vec<ContinueWatchingDismissal>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) watch_status_dismissals: Vec<ContinueWatchingDismissal>,
    pub library: Vec<MediaItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub library_status_added: Vec<String>,
    pub lists: Vec<UserListWithItems>,
    pub watch_statuses: HashMap<String, String>,
    pub settings: AppSettingsExport,
}

/// Addons, preferences, profile, and learned language picks — everything the settings
/// store and per-title language memory hold besides transient update-notification state.
#[derive(Debug, Serialize)]
pub struct AppSettingsExport {
    /// Capability snapshots stripped: restore re-classifies from the manifest.
    pub addon_configs: Vec<AddonConfig>,
    pub app_ui_preferences: AppUiPreferences,
    pub profile_preferences: ProfilePreferences,
    /// Absent until the user touches selector filters — a restore shouldn't mark an untouched selector as configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_selector_preferences: Option<StreamSelectorPreferences>,
    pub playback_language_preferences: PlaybackLanguagePreferences,
    pub title_language_preferences: BTreeMap<String, PlaybackLanguagePreferencesSnapshot>,
}

/// Restore-side decode view of [`AppDataExport`]: sections arrive as raw `Value`s so one
/// malformed record drops only itself. Envelope fields stay strict — no `version`, no backup.
#[derive(Debug, Deserialize)]
struct AppDataImportPayload {
    version: u32,
    #[serde(default)]
    history: Vec<Value>,
    #[serde(default)]
    continue_watching_dismissals: Vec<Value>,
    #[serde(default)]
    watch_status_dismissals: Vec<Value>,
    #[serde(default)]
    library: Vec<Value>,
    #[serde(default)]
    library_status_added: Vec<Value>,
    #[serde(default)]
    lists: Vec<Value>,
    #[serde(default)]
    watch_statuses: BTreeMap<String, Value>,
    #[serde(default)]
    settings: AppSettingsImportPayload,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AppSettingsImportPayload {
    addon_configs: Option<Value>,
    app_ui_preferences: Option<Value>,
    profile_preferences: Option<Value>,
    stream_selector_preferences: Option<Value>,
    playback_language_preferences: Option<Value>,
    title_language_preferences: HashMap<String, Value>,
}

/// Counts of records written during a successful import.
#[derive(Debug, Serialize)]
pub struct ImportResult {
    pub history_imported: usize,
    pub library_imported: usize,
    pub lists_imported: usize,
    pub statuses_imported: usize,
    pub addons_imported: usize,
    /// True when the backup carried preferences that were applied.
    pub settings_restored: bool,
}

/// Reject growth past `limit`, but permit no-growth restores of over-cap stores.
pub(super) fn validate_import_capacity(
    existing_count: usize,
    merged_count: usize,
    limit: usize,
    domain: &str,
) -> Result<(), BackupError> {
    if merged_count > limit && merged_count > existing_count {
        return Err(BackupError::new(
            BackupErrorKind::CapacityExceeded,
            format!("Backup import would exceed the {domain} limit of {limit}."),
        ));
    }
    Ok(())
}

// Prepare canonical maps before mutating any store; local records always win.
fn merge_import_records<T>(
    records: &mut HashMap<String, T>,
    incoming: impl IntoIterator<Item = (String, T)>,
    limit: usize,
    domain: &str,
) -> Result<HashSet<String>, BackupError> {
    let existing_count = records.len();
    let mut added = HashSet::new();
    for (id, value) in incoming {
        if let std::collections::hash_map::Entry::Vacant(entry) = records.entry(id) {
            added.insert(entry.key().clone());
            entry.insert(value);
        }
    }
    validate_import_capacity(existing_count, records.len(), limit, domain)?;
    Ok(added)
}

/// Parses the backup's list section before any store mutation: malformed records skip,
/// readable local lists keep their edits; ghost order entries can be restored in place.
pub(super) fn prepare_import_lists(
    raw_lists: Vec<Value>,
    existing_order: &[String],
    store: &super::DurableStore,
) -> Result<Vec<UserListWithItems>, BackupError> {
    let mut known_ids: HashSet<String> = existing_order
        .iter()
        .filter(|id| load_list(store, id).is_ok())
        .cloned()
        .collect();
    let mut prepared = Vec::with_capacity(raw_lists.len());
    for list in raw_lists {
        // serde ignores the legacy "rules" key — an old smart list imports
        // as a manual list keeping its snapshot items.
        let Ok(list) = serde_json::from_value::<UserListWithItems>(list) else {
            continue;
        };
        // Normalize the incoming id once: the skip and preserve checks must agree —
        // a padded id would re-import as a duplicate under a fresh uuid.
        let normalized_id = normalize_non_empty(&list.id);
        if normalized_id
            .as_ref()
            .is_some_and(|id| known_ids.contains(id))
        {
            continue; // list already present — skip to keep user edits
        }
        // Backup names/icons are untrusted: shared ingress rule trims, bounds, and
        // skips empty names so a malformed record drops only itself.
        let Some(import_name) = normalize_list_name(&list.name) else {
            continue;
        };
        let import_icon = normalize_list_icon(Some(list.icon.as_str()));
        // Reuse live add-to-list normalization/dedupe; no truncation.
        let mut seen_ids: HashSet<String> = HashSet::with_capacity(list.items.len());
        let valid_items: Vec<_> = list
            .items
            .into_iter()
            .filter_map(normalize_library_item)
            .filter(|item| seen_ids.insert(item.id.clone()))
            .collect();
        if valid_items.len() > MAX_LIST_ITEMS {
            return Err(BackupError::new(
                BackupErrorKind::CapacityExceeded,
                format!(
                    "Backup import would exceed the list item limit of {}.",
                    MAX_LIST_ITEMS
                ),
            ));
        }
        let new_id = normalized_id
            .as_deref()
            .and_then(normalize_list_id)
            .unwrap_or_else(|| format!("list_{}", uuid::Uuid::new_v4().simple()));
        // Repeated invalid backup ids fold into the prepared list after the fresh id.
        if let Some(id) = normalized_id {
            known_ids.insert(id);
        }
        known_ids.insert(new_id.clone());
        prepared.push(UserListWithItems {
            id: new_id,
            name: import_name,
            icon: import_icon,
            item_ids: valid_items.iter().map(|item| item.id.clone()).collect(),
            items: valid_items,
        });
    }
    // Ghost order slots remain reserved so restoring one does not count as growth.
    let mut order_ids: HashSet<&str> = existing_order.iter().map(String::as_str).collect();
    let existing_count = order_ids.len();
    order_ids.extend(prepared.iter().map(|list| list.id.as_str()));
    validate_import_capacity(existing_count, order_ids.len(), MAX_LISTS, "list")?;
    Ok(prepared)
}

fn export_settings(
    app: &AppHandle,
    service: &PlaybackStateService,
) -> Result<AppSettingsExport, String> {
    let store = super::open_store(app, SETTINGS_STORE_FILE)?;
    let (stream_selector_preferences, selector_initialized) =
        load_stream_selector_preferences_state(&store);
    Ok(AppSettingsExport {
        addon_configs: AddonConfig::load_identities(&store),
        app_ui_preferences: load_app_ui_preferences(&store),
        profile_preferences: load_profile_preferences(
            &store,
            &super::open_store(app, PROFILE_AVATAR_STORE_FILE)?,
        ),
        stream_selector_preferences: selector_initialized.then_some(stream_selector_preferences),
        playback_language_preferences: read_playback_language_preferences_from_store(&store),
        title_language_preferences: service.export_title_language_preferences(app)?,
    })
}

/// Settings restore replaces preferences and profile, while addons and learned
/// per-title language picks merge — installed addons and device picks are kept.
fn import_settings(
    app: &AppHandle,
    service: &PlaybackStateService,
    settings: AppSettingsImportPayload,
    addons: PreparedAddonImport,
) -> Result<(usize, bool), String> {
    let store = super::open_store(app, SETTINGS_STORE_FILE)?;
    let avatars = super::open_store(app, PROFILE_AVATAR_STORE_FILE)?;
    let mut restored = false;
    // A failed avatar write must not stage preferences that never reach the native shell.
    if let Some(preferences) = settings
        .profile_preferences
        .and_then(parse_profile_preferences)
    {
        save_profile_preferences_to_store(&store, &avatars, &preferences)?;
        restored = true;
    }
    if let Some(preferences) = settings
        .app_ui_preferences
        .and_then(parse_app_ui_preferences)
    {
        save_app_ui_preferences_to_store(&store, &preferences);
        restored = true;
    }
    if let Some(mut preferences) = settings
        .stream_selector_preferences
        .and_then(parse_stream_selector_preferences)
    {
        if let Some(id) = addons.source_ids.get(&preferences.addon) {
            preferences.addon.clone_from(id);
        }
        save_stream_selector_preferences_to_store(&store, &preferences);
        restored = true;
    }
    if let Some(preferences) = settings
        .playback_language_preferences
        .and_then(|value| serde_json::from_value::<PlaybackLanguagePreferences>(value).ok())
    {
        write_playback_language_preferences(
            &store,
            &PlaybackLanguagePreferences {
                preferred_audio_language: normalize_language_token(
                    preferences.preferred_audio_language.as_deref(),
                    false,
                ),
                preferred_subtitle_language: normalize_language_token(
                    preferences.preferred_subtitle_language.as_deref(),
                    true,
                ),
            },
        );
        restored = true;
    }
    let addons_imported = addons.added;
    if addons_imported > 0 {
        save_addon_configs_to_store(&store, &addons.configs);
    }
    if restored || addons_imported > 0 {
        super::app_shell_commands::sync_preferences(
            app,
            &load_app_ui_preferences(&store),
            "import-preferences-tray-sync",
        );
        store.save()?;
    }

    let titles_imported =
        service.import_title_language_preferences(app, settings.title_language_preferences)?;
    Ok((addons_imported, restored || titles_imported > 0))
}

/// Serialises all persisted user data to JSON for a file download.
/// Internal helper — only the file-path command wrappers call it; not IPC surface.
async fn export_app_data(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
) -> Result<Vec<u8>, BackupError> {
    let deadline = tokio::time::Instant::now() + BLOCKING_OP_TIMEOUT;
    let export = run_store_op_at(deadline, {
        let service = playback_state.inner().clone();
        move || {
            // Only opaque stream-key identities may leave the app. A failed history read
            // must fail the export — a backup with zero history is only noticed on restore.
            let (history, continue_watching_dismissals, watch_status_dismissals) = service
                .with_resume_store(&app, |store| {
                    Ok((
                        resume_rows(store.load_entries()?),
                        store.load_continue_watching_dismissals(DismissalSource::Manual)?,
                        store.load_continue_watching_dismissals(DismissalSource::WatchStatus)?,
                    ))
                })?;

            let lib_store = super::open_store(&app, LIBRARY_STORE_FILE)?;
            let library: Vec<MediaItem> = load_library_map(&lib_store)?.into_values().collect();

            let lists_store = super::open_store(&app, LISTS_STORE_FILE)?;
            let lists = super::list_commands::read_lists(&lists_store)?;

            let status_store = super::open_store(&app, WATCH_STATUS_STORE_FILE)?;
            let watch_statuses = load_watch_statuses_map(&status_store)?;

            Ok::<_, BackupError>(AppDataExport {
                version: 1,
                exported_at: now_unix_millis(),
                history,
                continue_watching_dismissals,
                watch_status_dismissals,
                library,
                library_status_added: load_status_added_ids(&lib_store),
                lists,
                watch_statuses,
                settings: export_settings(&app, &service)?,
            })
        }
    })
    .await?;
    run_blocking_op(deadline, PERSISTENCE_TIMEOUT_MESSAGE, move || {
        Ok(serialize_backup(&export))
    })
    .await?
}

async fn parse_backup(
    deadline: tokio::time::Instant,
    data: String,
) -> Result<AppDataImportPayload, BackupError> {
    validate_backup_size(data.len())?;
    run_blocking_op(deadline, PERSISTENCE_TIMEOUT_MESSAGE, move || {
        Ok(parse_backup_payload(&data))
    })
    .await?
}

fn parse_backup_payload(data: &str) -> Result<AppDataImportPayload, BackupError> {
    let export: AppDataImportPayload = serde_json::from_str(data).map_err(|e| {
        BackupError::new(
            BackupErrorKind::InvalidBackup,
            format!("Invalid backup file: {}", e),
        )
    })?;
    if export.history.len() > MAX_IMPORT_HISTORY
        || export.library.len() > MAX_IMPORT_LIBRARY
        || export.continue_watching_dismissals.len() > MAX_CONTINUE_WATCHING_DISMISSALS as usize
        || export.watch_status_dismissals.len() > MAX_IMPORT_HISTORY
        || export.library_status_added.len() > MAX_IMPORT_LIBRARY
        || export.lists.len() > MAX_IMPORT_LISTS
        || export.watch_statuses.len() > MAX_IMPORT_STATUSES
        || export.settings.title_language_preferences.len() > MAX_IMPORT_TITLE_LANGUAGES
    {
        return Err(BackupError::new(
            BackupErrorKind::TooLarge,
            "Backup file contains too many records and was rejected.",
        ));
    }
    if export.version != 1 {
        return Err(BackupError::new(
            BackupErrorKind::UnsupportedVersion,
            format!(
                "Unsupported backup version: {}. Only version 1 is supported.",
                export.version
            ),
        ));
    }
    Ok(export)
}

/// Merges an exported JSON backup into the current data stores. Non-destructive:
/// history keeps the newer `last_watched`; library, lists, and watch statuses only
/// add absent ids; settings restore preferences/profile; addons and language picks merge.
/// Internal helper — reached via `import_app_data_from_file`, which owns path validation.
async fn import_app_data(
    app: AppHandle,
    playback_state: State<'_, PlaybackStateService>,
    data: String,
) -> Result<ImportResult, BackupError> {
    let deadline = tokio::time::Instant::now() + BLOCKING_OP_TIMEOUT;
    let export = parse_backup(deadline, data).await?;
    let service = playback_state.inner().clone();
    run_store_op_at(deadline, move || {
        let app = &app;
        let result = import_app_data_entries(app, &service, export);
        if result.as_ref().map_or(true, |result| {
            result.addons_imported > 0 || result.settings_restored
        }) {
            // Clear caches at actual completion — a later write can fail after earlier domains changed.
            clear_addon_caches(app);
        }
        result
    })
    .await
}

fn prepare_import_watch_statuses(raw_statuses: BTreeMap<String, Value>) -> HashMap<String, String> {
    let mut statuses = HashMap::with_capacity(raw_statuses.len());
    for (id, status) in raw_statuses {
        let Some(clean_id) = normalize_media_id(&id) else {
            continue;
        };
        let Some(clean_status) = status.as_str().and_then(normalize_watch_status) else {
            continue;
        };
        // Canonical keys win; sorted raw keys make the first valid alias deterministic.
        if id == clean_id {
            statuses.insert(clean_id, clean_status);
        } else {
            statuses.entry(clean_id).or_insert(clean_status);
        }
    }
    statuses
}

fn import_library_status_added(
    store: &super::DurableStore,
    records: Vec<Value>,
    new_library_ids: &HashSet<String>,
    imported_status_ids: &HashSet<String>,
) -> Result<(), String> {
    let mut ids = load_status_added_ids(store);
    let mut known: HashSet<String> = ids.iter().cloned().collect();
    let previous_count = ids.len();
    for id in records
        .iter()
        .filter_map(Value::as_str)
        .filter_map(normalize_media_id)
    {
        if new_library_ids.contains(&id)
            && imported_status_ids.contains(&id)
            && known.insert(id.clone())
        {
            ids.push(id);
        }
    }
    if ids.len() != previous_count {
        store.set(LIBRARY_STATUS_ADDED_KEY, json!(ids));
        store.save()?;
    }
    Ok(())
}

fn remap_imported_history_source(
    progress: &mut WatchProgress,
    source_ids: &HashMap<String, String>,
) {
    let Some((from, to)) = progress
        .source_id
        .as_ref()
        .and_then(|id| source_ids.get(id).map(|mapped| (id, mapped)))
    else {
        return;
    };
    if let Some(family) = progress
        .stream_family
        .as_deref()
        .and_then(|family| super::streaming_helpers::remap_stream_family_source(family, from, to))
    {
        progress.stream_family = Some(family);
    }
    progress.source_id = Some(to.clone());
}

/// Synchronous backup-merge body. Runs inside `run_store_op_at`.
fn import_app_data_entries(
    app: &AppHandle,
    service: &PlaybackStateService,
    mut export: AppDataImportPayload,
) -> Result<ImportResult, BackupError> {
    // Preflight before the first mutation: every touched store file must parse and capacities must hold.
    let lib_store = super::open_store(app, LIBRARY_STORE_FILE)?;
    let library_snapshot = read_library_snapshot(&lib_store)?;
    let status_store = super::open_store(app, WATCH_STATUS_STORE_FILE)?;
    let status_snapshot = read_watch_status_snapshot(&status_store)?;
    let lists_store = super::open_store(app, LISTS_STORE_FILE)?;
    let existing_order = load_lists_order(&lists_store)?;
    // `import_settings` reopens these via the registry cache; opening now validates the files first.
    let settings_store = super::open_store(app, SETTINGS_STORE_FILE)?;
    super::open_store(app, PROFILE_AVATAR_STORE_FILE)?;
    super::open_store(app, super::playback_state::PLAYBACK_STATE_STORE_FILE)?;

    let mut lib_map = library_snapshot.items;
    let new_library_ids = merge_import_records(
        &mut lib_map,
        export.library.into_iter().filter_map(|item| {
            let item = serde_json::from_value::<MediaItem>(item)
                .ok()
                .and_then(normalize_library_item)?;
            Some((item.id.clone(), item))
        }),
        MAX_LIBRARY_ITEMS,
        "library",
    )?;
    let mut statuses = status_snapshot.items;
    let imported_status_ids = merge_import_records(
        &mut statuses,
        prepare_import_watch_statuses(export.watch_statuses),
        MAX_WATCH_STATUS_ITEMS,
        "watch status",
    )?;

    let prepared_lists = prepare_import_lists(export.lists, &existing_order, &lists_store)?;

    let addons = prepare_imported_addon_configs(
        &settings_store,
        export
            .settings
            .addon_configs
            .take()
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(AddonConfig::from_identity),
    );
    let mut history_entries = Vec::with_capacity(export.history.len());
    for item in export.history {
        let Some(mut sanitized) = serde_json::from_value::<WatchProgress>(item)
            .ok()
            .and_then(sanitize_watch_progress)
        else {
            continue;
        };
        remap_imported_history_source(&mut sanitized, &addons.source_ids);
        let key = history_storage_key(&sanitized);
        history_entries.push((key, sanitized));
    }
    let dismissals = export
        .continue_watching_dismissals
        .into_iter()
        .filter_map(|record| serde_json::from_value::<ContinueWatchingDismissal>(record).ok())
        .chain(
            export
                .watch_status_dismissals
                .into_iter()
                .filter_map(|record| {
                    let mut dismissal: ContinueWatchingDismissal =
                        serde_json::from_value(record).ok()?;
                    let id = normalize_media_id(&dismissal.media_id)?;
                    if !super::watch_status_commands::hides_from_continue_watching(
                        statuses.get(&id).map(String::as_str),
                    ) {
                        return None;
                    }
                    dismissal.source = DismissalSource::WatchStatus;
                    Some(dismissal)
                }),
        )
        .collect();
    let history_imported = service.import_history_entries(app, history_entries, dismissals)?;

    persist_index_map(
        &lib_store,
        LIBRARY_LAYOUT,
        &library_snapshot.index,
        &lib_map,
    )?;

    let mut new_order = existing_order;
    let lists_imported = prepared_lists.len();

    for list in prepared_lists {
        let list_id = list.id;
        lists_store.set(
            list_meta_key(&list_id),
            json!(UserList {
                id: list_id.clone(),
                name: list.name,
                icon: list.icon,
                item_ids: list.item_ids,
            }),
        );
        for item in &list.items {
            lists_store.set(list_item_store_key(&list_id, &item.id), json!(item));
        }
        if !new_order.contains(&list_id) {
            new_order.push(list_id);
        }
    }
    lists_store.set(LISTS_ORDER_KEY, json!(new_order));
    lists_store.save()?;

    persist_index_map(
        &status_store,
        WATCH_STATUS_LAYOUT,
        &status_snapshot.index,
        &statuses,
    )?;

    // Statuses must reach disk before ownership: a failed status save must never
    // make a newly restored Library item removable by a later single-status clear.
    import_library_status_added(
        &lib_store,
        export.library_status_added,
        &new_library_ids,
        &imported_status_ids,
    )?;

    let (addons_imported, settings_restored) =
        import_settings(app, service, export.settings, addons)?;

    Ok(ImportResult {
        history_imported,
        library_imported: new_library_ids.len(),
        lists_imported,
        statuses_imported: imported_status_ids.len(),
        addons_imported,
        settings_restored,
    })
}

fn backup_file_name() -> String {
    // Convert UTC epoch days to a Gregorian date.
    let days = now_unix_millis() / 86_400_000 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    format!("stremiro-backup-{year:04}-{month:02}-{day:02}.json")
}

async fn prompt_backup_path(
    app: &AppHandle,
    window: &tauri::Window,
    title: &str,
    default_file_name: Option<String>,
) -> Result<Option<std::path::PathBuf>, BackupError> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let dialog = app
        .dialog()
        .file()
        .set_parent(window)
        .set_title(title)
        .add_filter("JSON", &["json"]);
    if let Some(file_name) = default_file_name {
        dialog.set_file_name(file_name).save_file(move |path| {
            let _ = sender.send(path);
        });
    } else {
        dialog.pick_file(move |path| {
            let _ = sender.send(path);
        });
    }
    let Some(path) = receiver.await.map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    path.into_path()
        .map(Some)
        .map_err(|error| error.to_string().into())
}

/// Exports app data to a native-dialog selection. Atomic: temp file fsynced and renamed
/// over the target, so a crash mid-export can't leave a torn file.
#[command]
pub async fn export_app_data_to_file(
    app: AppHandle,
    window: tauri::Window,
) -> Result<bool, BackupError> {
    let Some(mut path) = prompt_backup_path(
        &app,
        &window,
        "Export Stremiro Backup",
        Some(backup_file_name()),
    )
    .await?
    else {
        return Ok(false);
    };
    if !has_json_extension(path.as_os_str().to_string_lossy().as_bytes()) {
        path.as_mut_os_string().push(".json");
    }
    let target_path = path
        .to_str()
        .and_then(normalize_backup_path)
        .ok_or_else(|| "Export path must be an absolute .json file path.".to_string())?;
    let payload = export_app_data(app.clone(), app.state::<PlaybackStateService>()).await?;
    let target_path = std::path::PathBuf::from(target_path);
    let store_path = super::durable_store::resolve_store_path(&app, SETTINGS_STORE_FILE)?;
    // File write rides the blocking pool separately so no store lock is held across user-path IO.
    super::run_blocking_op(
        tokio::time::Instant::now() + super::BLOCKING_OP_TIMEOUT,
        "Backup export timed out.",
        move || {
            validate_backup_export_path(&target_path, &store_path)?;
            super::write_atomic_file(&target_path, &payload, false)
        },
    )
    .await?;
    Ok(true)
}

/// Reads backup JSON from a native-dialog selection and imports it.
#[command]
pub async fn import_app_data_from_file(
    app: AppHandle,
    window: tauri::Window,
) -> Result<Option<ImportResult>, BackupError> {
    let Some(path) = prompt_backup_path(&app, &window, "Import Stremiro Backup", None).await?
    else {
        return Ok(None);
    };
    let source_path = path
        .to_str()
        .and_then(normalize_backup_path)
        .ok_or_else(|| {
            BackupError::new(
                BackupErrorKind::InvalidBackup,
                "Import path must be an absolute .json file path.",
            )
        })?;
    // File IO must not hold the store gate; capped read avoids TOCTOU/RAM overshoot.
    let data = super::run_blocking_op(
        tokio::time::Instant::now() + super::BLOCKING_OP_TIMEOUT,
        "Backup import timed out.",
        move || Ok(read_backup_file(&source_path)),
    )
    .await??;
    import_app_data(app.clone(), app.state::<PlaybackStateService>(), data)
        .await
        .map(Some)
}

fn read_backup_file(source_path: &str) -> Result<String, BackupError> {
    use std::io::Read as _;
    let path = std::path::Path::new(source_path);
    let limit = usize_to_u64_saturating(MAX_IMPORT_BYTES);
    let file = std::fs::File::open(path).map_err(|error| {
        log_warn(
            "backup",
            "open-file",
            "failed",
            &[field("path", path.display()), field("error", &error)],
        );
        error.to_string()
    })?;
    let mut limited = file.take(limit.saturating_add(1));
    let mut bytes = Vec::new();
    limited.read_to_end(&mut bytes).map_err(|e| {
        log_warn(
            "backup",
            "read-file",
            "failed",
            &[field("path", path.display()), field("error", &e)],
        );
        let kind = if e.kind() == std::io::ErrorKind::InvalidData {
            BackupErrorKind::InvalidBackup
        } else {
            BackupErrorKind::Failed
        };
        BackupError::new(kind, e.to_string())
    })?;
    validate_backup_size(bytes.len())?;
    String::from_utf8(bytes).map_err(|_| {
        BackupError::new(
            BackupErrorKind::InvalidBackup,
            "stream did not contain valid UTF-8",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn backup_preflight_counts_canonical_records_not_raw_index_slots() {
        use super::super::store_helpers::{library_item_key, watch_status_item_key};
        use crate::test_helpers::{test_media_item, test_store};

        let library = test_store();
        for (key, title) in [(" a ", "Alias"), ("a", "Local"), ("b", "Other")] {
            let mut item = test_media_item(key, "movie");
            item.title = title.into();
            library.store.set(library_item_key(key), json!(item));
        }
        library.store.set(library_item_key("invalid"), Value::Null);
        for index in [
            json!([" a ", "b"]),
            json!([" a ", "a", "b", "missing", "invalid"]),
        ] {
            library.store.set(LIBRARY_LAYOUT.index_key, index);
            library.store.save().unwrap();
            let before = std::fs::read(&library.path).unwrap();
            let mut records = read_library_snapshot(&library.store).unwrap().items;
            assert_eq!(records.len(), 2);
            let original = serde_json::to_value(&records).unwrap();
            for limit in [2, 1] {
                let incoming = test_media_item("a", "movie");
                let added =
                    merge_import_records(&mut records, [("a".into(), incoming)], limit, "library")
                        .unwrap();
                assert!(added.is_empty());
                assert_eq!(serde_json::to_value(&records).unwrap(), original);
            }
            let incoming = test_media_item("new", "movie");
            let error =
                merge_import_records(&mut records, [("new".into(), incoming)], 2, "library")
                    .unwrap_err();
            assert_eq!(error.kind, BackupErrorKind::CapacityExceeded);
            assert_eq!(std::fs::read(&library.path).unwrap(), before);
            assert_eq!(
                read_library_snapshot(&library.store).unwrap().items.len(),
                2
            );
        }

        let statuses = test_store();
        statuses
            .store
            .set(WATCH_STATUS_LAYOUT.index_key, json!([" a ", "b"]));
        statuses
            .store
            .set(watch_status_item_key(" a "), json!("watching"));
        statuses
            .store
            .set(watch_status_item_key("b"), json!("watched"));
        let mut records = read_watch_status_snapshot(&statuses.store).unwrap().items;
        assert_eq!(records.len(), 2);
        let added = merge_import_records(
            &mut records,
            [("a".into(), "dropped".into())],
            2,
            "watch status",
        )
        .unwrap();
        assert!(added.is_empty());
        assert_eq!(records["a"], "watching");
    }

    #[test]
    fn backup_merge_keeps_local_records_and_first_incoming_duplicate() {
        let mut records = HashMap::from([("local".into(), "local value")]);
        let added = merge_import_records(
            &mut records,
            [
                ("local".into(), "replaced"),
                ("new".into(), "first"),
                ("new".into(), "second"),
            ],
            2,
            "library",
        )
        .unwrap();
        assert_eq!(added, HashSet::from(["new".into()]));
        assert_eq!(
            records,
            HashMap::from([("local".into(), "local value"), ("new".into(), "first"),])
        );
    }

    #[test]
    fn backup_serialization_preserves_pretty_json_bytes() {
        let value = json!({
            "version": 1,
            "library": [{"title": "映画 🎬", "description": "line\n\"quoted\"\\path"}],
            "settings": {"enabled": true, "optional": null},
        });
        assert_eq!(
            serialize_backup(&value).unwrap(),
            serde_json::to_string_pretty(&value).unwrap().into_bytes()
        );
    }

    #[test]
    fn backup_serialization_accepts_exact_limit_and_rejects_growth() {
        let mut text = "a".repeat(MAX_IMPORT_BYTES - 2);
        let payload = serialize_backup(&text).unwrap();
        assert_eq!(payload.len(), MAX_IMPORT_BYTES);
        assert_eq!(payload, serde_json::to_vec_pretty(&text).unwrap());

        text.push('a');
        let error = serialize_backup(&text).unwrap_err();
        let expected = validate_backup_size(MAX_IMPORT_BYTES + 1).unwrap_err();
        assert_eq!(error.kind, expected.kind);
        assert_eq!(error.message, expected.message);
    }

    #[test]
    fn backup_at_byte_limit_round_trips_without_indentation() {
        let mut value = json!({"version": 1, "library": [{"title": ""}]});
        let padding = MAX_IMPORT_BYTES - serde_json::to_vec(&value).unwrap().len();
        value["library"][0]["title"] = "a".repeat(padding).into();
        let bytes = serialize_backup(&value).unwrap();
        assert_eq!(bytes.len(), MAX_IMPORT_BYTES);
        let parsed = parse_backup_payload(std::str::from_utf8(&bytes).unwrap()).unwrap();
        assert_eq!(parsed.library[0], value["library"][0]);
    }

    #[test]
    fn backup_writer_rejects_overflow_without_growing_its_buffer() {
        let mut writer = BackupWriter::default();
        writer.write_all(b"{").unwrap();
        let capacity = writer.bytes.capacity();
        assert!(writer.write_all(&vec![b'x'; MAX_IMPORT_BYTES]).is_err());
        assert_eq!(writer.bytes, b"{");
        assert_eq!(writer.bytes.capacity(), capacity);
        assert_eq!(writer.len, MAX_IMPORT_BYTES + 1);
    }

    #[test]
    fn backup_watch_status_collisions_prefer_canonical_keys_then_first_sorted_valid_alias() {
        for (data, expected) in [
            (
                r#"{"version":1,"watch_statuses":{"tt123":"watching"," tt123 ":"dropped","tt123 ":"watched"}}"#,
                "watching",
            ),
            (
                r#"{"version":1,"watch_statuses":{"tt123 ":"watched"," tt123 ":"dropped","tt123":"watching"}}"#,
                "watching",
            ),
            (
                r#"{"version":1,"watch_statuses":{"tt123 ":"watching"," tt123 ":"dropped"}}"#,
                "dropped",
            ),
            (
                r#"{"version":1,"watch_statuses":{" tt123 ":"dropped","tt123 ":"watching","tt123":null,"  tt123":"invalid"}}"#,
                "dropped",
            ),
        ] {
            let export = parse_backup_payload(data).unwrap();
            assert_eq!(
                prepare_import_watch_statuses(export.watch_statuses),
                HashMap::from([("tt123".to_string(), expected.to_string())]),
                "{data}",
            );
        }
    }

    #[test]
    fn backup_ownership_sections_are_additive_and_drop_malformed_records_independently() {
        let legacy = parse_backup_payload(r#"{"version":1}"#).unwrap();
        assert!(legacy.continue_watching_dismissals.is_empty());
        assert!(legacy.watch_status_dismissals.is_empty());
        assert!(legacy.library_status_added.is_empty());
        let library = crate::test_helpers::test_store();
        let snapshot = AppDataExport {
            version: 1,
            exported_at: 200,
            history: Vec::new(),
            continue_watching_dismissals: vec![ContinueWatchingDismissal {
                media_type: "movie".into(),
                media_id: "valid".into(),
                dismissed_through: 100,
                source: DismissalSource::Manual,
            }],
            watch_status_dismissals: Vec::new(),
            library: vec![crate::test_helpers::test_media_item("valid", "movie")],
            library_status_added: vec!["valid".into()],
            lists: Vec::new(),
            watch_statuses: HashMap::from([("valid".into(), "watching".into())]),
            settings: AppSettingsExport {
                addon_configs: Vec::new(),
                app_ui_preferences: load_app_ui_preferences(&library.store),
                profile_preferences: load_profile_preferences(&library.store, &library.store),
                stream_selector_preferences: None,
                playback_language_preferences: PlaybackLanguagePreferences::default(),
                title_language_preferences: BTreeMap::new(),
            },
        };
        let mut payload: Value =
            serde_json::from_slice(&serialize_backup(&snapshot).unwrap()).unwrap();
        payload["continue_watching_dismissals"]
            .as_array_mut()
            .unwrap()
            .extend([
                Value::Null,
                json!({"media_type":"movie","media_id":"wrong-time","dismissed_through":"100"}),
                json!({"media_type":"movie","media_id":"fraction","dismissed_through":100.5}),
                json!({"media_type":"movie","media_id":"missing-time"}),
                json!({"media_type":"movie","media_id":"null-time","dismissed_through":null}),
            ]);
        payload["library_status_added"]
            .as_array_mut()
            .unwrap()
            .extend([Value::Null, json!(12), json!({})]);
        let payload = serialize_backup(&payload).unwrap();
        let restored = parse_backup_payload(std::str::from_utf8(&payload).unwrap()).unwrap();
        assert_eq!(restored.version, 1);
        let markers: Vec<_> = restored
            .continue_watching_dismissals
            .into_iter()
            .filter_map(|record| serde_json::from_value::<ContinueWatchingDismissal>(record).ok())
            .collect();
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].media_id, "valid");
        assert_eq!(markers[0].dismissed_through, 100);
        let new_ids = HashSet::from(["valid".into()]);
        import_library_status_added(
            &library.store,
            restored.library_status_added,
            &new_ids,
            &new_ids,
        )
        .unwrap();
        assert_eq!(load_status_added_ids(&library.store), ["valid"]);
    }

    #[test]
    fn backup_library_ownership_requires_new_items_and_imported_statuses() {
        let library = crate::test_helpers::test_store();
        library
            .store
            .set(LIBRARY_STATUS_ADDED_KEY, json!(["local-owned"]));
        library.store.save().unwrap();
        let records = json!([
            " new-owned ",
            "new-owned",
            "manual-local",
            "missing-status",
            "local-status",
            "orphan",
            "local-owned",
            null,
            false,
            {},
            "null",
            ""
        ])
        .as_array()
        .unwrap()
        .clone();
        import_library_status_added(
            &library.store,
            records,
            &HashSet::from([
                "new-owned".into(),
                "missing-status".into(),
                "local-status".into(),
            ]),
            &HashSet::from(["new-owned".into(), "manual-local".into(), "orphan".into()]),
        )
        .unwrap();
        let reopened = super::super::DurableStoreRegistry::default()
            .open_path(library.path.clone())
            .unwrap();
        assert_eq!(
            load_status_added_ids(&reopened),
            ["local-owned", "new-owned"]
        );
        let before = std::fs::read(&library.path).unwrap();
        import_library_status_added(&library.store, Vec::new(), &HashSet::new(), &HashSet::new())
            .unwrap();
        assert_eq!(std::fs::read(&library.path).unwrap(), before);
    }

    #[test]
    fn backup_envelope_rejects_each_record_cap_before_version_validation() {
        for (section, limit) in [
            ("history", MAX_IMPORT_HISTORY),
            ("library", MAX_IMPORT_LIBRARY),
            ("library_status_added", MAX_IMPORT_LIBRARY),
            (
                "continue_watching_dismissals",
                MAX_CONTINUE_WATCHING_DISMISSALS as usize,
            ),
            ("watch_status_dismissals", MAX_IMPORT_HISTORY),
            ("lists", MAX_IMPORT_LISTS),
            ("watch_statuses", MAX_IMPORT_STATUSES),
            ("title_language_preferences", MAX_IMPORT_TITLE_LANGUAGES),
        ] {
            let mut value = json!({"version": 2});
            if matches!(section, "watch_statuses" | "title_language_preferences") {
                let records = (0..=limit)
                    .map(|index| (index.to_string(), Value::Null))
                    .collect::<serde_json::Map<_, _>>();
                if section == "title_language_preferences" {
                    value["settings"] = json!({section: records});
                } else {
                    value[section] = records.into();
                }
            } else {
                value[section] = vec![Value::Null; limit + 1].into();
            }
            let error = parse_backup_payload(&value.to_string()).unwrap_err();
            assert_eq!(error.kind, BackupErrorKind::TooLarge, "{section}");
            assert_eq!(
                error.message,
                "Backup file contains too many records and was rejected."
            );
        }
    }

    #[tokio::test]
    async fn backup_envelope_parsing_does_not_wait_for_the_store_gate() {
        let _guard = super::super::STORE_OP_LOCK.lock().await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        assert_eq!(
            parse_backup(deadline, r#"{"version":1}"#.into())
                .await
                .unwrap()
                .version,
            1
        );
        let error = parse_backup(deadline, r#"{"version":2}"#.into())
            .await
            .unwrap_err();
        assert_eq!(error.kind, BackupErrorKind::UnsupportedVersion);
        assert_eq!(
            error.message,
            "Unsupported backup version: 2. Only version 1 is supported."
        );
        let malformed = format!("{}{{", " ".repeat(MAX_IMPORT_BYTES - 1));
        let expected = serde_json::from_str::<AppDataImportPayload>(&malformed).unwrap_err();
        let error = parse_backup(deadline, malformed).await.unwrap_err();
        assert_eq!(error.kind, BackupErrorKind::InvalidBackup);
        assert_eq!(error.message, format!("Invalid backup file: {expected}"));
    }

    #[tokio::test]
    async fn backup_import_store_phase_keeps_the_parsing_deadline() {
        let _guard = super::super::STORE_OP_LOCK.lock().await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(100);
        let export = parse_backup(deadline, r#"{"version":1}"#.into())
            .await
            .unwrap();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let operation = run_store_op_at(deadline, move || {
            let _ = sender.send(export.version);
            Ok::<_, BackupError>(())
        });
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), operation)
            .await
            .expect("the store phase must not start a fresh ten-second budget")
            .unwrap_err();
        assert_eq!(error.kind, BackupErrorKind::Failed);
        assert_eq!(error.message, "Background persistence timed out.");
        assert!(receiver.await.is_err());
    }
}
