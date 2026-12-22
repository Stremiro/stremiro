export function canRestoreStartupRoute() {
  return window.location.pathname === '/' && (window.history.state?.idx ?? 0) === 0;
}

// React holds a suspended reveal for 300ms, and lazy() suspends on any real promise.
// A loaded chunk answers lazy() synchronously so warmed pages render without suspending.
function lazyChunk<T>(load: () => Promise<T>): () => Promise<T> {
  let loaded: T | undefined;
  return () =>
    loaded === undefined
      ? load().then((module) => (loaded = module))
      : // eslint-disable-next-line unicorn/no-thenable -- lazy() only calls `then`.
        ({ then: (resolve: (module: T) => void) => resolve(loaded!) } as Promise<T>);
}

export const routeChunks = {
  home: lazyChunk(() => import('@/pages/home').then((module) => ({ default: module.Home }))),
  search: lazyChunk(() => import('@/pages/search').then((module) => ({ default: module.Search }))),
  details: lazyChunk(() =>
    import('@/pages/details').then((module) => ({ default: module.Details })),
  ),
  settings: lazyChunk(() =>
    import('@/pages/settings/index').then((module) => ({ default: module.Settings })),
  ),
  profile: lazyChunk(() =>
    import('@/pages/profile').then((module) => ({ default: module.Profile })),
  ),
  calendar: lazyChunk(() =>
    import('@/pages/calendar').then((module) => ({ default: module.Calendar })),
  ),
  player: lazyChunk(() => import('@/pages/player').then((module) => ({ default: module.Player }))),
};

const ROUTE_CHUNK_WARMERS: Record<string, () => Promise<unknown>> = {
  '/': routeChunks.home,
  '/search': routeChunks.search,
  '/calendar': routeChunks.calendar,
  '/settings': routeChunks.settings,
  '/profile': routeChunks.profile,
  '/library': routeChunks.profile,
};

async function warmChunk(loader: (() => Promise<unknown>) | undefined) {
  try {
    await loader?.();
  } catch {
    // The mounted route retries and reports a failed import.
  }
}

/** Settles once the lazy route chunk for a pathname or route URL has loaded or failed. */
export function loadRouteChunk(path: string): Promise<void> {
  const pathname = path.split(/[?#]/, 1)[0] ?? path;
  const loader = pathname.startsWith('/details/')
    ? routeChunks.details
    : pathname.startsWith('/player/')
      ? routeChunks.player
      : ROUTE_CHUNK_WARMERS[pathname];
  return warmChunk(loader);
}

/** Warm a lazy route chunk before Suspense mounts. */
export function warmRouteChunk(path: string): void {
  void loadRouteChunk(path);
}

export function warmDetailsChunk() {
  void warmChunk(routeChunks.details);
}

/** Kick the player chunk fetch early so launch is an instant Suspense hit. */
export function warmPlayerChunk() {
  void warmChunk(routeChunks.player);
}

export const panelChunks = {
  saveToCollection: lazyChunk(() =>
    import('@/components/list/save-to-collection').then((module) => ({
      default: module.SaveToCollectionPanel,
    })),
  ),
  playerEpisodesPanel: lazyChunk(() =>
    import('@/components/player-episodes-panel').then((module) => ({
      default: module.PlayerEpisodesPanel,
    })),
  ),
};

export function warmSaveToCollectionChunk() {
  void warmChunk(panelChunks.saveToCollection);
}

export function warmPlayerEpisodesPanelChunk() {
  void warmChunk(panelChunks.playerEpisodesPanel);
}
