import { queryOptions } from '@tanstack/react-query';
import type {
  AddonConfig,
  AddonConfigsOp,
  AddonShareLink,
  AddonUrlInspection,
  AppLink,
  AppUiPreferences,
  AppUiPreferencesPatch,
  BootstrapSnapshot,
  DataStats,
  EpisodeCoordinates,
  EpisodesWatchedResult,
  ImportResult,
  LibraryFilters,
  MediaItem,
  ProfileLibrary,
  ProfilePreferences,
  ProfilePreferencesPatch,
  RemovedListItem,
  StreamSelectorPreferencesPatch,
  StreamSelectorPreferencesState,
  UserList,
  UserListSummary,
  WatchStatus,
} from '@/lib/api';
import {
  bumpWatchProgressEpoch,
  clearProviderDataCaches,
  trackWatchProgressEpochWrite,
} from '@/lib/api-cache';
import { safeInvoke, type InvokeApi } from '@/lib/api-core';
import { trackPendingAppWrite } from '@/lib/pending-app-writes';
import type { PlayerActionId } from '@/lib/player-keybindings';
import {
  ADDON_CONFIGS_QUERY_KEY,
  ADDON_CONFIGS_STALE_TIME_MS,
  DATA_STATS_QUERY_KEY,
  DATA_STATS_STALE_TIME_MS,
} from '@/lib/query-invalidation';

/** Persist only `MediaItem` fields — a `MediaDetails` caller must not ship episode/trailer arrays over IPC. */
export function toMediaItem({
  id,
  title,
  poster,
  backdrop,
  logo,
  description,
  year,
  primaryYear,
  displayYear,
  genres,
  type,
}: MediaItem): MediaItem {
  return {
    id,
    title,
    poster,
    backdrop,
    logo,
    description,
    year,
    primaryYear,
    displayYear,
    genres,
    type,
  };
}

const getAddonConfigs = () => safeInvoke<AddonConfig[]>('get_addon_configs');
const getLaunchAtLogin = () => safeInvoke<boolean>('get_launch_at_login');
const getDataStats = () => safeInvoke<DataStats>('get_data_stats');
const write: InvokeApi = (command, args) => trackPendingAppWrite(safeInvoke(command, args));
const addTitlesToList = (listId: string, items: MediaItem[]) =>
  write<{ summary: UserListSummary; added: number; acceptedIndices: number[]; failure: unknown }>(
    'add_titles_to_list',
    { listId, items: items.map(toMediaItem) },
  );
// Preference reads issued while the startup snapshot is in flight reuse it instead of a second IPC.
let pendingBootstrap: Promise<BootstrapSnapshot | undefined> | undefined;

export const storeApi = {
  getAddonConfigs,
  addonConfigsQueryOptions: () =>
    queryOptions({
      queryKey: ADDON_CONFIGS_QUERY_KEY,
      queryFn: getAddonConfigs,
      staleTime: ADDON_CONFIGS_STALE_TIME_MS,
    }),
  getAddonShareLink: (id: string) => safeInvoke<AddonShareLink>('get_addon_share_link', { id }),
  openAddonConfigurePage: (id: string) => safeInvoke<void>('open_addon_configure_page', { id }),
  inspectAddonUrl: (url: string, replacingId?: string) =>
    safeInvoke<AddonUrlInspection>('inspect_addon_url', { url, replacingId }),
  updateAddonConfigs: (op: AddonConfigsOp) =>
    // Track the full write incl. cache-clear so a close/export during save waits on it — and sees failure.
    trackPendingAppWrite(
      // A failed save may still have applied the registry in memory.
      safeInvoke<AddonConfig[]>('update_addon_configs', { op }).finally(clearProviderDataCaches),
    ),
  getAppUiPreferences: () => safeInvoke<AppUiPreferences>('get_app_ui_preferences'),
  getDefaultPlayerKeybindings: () =>
    safeInvoke<Record<string, string[]>>('get_default_player_keybindings'),
  bindPlayerKeybinding: (
    overrides: Readonly<Record<string, string[]>>,
    action: PlayerActionId,
    slot: number,
    key: string | null,
  ) =>
    safeInvoke<Record<string, string[]>>('bind_player_keybinding', {
      overrides,
      action,
      slot,
      key,
    }),
  getBootstrapSnapshot: (request = safeInvoke<BootstrapSnapshot>('get_bootstrap_snapshot')) => {
    const pending = request
      .catch(() => undefined)
      .finally(() => {
        if (pendingBootstrap === pending) pendingBootstrap = undefined;
      });
    pendingBootstrap = pending;
    return request;
  },
  pendingBootstrapSnapshot: () => pendingBootstrap,
  launchAtLoginQueryOptions: () =>
    queryOptions({
      queryKey: ['launch-at-login'] as const,
      queryFn: getLaunchAtLogin,
      staleTime: 30_000,
      refetchOnWindowFocus: true,
    }),
  setLaunchAtLogin: (enabled: boolean) => write<boolean>('set_launch_at_login', { enabled }),
  hideMainWindowToTray: () => safeInvoke<void>('hide_main_window_to_tray'),
  closeMainWindowToTray: () => safeInvoke<boolean>('close_main_window_to_tray'),
  markFrontendQuitReady: () => safeInvoke<void>('mark_frontend_quit_ready'),
  takePendingAppLink: () => safeInvoke<AppLink | null>('take_pending_app_link'),
  resolveAppLink: (link: string) => safeInvoke<AppLink | null>('resolve_app_link', { link }),
  saveAppUiPreferences: (patch: AppUiPreferencesPatch) =>
    safeInvoke<AppUiPreferences>('save_app_ui_preferences', {
      patch,
    }),
  recordRecentSearch: (query: string) =>
    safeInvoke<AppUiPreferences>('record_recent_search', { query }),
  getProfilePreferences: () => safeInvoke<ProfilePreferences>('get_profile_preferences'),
  saveProfilePreferences: (patch: ProfilePreferencesPatch) =>
    safeInvoke<ProfilePreferences>('save_profile_preferences', {
      patch,
    }),
  setProfileAvatarFromBytes: async (file: Blob) => {
    const bytes = new Uint8Array(
      await file.arrayBuffer().catch(() => {
        throw new Error("Couldn't read that image — try a PNG, JPEG, or WebP");
      }),
    );
    return safeInvoke<ProfilePreferences>('set_profile_avatar_from_bytes', bytes, {
      headers: { 'Content-Type': 'application/octet-stream' },
    });
  },
  clearProfileAvatar: () => safeInvoke<ProfilePreferences>('clear_profile_avatar'),
  getStreamSelectorPreferences: () =>
    safeInvoke<StreamSelectorPreferencesState>('get_stream_selector_preferences'),
  // Display filters only: ranking never reads them, so resolved winners stay cached.
  patchStreamSelectorPreferences: (patch: StreamSelectorPreferencesPatch) =>
    safeInvoke<StreamSelectorPreferencesState>('patch_stream_selector_preferences', {
      patch,
    }),
  addToLibrary: (item: MediaItem) =>
    write<MediaItem>('add_to_library', { item: toMediaItem(item) }),
  removeFromLibrary: (id: string) => write<void>('remove_from_library', { id }),
  bulkRemoveFromLibrary: async (ids: string[]): Promise<number> => {
    if (ids.length === 0) return 0;
    return write<number>('bulk_remove_from_library', { ids });
  },
  getLibraryIds: () => safeInvoke<string[]>('get_library_ids'),
  getProfileLibrary: (filters: LibraryFilters) =>
    safeInvoke<ProfileLibrary>('get_profile_library', { filters }),
  getWatchlist: () => safeInvoke<MediaItem[]>('get_watchlist'),
  createList: (name: string, icon?: string) => write<UserList>('create_list', { name, icon }),
  deleteList: (listId: string) => write<void>('delete_list', { listId }),
  renameList: (listId: string, name: string, icon?: string) =>
    write<void>('rename_list', { listId, name, icon }),
  addToList: async (listId: string, item: MediaItem) => {
    const { summary, failure } = await addTitlesToList(listId, [item]);
    if (failure) throw failure;
    return summary;
  },
  addTitlesToList,
  bulkAddToList: (listId: string, itemIds: string[]) =>
    write<number>('bulk_add_to_list', { listId, itemIds }),
  removeFromList: (listId: string, itemId: string) =>
    write<void>('remove_from_list', { listId, itemId }),
  bulkRemoveFromList: (listId: string, itemIds: string[]) =>
    write<RemovedListItem[]>('bulk_remove_from_list', { listId, itemIds }),
  restoreListItems: (listId: string, entries: RemovedListItem[]) =>
    write<void>('restore_list_items', { listId, entries }),
  getLists: () => safeInvoke<UserList[]>('get_lists'),
  getListSummaries: (itemId?: string) =>
    safeInvoke<UserListSummary[]>('get_list_summaries', { itemId: itemId ?? null }),
  reorderListItems: (listId: string, itemIds: string[]) =>
    write<void>('reorder_list_items', { listId, itemIds }),
  reorderLists: (listIds: string[]) => write<void>('reorder_lists', { listIds }),
  setWatchStatus: (item: MediaItem, status: WatchStatus | null) =>
    write<MediaItem | null>('set_watch_status', { item: toMediaItem(item), status }),
  bulkSetWatchStatus: (ids: string[], status: WatchStatus | null) =>
    write<number>('bulk_set_watch_status', { ids, status }),
  setEpisodesWatched: (
    item: MediaItem & { episodes?: readonly EpisodeCoordinates[] },
    episodes: readonly EpisodeCoordinates[],
    watched: boolean,
  ) =>
    trackWatchProgressEpochWrite(
      safeInvoke<EpisodesWatchedResult>('set_episodes_watched', {
        item: toMediaItem(item),
        episodes: episodes.map(({ season, episode }) => ({ season, episode })),
        watched,
        titleEpisodes: item.episodes?.map(({ season, episode }) => ({ season, episode })) ?? null,
      }),
    ),
  getAllWatchStatuses: () => safeInvoke<Record<string, WatchStatus>>('get_all_watch_statuses'),
  dataStatsQueryOptions: () =>
    queryOptions({
      queryKey: DATA_STATS_QUERY_KEY,
      queryFn: getDataStats,
      staleTime: DATA_STATS_STALE_TIME_MS,
    }),
  clearWatchHistory: () =>
    trackWatchProgressEpochWrite(
      safeInvoke<void>('clear_watch_history').finally(clearProviderDataCaches),
    ),
  clearLibrary: () => write<void>('clear_library'),
  clearAllLists: () => write<void>('clear_all_lists'),
  clearAllWatchStatuses: () => write<void>('clear_all_watch_statuses'),
  exportAppDataToFile: () => write<boolean>('export_app_data_to_file'),
  // Bump on both edges: a prefetch bundle started before or during the import
  // must not publish a pre-import resume snapshot.
  importAppDataFromFile: () =>
    trackWatchProgressEpochWrite(
      safeInvoke<ImportResult | null>('import_app_data_from_file').finally(() => {
        bumpWatchProgressEpoch();
        clearProviderDataCaches();
      }),
    ),
};
