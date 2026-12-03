use super::config_store::{
    addon_display_url, is_pinned_default_addon_url, load_addon_configs, normalize_addon_url,
    opaque_addon_id, resolve_addon_configs, save_addon_configs_to_store, AddonConfig,
    AddonConfigView,
};
use super::DurableStore;
use crate::providers::addon_manifest::{
    build_configure_url, fetch_addon_manifest_snapshot, snapshot_is_classified,
    ADDON_CONFIGURATION_REQUIRED_MESSAGE,
};
use crate::providers::addon_resource::AddonResourceClient;
use crate::providers::addons::AddonTransport;
use crate::providers::{build_provider_http_client, trim_to_max, ADDON_URL_INVALID_MESSAGE};
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tauri::{command, AppHandle, Emitter, Manager};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::Mutex;

const ADDON_CLASSIFY_CONCURRENCY: usize = 4;
/// Shared classify pool — reuses keep-alive/TLS sessions across settings opens
/// instead of paying re-handshakes per burst.
static CLASSIFY_CLIENT: LazyLock<reqwest::Result<reqwest::Client>> =
    LazyLock::new(|| build_provider_http_client(Some(ADDON_CLASSIFY_CONCURRENCY)));
const STARTUP_CAPABILITY_REFRESH_DELAY: Duration = Duration::from_secs(8);
const CLASSIFY_RETRY_COOLDOWN: Duration = Duration::from_secs(60);
static CLASSIFICATION: Mutex<Classification> = Mutex::const_new(Classification {
    last_started: None,
    refresh_classified: true,
});

struct Classification {
    last_started: Option<Instant>,
    refresh_classified: bool,
}
/// Registry and reorder-payload bound, shared with backup import.
const MAX_ADDON_CONFIGS: usize = 32;
/// Bound client-supplied addon identity fields so an oversized IPC payload
/// can't persist unbounded strings.
const MAX_ADDON_FIELD_CHARS: usize = 256;

pub(crate) struct PreparedAddonImport {
    pub configs: Vec<AddonConfig>,
    pub source_ids: HashMap<String, String>,
    pub added: usize,
}

/// Prepares the merged registry without mutating stores. Imported snapshots
/// are discarded; installed identities and device toggles stay unchanged.
pub(crate) fn prepare_imported_addon_configs(
    store: &DurableStore,
    imported: impl IntoIterator<Item = AddonConfig>,
) -> PreparedAddonImport {
    let mut configs = load_addon_configs(store);
    let before = configs.len();
    let mut source_urls = HashMap::new();
    for mut config in imported {
        let verdict = validate_installable_addon_reference(&config.url);
        let Some(url) = verdict.normalized_url else {
            continue;
        };
        let source_id = opaque_addon_id(config.id.clone());
        if !configs.iter().any(|existing| existing.url == url) {
            if configs.len() >= MAX_ADDON_CONFIGS {
                continue;
            }
            config.url.clone_from(&url);
            config.name = trim_to_max(&config.name, MAX_ADDON_FIELD_CHARS).unwrap_or_default();
            config.capabilities = None;
            configs.push(config);
        }
        if super::streaming_helpers::normalize_source_id(&source_id).is_some()
            && !source_id.eq_ignore_ascii_case("all")
        {
            source_urls.entry(source_id).or_insert(url);
        }
    }
    let registry_changed = configs.len() != before;
    let configs = if !registry_changed {
        configs
    } else {
        resolve_addon_configs(Some(configs))
    };
    let added = configs.len().saturating_sub(before);
    let source_ids = source_urls
        .into_iter()
        .filter_map(|(source, url)| {
            let url = if registry_changed {
                normalize_addon_url(&url).ok().flatten()?
            } else {
                url
            };
            let target = &configs.iter().find(|config| config.url == url)?.id;
            (source != *target).then(|| (source, target.clone()))
        })
        .collect();
    PreparedAddonImport {
        configs,
        source_ids,
        added,
    }
}

/// Only the add flow's seeded host-placeholder label is replaced by the fetched
/// manifest name — an explicit custom or pinned name is never overwritten.
fn is_host_fallback_name(config: &AddonConfig) -> bool {
    reqwest::Url::parse(&config.url)
        .ok()
        .and_then(|url| {
            url.host_str().map(|host| {
                // JS `URL.host` (the frontend fallback) keeps a non-default
                // port; `host_str` never carries one.
                match url.port() {
                    Some(port) => config.name == host || config.name == format!("{host}:{port}"),
                    None => config.name == host,
                }
            })
        })
        .unwrap_or(false)
}

async fn refresh_installed_addon_capabilities(
    configs: Vec<AddonConfig>,
    refresh_classified: bool,
) -> Vec<AddonConfig> {
    let Ok(client) = CLASSIFY_CLIENT.as_ref() else {
        return Vec::new();
    };
    // A failed first-pass manifest waits for normal recovery instead of retrying at startup.
    stream::iter(
        configs
            .into_iter()
            .filter(|config| config.enabled && config.needs_classification() != refresh_classified),
    )
    .map(|mut config| async move {
        let snapshot = fetch_addon_manifest_snapshot(client, &config.url, false)
            .await
            .ok()?;
        snapshot_is_classified(&snapshot).then(|| {
            config.capabilities = Some(snapshot);
            config
        })
    })
    .buffer_unordered(ADDON_CLASSIFY_CONCURRENCY)
    .filter_map(std::future::ready)
    .collect()
    .await
}

/// Returns whether snapshots changed and whether their routing changed.
pub(super) fn merge_classified_capabilities(
    latest: &mut [AddonConfig],
    classified: impl IntoIterator<Item = AddonConfig>,
    new_install: bool,
) -> (bool, bool) {
    let mut snapshots: HashMap<_, _> = classified
        .into_iter()
        .filter_map(|config| {
            config
                .capabilities
                .map(|snapshot| (config.id, (config.url, snapshot)))
        })
        .collect();

    let mut changed = false;
    let mut routing_changed = false;
    for config in latest {
        if let Some((url, snapshot)) = snapshots.remove(&config.id) {
            if config.url == url
                && config.capabilities.as_ref() != Some(&snapshot)
                && snapshot_is_classified(&snapshot)
            {
                routing_changed |= config.capabilities.as_ref().is_none_or(|previous| {
                    previous.resources != snapshot.resources
                        || previous.catalogs != snapshot.catalogs
                });
                if new_install && is_host_fallback_name(config) {
                    config.name = snapshot.name.clone();
                }
                config.capabilities = Some(snapshot);
                changed = true;
            }
        }
    }

    (changed, routing_changed)
}

pub(super) fn schedule_capability_classification(
    app: &AppHandle,
    on_error: impl FnOnce(String) + Send + 'static,
) {
    let Ok(mut state) = CLASSIFICATION.try_lock() else {
        return;
    };
    let now = Instant::now();
    if state
        .last_started
        .is_some_and(|last| now.duration_since(last) < CLASSIFY_RETRY_COOLDOWN)
    {
        return;
    }
    state.last_started = Some(now);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = classify_installed_addons(app, &mut state).await {
            on_error(error);
        }
    });
}

async fn classify_installed_addons(
    app: AppHandle,
    state: &mut Classification,
) -> Result<(), String> {
    let fresh = refresh_addon_capabilities(app.clone(), false, &[]).await?;
    if std::mem::take(&mut state.refresh_classified) {
        tokio::time::sleep(STARTUP_CAPABILITY_REFRESH_DELAY).await;
        refresh_addon_capabilities(app, true, &fresh).await?;
    }
    Ok(())
}

/// Returns the `(id, url)` identities it just classified so a follow-up pass can skip them.
async fn refresh_addon_capabilities(
    app: AppHandle,
    refresh_classified: bool,
    skip: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    let mut current = super::with_store(app.clone(), super::SETTINGS_STORE_FILE, |store| {
        Ok::<_, String>(load_addon_configs(&store))
    })
    .await?;
    current.retain(|config| {
        !skip
            .iter()
            .any(|(id, url)| *id == config.id && *url == config.url)
    });
    let classified = refresh_installed_addon_capabilities(current, refresh_classified).await;
    if classified.is_empty() {
        return Ok(Vec::new());
    }
    let identities = classified
        .iter()
        .map(|config| (config.id.clone(), config.url.clone()))
        .collect();

    super::run_blocking_store_op(move || {
        let store = super::open_store(&app, super::SETTINGS_STORE_FILE)?;
        let mut latest = load_addon_configs(&store);
        let (changed, routing_changed) =
            merge_classified_capabilities(&mut latest, classified, false);
        persist_addon_configs(&store, &latest, changed, || {
            // Payload: whether catalog routing moved; display-only changes refresh just the addon rows.
            let _ = app.emit("app://addon-capabilities-changed", routing_changed);
        })
    })
    .await?;
    Ok(identities)
}

#[command]
pub async fn get_addon_configs(app: AppHandle) -> Result<Vec<AddonConfigView>, String> {
    // Full load: rows show manifest facts (logo, version, resource kinds) from the snapshots.
    super::with_store(app, super::SETTINGS_STORE_FILE, |store| {
        Ok(load_addon_configs(&store)
            .into_iter()
            .map(AddonConfigView::from_config)
            .collect())
    })
    .await
}

fn load_addon_configure_url(store: &DurableStore, id: &str) -> Result<String, String> {
    let addon = load_addon_configs(store)
        .into_iter()
        .find(|addon| addon.id == id)
        .ok_or_else(|| "Addon not found.".to_string())?;
    if !addon
        .capabilities
        .is_some_and(|snapshot| snapshot.configurable)
    {
        return Err("This addon has no configuration page.".to_string());
    }
    build_configure_url(&addon.url)
}

/// Opened from Rust so the webview's opener scope stays limited to its fixed hosts.
#[command]
pub async fn open_addon_configure_page(app: AppHandle, id: String) -> Result<(), String> {
    let url = super::with_store(app.clone(), super::SETTINGS_STORE_FILE, move |store| {
        load_addon_configure_url(&store, &id)
    })
    .await?;
    // The opener error can echo the URL, which may carry addon credentials.
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|_| "Could not open the addon's configuration page.".to_string())
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddonShareLink {
    pub link: String,
    /// A path or query past the host is where addons keep per-user setup such as API keys.
    pub includes_config: bool,
}

fn load_addon_share_link(store: &DurableStore, id: &str) -> Result<AddonShareLink, String> {
    let url = AddonConfig::load_identities(store)
        .into_iter()
        .find(|addon| addon.id == id)
        .map(|addon| addon.url)
        .ok_or_else(|| "Addon not found.".to_string())?;
    let includes_config = reqwest::Url::parse(&url)
        .is_ok_and(|parsed| parsed.path() != "/" || parsed.query().is_some());
    Ok(AddonShareLink {
        link: super::app_links::addon_share_link(&url).unwrap_or(url),
        includes_config,
    })
}

#[command]
pub async fn get_addon_share_link(app: AppHandle, id: String) -> Result<AddonShareLink, String> {
    super::with_store(app, super::SETTINGS_STORE_FILE, move |store| {
        load_addon_share_link(&store, &id)
    })
    .await
}

/// Pasted install URLs are short; anything longer is junk, not an addon.
pub(super) const MAX_ADDON_URL_INPUT_CHARS: usize = 4_096;

/// Add-box verdict, built from the same normalizer the save path stores
/// with, so a URL the UI accepts can't be rejected or duplicated at save.
#[derive(Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddonUrlInspection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_url: Option<String>,
    #[serde(skip)]
    normalized_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// A `/configure` page, not a manifest: the user must finish setup first.
    pub configure_page: bool,
    /// Name of the installed addon this URL already points at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
}

fn validate_installable_addon_reference(url: &str) -> AddonUrlInspection {
    if url.chars().nth(MAX_ADDON_URL_INPUT_CHARS).is_some() {
        return AddonUrlInspection {
            error: Some("Addon URL is too long.".to_string()),
            ..AddonUrlInspection::default()
        };
    }
    let normalized_url = match normalize_addon_url(url) {
        Ok(Some(normalized_url)) => normalized_url,
        Ok(None) => return AddonUrlInspection::default(),
        Err(error) => {
            return AddonUrlInspection {
                error: Some(error),
                ..AddonUrlInspection::default()
            }
        }
    };
    let configure_page = reqwest::Url::parse(&normalized_url).is_ok_and(|parsed| {
        parsed
            .path()
            .trim_end_matches('/')
            .rsplit_once('/')
            .is_some_and(|(_, segment)| segment.eq_ignore_ascii_case("configure"))
    });
    AddonUrlInspection {
        display_url: (!configure_page).then(|| addon_display_url(&normalized_url)),
        normalized_url: (!configure_page).then_some(normalized_url),
        error: configure_page.then(|| ADDON_CONFIGURATION_REQUIRED_MESSAGE.to_string()),
        configure_page,
        duplicate_of: None,
    }
}

fn inspect_addon_url_against(
    url: &str,
    installed: &[AddonConfig],
    replacing_id: Option<&str>,
) -> AddonUrlInspection {
    let mut verdict = validate_installable_addon_reference(url);
    verdict.duplicate_of = verdict.normalized_url.as_ref().and_then(|url| {
        installed
            .iter()
            .find(|addon| Some(addon.id.as_str()) != replacing_id && &addon.url == url)
            .map(|addon| addon.name.clone())
    });
    verdict
}

#[command]
pub async fn inspect_addon_url(
    app: AppHandle,
    url: String,
    replacing_id: Option<String>,
) -> Result<AddonUrlInspection, String> {
    super::with_store(app, super::SETTINGS_STORE_FILE, move |store| {
        Ok(inspect_addon_url_against(
            &url,
            &AddonConfig::load_identities(&store),
            replacing_id.as_deref(),
        ))
    })
    .await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AddonConfigsOp {
    Add { url: String },
    ReplaceUrl { id: String, url: String },
    Remove { id: String },
    SetEnabled { id: String, enabled: bool },
    Reorder { ids: Vec<String> },
}

fn apply_addon_configs_op(
    configs: &mut Vec<AddonConfig>,
    op: AddonConfigsOp,
    new_addon_id: &str,
) -> Result<bool, String> {
    Ok(match op {
        AddonConfigsOp::Add { ref url } | AddonConfigsOp::ReplaceUrl { ref url, .. } => {
            let replacing_id = match &op {
                AddonConfigsOp::ReplaceUrl { id, .. } => Some(id.as_str()),
                _ => None,
            };
            let verdict = inspect_addon_url_against(url, configs, replacing_id);
            if let Some(error) = verdict.error {
                return Err(error);
            }
            let url = verdict
                .normalized_url
                .ok_or_else(|| ADDON_URL_INVALID_MESSAGE.to_string())?;
            if let Some(name) = verdict.duplicate_of {
                return Err(format!("This addon URL is already configured as {name}."));
            }
            if let Some(id) = replacing_id {
                let config = configs
                    .iter_mut()
                    .find(|config| config.id == id && !is_pinned_default_addon_url(&config.url))
                    .ok_or_else(|| "This addon link cannot be updated.".to_string())?;
                if config.url == url {
                    return Ok(false);
                }
                config.url = url;
                config.name.clear();
                config.capabilities = None;
            } else if configs.len() >= MAX_ADDON_CONFIGS {
                return Err(format!(
                    "Too many addon configs. Maximum is {MAX_ADDON_CONFIGS}."
                ));
            } else {
                configs.push(AddonConfig {
                    id: new_addon_id.to_string(),
                    url,
                    name: String::new(),
                    enabled: true,
                    capabilities: None,
                });
            }
            *configs = resolve_addon_configs(Some(std::mem::take(configs)));
            true
        }
        AddonConfigsOp::Remove { id } => {
            let before = configs.len();
            configs.retain(|config| config.id != id || is_pinned_default_addon_url(&config.url));
            configs.len() != before
        }
        AddonConfigsOp::SetEnabled { id, enabled } => {
            let Some(config) = configs.iter_mut().find(|config| config.id == id) else {
                return Ok(false);
            };
            std::mem::replace(&mut config.enabled, enabled) != enabled
        }
        AddonConfigsOp::Reorder { ids } => {
            if ids.len() > MAX_ADDON_CONFIGS {
                return Err(format!(
                    "Too many addon ids. Maximum is {MAX_ADDON_CONFIGS}."
                ));
            }
            let current = configs
                .iter()
                .filter(|config| !is_pinned_default_addon_url(&config.url))
                .map(|config| config.id.clone())
                .collect::<Vec<_>>();
            let reordered = super::store_helpers::reorder_known_ids(&current, ids);
            if reordered == current {
                return Ok(false);
            }
            let (pinned, user): (Vec<_>, Vec<_>) = std::mem::take(configs)
                .into_iter()
                .partition(|config| is_pinned_default_addon_url(&config.url));
            let mut by_id: HashMap<_, _> = user
                .into_iter()
                .map(|config| (config.id.clone(), config))
                .collect();
            *configs = pinned;
            configs.extend(reordered.into_iter().filter_map(|id| by_id.remove(&id)));
            true
        }
    })
}

pub(super) fn clear_addon_caches(app: &AppHandle) {
    app.state::<AddonTransport>().clear_cache();
    app.state::<AddonResourceClient>().clear_cache();
    app.state::<super::calendar_commands::CalendarScheduleCache>()
        .clear_cache();
}

fn persist_addon_configs(
    store: &DurableStore,
    updated: &[AddonConfig],
    changed: bool,
    invalidate: impl FnOnce(),
) -> Result<(), String> {
    if changed {
        save_addon_configs_to_store(store, updated);
    }
    let result = store.save();
    if changed {
        invalidate();
    }
    result
}

#[command]
pub async fn update_addon_configs(
    app: AppHandle,
    op: AddonConfigsOp,
) -> Result<Vec<AddonConfigView>, String> {
    let new_addon_id = if matches!(op, AddonConfigsOp::Add { .. }) {
        format!("addon-{}", uuid::Uuid::new_v4())
    } else {
        String::new()
    };
    let (mut classified, replaced_url) = if matches!(
        op,
        AddonConfigsOp::Add { .. } | AddonConfigsOp::ReplaceUrl { .. }
    ) {
        super::with_store(app.clone(), super::SETTINGS_STORE_FILE, {
            let op = op.clone();
            let new_addon_id = new_addon_id.clone();
            move |store| {
                let mut updated = load_addon_configs(&store);
                let (id, replaced_url) = if let AddonConfigsOp::ReplaceUrl { id, .. } = &op {
                    let previous_url = updated
                        .iter()
                        .find(|config| &config.id == id)
                        .map(|config| config.url.clone());
                    (id.clone(), previous_url)
                } else {
                    (new_addon_id.clone(), None)
                };
                if !apply_addon_configs_op(&mut updated, op, &new_addon_id)? {
                    return Ok((None, replaced_url));
                }
                let candidate = updated
                    .into_iter()
                    .find(|config| config.id == id)
                    .ok_or_else(|| "Could not prepare the addon link.".to_string())?;
                Ok::<_, String>((Some(candidate), replaced_url))
            }
        })
        .await?
    } else {
        (None, None)
    };
    if let Some(candidate) = &mut classified {
        let client = CLASSIFY_CLIENT
            .as_ref()
            .map_err(|_| "Could not initialize the addon manifest HTTP client.".to_string())?;
        candidate.capabilities =
            Some(fetch_addon_manifest_snapshot(client, &candidate.url, true).await?);
    }

    // Manifest IO stays off the store gate; only the delta is reapplied at commit.
    let updated = super::run_blocking_store_op(move || {
        let store = super::open_store(&app, super::SETTINGS_STORE_FILE)?;
        let mut updated = load_addon_configs(&store);
        if let AddonConfigsOp::ReplaceUrl { id, .. } = &op {
            let current = updated.iter().find(|config| &config.id == id);
            if current.map(|config| &config.url) != replaced_url.as_ref() {
                return Err("The addon link changed while it was being checked. Try again.".into());
            }
        }
        let mut changed = apply_addon_configs_op(&mut updated, op, &new_addon_id)?;
        changed |= merge_classified_capabilities(&mut updated, classified, true).0;
        persist_addon_configs(&store, &updated, changed, || {
            // The live registry changed even if saving fails or its caller timed out.
            clear_addon_caches(&app)
        })?;
        Ok::<_, String>(updated)
    })
    .await?;
    Ok(updated
        .into_iter()
        .map(AddonConfigView::from_config)
        .collect())
}

#[cfg(test)]
mod tests;
