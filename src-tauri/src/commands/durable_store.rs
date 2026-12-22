//! App-owned durable JSON stores: shared in-memory maps committed atomically on
//! `save`/exit; file locations and `{key: value}` schema unchanged from `tauri-plugin-store`.

use serde_json::Value;
use std::collections::{hash_map::Entry, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager};

use crate::operational_log::{field, log_warn};
use crate::providers::lock_or_recover;

/// Windows AV/indexer scans briefly lock files and fail fs ops with
/// ACCESS_DENIED/SHARING_VIOLATION — retry briefly instead of failing the command.
fn is_transient_fs_lock(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5) | Some(32))
}

fn retry_transient_fs<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    const MAX_ATTEMPTS: u32 = 8;
    const DELAY: std::time::Duration = std::time::Duration::from_millis(30);
    let mut attempt = 0;
    loop {
        match op() {
            Err(error) if is_transient_fs_lock(&error) && attempt + 1 < MAX_ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(DELAY);
            }
            outcome => return outcome,
        }
    }
}

/// Clear stale store flags so Windows can replace the destination.
#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly_flag(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let mut permissions = metadata.permissions();
    if !permissions.readonly() {
        return false;
    }
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions).is_ok()
}

/// Same `BaseDirectory::AppData` file the plugin used — existing installs
/// keep their data. Caller paths are static store file names.
pub(crate) fn resolve_store_path(app: &AppHandle, file: &str) -> Result<PathBuf, String> {
    app.path()
        .resolve(file, tauri::path::BaseDirectory::AppData)
        .map_err(|error| error.to_string())
}

/// Opens a store file through the per-app registry — one live map per path.
pub(crate) fn open_store(app: &AppHandle, file: &str) -> Result<DurableStore, String> {
    let path = resolve_store_path(app, file)?;
    app.state::<DurableStoreRegistry>().open_path(path)
}

/// Per-app registry of opened stores — one shared handle per path so
/// mutations and dirty state are visible to every caller.
#[derive(Default)]
pub(crate) struct DurableStoreRegistry {
    stores: Mutex<HashMap<PathBuf, DurableStore>>,
}

impl DurableStoreRegistry {
    pub(crate) fn open_path(&self, path: PathBuf) -> Result<DurableStore, String> {
        if let Some(store) = lock_or_recover(&self.stores).get(&path) {
            return Ok(store.clone());
        }
        // Read and parse outside the registry lock. Only the first opener can
        // move a corrupt file aside and publish its replacement map.
        let entries = read_store_entries(&path)?;
        let mut stores = lock_or_recover(&self.stores);
        match stores.entry(path) {
            Entry::Occupied(slot) => Ok(slot.get().clone()),
            Entry::Vacant(slot) => {
                let path = slot.key().as_path();
                let entries = match entries {
                    Ok(entries) => entries,
                    Err(error) => {
                        quarantine_store(path, &error)?;
                        HashMap::new()
                    }
                };
                let store = DurableStore {
                    path: Arc::from(path),
                    data: Arc::new(Mutex::new(StoreData {
                        entries,
                        dirty: false,
                        list_index_validated: false,
                        #[cfg(test)]
                        save_count: 0,
                    })),
                };
                Ok(slot.insert(store).clone())
            }
        }
    }

    /// Persists every store with unsaved mutations — the exit path's
    /// replacement for the plugin autosave. Every dirty store is attempted.
    pub(crate) fn flush_dirty(&self) -> Result<(), String> {
        let stores: Vec<DurableStore> = lock_or_recover(&self.stores).values().cloned().collect();
        let mut first_error = None;
        for store in stores {
            if let Err(error) = store.save() {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

/// Shared handle to one persisted JSON object; clones share the live map
/// and the dirty flag the exit flush reads.
#[derive(Clone)]
pub(crate) struct DurableStore {
    path: Arc<Path>,
    data: Arc<Mutex<StoreData>>,
}

struct StoreData {
    entries: HashMap<String, Value>,
    dirty: bool,
    list_index_validated: bool,
    #[cfg(test)]
    save_count: usize,
}

impl StoreData {
    fn mark_changed(&mut self) {
        self.dirty = true;
        self.list_index_validated = false;
    }
}

fn read_store_entries(path: &Path) -> Result<serde_json::Result<HashMap<String, Value>>, String> {
    match retry_transient_fs(|| std::fs::read(path)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Ok(HashMap::new())),
        Err(error) => {
            log_warn(
                "durable-store",
                "load",
                "failed",
                &[field("path", path.display()), field("error", &error)],
            );
            Err(error.to_string())
        }
    }
}

fn quarantine_store(path: &Path, error: &serde_json::Error) -> Result<(), String> {
    let quarantine = path.with_extension(format!(
        "corrupt-{}-{}",
        super::now_unix_millis(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::rename(path, quarantine).map_err(|rename_error| {
        format!(
            "Invalid store file {}: {error}. Could not quarantine: {rename_error}",
            path.display()
        )
    })?;
    log_warn(
        "durable-store",
        "load",
        "quarantined",
        &[field("path", path.display())],
    );
    Ok(())
}

impl DurableStore {
    pub(super) fn list_index_validated(&self) -> bool {
        lock_or_recover(&self.data).list_index_validated
    }

    pub(super) fn mark_list_index_validated(&self) {
        lock_or_recover(&self.data).list_index_validated = true;
    }

    pub(crate) fn get(&self, key: impl AsRef<str>) -> Option<Value> {
        lock_or_recover(&self.data)
            .entries
            .get(key.as_ref())
            .cloned()
    }

    pub(crate) fn with_value<T>(
        &self,
        key: impl AsRef<str>,
        read: impl FnOnce(Option<&Value>) -> T,
    ) -> T {
        let data = lock_or_recover(&self.data);
        read(data.entries.get(key.as_ref()))
    }

    /// Typed read sharing the drop-on-malformed policy every snapshot/item
    /// loader uses: a corrupt value reads as absent rather than erroring.
    pub(crate) fn get_typed<T: serde::de::DeserializeOwned>(
        &self,
        key: impl AsRef<str>,
    ) -> Option<T> {
        let data = lock_or_recover(&self.data);
        T::deserialize(data.entries.get(key.as_ref())?).ok()
    }

    pub(crate) fn set(&self, key: impl AsRef<str>, value: Value) {
        let mut data = lock_or_recover(&self.data);
        if let Some(existing) = data.entries.get_mut(key.as_ref()) {
            if existing == &value {
                return;
            }
            *existing = value;
        } else {
            data.entries.insert(key.as_ref().to_string(), value);
        }
        data.mark_changed();
    }

    pub(crate) fn delete(&self, key: impl AsRef<str>) -> bool {
        let mut data = lock_or_recover(&self.data);
        if data.entries.remove(key.as_ref()).is_some() {
            data.mark_changed();
            return true;
        }
        false
    }

    pub(crate) fn delete_matching(&self, mut matches: impl FnMut(&str) -> bool) {
        let mut data = lock_or_recover(&self.data);
        let before = data.entries.len();
        data.entries.retain(|key, _| !matches(key));
        if data.entries.len() != before {
            data.mark_changed();
        }
    }

    #[cfg(test)]
    pub(super) fn is_dirty(&self) -> bool {
        lock_or_recover(&self.data).dirty
    }

    #[cfg(test)]
    pub(super) fn save_count(&self) -> usize {
        lock_or_recover(&self.data).save_count
    }

    /// Atomic commit with the map lock held through serialize+rename; `dirty` stays
    /// set on failure so the exit flush can retry. A clean store no-ops.
    pub(crate) fn save(&self) -> Result<(), String> {
        let mut data = lock_or_recover(&self.data);
        if !data.dirty {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&data.entries).map_err(|e| e.to_string())?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                log_warn(
                    "durable-store",
                    "create-directory",
                    "failed",
                    &[field("path", parent.display()), field("error", &error)],
                );
                error.to_string()
            })?;
        }
        write_atomic_file(&self.path, &bytes, true)?;
        data.dirty = false;
        #[cfg(test)]
        {
            data.save_count += 1;
        }
        Ok(())
    }
}

/// The one atomic commit for stores and exports: fsync a self-created `.partial-*`
/// sibling, then rename over the destination. Callers own the parent directory.
pub(crate) fn write_atomic_file(
    path: &Path,
    bytes: &[u8],
    clear_readonly_on_denied: bool,
) -> Result<(), String> {
    let temp_path = path.with_file_name(format!(
        "{}.partial-{}-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("store"),
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut created = false;
    let write_outcome: std::io::Result<()> = (|| {
        let file = retry_transient_fs(|| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
        })?;
        created = true;
        let mut initial_file = Some(file);
        // Keep the exclusive-create handle for the first write; only a transient
        // mid-write failure needs to re-open and truncate our temp.
        retry_transient_fs(|| {
            let mut file = match initial_file.take() {
                Some(file) => file,
                None => std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&temp_path)?,
            };
            file.write_all(bytes)?;
            file.sync_all()
        })?;
        // Rename over a read-only destination always fails; the flag clears
        // once for app-owned stores, then lock retries ride out the scan.
        let mut cleared_readonly = false;
        retry_transient_fs(|| match std::fs::rename(&temp_path, path) {
            Err(error)
                if error.raw_os_error() == Some(5)
                    && clear_readonly_on_denied
                    && !cleared_readonly =>
            {
                cleared_readonly = clear_readonly_flag(path);
                Err(error)
            }
            outcome => outcome,
        })
    })();
    if write_outcome.is_err() && created {
        let _ = std::fs::remove_file(&temp_path);
    }
    write_outcome.map_err(|error| {
        log_warn(
            "durable-store",
            "atomic-write",
            "failed",
            &[field("path", path.display()), field("error", &error)],
        );
        error.to_string()
    })?;

    Ok(())
}

#[cfg(test)]
mod tests;
