import { useQuery } from '@tanstack/react-query';
import { useNearViewport } from '@/hooks/use-near-viewport';
import { useOnlineStatus } from '@/hooks/use-online-status';
import { api, type MediaItem } from '@/lib/api';
import {
  MEDIA_ROW_STALE_TIME_MS,
  placeholderWhileKeyPrefixMatches,
} from '@/lib/query-invalidation';
import { HorizontalMediaRail } from './horizontal-media-rail';
import { mediaCardRailKey, renderMediaCardRailItem } from './media-card';
import { RetryBanner } from './retry-banner';

/** Fewer matches than this reads as filler — the rail hides instead. */
const MIN_SIMILAR_TITLES = 4;
const EMPTY_TITLES: MediaItem[] = [];

interface DetailsSimilarTitlesProps {
  item: MediaItem;
  metadataReady: boolean;
  contentInsetsClassName: string;
}

export function DetailsSimilarTitles({
  item,
  metadataReady,
  contentInsetsClassName,
}: DetailsSimilarTitlesProps) {
  const isOnline = useOnlineStatus();
  // The rail sits below the episodes; fetch once it nears the viewport.
  const { anchorRef, nearViewport } = useNearViewport();

  const hasSeed = isOnline && (item.genres?.length ?? 0) > 0;
  const queryEnabled = hasSeed && metadataReady && nearViewport;
  const options = api.similarTitlesQueryOptions(item);
  const {
    data: titles,
    isLoading,
    isError,
    isFetched,
    isFetching,
    refetch,
  } = useQuery({
    ...options,
    enabled: queryEnabled,
    // Match the trending/similar/type/id scope, not the changing ranking inputs.
    placeholderData: placeholderWhileKeyPrefixMatches(options.queryKey.slice(0, 4)),
    staleTime: MEDIA_ROW_STALE_TIME_MS,
  });

  // A failed refetch keeps the last good data — stale cards beat a notice.
  const hasTitles = !!titles && titles.length >= MIN_SIMILAR_TITLES;
  // The deferred skeleton reserves the rail's height so the fetch can't shift the page.
  const showSkeleton = hasSeed && !hasTitles && (!queryEnabled || (isLoading && !isFetched));
  const showRetry = queryEnabled && isError && !hasTitles;

  return (
    <div ref={anchorRef}>
      {hasTitles || showSkeleton ? (
        <HorizontalMediaRail<MediaItem>
          title='More like this'
          contentInsetsClassName={contentInsetsClassName}
          sectionClassName='pt-8 animate-in fade-in duration-500 motion-reduce:animate-none'
          railId={`similar:${mediaCardRailKey(item)}`}
          items={titles ?? EMPTY_TITLES}
          isLoading={showSkeleton}
          skeletonCount={6}
          getItemKey={mediaCardRailKey}
          renderItem={renderMediaCardRailItem}
        />
      ) : showRetry ? (
        <div className={`${contentInsetsClassName} pt-8`}>
          <h2 className='text-xl font-semibold leading-7 tracking-[-0.02em] text-zinc-100'>
            More like this
          </h2>
          <RetryBanner
            className='mt-2'
            message="Couldn't load recommendations."
            isRetrying={isFetching}
            onRetry={() => void refetch()}
          />
        </div>
      ) : null}
    </div>
  );
}
