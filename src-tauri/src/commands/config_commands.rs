use super::config_store::{
    apply_app_ui_preferences_patch, apply_profile_preferences_patch,
    apply_stream_selector_preferences_patch, default_player_keybindings,
    default_stream_selector_preferences, load_app_ui_preferences,
    load_last_notified_app_update_version, load_profile_preferences,
    load_stream_selector_preferences_state, normalize_start_minimized, push_recent_search,
    save_app_ui_preferences_to_store, save_last_notified_app_update_version_to_store,
    save_profile_preferences_to_store, save_stream_selector_preferences_to_store, startup_route,
    AppUiPreferencesPatch, AppUiPreferencesView, ProfilePreferences, ProfilePreferencesPatch,
    StreamSelectorPreferences, StreamSelectorPreferencesPatch,
};
use serde::Serialize;
use std::collections::BTreeMap;
use tauri::{command, AppHandle};
use tauri_plugin_autostart::ManagerExt;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamSelectorPreferencesState {
    pub preferences: StreamSelectorPreferences,
    pub initialized: bool,
    pub default_preferences: StreamSelectorPreferences,
    pub episode_default_preferences: StreamSelectorPreferences,
}

impl StreamSelectorPreferencesState {
    fn new(preferences: StreamSelectorPreferences, initialized: bool) -> Self {
        Self {
            preferences,
            initialized,
            default_preferences: default_stream_selector_preferences(false),
            episode_default_preferences: default_stream_selector_preferences(true),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapSnapshot {
    pub profile_preferences: ProfilePreferences,
    pub app_ui_preferences: AppUiPreferencesView,
    pub stream_selector_preferences: StreamSelectorPreferencesState,
    pub startup_route: Option<String>,
}

#[command]
pub fn get_default_player_keybindings() -> &'static BTreeMap<String, Vec<String>> {
    default_player_keybindings()
}

#[command]
pub fn bind_player_keybinding(
    overrides: BTreeMap<String, Vec<String>>,
    action: String,
    slot: usize,
    key: Option<String>,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    super::config_store::bind_player_key(overrides, &action, slot, key.as_deref())
}

#[command]
pub async fn get_app_ui_preferences(app: AppHandle) -> Result<AppUiPreferencesView, String> {
    // Settings store file IO is blocking: run every read-modify-write off
    // the async worker, matching the library/history command pattern.
    super::run_blocking_store_op(move || {
        let store = super::open_store(&app, super::SETTINGS_STORE_FILE)?;
        let preferences = load_app_ui_preferences(&store);
        super::app_shell_commands::hydrate_preferences(&app, &preferences);
        Ok(AppUiPreferencesView::from_preferences(preferences))
    })
    .await
}

#[command]
pub async fn get_bootstrap_snapshot(app: AppHandle) -> Result<BootstrapSnapshot, String> {
    super::run_blocking_store_op(move || {
        let store = super::open_store(&app, super::SETTINGS_STORE_FILE)?;
        let avatars = super::open_store(&app, super::PROFILE_AVATAR_STORE_FILE)?;
        let profile_preferences = load_profile_preferences(&store, &avatars);
        let app_ui_preferences = load_app_ui_preferences(&store);
        super::app_shell_commands::hydrate_preferences(&app, &app_ui_preferences);
        let startup_route = startup_route(&app_ui_preferences);
        let (selector_preferences, selector_initialized) =
            load_stream_selector_preferences_state(&store);
        Ok(BootstrapSnapshot {
            profile_preferences,
            app_ui_preferences: AppUiPreferencesView::from_preferences(app_ui_preferences),
            stream_selector_preferences: StreamSelectorPreferencesState::new(
                selector_preferences,
                selector_initialized,
            ),
            startup_route,
        })
    })
    .await
}

#[command]
pub async fn save_app_ui_preferences(
    app: AppHandle,
    patch: AppUiPreferencesPatch,
) -> Result<AppUiPreferencesView, String> {
    super::run_blocking_store_op(move || {
        let store = super::open_store(&app, super::SETTINGS_STORE_FILE)?;
        let sync_tray = patch.close_to_tray.is_some() || patch.minimize_to_tray.is_some();
        let check_start_minimized = sync_tray || patch.start_minimized.is_some();
        let mut preferences =
            apply_app_ui_preferences_patch(load_app_ui_preferences(&store), patch);
        if check_start_minimized
            && preferences.start_minimized
            && !preferences.close_to_tray
            && !preferences.minimize_to_tray
        {
            // An unreadable OS autostart state must not block saving the other preferences.
            normalize_start_minimized(
                &mut preferences,
                app.autolaunch().is_enabled().unwrap_or(true),
            );
        }

        save_app_ui_preferences_to_store(&store, &preferences);
        if sync_tray {
            // Match the in-memory preference even if saving fails; closing still verifies the tray.
            super::app_shell_commands::sync_preferences(
                &app,
                &preferences,
                "save-preferences-tray-sync",
            );
        }
        store.save()?;

        Ok(AppUiPreferencesView::from_preferences(preferences))
    })
    .await
}

/// Prepends a submitted query to the recent-search list in one store round-trip.
#[command]
pub async fn record_recent_search(
    app: AppHandle,
    query: String,
) -> Result<AppUiPreferencesView, String> {
    super::with_store(app, super::SETTINGS_STORE_FILE, move |store| {
        let mut preferences = load_app_ui_preferences(&store);
        let previous = preferences.recent_searches.clone();
        push_recent_search(&mut preferences, query);
        if preferences.recent_searches != previous {
            save_app_ui_preferences_to_store(&store, &preferences);
            store.save()?;
        }
        Ok(AppUiPreferencesView::from_preferences(preferences))
    })
    .await
}

pub(crate) async fn get_last_notified_app_update_version(
    app: AppHandle,
) -> Result<Option<String>, String> {
    super::with_store(app, super::SETTINGS_STORE_FILE, |store| {
        Ok(load_last_notified_app_update_version(&store))
    })
    .await
}

#[command]
pub async fn save_last_notified_app_update_version(
    app: AppHandle,
    version: Option<String>,
) -> Result<Option<String>, String> {
    super::with_store(app, super::SETTINGS_STORE_FILE, move |store| {
        save_last_notified_app_update_version_to_store(&store, version);
        store.save()?;

        Ok(load_last_notified_app_update_version(&store))
    })
    .await
}

#[command]
pub async fn get_profile_preferences(app: AppHandle) -> Result<ProfilePreferences, String> {
    super::run_blocking_store_op(move || {
        let store = super::open_store(&app, super::SETTINGS_STORE_FILE)?;
        let avatars = super::open_store(&app, super::PROFILE_AVATAR_STORE_FILE)?;
        Ok(load_profile_preferences(&store, &avatars))
    })
    .await
}

pub(super) async fn update_profile_preferences(
    app: AppHandle,
    update: impl FnOnce(ProfilePreferences) -> ProfilePreferences + Send + 'static,
) -> Result<ProfilePreferences, String> {
    super::run_blocking_store_op(move || {
        let store = super::open_store(&app, super::SETTINGS_STORE_FILE)?;
        let avatars = super::open_store(&app, super::PROFILE_AVATAR_STORE_FILE)?;
        let preferences = update(load_profile_preferences(&store, &avatars));
        save_profile_preferences_to_store(&store, &avatars, &preferences)?;
        store.save()?;
        Ok(preferences)
    })
    .await
}

#[command]
pub async fn save_profile_preferences(
    app: AppHandle,
    patch: ProfilePreferencesPatch,
) -> Result<ProfilePreferences, String> {
    update_profile_preferences(app, move |preferences| {
        apply_profile_preferences_patch(preferences, patch)
    })
    .await
}

#[command]
pub async fn get_stream_selector_preferences(
    app: AppHandle,
) -> Result<StreamSelectorPreferencesState, String> {
    super::with_store(app, super::SETTINGS_STORE_FILE, |store| {
        let (preferences, initialized) = load_stream_selector_preferences_state(&store);
        Ok(StreamSelectorPreferencesState::new(
            preferences,
            initialized,
        ))
    })
    .await
}

#[command]
pub async fn patch_stream_selector_preferences(
    app: AppHandle,
    patch: StreamSelectorPreferencesPatch,
) -> Result<StreamSelectorPreferencesState, String> {
    super::with_store(app, super::SETTINGS_STORE_FILE, move |store| {
        let (preferences, initialized) = load_stream_selector_preferences_state(&store);
        let preferences = apply_stream_selector_preferences_patch(preferences, initialized, patch);

        save_stream_selector_preferences_to_store(&store, &preferences);
        store.save()?;

        Ok(StreamSelectorPreferencesState::new(preferences, true))
    })
    .await
}
