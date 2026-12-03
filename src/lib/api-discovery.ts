import { queryOptions } from '@tanstack/react-query';
import type {
  BrowseGenres,
  CalendarRange,
  CalendarSchedule,
  DetailsPrefetchBundle,
  Episode,
  EpisodeNavigationRequest,
  MediaDetails,
  MediaItem,
  SearchCatalogPage,
  SearchCatalogQuery,
  TitleCredits,
  UnairedEpisodesRequest,
} from '@/lib/api';
import { cancelStreamRequest, safeInvoke, withIpcProgress } from '@/lib/api-core';
import {
  detailsCardQueryKey,
  detailsQueryKey,
  DETAILS_GC_TIME_MS,
  DETAILS_STALE_TIME_MS,
  trendingRowQueryKey,
} from '@/lib/query-invalidation';

// The synopsis feeds ranking but stays out of the key, which also names the rail's scroll memory.
export function similarTitlesQueryKey({ id, title, type, year, genres }: MediaItem) {
  return trendingRowQueryKey('similar', type, id, title, year ?? '', ...(genres ?? []));
}

async function invokeDiscoveryRequest<T>(
  command: string,
  args: Record<string, unknown>,
  signal?: AbortSignal,
) {
  if (!signal) return safeInvoke<T>(command, args);
  signal.throwIfAborted();
  const requestId = crypto.randomUUID();
  const cancel = () => {
    void cancelStreamRequest(requestId).catch(() => {});
  };
  signal.addEventListener('abort', cancel, { once: true });
  try {
    return await safeInvoke<T>(command, { ...args, requestId });
  } finally {
    signal.removeEventListener('abort', cancel);
  }
}

const querySearchCatalogPage = (request: SearchCatalogQuery, signal?: AbortSignal) =>
  invokeDiscoveryRequest<SearchCatalogPage>('query_search_catalog', { request }, signal);

const getMediaDetails = (type: string, id: string, includeEpisodes = true) =>
  safeInvoke<MediaDetails>('get_media_details', {
    mediaType: type,
    id,
    includeEpisodes,
  });

const getEpisodeNavigation = async <E extends EpisodeNavigationRequest['episodes'][number]>(
  request: EpisodeNavigationRequest & { episodes: E[] },
) => {
  const { previousIndex, nextIndex } = await safeInvoke<{
    previousIndex: number | null;
    nextIndex: number | null;
  }>('get_episode_navigation', {
    request: {
      ...request,
      episodes: request.episodes.map(({ season, episode, releaseDate }) => ({
        season,
        episode,
        releaseDate,
      })),
    },
  });
  return {
    previous: previousIndex === null ? undefined : request.episodes[previousIndex],
    next: nextIndex === null ? undefined : request.episodes[nextIndex],
  };
};

const getUnairedEpisodeIndices = (request: UnairedEpisodesRequest) =>
  safeInvoke<number[]>('get_unaired_episode_indices', { request });

// `episodes` is query-shared and identity-keyed upstream, so debounced keystrokes
// resend an identical strip — cache it on the array itself.
const searchedEpisodePayloads = new WeakMap<
  readonly Episode[],
  Pick<Episode, 'season' | 'episode' | 'title' | 'overview'>[]
>();

const searchEpisodes = (episodes: Episode[], query: string) => {
  let stripped = searchedEpisodePayloads.get(episodes);
  if (!stripped) {
    stripped = episodes.map(({ season, episode, title, overview }) => ({
      season,
      episode,
      title,
      overview,
    }));
    searchedEpisodePayloads.set(episodes, stripped);
  }
  return safeInvoke<number[]>('search_episodes', { query, episodes: stripped });
};

const searchTitles = (titles: string[], query: string) =>
  safeInvoke<number[]>('search_titles', { titles, query });

const buildDetailsQueryOptions =
  <TKey extends readonly unknown[]>(
    queryKey: (type: string, id: string | undefined) => TKey,
    includeEpisodes: boolean,
  ) =>
  (type: string, id: string | undefined, missingIdMessage?: string) =>
    queryOptions({
      queryKey: queryKey(type, id),
      queryFn: () =>
        missingIdMessage && !id
          ? Promise.reject(new Error(missingIdMessage))
          : getMediaDetails(type, id!, includeEpisodes),
      staleTime: DETAILS_STALE_TIME_MS,
      gcTime: DETAILS_GC_TIME_MS,
    });
const detailsQueryOptions = buildDetailsQueryOptions(detailsQueryKey, true);
const cardDetailsQueryOptions = buildDetailsQueryOptions(detailsCardQueryKey, false);

// One IPC for the details-route prefetch: card details + resume snapshot.
const getDetailsPrefetchBundle = (type: string, id: string) =>
  safeInvoke<DetailsPrefetchBundle>('get_details_prefetch_bundle', {
    mediaType: type,
    id,
  });

const getCalendarEvents = async (
  range: CalendarRange,
  onCached: ((schedule: CalendarSchedule) => void) | undefined,
  signal?: AbortSignal,
) => {
  signal?.throwIfAborted();
  return withIpcProgress(onCached, (channel) =>
    invokeDiscoveryRequest<CalendarSchedule>(
      'get_calendar_events',
      { range, onCached: channel },
      signal,
    ),
  );
};

const getTitleCredits = (mediaType: string, id: string, imdbId?: string) =>
  safeInvoke<TitleCredits>('get_title_credits', { mediaType, id, imdbId });

const openTitleCreditsLink = (
  mediaType: string,
  id: string,
  imdbId: string | undefined,
  url: string,
) => safeInvoke<void>('open_title_credits_link', { mediaType, id, imdbId, url });

// Lazy single query: the Rust enrichment cache owns transport lifetime; the
// view payload mirrors its 12h-populated / 1h-empty TTLs.
const TITLE_CREDITS_FULL_STALE_TIME_MS = 12 * 60 * 60 * 1000;
const TITLE_CREDITS_EMPTY_STALE_TIME_MS = 60 * 60 * 1000;
const titleCreditsQueryOptions = (mediaType: string, id: string, imdbId?: string) =>
  queryOptions({
    queryKey: ['title-credits', mediaType, id, imdbId ?? ''],
    queryFn: () => getTitleCredits(mediaType, id, imdbId),
    staleTime: (query) =>
      query.state.data && query.state.data.source
        ? TITLE_CREDITS_FULL_STALE_TIME_MS
        : TITLE_CREDITS_EMPTY_STALE_TIME_MS,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    retry: false,
  });

const getBrowseGenres = () => safeInvoke<BrowseGenres>('get_browse_genres');

const getRecentWatchSeed = () => safeInvoke<MediaItem | null>('get_recent_watch_seed');

// Rust picks the browse catalog and seed genres from the source's genres.
const querySimilarTitles = (source: MediaItem) =>
  safeInvoke<MediaItem[]>('query_similar_titles', {
    source: {
      id: source.id,
      title: source.title,
      type: source.type,
      year: source.year,
      genres: source.genres,
      description: source.description,
    },
  });

export const discoveryApi = {
  querySearchCatalogPage,
  detailsQueryOptions,
  cardDetailsQueryOptions,
  getEpisodeNavigation,
  getUnairedEpisodeIndices,
  searchEpisodes,
  searchTitles,
  getDetailsPrefetchBundle,
  openTitleCreditsLink,
  titleCreditsQueryOptions,
  getCalendarEvents,
  getBrowseGenres,
  getRecentWatchSeed,
  querySimilarTitles,
};
