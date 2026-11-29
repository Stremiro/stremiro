import {
  keepPreviousData,
  type QueryFunction,
  type QueryFunctionContext,
  useQuery,
} from '@tanstack/react-query';
import {
  Bookmark,
  ChevronRight,
  Clapperboard,
  Flame,
  type LucideIcon,
  Sparkles,
  Tv,
  WifiOff,
} from 'lucide-react';
import type { ReactNode } from 'react';
import { Link } from 'react-router';
import { Hero } from '@/components/hero';
import {
  HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS,
  HorizontalMediaRail,
  RailSkeleton,
} from '@/components/horizontal-media-rail';
import { mediaCardRailKey, renderMediaCardRailItem } from '@/components/media-card';
import { ResumeSection } from '@/components/resume-section';
import { RetryBanner } from '@/components/retry-banner';
import { ScrollToTop } from '@/components/scroll-to-top';
import { Skeleton } from '@/components/ui/skeleton';
import { useNearViewport } from '@/hooks/use-near-viewport';
import { useOnlineStatus } from '@/hooks/use-online-status';
import { api, getErrorMessage, isNoCapableAddonError, type MediaItem } from '@/lib/api';
import { similarTitlesQueryKey } from '@/lib/api-discovery';
import {
  MEDIA_ROW_STALE_TIME_MS,
  RECENT_WATCH_SEED_QUERY_KEY,
  WATCH_HISTORY_STALE_TIME_MS,
  WATCHLIST_QUERY_KEY,
  trendingRowQueryKey,
} from '@/lib/query-invalidation';
import { homeTrendingQueryOptions } from '@/lib/search-catalog';
import { cn, PAGE_NOTICE_CLASS, queryNeedsRetry } from '@/lib/utils';

const EMPTY_ITEMS: MediaItem[] = [];
const selectFeaturedItems = (items: MediaItem[]) => items.slice(0, 5);

// Below-the-fold discovery rows; Trending already unions every type, so these go deeper per type.
const discoveryRow = (mediaType: 'movie' | 'series', title: string, icon: LucideIcon) => ({
  mediaType,
  title,
  icon,
  queryKey: trendingRowQueryKey('catalog', mediaType),
  queryFn: ({ signal }: QueryFunctionContext) =>
    api.querySearchCatalogPage({ mediaType }, signal).then((page) => page.items),
});
const DISCOVERY_ROWS = [
  discoveryRow('movie', 'Popular Movies', Clapperboard),
  discoveryRow('series', 'Popular Series', Tv),
];

const recentWatchSeedQueryOptions = {
  queryKey: RECENT_WATCH_SEED_QUERY_KEY,
  queryFn: api.getRecentWatchSeed,
  staleTime: WATCH_HISTORY_STALE_TIME_MS,
  retry: false,
};

function HomeRowPlaceholder() {
  return (
    <div aria-hidden='true' className='relative py-4 md:py-5'>
      <div className={`${HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS} mb-3`}>
        <div className='flex min-h-10 items-center'>
          <Skeleton className='h-7 w-52 bg-white/[0.06]' />
        </div>
      </div>
      <div className={`${HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS} overflow-hidden`}>
        <div className='flex gap-4 px-1 pt-1 pb-8'>
          <RailSkeleton />
        </div>
      </div>
    </div>
  );
}

// Local-only rail: no skeleton or error surface, so it never appears for an empty watchlist.
function WatchlistRail() {
  const { data: watchlist } = useQuery({
    queryKey: WATCHLIST_QUERY_KEY,
    queryFn: api.getWatchlist,
    staleTime: WATCH_HISTORY_STALE_TIME_MS,
  });
  if (!watchlist?.length) return null;

  return (
    <HorizontalMediaRail
      icon={Bookmark}
      title={<RailTitleLink to='/profile?status=plan_to_watch' title='Watchlist' />}
      railId='watchlist'
      items={watchlist}
      isLoading={false}
      getItemKey={mediaCardRailKey}
      renderItem={renderMediaCardRailItem}
    />
  );
}

function RecentWatchRecommendations() {
  const isOnline = useOnlineStatus();
  const recentWatchSeedQuery = useQuery({
    ...recentWatchSeedQueryOptions,
    enabled: isOnline,
  });
  const { data: recentWatchSeed } = recentWatchSeedQuery;
  const { anchorRef, nearViewport } = useNearViewport(Boolean(recentWatchSeed));

  return (
    <>
      {isOnline && queryNeedsRetry(recentWatchSeedQuery) && (
        <div className={HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS}>
          <RetryBanner
            className='px-2.5 py-2'
            message="Couldn't load recommendations."
            isRetrying={recentWatchSeedQuery.isFetching}
            onRetry={() => void recentWatchSeedQuery.refetch()}
          />
        </div>
      )}
      {recentWatchSeed && (
        <div ref={anchorRef}>
          {nearViewport ? (
            <CatalogRail
              key={`${recentWatchSeed.type}:${recentWatchSeed.id}`}
              icon={Sparkles}
              title={`Because you watched ${recentWatchSeed.title}`}
              queryKey={similarTitlesQueryKey(recentWatchSeed)}
              queryFn={() => api.querySimilarTitles(recentWatchSeed)}
              enabled={isOnline}
              minItems={4}
            />
          ) : (
            <HomeRowPlaceholder />
          )}
        </div>
      )}
    </>
  );
}

export function Home() {
  const isOnline = useOnlineStatus();
  // One gate for both discovery rows keeps their catalog requests off the launch path.
  const { anchorRef: discoveryRef, nearViewport: discoveryNear } = useNearViewport();

  // Same key/queryFn/staleTime as the Trending rail — hero and row share one fetch.
  const { data: heroItems = EMPTY_ITEMS, isPending: isHeroPending } = useQuery({
    ...homeTrendingQueryOptions,
    enabled: isOnline,
    select: selectFeaturedItems,
  });

  const showHero = heroItems.length > 0 || (isOnline && isHeroPending);

  return (
    <div className='relative flex min-h-[calc(100vh-2rem)] flex-col page-enter'>
      <ScrollToTop />
      {showHero && <Hero items={heroItems} />}

      {/* An opaque ramp across the hero overlap prevents an ambient band below the rails.
          Intermediate stops reduce banding on 8-bit panels. */}
      <div
        className={cn(
          'relative z-10 flex-1 space-y-3 pb-20 md:space-y-5',
          showHero ? '-mt-32 md:-mt-40 pt-32 md:pt-40' : 'pt-6',
        )}
        style={
          showHero
            ? {
                background:
                  'linear-gradient(to bottom, transparent 0, rgb(0 0 0 / 0.18) 36px, rgb(0 0 0 / 0.45) 80px, rgb(0 0 0 / 0.78) 112px, black 140px)',
              }
            : undefined
        }
      >
        {!isOnline && (
          <div className={HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS}>
            <div role='status' className={cn(PAGE_NOTICE_CLASS, 'mb-4')}>
              <WifiOff aria-hidden='true' className='h-4 w-4 shrink-0 text-zinc-500' />
              <p>You're offline. Reconnect to refresh titles or find streams.</p>
            </div>
          </div>
        )}
        <ResumeSection />
        <WatchlistRail />

        <RecentWatchRecommendations />

        <CatalogRail
          icon={Flame}
          title='Trending'
          titleHref='/search'
          primary
          queryKey={homeTrendingQueryOptions.queryKey}
          queryFn={homeTrendingQueryOptions.queryFn}
          enabled={isOnline}
        />

        <div ref={discoveryRef}>
          {discoveryNear ? (
            DISCOVERY_ROWS.map(({ mediaType, title, icon, queryKey, queryFn }) => (
              <CatalogRail
                key={mediaType}
                icon={icon}
                title={title}
                titleHref={`/search?type=${mediaType}`}
                queryKey={queryKey}
                queryFn={queryFn}
                enabled={isOnline}
                minItems={4}
              />
            ))
          ) : (
            <HomeRowPlaceholder />
          )}
        </div>
      </div>
    </div>
  );
}

interface CatalogRailProps {
  title: string;
  titleHref?: string;
  icon: LucideIcon;
  queryKey: string[];
  queryFn: QueryFunction<MediaItem[], string[]>;
  enabled: boolean;
  minItems?: number;
  /** The page's primary rail owns error/empty notices; secondary rails stay silent. */
  primary?: boolean;
}

function RailTitleLink({ to, title }: { to: string; title: string }) {
  return (
    <Link
      to={to}
      aria-label={`Browse ${title}`}
      className='group/rail-title inline-flex max-w-full items-center gap-1.5 rounded-xs transition-colors hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--accent-nav)/60 motion-reduce:transition-none'
    >
      <span className='page-heading-sheen'>{title}</span>
      <ChevronRight
        aria-hidden='true'
        className='size-3.5 shrink-0 text-zinc-500 transition-[color,translate] duration-150 motion-reduce:transition-none motion-safe:group-hover/rail-title:translate-x-0.5 motion-safe:group-focus-visible/rail-title:translate-x-0.5 group-hover/rail-title:text-zinc-100 group-focus-visible/rail-title:text-zinc-100'
      />
    </Link>
  );
}

function CatalogRail({
  title,
  titleHref,
  icon,
  queryKey,
  queryFn,
  enabled,
  minItems = 1,
  primary = false,
}: CatalogRailProps) {
  const {
    data = EMPTY_ITEMS,
    isFetching,
    isLoading,
    isPlaceholderData,
    error,
    refetch,
  } = useQuery({
    queryKey,
    queryFn,
    staleTime: MEDIA_ROW_STALE_TIME_MS,
    enabled,
    // Updated recommendation inputs can keep their previous results while refreshing.
    placeholderData: enabled ? keepPreviousData : undefined,
  });

  const retryBanner = (
    <RetryBanner
      className='w-full max-w-xl'
      message={data.length > 0 ? "Couldn't refresh this row." : "Couldn't load this row."}
      isRetrying={isFetching}
      onRetry={() => void refetch()}
    />
  );

  const manageAddonsLink = (
    <Link
      to='/settings?section=addons'
      className='rounded-xs text-zinc-200 underline underline-offset-4 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40'
    >
      Manage addons
    </Link>
  );

  let notice: ReactNode;
  if (!enabled && data.length === 0) {
    if (!primary) return null;
    notice = <p>Reconnect to browse this catalog.</p>;
  } else if (error && data.length === 0 && !isNoCapableAddonError(error)) {
    notice = retryBanner;
  } else if (data.length === 0 && (error || !isLoading)) {
    if (!primary) return null;
    notice = (
      <>
        <p>
          {error
            ? getErrorMessage(error)
            : 'No titles available. Check your catalog addons or try again later.'}
        </p>
        {manageAddonsLink}
      </>
    );
  } else if (!isLoading && data.length < minItems) {
    return null;
  }

  return (
    <HorizontalMediaRail
      icon={icon}
      title={titleHref ? <RailTitleLink to={titleHref} title={title} /> : title}
      // Scroll memory keyed by the query — stable across remounts.
      railId={`media-row:${queryKey.join(':')}`}
      items={data}
      isLoading={isLoading}
      isPlaceholderData={isPlaceholderData}
      notice={notice}
      getItemKey={mediaCardRailKey}
      renderItem={renderMediaCardRailItem}
      headerContent={error && !notice && <div className='mt-3'>{retryBanner}</div>}
      viewportClassName={cn(
        'transition-opacity duration-200 motion-reduce:transition-none',
        isPlaceholderData && 'opacity-60 delay-150',
      )}
    />
  );
}
