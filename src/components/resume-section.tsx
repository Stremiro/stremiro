import { History } from 'lucide-react';
import { useMemo } from 'react';
import { RetryBanner } from '@/components/retry-banner';
import { WatchProgressCard } from '@/components/watch-progress-card';
import { useLocalDay } from '@/hooks/use-local-day';
import { useRemoveFromContinueWatching, useResumeRail } from '@/hooks/use-media-library';
import type { ResumeRailEntry } from '@/lib/api';
import { isSameMediaKind, watchProgressItemKey } from '@/lib/history-playback';
import { usePlayerSession } from '@/lib/player-session';
import { toLocalDate } from '@/lib/schedule-dates';
import { cn, isSeriesLikeMediaType, queryNeedsRetry } from '@/lib/utils';
import { HorizontalMediaRail, HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS } from './horizontal-media-rail';

// A stable empty keeps the rail's key-set diff from re-running while loading.
const EMPTY_ENTRIES: ResumeRailEntry[] = [];

// Stable callbacks keep the rail's key-set diff from re-running per render.
const resumeEntryKey = (entry: ResumeRailEntry) => watchProgressItemKey(entry.row);

const renderResumeEntry = (entry: ResumeRailEntry) => <ResumeCard entry={entry} />;

export function isActiveResumeRow(
  row: ResumeRailEntry['row'],
  session: { id?: string; type?: string; season?: string; episode?: string },
) {
  if (session.id !== row.id || !isSameMediaKind(session.type, row.type_)) return false;
  if (!isSeriesLikeMediaType(row.type_)) return true;
  const season = Number(session.season);
  const episode = Number(session.episode);
  if (!Number.isInteger(season) || !Number.isInteger(episode)) return true;
  return (
    (row.absolute_season ?? row.season) === season &&
    (row.absolute_episode ?? row.episode) === episode
  );
}

export function ResumeSection() {
  const localDay = useLocalDay();
  const localToday = toLocalDate(localDay).toString();
  const resumeRailQuery = useResumeRail(localToday, localDay.getTime());
  const {
    data: entries = EMPTY_ENTRIES,
    isLoading,
    isError,
    isFetching,
    refetch,
  } = resumeRailQuery;
  const { session } = usePlayerSession();
  const visibleEntries = useMemo(() => {
    if (!session?.id) return entries;
    return entries.filter(({ row }) => !isActiveResumeRow(row, session));
  }, [entries, session]);
  const showRetry = queryNeedsRetry(resumeRailQuery) && entries.length === 0;
  if (!showRetry && !isLoading && visibleEntries.length === 0) return null;

  const retryBanner = (showRetry || isError) && (
    <RetryBanner
      className='w-full max-w-xl'
      message={
        entries.length > 0
          ? "Couldn't refresh continue watching."
          : "Couldn't load continue watching — try again."
      }
      isRetrying={isFetching}
      onRetry={() => void refetch()}
    />
  );

  return (
    <section data-resume-section aria-label='Continue Watching' tabIndex={-1}>
      {showRetry ? (
        <div className={cn(HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS, 'mb-2')}>{retryBanner}</div>
      ) : (
        <HorizontalMediaRail
          icon={History}
          title='Continue Watching'
          railId='continue-watching'
          items={visibleEntries}
          isLoading={isLoading}
          getItemKey={resumeEntryKey}
          renderItem={renderResumeEntry}
          skeletonCount={5}
          headerContent={isError && <div className='mt-3'>{retryBanner}</div>}
          sectionClassName='pb-6 md:pb-7'
          scrollerClassName='pt-2 relative z-0'
        />
      )}
    </section>
  );
}

function ResumeCard({ entry }: { entry: ResumeRailEntry }) {
  const { row: item, isNewEpisode } = entry;
  const isUpNext = isNewEpisode !== undefined;
  const { mutate: removeFromContinueWatching } = useRemoveFromContinueWatching({
    itemId: item.id,
    itemTitle: item.title,
    mediaType: item.type_,
  });

  return (
    <WatchProgressCard
      item={item}
      onRemove={removeFromContinueWatching}
      removeFrom='Continue Watching'
      episodeActions
      playbackIntent={isUpNext ? 'next-episode' : 'resume'}
      isNewEpisode={isNewEpisode === true}
      metaLine={isUpNext ? 'Up next' : undefined}
      playErrorTitle={
        isUpNext ? 'Failed to open the next episode' : 'Failed to open continue watching item'
      }
    />
  );
}
