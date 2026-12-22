import { useEffect, useEffectEvent, useRef, useState } from 'react';
import { toast } from 'sonner';
import { type Episode, type MediaDetails, type TitleWatchProgress } from '@/lib/api';
import { findEpisodeByCoordinates, isEpisodeSpoiler } from '@/lib/episode-stream-target';
import {
  type DetailsHistoryRouteState,
  episodeProgressKey,
  getHistoryPlaybackFallbackNotice,
  playableResumePosition,
} from '@/lib/history-playback';
import { currentPathWithSearch, navigateApp, takeDetailsReturnState } from '@/lib/navigation';
import { type PlayerRouteMediaType, resolvePlayerRouteMediaType } from '@/lib/player-navigation';
import type { StreamSelectorTarget } from '@/lib/stream-selector-utils';
import { getEpisodeTitle, isSeriesLikeMediaType } from '@/lib/utils';

// Stream-selector state for the details page. The player's Back hands over a
// "reopen selector" payload — inline on a replace, or via the path-keyed stash
// on a POP (which can't write history state). The effect consumes it once.
export function useDetailsStreamSelector({
  item,
  isPlaceholderData,
  baseRouteType,
  baseRouteId,
  locationState,
  detailsEntryKey,
  spoilerProtection,
  titleProgress,
}: {
  item: MediaDetails | undefined;
  /** Card placeholder carries no episodes — the handoff waits for the full payload. */
  isPlaceholderData: boolean;
  baseRouteType: string;
  baseRouteId: string;
  locationState: unknown;
  detailsEntryKey: string;
  spoilerProtection: boolean;
  titleProgress: TitleWatchProgress | undefined;
}) {
  const [streamSelectorOpen, setStreamSelectorOpen] = useState(false);
  const [streamTarget, setStreamTarget] = useState<StreamSelectorTarget | null>(null);
  // One-shot latch, not render state — it's only read inside the effect.
  const reopenSelectorConsumedRef = useRef(false);

  const preferredStreamId = item?.imdbId || item?.id;

  // Forwarded into the player route so Back→details→Back reaches the real
  // origin instead of dead-ending on the details route.
  const rawDetailsFrom = (locationState as DetailsHistoryRouteState | undefined)?.from;
  const detailsOriginFrom = typeof rawDetailsFrom === 'string' ? rawDetailsFrom : undefined;

  const streamSelectorType: PlayerRouteMediaType = resolvePlayerRouteMediaType(
    // Rust-derived anime classification beats a meta payload's generic 'series';
    // movies stay movies, since `anime` streams resolve through series endpoints.
    item?.isAnime && item.type === 'series' ? 'anime' : item?.type || baseRouteType,
  );

  // One builder for the fields every details-launched target shares.
  const buildBaseTarget = (): StreamSelectorTarget => ({
    type: streamSelectorType,
    id: item?.id ?? '',
    originFrom: detailsOriginFrom,
    poster: item?.poster,
    backdrop: item?.backdrop,
    logo: item?.logo,
    episodes: item?.episodes,
    from: currentPathWithSearch(),
    title: item?.title ?? '',
    overview: item?.description,
  });

  const handleWatchMovie = (startTime?: number) => {
    if (!item?.id || !preferredStreamId) return;
    setStreamTarget({
      ...buildBaseTarget(),
      streamId: preferredStreamId,
      startTime,
    });
    setStreamSelectorOpen(true);
  };

  const openEpisodeStreamSelector = (episodeInput: Episode, startTime?: number): boolean => {
    if (!item?.id || !preferredStreamId) return false;

    const epProgress =
      titleProgress?.episodeProgress[
        episodeProgressKey(baseRouteId, episodeInput.season, episodeInput.episode)
      ];
    const hideSpoiler = isEpisodeSpoiler(
      episodeInput,
      spoilerProtection,
      titleProgress?.watchedEpisodeCeiling,
      epProgress,
    );

    setStreamTarget({
      ...buildBaseTarget(),
      streamId: episodeInput.streamLookupId,
      season: episodeInput.streamSeason,
      episode: episodeInput.streamEpisode,
      absoluteSeason: episodeInput.season,
      absoluteEpisode: episodeInput.episode,
      episodeTitle: getEpisodeTitle(
        hideSpoiler ? undefined : episodeInput.title,
        episodeInput.episode,
      ),
      targetMasked: hideSpoiler,
      overview: hideSpoiler ? item.description : episodeInput.overview || item.description,
      startTime,
    });
    setStreamSelectorOpen(true);
    return true;
  };

  const openDetailsReopenSelector = useEffectEvent(
    (
      state?: Pick<
        DetailsHistoryRouteState,
        'reopenStreamSelector' | 'reopenStreamSeason' | 'reopenStreamEpisode' | 'reopenStartTime'
      >,
    ): boolean => {
      if (!state?.reopenStreamSelector || !item || !preferredStreamId) {
        return false;
      }

      const startTime = playableResumePosition(undefined, state.reopenStartTime);

      if (!isSeriesLikeMediaType(item.type)) {
        handleWatchMovie(startTime);
        return true;
      }

      const { reopenStreamSeason: season, reopenStreamEpisode: episode } = state;
      if (typeof season !== 'number' || typeof episode !== 'number') {
        return false;
      }

      return openEpisodeStreamSelector(
        findEpisodeByCoordinates(item.episodes, season, episode) ?? {
          id: '',
          season,
          episode,
          streamLookupId: preferredStreamId,
          streamSeason: season,
          streamEpisode: episode,
        },
        startTime,
      );
    },
  );

  useEffect(() => {
    if (reopenSelectorConsumedRef.current || !item || isPlaceholderData || !preferredStreamId) {
      return;
    }

    const navState = locationState as DetailsHistoryRouteState | undefined;
    // POP returns can't carry state — the player stashes the handoff path-keyed.
    const handoff = navState?.reopenStreamSelector
      ? navState
      : (takeDetailsReturnState(currentPathWithSearch()) as DetailsHistoryRouteState | undefined);

    if (!handoff) return;

    reopenSelectorConsumedRef.current = true;
    // Clean POP exits also carry the season; only reopening is conditional.
    const from = navState?.from ?? handoff.from;
    navigateApp(currentPathWithSearch(), {
      replace: true,
      state: {
        detailsEntryKey,
        ...(from !== undefined ? { from } : {}),
        season: handoff.season ?? navState?.season,
      },
    });
    if (!handoff.reopenStreamSelector || streamTarget || streamSelectorOpen) return;
    if (!openDetailsReopenSelector(handoff)) {
      const notice = getHistoryPlaybackFallbackNotice('select-episode');
      toast.error(notice.title, { description: notice.description });
    }
  }, [
    item,
    isPlaceholderData,
    locationState,
    detailsEntryKey,
    preferredStreamId,
    streamTarget,
    streamSelectorOpen,
  ]);

  const handleSelectorClose = () => {
    setStreamSelectorOpen(false);
    reopenSelectorConsumedRef.current = true;
  };

  const handleSelectorClosed = () => {
    setStreamTarget(null);
  };

  return {
    streamSelectorOpen,
    streamTarget,
    handleWatchMovie,
    openEpisodeStreamSelector,
    handleSelectorClose,
    handleSelectorClosed,
  };
}
