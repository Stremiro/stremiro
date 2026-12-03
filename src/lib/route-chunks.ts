export const routeChunks = {
  home: () => import('@/pages/home'),
  search: () => import('@/pages/search'),
  details: () => import('@/pages/details'),
  settings: () => import('@/pages/settings/index'),
  profile: () => import('@/pages/profile'),
  calendar: () => import('@/pages/calendar'),
  player: () => import('@/pages/player'),
};

const ROUTE_CHUNK_WARMERS: Record<string, () => Promise<unknown>> = {
  '/': routeChunks.home,
  '/search': routeChunks.search,
  '/calendar': routeChunks.calendar,
  '/settings': routeChunks.settings,
  '/profile': routeChunks.profile,
  '/library': routeChunks.profile,
};

function warmChunk(loader: (() => Promise<unknown>) | undefined) {
  void loader?.().catch(() => undefined);
}

/** Warm a lazy route chunk by pathname or route URL before Suspense mounts. */
export function warmRouteChunk(path: string): void {
  const pathname = path.split(/[?#]/, 1)[0] ?? path;
  const loader = pathname.startsWith('/details/')
    ? routeChunks.details
    : pathname.startsWith('/player/')
      ? routeChunks.player
      : ROUTE_CHUNK_WARMERS[pathname];
  warmChunk(loader);
}

export function warmDetailsChunk() {
  warmChunk(routeChunks.details);
}

/** Kick the player chunk fetch early so launch is an instant Suspense hit. */
export function warmPlayerChunk() {
  warmChunk(routeChunks.player);
}

export const panelChunks = {
  streamSelector: () =>
    import('@/components/stream-selector').then((module) => ({ default: module.StreamSelector })),
  playerEpisodesPanel: () =>
    import('@/components/player-episodes-panel').then((module) => ({
      default: module.PlayerEpisodesPanel,
    })),
};

export function warmStreamSelectorChunk() {
  warmChunk(panelChunks.streamSelector);
}

export function warmPlayerEpisodesPanelChunk() {
  warmChunk(panelChunks.playerEpisodesPanel);
}
