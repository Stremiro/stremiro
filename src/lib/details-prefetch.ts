import { useQueryClient, type QueryClient } from '@tanstack/react-query';

import { api, type DetailsPrefetchBundle } from '@/lib/api';
import { getWatchProgressEpoch, getWatchProgressSnapshotRevision } from '@/lib/api-cache';
import { resolvePlayerRouteMediaType } from '@/lib/player-navigation';
import { warmDetailsChunk } from '@/lib/route-chunks';
import {
  detailsCardQueryKey,
  detailsQueryKey,
  getDiscoveryEpoch,
  titleWatchProgressQueryKey,
} from '@/lib/query-invalidation';
import { isHttpUrl, isSeriesLikeMediaType } from '@/lib/utils';

interface PrefetchDetailsRouteDataOptions {
  mediaId: string;
  mediaType?: string | null;
}

// Share one in-flight bundle per title and discovery generation; obsolete
// provider work must not delay callers after addon settings change.
const detailsPrefetchInFlight = new Map<
  string,
  Promise<Partial<DetailsPrefetchBundle> | undefined>
>();

export function pendingDetailsPrefetch(mediaType: string | undefined, id: string) {
  return detailsPrefetchInFlight.get(
    `${getDiscoveryEpoch()}:${resolvePlayerRouteMediaType(mediaType)}:${id.trim()}`,
  );
}

export function usePrefetchDetails(mediaId: string, mediaType?: string | null) {
  const queryClient = useQueryClient();
  return () => prefetchDetailsRouteData(queryClient, { mediaId, mediaType });
}

export function prefetchDetailsRouteData(
  queryClient: QueryClient,
  {
    mediaId,
    mediaType,
    warmChunk = true,
  }: PrefetchDetailsRouteDataOptions & { warmChunk?: boolean },
) {
  const normalizedId = mediaId.trim();
  if (!normalizedId) {
    return;
  }

  const routeType = resolvePlayerRouteMediaType(mediaType);

  if (warmChunk) warmDetailsChunk();

  // One IPC warms both reads: the episode-free card payload (hover stays cheap;
  // the route fetches the full payload on commit) plus the resume snapshot.
  const detailsKey = detailsCardQueryKey(routeType, normalizedId);
  const progressKey = titleWatchProgressQueryKey(normalizedId);
  const detailsState = queryClient.getQueryState(detailsKey);
  const fullDetailsState = queryClient.getQueryState(detailsQueryKey(routeType, normalizedId));
  const progressState = queryClient.getQueryState(progressKey);
  if (
    (detailsState?.data !== undefined ||
      detailsState?.fetchStatus === 'fetching' ||
      fullDetailsState?.data !== undefined ||
      fullDetailsState?.fetchStatus === 'fetching') &&
    (progressState?.data !== undefined || progressState?.fetchStatus === 'fetching')
  ) {
    return;
  }

  const discoveryEpoch = getDiscoveryEpoch();
  const inFlightKey = `${discoveryEpoch}:${routeType}:${normalizedId}`;
  if (detailsPrefetchInFlight.has(inFlightKey)) {
    return;
  }

  // Cached-data guard re-checked at write time so a mount-time
  // fetch that landed first wins. A failed/absent details half leaves the
  // mounted query's own fetch; a failed bundle leaves no state entry, so the
  // next hover retries instead of blocking until GC.
  const progressEpoch = getWatchProgressEpoch();
  const progressRevision = getWatchProgressSnapshotRevision();
  const request = api
    .getDetailsPrefetchBundle(routeType, normalizedId)
    .then((bundle) => {
      if (discoveryEpoch !== getDiscoveryEpoch()) return;
      if (bundle.details && queryClient.getQueryData(detailsKey) === undefined) {
        queryClient.setQueryData(detailsKey, bundle.details);
      }
      // A warm logo paints with the page instead of fading in after it.
      if (isHttpUrl(bundle.details?.logo)) {
        const image = new Image();
        image.decoding = 'async';
        image.fetchPriority = 'low';
        image.referrerPolicy = 'no-referrer';
        image.src = bundle.details.logo;
      }
      const progressCurrent =
        progressEpoch === getWatchProgressEpoch() &&
        progressRevision === getWatchProgressSnapshotRevision();
      if (progressCurrent && queryClient.getQueryData(progressKey) === undefined) {
        queryClient.setQueryData(progressKey, bundle.progress);
      }
      return {
        details: bundle.details,
        progress: progressCurrent ? bundle.progress : undefined,
      };
    })
    .catch(() => undefined)
    .finally(() => {
      if (detailsPrefetchInFlight.get(inFlightKey) === request) {
        detailsPrefetchInFlight.delete(inFlightKey);
      }
    });
  detailsPrefetchInFlight.set(inFlightKey, request);
}

/**
 * Full details payload (episodes + imdb anchor) for series-like titles — the
 * player's episode-mapping gate waits on it, so resume clicks prefetch in
 * parallel. Movies skip it.
 */
export function prefetchFullDetailsData(
  queryClient: QueryClient,
  { mediaId, mediaType }: PrefetchDetailsRouteDataOptions,
) {
  const normalizedId = mediaId.trim();
  if (!normalizedId) {
    return;
  }
  // Legacy kitsu: history rows predate the anime type but still need episode mapping.
  if (!isSeriesLikeMediaType(mediaType) && !normalizedId.startsWith('kitsu:')) {
    return;
  }

  // Legacy kitsu: rows play through the anime route; the player's details query
  // keys on the resolved route type, not the saved type.
  const routeType = normalizedId.startsWith('kitsu:')
    ? 'anime'
    : resolvePlayerRouteMediaType(mediaType);

  const options = api.detailsQueryOptions(routeType, normalizedId);
  if (queryClient.getQueryData(options.queryKey) === undefined) {
    void queryClient.prefetchQuery(options);
  }
}

export function prefetchDetailsOnOpen(
  queryClient: QueryClient,
  { mediaId, mediaType }: PrefetchDetailsRouteDataOptions,
) {
  const id = mediaId.trim();
  if (!id) return;

  warmDetailsChunk();
  void queryClient.prefetchQuery(
    api.detailsQueryOptions(resolvePlayerRouteMediaType(mediaType), id),
  );
}
