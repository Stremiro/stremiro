import { replaceEqualDeep, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import { itemsAtIndices, useDebouncedItemSearch } from '@/hooks/use-item-search';
import { useOnlineStatus } from '@/hooks/use-online-status';
import { useTitleWatchProgress } from '@/hooks/use-media-library';
import { useSelectorPreferencesState } from '@/hooks/use-selector-preferences';
import { useSelectorResolution } from '@/hooks/use-selector-resolution';
import {
  api,
  type AddonStream,
  type StreamSelectorData,
  type StreamSelectorStats,
  type StreamSelectorPreferences,
  type StreamSourceSummary,
} from '@/lib/api';
import { episodeProgressKey } from '@/lib/history-playback';
import { getDiscoveryEpoch, streamSelectorQueryKey } from '@/lib/query-invalidation';
import { playerStreamRankingOptions } from '@/lib/resolve-player-stream';
import { buildStreamRankingCacheKey } from '@/lib/api-cache';
import type { StreamSelectorTarget } from '@/lib/stream-selector-utils';
import { createObjectIdentity, isSeriesLikeMediaType } from '@/lib/utils';

const STREAM_SELECTOR_GC_TIME_MS = 1000 * 60 * 2;
const EMPTY_SELECTOR_STREAMS: AddonStream[] = [];
const getSelectorPoolId = createObjectIdentity();

// Stable fallback so `?? []` never changes memo identity across renders.
const EMPTY_SOURCE_SUMMARIES: StreamSourceSummary[] = [];
const EMPTY_STREAM_STATS: StreamSelectorStats = {
  resCounts: { '4k': 0, '1080p': 0, '720p': 0, sd: 0 },
  playableCount: 0,
  p2pCount: 0,
  cachedCount: 0,
  totalBatchCount: 0,
  batchCount: 0,
  episodeLikeCount: 0,
  sourceHealth: { returned: 0, degraded: 0, offline: 0, pending: 0 },
};

function shareStreamSelectorData(previousData: unknown, nextData: unknown): StreamSelectorData {
  const previous = previousData as StreamSelectorData | undefined;
  const next = nextData as StreamSelectorData;
  if (!previous || previous === next) return next;

  const { streams: previousStreams, ...previousFields } = previous;
  const { streams: nextStreams, ...nextFields } = next;
  if (!previousStreams.length && nextStreams.length) return next;

  // Only build the key index if ranking actually moved a row.
  let previousByKey: Map<string, AddonStream> | undefined;
  let streams: AddonStream[] | undefined =
    nextStreams.length === previousStreams.length ? undefined : [];
  for (let index = 0; index < nextStreams.length; index++) {
    const stream = nextStreams[index]!;
    let prior = previousStreams[index];
    if (!previousByKey && prior && prior.streamKey !== stream.streamKey) {
      previousByKey = new Map();
      for (const row of previousStreams) previousByKey.set(row.streamKey, row);
    }
    if (previousByKey) prior = previousByKey.get(stream.streamKey);
    const shared = replaceEqualDeep(prior, stream);
    if (!streams && shared !== previousStreams[index]) streams = previousStreams.slice(0, index);
    streams?.push(shared);
  }
  const fields = replaceEqualDeep(previousFields, nextFields);
  if (!streams && fields === previousFields) return previous;
  return { ...fields, streams: streams ?? previousStreams };
}

interface UseStreamSelectorControllerArgs {
  open: boolean;
  onClose: () => void;
  onBeforePlayerNavigation?: () => void | Promise<void>;
  getStartTime?: () => number | undefined;
  target: StreamSelectorTarget;
}

export function useStreamSelectorController({
  open,
  onClose,
  onBeforePlayerNavigation,
  getStartTime,
  target,
}: UseStreamSelectorControllerArgs) {
  const { type, id, streamId, season, episode, absoluteSeason, absoluteEpisode, title, overview } =
    target;
  const queryClient = useQueryClient();
  const isOnline = useOnlineStatus();
  const isSeriesLike = isSeriesLikeMediaType(type);

  const lookupId = streamId || id;
  // Type+id join the key so titles sharing a lookup id (kitsu/tt aliases) can't collide.
  const selectorSessionKey = JSON.stringify([
    type,
    id,
    lookupId,
    season ?? null,
    episode ?? null,
    absoluteSeason ?? null,
    absoluteEpisode ?? null,
  ]);
  const {
    filters,
    hasActiveFilter: hasPreferenceFilter,
    resetFilters: resetPreferenceFilters,
    setFilters,
    showBatchFilter,
  } = useSelectorPreferencesState({
    episode,
    isSeriesLike,
    open,
    season,
    selectorSessionKey,
  });
  const [searchQuery, setSearchQuery] = useState('');
  const normalizedSearchQuery = searchQuery.trim();
  const requestedSearchQuery = useDebouncedItemSearch(normalizedSearchQuery);
  useEffect(() => {
    setSearchQuery('');
  }, [open, selectorSessionKey]);
  const resetFilters = () => {
    setSearchQuery('');
    resetPreferenceFilters();
  };
  const hasActiveFilter = hasPreferenceFilter || normalizedSearchQuery.length > 0;
  const normalizedOverview = overview?.replace(/\s+/g, ' ').trim() ?? '';
  const compactOverview =
    normalizedOverview.length > 200
      ? `${normalizedOverview.slice(0, 200).trimEnd()}…`
      : normalizedOverview;
  const {
    activeResolveEpisode,
    activeResolveFeedback,
    activeResolveKey,
    cancelResolve,
    handleRequestClose,
    handleSelectStream,
    isAnyResolving,
  } = useSelectorResolution({
    getStartTime,
    lookupId,
    onBeforePlayerNavigation,
    onClose,
    open,
    selectorSessionKey,
    target,
  });

  const rankingOptions = playerStreamRankingOptions({
    mediaId: id,
    mediaType: type,
    streamSeason: season,
    streamEpisode: episode,
    absoluteSeason,
    absoluteEpisode,
    title,
  });

  // Ranking inputs are part of the key so titles/episodes never share pages.
  const selectorQueryKey = streamSelectorQueryKey(
    type,
    lookupId,
    season,
    episode,
    absoluteEpisode,
    buildStreamRankingCacheKey(rankingOptions),
  );
  const selectorOpenRef = useRef(open);
  useEffect(() => {
    selectorOpenRef.current = open;
    return () => {
      selectorOpenRef.current = false;
    };
  }, [open]);
  const {
    data: streamSelectorData,
    error: streamSelectorDataError,
    isFetching: isFetchingStreamSelectorData,
    refetch: refetchStreamSelectorData,
  } = useQuery({
    queryKey: selectorQueryKey,
    // Do not consume signal: TanStack would cancel and revert this fetch on unmount.
    queryFn: () => {
      // Refresh atomically: the existing rows stay visible until the settled result.
      const query = queryClient
        .getQueryCache()
        .find<StreamSelectorData>({ queryKey: selectorQueryKey });
      // The native channel can outlive cancellation or a replacement fetch.
      const request = query?.promise;
      const discoveryEpoch = getDiscoveryEpoch();
      return api.getStreamSelectorData(
        type,
        lookupId,
        season,
        episode,
        absoluteEpisode,
        rankingOptions,
        query?.state.data?.streams.length
          ? undefined
          : (snapshot) => {
              if (
                selectorOpenRef.current &&
                query?.state.fetchStatus === 'fetching' &&
                query.promise === request &&
                discoveryEpoch === getDiscoveryEpoch()
              ) {
                queryClient.setQueryData<StreamSelectorData>(selectorQueryKey, (previous) =>
                  previous?.streams.length && snapshot.streams.length === 0 ? previous : snapshot,
                );
              }
            },
      );
    },
    structuralSharing: shareStreamSelectorData,
    enabled: open && !!lookupId?.trim() && isOnline,
    // Empty results expire with Rust's 30 s empty/failure caches so a reopen retries transient misses.
    staleTime: (query) => (query.state.data?.streams.length ? 1000 * 60 * 3 : 1000 * 30),
    gcTime: STREAM_SELECTOR_GC_TIME_MS,
    retry: 0,
  });
  const streams = streamSelectorData?.streams ?? EMPTY_SELECTOR_STREAMS;
  const streamStats = streamSelectorData?.stats ?? EMPTY_STREAM_STATS;
  const hasEnabledAddons = streamSelectorData?.hasEnabledAddons ?? false;

  const addonHealthMetrics = streamSelectorData?.sourceSummaries ?? EMPTY_SOURCE_SUMMARIES;

  const requestedAddonFilter = filters.addon.trim();
  const effectiveAddonFilter =
    requestedAddonFilter !== 'all' &&
    addonHealthMetrics.some((source) => source.id === requestedAddonFilter)
      ? requestedAddonFilter
      : 'all';
  const effectiveFilters: StreamSelectorPreferences = {
    ...filters,
    addon: effectiveAddonFilter,
    batch: showBatchFilter ? filters.batch : 'all',
  };

  // Badge the row the title last played so a reopening user can re-pick what worked.
  const { data: titleProgress } = useTitleWatchProgress(id, {
    enabled: open && Boolean(id),
  });
  // Exact episode targets read the per-episode map; anything else takes the newest same-kind head.
  const targetSeason = absoluteSeason ?? season;
  const targetEpisode = absoluteEpisode ?? episode;
  const exactStreamEntry =
    isSeriesLike && id && targetSeason !== undefined && targetEpisode !== undefined
      ? titleProgress?.episodeProgress?.[episodeProgressKey(id, targetSeason, targetEpisode)]
      : undefined;
  const lastStreamEntry =
    exactStreamEntry ??
    (isSeriesLike ? titleProgress?.latestSeriesEntry : titleProgress?.latestMovieEntry);
  const lastStreamKey = lastStreamEntry?.last_stream_key || undefined;
  const lastStreamFamily = lastStreamEntry?.stream_family || undefined;
  // Per-episode watch rows — the pack picker reads resume points from the same snapshot as the badge.
  const episodeProgress = titleProgress?.episodeProgress;
  // Batch never reaches the index query: the backend-ranked set is split client-side, so
  // segment counts always reflect the other filters and batch toggles reuse the same cache.
  const indexFilters: StreamSelectorPreferences =
    effectiveFilters.batch === 'all' ? effectiveFilters : { ...effectiveFilters, batch: 'all' };
  const listResetKey = JSON.stringify([effectiveFilters, requestedSearchQuery]);
  const unfilteredView =
    effectiveFilters.quality === 'all' &&
    effectiveFilters.source === 'all' &&
    effectiveFilters.addon === 'all' &&
    effectiveFilters.sort === 'smart' &&
    !requestedSearchQuery
      ? { streams, packs: streamStats.totalBatchCount }
      : undefined;
  const selectorPoolId = getSelectorPoolId(streams);
  const {
    data: selectorView,
    error: selectorViewError,
    isFetching: isFetchingSelectorView,
    refetch: refetchSelectorView,
  } = useQuery({
    queryKey: [
      'stream-selector-view',
      selectorSessionKey,
      selectorPoolId,
      indexFilters,
      requestedSearchQuery,
    ],
    queryFn: async () => {
      const indices = await api.getStreamSelectorIndices(
        streams,
        indexFilters,
        requestedSearchQuery,
      );
      const matches = itemsAtIndices(streams, indices);
      let packs = 0;
      for (const stream of matches) {
        if (stream.presentation.isBatch) packs++;
      }
      return { streams: matches, packs };
    },
    initialData: unfilteredView,
    placeholderData: (previousData, previousQuery) =>
      unfilteredView ??
      (previousQuery?.queryKey[1] === selectorSessionKey ? previousData : undefined),
    enabled: open && streams.length > 0 && !unfilteredView,
    staleTime: Infinity,
    gcTime: unfilteredView || requestedSearchQuery ? 0 : STREAM_SELECTOR_GC_TIME_MS,
    retry: false,
    structuralSharing: false,
  });
  useEffect(() => {
    // Superseded pool identities cannot be revisited; keep current filters and other observers.
    queryClient.removeQueries({
      queryKey: ['stream-selector-view', selectorSessionKey],
      predicate: (query) => query.queryKey[2] !== selectorPoolId && query.getObserversCount() === 0,
    });
  }, [queryClient, selectorSessionKey, selectorPoolId]);
  const view = unfilteredView ?? selectorView;
  const matchingStreams = view?.streams ?? EMPTY_SELECTOR_STREAMS;
  const packs = view?.packs ?? 0;
  const batchCounts = {
    all: matchingStreams.length,
    episodes: matchingStreams.length - packs,
    packs,
  };
  // A subsequence keeps the backend's playable-first ordering and chosen sort.
  const sortedStreams =
    batchCounts[effectiveFilters.batch] === matchingStreams.length
      ? matchingStreams
      : matchingStreams.filter(
          (stream) => stream.presentation.isBatch === (effectiveFilters.batch === 'packs'),
        );
  const isSearchPending = normalizedSearchQuery !== requestedSearchQuery || isFetchingSelectorView;

  const [retryState, setRetryState] = useState<{
    sessionKey: string;
    error: unknown;
  } | null>(null);
  const isRetrying = retryState?.sessionKey === selectorSessionKey;
  const refreshFailed =
    streams.length > 0 && !!streamSelectorDataError && !isFetchingStreamSelectorData;

  const fatalAddonError =
    selectorViewError ??
    (streams.length === 0
      ? (streamSelectorData?.fatalErrorMessage ??
        streamSelectorDataError ??
        (isRetrying ? retryState?.error : null) ??
        null)
      : null);

  // Snapshots don't end the fetch; fetch state settles on error/cancel even with an incomplete last snapshot.
  const isLoading =
    !fatalAddonError &&
    !isRetrying &&
    ((streams.length === 0 && isFetchingStreamSelectorData) ||
      (streams.length > 0 && !selectorView && isFetchingSelectorView));

  const refetchStreams = () => {
    if (isRetrying) return;
    const retry = { sessionKey: selectorSessionKey, error: fatalAddonError };
    setRetryState(retry);
    const request = selectorViewError
      ? refetchSelectorView({ cancelRefetch: false })
      : refetchStreamSelectorData({ cancelRefetch: false });
    void request.then(() => {
      setRetryState((current) => (current === retry ? null : current));
    });
  };

  const sourcesStillLoading = !fatalAddonError && isFetchingStreamSelectorData;

  const handleDialogOpenChange = (nextOpen: boolean) => {
    if (!nextOpen) handleRequestClose();
  };
  return {
    activeResolveEpisode,
    activeResolveFeedback,
    activeResolveKey,
    addonHealthMetrics,
    batchCounts,
    cancelResolve,
    compactOverview,
    effectiveAddonFilter,
    hasEnabledAddons,
    episodeProgress,
    watchedEpisodeCeiling: titleProgress?.watchedEpisodeCeiling,
    fatalAddonError,
    filters,
    lastStreamKey,
    lastStreamFamily,
    listResetKey,
    lookupId,
    streamSourceCount: addonHealthMetrics.length,
    handleDialogOpenChange,
    handleRequestClose,
    handleSelectStream,
    hasActiveFilter,
    healthSummary: streamStats.sourceHealth,
    isAnyResolving,
    isLoading,
    isOnline,
    isRetrying,
    isSearchPending,
    rankingOptions,
    refetchStreams,
    refreshFailed,
    resetFilters,
    selectorSessionKey,
    searchQuery,
    setSearchQuery,
    setFilters,
    showBatchFilter,
    sortedStreams,
    sourcesStillLoading,
    streamStats,
    streams,
  };
}
