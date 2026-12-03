import {
  keepPreviousData,
  useInfiniteQuery,
  useQuery,
  useQueryClient,
} from '@tanstack/react-query';
import {
  Check,
  ChevronRight,
  ChevronsUpDown,
  Clock3,
  Compass,
  Flame,
  History as HistoryIcon,
  Puzzle,
  Search as SearchIcon,
  SearchX,
  Sparkles,
  WifiOff,
  X,
} from 'lucide-react';
import {
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { Link, NavigationType, useNavigationType } from 'react-router';
import { CompactFloatingBar } from '@/components/compact-floating-bar';
import { GenreIcon } from '@/components/genre-icon';
import { PageCard } from '@/components/page-section';
import { PosterThumb } from '@/components/poster-thumb';
import { StatePanel } from '@/components/state-panel';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import {
  MEDIA_CARD_GRID_CLASS_NAME,
  MediaCard,
  MediaCardSkeleton,
  mediaCardRailKey,
} from '@/components/media-card';
import { Input } from '@/components/ui/input';
import { IndeterminateBar, Skeleton } from '@/components/ui/skeleton';
import { SegmentPill } from '@/components/ui/segmented-control';
import { WindowVirtualizedGrid } from '@/components/window-virtualized-grid';
import { ScrollToTop } from '@/components/scroll-to-top';
import { useRecentSearches } from '@/hooks/use-app-ui-preferences';
import { useFindShortcut } from '@/hooks/use-browse-hotkeys';
import { useDocumentTitle } from '@/hooks/use-document-title';
import { useLocalDay } from '@/hooks/use-local-day';
import { useOnlineStatus } from '@/hooks/use-online-status';
import { useScrolledPastTitlebar } from '@/hooks/use-scroll-edge-indicators';
import { useSearchPageState } from '@/hooks/use-search-page-state';
import { api, getErrorMessage, isNoCapableAddonError, type MediaItem } from '@/lib/api';
import { foldAsciiCase } from '@/lib/api-cache';
import { isAppLinkText, openAppLinkText } from '@/lib/app-links';
import { prefetchDetailsOnOpen } from '@/lib/details-prefetch';
import { handleRovingGroupKeyDown, isPlainKeyEvent, whenRowMounted } from '@/lib/dom';
import { currentPathWithSearch, navigateApp, navigateBack } from '@/lib/navigation';
import { buildDetailsRoute } from '@/lib/player-navigation';
import { ADDON_CONFIGS_STALE_TIME_MS, BROWSE_GENRES_QUERY_KEY } from '@/lib/query-invalidation';
import { prefetchSearchCatalog, searchCatalogQueryOptions } from '@/lib/search-catalog';
import { MAX_SEARCH_GENRES, type SearchFeed, type SearchMediaType } from '@/lib/search-page-state';
import {
  cn,
  mediaTypeLabel,
  PAGE_NOTICE_CLASS,
  pluralize,
  queryNeedsRetry,
  scrollBehavior,
  SIDEBAR_PAGE_COLUMN_INSETS,
  TITLE_ICON_CLASS,
} from '@/lib/utils';

// Scroll margins keep keyboard-focused cards clear of the fixed compact header.
const SEARCH_RESULT_ITEM_CLASS_NAME = 'min-w-0 scroll-mt-24 scroll-mb-4';

const SEARCH_TYPE_OPTIONS: ReadonlyArray<{ id: SearchMediaType; label: string }> = [
  { id: 'all', label: 'All' },
  { id: 'movie', label: 'Movies' },
  { id: 'series', label: 'Series' },
  { id: 'anime', label: 'Anime' },
];

const SEARCH_FEED_OPTIONS: ReadonlyArray<{
  id: SearchFeed;
  label: string;
  icon: typeof Flame;
  tint: string;
}> = [
  { id: 'popular', label: 'Trending', icon: Flame, tint: 'text-[#f59e42]' },
  { id: 'featured', label: 'Featured', icon: Sparkles, tint: 'text-[#f5cf54]' },
  { id: 'new', label: 'New', icon: Clock3, tint: 'text-[#5ec4ff]' },
];

const SEARCH_SKELETON_COUNT = 21;
const SEARCH_SKELETON_KEYS = Array.from(
  { length: SEARCH_SKELETON_COUNT },
  (_, index) => `search-skeleton-${index}`,
);
const renderSearchResult = (item: MediaItem, index: number) => (
  <div data-search-result-index={index} className={SEARCH_RESULT_ITEM_CLASS_NAME}>
    <MediaCard item={item} showLibraryMark />
  </div>
);
const SEARCH_PILL_BUTTON_CLASS =
  'h-9 rounded-md border border-white/[0.08] bg-white/[0.04] px-3.5 text-[13px] font-medium text-zinc-300 transition-colors duration-150 motion-reduce:transition-none hover:enabled:not-aria-disabled:bg-white/[0.08] hover:enabled:not-aria-disabled:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/25 aria-disabled:cursor-default aria-disabled:opacity-50';
const SEARCH_FACET_BUTTON_CLASS =
  'nav-switch-item group flex h-10 shrink-0 items-center justify-between gap-2.5 rounded-md border px-3 text-[13.5px] font-medium transition-[color,background-color,border-color] duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/25 motion-reduce:transition-none';
const FACET_ICON_CLASS = 'size-4 shrink-0';
const SEARCH_PANEL_CLASS =
  'absolute inset-x-0 top-full z-30 mt-1.5 overflow-hidden rounded-md border border-white/[0.09] bg-[#09090b] shadow-[0_16px_40px_-8px_rgb(0_0_0/0.9)] animate-surface-in motion-reduce:animate-none';
const SEARCH_PANEL_ROW_CLASS =
  'flex h-9 items-center rounded-sm text-zinc-200 transition-colors duration-100 hover:bg-white/[0.07] hover:text-white focus-visible:bg-white/[0.08] focus-visible:text-white focus-visible:outline-none';
const SEARCH_SUGGESTION_LIMIT = 5;
// Mouse picks keep focus in the field so the panel stays put and typing continues.
const keepSearchInputFocus = (event: ReactMouseEvent) => event.preventDefault();
const SEARCH_FACET_IDLE_CLASS =
  'border-white/[0.09] bg-[#0c0c0f] text-zinc-300 hover:border-white/[0.16] hover:bg-[#121216] hover:text-zinc-100 data-[state=open]:border-white/[0.22] data-[state=open]:bg-[#131317] data-[state=open]:text-white';
const SEARCH_FACET_ACTIVE_CLASS =
  'border-white/[0.2] bg-[#131317] text-white hover:border-white/[0.28] hover:bg-[#18181e] data-[state=open]:border-white/[0.28] data-[state=open]:bg-[#18181e]';

function SearchPanel({
  action,
  description,
  icon,
  role,
  title,
  titleRole,
}: {
  action?: ReactNode;
  description?: ReactNode;
  icon?: ReactNode;
  role?: string;
  title: ReactNode;
  titleRole?: string;
}) {
  return (
    <PageCard role={role} className='mx-auto mt-10 max-w-md px-8 py-12'>
      <StatePanel
        role='presentation'
        icon={icon}
        title={title}
        titleRole={titleRole}
        description={description}
        action={action}
      />
    </PageCard>
  );
}

interface SearchResultsProps {
  activeGenres: readonly string[];
  errorObj: unknown;
  fetchNextPage: () => Promise<unknown>;
  hasActiveFilters: boolean;
  hasNextPage: boolean;
  isError: boolean;
  isFetchNextPageError: boolean;
  isFetching: boolean;
  isFetchingNextPage: boolean;
  isOnline: boolean;
  isPlaceholderData: boolean;
  isRefining: boolean;
  isRetryingInitialLoad: boolean;
  onResetFilters: () => void;
  onClearSearch: () => void;
  refetch: () => Promise<unknown>;
  results: MediaItem[];
  partial: boolean;
  showSkeleton: boolean;
  trimmedDebouncedQuery: string;
}

function SearchResults({
  activeGenres,
  errorObj,
  fetchNextPage,
  hasActiveFilters,
  hasNextPage,
  isError,
  isFetchNextPageError,
  isFetching,
  isFetchingNextPage,
  isOnline,
  isPlaceholderData,
  isRefining,
  isRetryingInitialLoad,
  onResetFilters,
  onClearSearch,
  refetch,
  results,
  partial,
  showSkeleton,
  trimmedDebouncedQuery,
}: SearchResultsProps) {
  // Sentinel observer; view-state deps re-attach it after offline/error/loading remounts.
  const loadMoreRef = useRef<HTMLDivElement>(null);
  const [pagingFocused, setPagingFocused] = useState(false);
  const isPending = isFetching || isRefining;
  const canLoadMoreOrRetry = hasNextPage || isError || partial;
  const showPaging = canLoadMoreOrRetry || isFetchingNextPage || pagingFocused;
  const retryMissingLabel = isFetching ? 'Retrying…' : 'Retry missing results';
  const completionMessage = partial
    ? "Some sources didn't respond — results may be incomplete"
    : `All ${pluralize(results.length, 'title')} loaded`;
  useEffect(() => {
    const sentinel = loadMoreRef.current;
    // `isError` must gate observation: a failed next-page leaves the sentinel
    // in view and re-observing would refire `fetchNextPage` in a loop.
    if (!sentinel || !isOnline || !hasNextPage || isError || isFetching || isRefining) {
      return;
    }
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries[0]?.isIntersecting) {
          void fetchNextPage();
        }
      },
      { rootMargin: '600px' },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [fetchNextPage, hasNextPage, isError, isFetching, isOnline, isRefining, showSkeleton]);

  const loadMoreOrRetry = () => {
    if (!isPending && canLoadMoreOrRetry) {
      void ((isError && !isFetchNextPageError) || (!hasNextPage && partial)
        ? refetch()
        : fetchNextPage());
    }
  };

  if (!isOnline && results.length === 0) {
    return (
      <SearchPanel
        icon={<WifiOff aria-hidden='true' className='h-5 w-5 text-zinc-400' />}
        title="You're offline"
        description='Connect to the internet to browse and search.'
      />
    );
  }

  if (results.length === 0 && hasNextPage && !isPlaceholderData && !showSkeleton) {
    return (
      <SearchPanel
        title={isError ? 'Failed to load content' : 'No matching titles yet'}
        description={
          isError
            ? getErrorMessage(errorObj)
            : 'No matches in the pages searched so far. Load more to keep looking.'
        }
        titleRole={isError ? 'alert' : 'status'}
        action={
          <button
            type='button'
            aria-disabled={isPending || undefined}
            aria-busy={isFetching || undefined}
            onClick={loadMoreOrRetry}
            className={cn(SEARCH_PILL_BUTTON_CLASS, 'mt-1 inline-flex items-center gap-2')}
          >
            {isFetching ? 'Loading more titles…' : isError ? 'Retry' : 'Load more'}
          </button>
        }
      />
    );
  }

  if (showSkeleton) {
    return (
      <>
        <span role='status' className='sr-only'>
          Loading results
        </span>
        <div aria-hidden='true' className={MEDIA_CARD_GRID_CLASS_NAME}>
          {SEARCH_SKELETON_KEYS.map((key) => (
            <div key={key} className={SEARCH_RESULT_ITEM_CLASS_NAME}>
              <MediaCardSkeleton />
            </div>
          ))}
        </div>
      </>
    );
  }

  // A failed next-page keeps the loaded grid; the full panel is only for a
  // query that produced nothing.
  if ((isError || isRetryingInitialLoad) && results.length === 0) {
    return (
      <SearchPanel
        role={isRetryingInitialLoad ? 'status' : 'alert'}
        title={isRetryingInitialLoad ? 'Loading content…' : 'Failed to load content'}
        description={isRetryingInitialLoad ? undefined : getErrorMessage(errorObj)}
        action={
          isNoCapableAddonError(errorObj) ? (
            <Link
              to='/settings?section=addons'
              className={cn(SEARCH_PILL_BUTTON_CLASS, 'mt-1 inline-flex items-center gap-2')}
            >
              Manage addons
            </Link>
          ) : (
            <button
              type='button'
              // Keep the recovery button mounted and focusable while it retries.
              aria-disabled={isPending || undefined}
              aria-busy={isFetching || undefined}
              onClick={() => {
                if (!isPending) void refetch();
              }}
              className={cn(SEARCH_PILL_BUTTON_CLASS, 'mt-1 inline-flex items-center gap-2')}
            >
              {isRetryingInitialLoad ? 'Retrying…' : 'Retry'}
            </button>
          )
        }
      />
    );
  }

  if (results.length === 0) {
    return (
      <SearchPanel
        icon={<SearchX aria-hidden='true' className='h-6 w-6 text-zinc-500' />}
        title={
          trimmedDebouncedQuery
            ? `No results for \u201c${trimmedDebouncedQuery}\u201d`
            : activeGenres.length === 1
              ? `No ${activeGenres[0]} titles found`
              : activeGenres.length
                ? 'No titles found for the selected genres'
                : 'No content available'
        }
        titleRole='status'
        description={
          partial
            ? completionMessage
            : trimmedDebouncedQuery
              ? 'Try a shorter title, check the spelling, or include the release year.'
              : activeGenres.length
                ? 'Try another genre or feed.'
                : 'Try changing the category.'
        }
        action={
          (hasActiveFilters || trimmedDebouncedQuery || partial) && (
            <div className='mt-1 flex flex-wrap justify-center gap-2'>
              {partial && isOnline && (
                <button
                  type='button'
                  aria-disabled={isPending || undefined}
                  aria-busy={isFetching || undefined}
                  onClick={loadMoreOrRetry}
                  className={SEARCH_PILL_BUTTON_CLASS}
                >
                  {retryMissingLabel}
                </button>
              )}
              {hasActiveFilters && (
                <button type='button' onClick={onResetFilters} className={SEARCH_PILL_BUTTON_CLASS}>
                  Reset filters
                </button>
              )}
              {trimmedDebouncedQuery && (
                <button type='button' onClick={onClearSearch} className={SEARCH_PILL_BUTTON_CLASS}>
                  Browse titles
                </button>
              )}
            </div>
          )
        }
      />
    );
  }

  return (
    // Old results also stand in during the debounce/composition interval,
    // before keepPreviousData takes over. Background refreshes stay full-opacity.
    <div
      aria-busy={(isOnline && isPending) || undefined}
      className={cn(
        'transition-opacity duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none',
        isRefining && 'opacity-60 delay-200',
      )}
    >
      {!isOnline && (
        <div role='status' className={cn(PAGE_NOTICE_CLASS, 'mb-5')}>
          <WifiOff aria-hidden='true' className='h-4 w-4 shrink-0 text-zinc-500' />
          You&apos;re offline. Showing cached titles until you reconnect.
        </div>
      )}
      <div className='animate-in fade-in-0 slide-in-from-bottom-1 duration-300 ease-out motion-reduce:animate-none'>
        <WindowVirtualizedGrid
          items={results}
          getItemKey={mediaCardRailKey}
          renderItem={renderSearchResult}
        />
      </div>
      <div ref={loadMoreRef} aria-hidden='true' className='h-1' />
      {isOnline &&
        (showPaging ? (
          <div className='mt-5 flex min-h-16 flex-col items-center justify-center gap-2 border-t border-white/[0.06] pt-5'>
            {isError && (
              <p
                role='alert'
                className='max-w-lg text-center text-[13px] leading-relaxed text-zinc-300'
              >
                {getErrorMessage(errorObj)}
              </p>
            )}
            {partial && !hasNextPage && !isError && (
              <p className='text-center text-[13px] leading-relaxed text-zinc-400'>
                {completionMessage}
              </p>
            )}
            <button
              type='button'
              aria-disabled={isPending || !canLoadMoreOrRetry || undefined}
              aria-busy={isFetching || undefined}
              onFocus={() => setPagingFocused(true)}
              onBlur={() => setPagingFocused(false)}
              onClick={loadMoreOrRetry}
              className={cn(SEARCH_PILL_BUTTON_CLASS, 'inline-flex items-center gap-2')}
            >
              {isFetchingNextPage && (
                <span aria-hidden='true' className='h-1.5 w-1.5 rounded-full bg-(--accent-nav)' />
              )}
              <span aria-live='polite'>
                {isFetchingNextPage
                  ? 'Loading more titles'
                  : isError
                    ? 'Retry'
                    : hasNextPage
                      ? 'Load more'
                      : partial
                        ? retryMissingLabel
                        : 'All titles loaded'}
              </span>
            </button>
          </div>
        ) : (
          !isPending && (
            <p className='mt-5 border-t border-white/[0.06] pt-5 text-center text-[13px] leading-relaxed text-zinc-400'>
              {completionMessage}
            </p>
          )
        ))}
    </div>
  );
}

// Facet switches swap the whole grid; land on the first row, not mid-list.
const resetScroll = () => window.scrollTo({ top: 0 });

function FacetMenuItem({
  multiple = false,
  checked,
  children,
  disabled,
  icon,
  onSelect,
}: {
  multiple?: boolean;
  checked: boolean;
  children: ReactNode;
  disabled?: boolean;
  icon?: ReactNode;
  onSelect: () => void;
}) {
  return (
    <DropdownMenuItem
      role={multiple ? 'menuitemcheckbox' : 'menuitemradio'}
      aria-checked={checked}
      disabled={disabled}
      onSelect={(event) => {
        if (multiple) event.preventDefault();
        else if (checked) return;
        onSelect();
        resetScroll();
      }}
      className='group/item flex min-h-9 items-center gap-3 rounded-sm px-2.5 py-2 text-[14px] font-normal text-zinc-200 focus:bg-white/[0.07] focus:text-white aria-checked:text-white'
    >
      <span
        aria-hidden='true'
        className={cn(
          'flex size-4 shrink-0 items-center justify-center rounded-[4px] border transition-colors duration-100 motion-reduce:transition-none',
          checked
            ? 'border-(--accent-nav) bg-(--accent-nav) text-(--on-accent-nav)'
            : 'border-white/25 bg-transparent group-hover/item:border-white/40',
        )}
      >
        {checked && <Check className='size-3' strokeWidth={3} />}
      </span>
      <span className='min-w-0 flex-1 truncate'>{children}</span>
      {icon && (
        <span className='shrink-0 opacity-75 transition-opacity duration-100 group-hover/item:opacity-100 group-aria-checked/item:opacity-100 motion-reduce:transition-none'>
          {icon}
        </span>
      )}
    </DropdownMenuItem>
  );
}

function includesGenre(options: readonly string[], genre: string) {
  const folded = foldAsciiCase(genre);
  return options.some((option) => foldAsciiCase(option) === folded);
}

export function Search() {
  const isOnline = useOnlineStatus();
  const queryClient = useQueryClient();
  const navigationType = useNavigationType();
  useDocumentTitle('Search');
  const {
    activeFeed,
    activeGenres,
    activeType,
    clearGenres,
    flushQuery,
    handleFeedChange,
    handleTypeChange,
    hasActiveFilters,
    isComposing,
    query,
    resetFilters,
    setQuery,
    setIsComposing,
    trimmedDebouncedQuery,
    trimmedQuery,
    toggleGenre,
  } = useSearchPageState();
  // The `new` feed is the provider `year` catalog. `useLocalDay` re-keys after
  // a midnight rollover; a one-time `getFullYear()` would pin the mount day.
  const localDay = useLocalDay();
  const {
    data,
    error: errorObj,
    fetchNextPage,
    hasNextPage,
    isError,
    isFetched,
    isFetchNextPageError,
    isFetching,
    isFetchingNextPage,
    isLoading,
    isPlaceholderData,
    refetch,
  } = useInfiniteQuery({
    ...searchCatalogQueryOptions(
      {
        query: trimmedDebouncedQuery,
        type: activeType,
        feed: activeFeed,
        genres: activeGenres,
      },
      localDay.getFullYear(),
    ),
    // Keep previous facet results visible during switches; offline switches
    // must not show them as cached results.
    placeholderData: isOnline ? keepPreviousData : undefined,
    enabled: isOnline,
  });
  const pages = data?.pages;
  const results = useMemo(() => pages?.flatMap((page) => page.items) ?? [], [pages]);
  const partial = data?.pages.some((page) => page.partial) ?? false;

  // Manifest-driven union of `genre` extra options the enabled addons declare
  // for the active catalog type (Cinemeta first), computed in Rust.
  const browseGenresQuery = useQuery({
    queryKey: BROWSE_GENRES_QUERY_KEY,
    queryFn: api.getBrowseGenres,
    enabled: isOnline,
    staleTime: ADDON_CONFIGS_STALE_TIME_MS,
  });
  const { data: browseGenres } = browseGenresQuery;
  const hasGenreError = queryNeedsRetry(browseGenresQuery);
  // `all` unions the movie and series genre sets.
  const genreOptions = browseGenres?.[activeType] ?? [];
  const addonGenres = browseGenres?.addon ?? [];
  const menuGenres = [
    ...activeGenres.filter(
      (genre) =>
        !includesGenre(genreOptions, genre) &&
        !(activeType === 'all' && includesGenre(addonGenres, genre)),
    ),
    ...genreOptions,
  ];
  const genreLabel = activeGenres.join(', ');
  const genreLimitReached = activeGenres.length >= MAX_SEARCH_GENRES;
  const genresForType = (nextType: SearchMediaType) =>
    !browseGenres || nextType === activeType
      ? activeGenres
      : activeGenres.filter(
          (genre) =>
            includesGenre(browseGenres[nextType], genre) ||
            (nextType === 'all' && includesGenre(addonGenres, genre)),
        );

  const renderGenre = (genre: string, showIcon = false) => {
    const checked = includesGenre(activeGenres, genre);
    return (
      <FacetMenuItem
        key={genre}
        multiple
        checked={checked}
        disabled={genreLimitReached && !checked}
        icon={showIcon ? <GenreIcon genre={genre} /> : undefined}
        onSelect={() => toggleGenre(genre)}
      >
        {genre}
      </FacetMenuItem>
    );
  };

  const selectType = (nextType: SearchMediaType) => {
    handleTypeChange(nextType, genresForType(nextType));
    // A no-op re-click changes nothing — don't bounce the scroll position.
    if (nextType !== activeType) resetScroll();
  };

  const isTyping = isComposing || trimmedQuery !== trimmedDebouncedQuery;
  // Hover/focus intent warms the next tab's catalog so the switch lands fast.
  const prefetchType = (nextType: SearchMediaType) => {
    if (!isOnline || isTyping || nextType === activeType) return;
    // Filtered text search reserves metadata verification for an explicit selection.
    if (trimmedDebouncedQuery && (genreLabel || nextType === 'anime')) return;
    void prefetchSearchCatalog(queryClient, {
      query: trimmedDebouncedQuery,
      type: nextType,
      feed: activeFeed,
      genres: genresForType(nextType),
    });
  };

  const searchInputRef = useRef<HTMLInputElement>(null);
  useFindShortcut(() => searchInputRef.current);
  const [autoFocusSearch] = useState(
    () => navigationType !== NavigationType.Pop || (!trimmedQuery && results.length === 0),
  );
  useEffect(() => {
    const input = searchInputRef.current;
    if (autoFocusSearch && input?.value) input.select();
  }, [autoFocusSearch]);
  const handleClearSearch = () => {
    setQuery('');
    setActiveSuggestion(null);
    searchInputRef.current?.focus({ preventScroll: true });
    resetScroll();
  };

  const { recentSearches, recordRecentSearch, removeRecentSearch, clearRecentSearches } =
    useRecentSearches();
  const [searchFieldFocused, setSearchFieldFocused] = useState(false);
  // Landing autofocus shouldn't drop the panel over the grid; the first click or key opens it.
  const [searchPanelDismissed, setSearchPanelDismissed] = useState(autoFocusSearch);
  const [activeSuggestion, setActiveSuggestion] = useState<string | null>(null);
  const showRecentSearches =
    searchFieldFocused && !searchPanelDismissed && !query && recentSearches.length > 0;
  const canSuggest =
    searchFieldFocused &&
    isOnline &&
    !isComposing &&
    !!trimmedDebouncedQuery &&
    (!isTyping || foldAsciiCase(trimmedQuery) === foldAsciiCase(trimmedDebouncedQuery));
  const suggestions =
    canSuggest && !isPlaceholderData ? results.slice(0, SEARCH_SUGGESTION_LIMIT) : [];
  const showSuggestions = !searchPanelDismissed && suggestions.length > 0;
  const activeSuggestionIndex =
    showSuggestions && activeSuggestion !== null
      ? suggestions.findIndex((item) => mediaCardRailKey(item) === activeSuggestion)
      : -1;
  const activeSuggestionId =
    activeSuggestionIndex >= 0 ? `search-suggestion-${activeSuggestionIndex}` : undefined;
  useEffect(() => {
    if (activeSuggestionId)
      document.getElementById(activeSuggestionId)?.scrollIntoView({ block: 'nearest' });
  }, [activeSuggestionId]);
  const recentListRef = useRef<HTMLUListElement>(null);
  const dismissRecentOnEscape = (event: ReactKeyboardEvent) => {
    if (event.key !== 'Escape' || !isPlainKeyEvent(event)) return;
    event.preventDefault();
    event.stopPropagation();
    setSearchPanelDismissed(true);
    searchInputRef.current?.focus({ preventScroll: true });
  };
  const focusRecentEntry = (index: number) => {
    const entries =
      recentListRef.current?.querySelectorAll<HTMLButtonElement>('[data-recent-entry]');
    if (!entries?.length) return;
    if (index < 0) searchInputRef.current?.focus({ preventScroll: true });
    else {
      const entry = entries[Math.min(index, entries.length - 1)];
      entry?.focus({ preventScroll: true });
      entry?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    }
  };
  // Only committed intent is remembered: Enter, opening a result, or a recent pick.
  const recordQuery = () => {
    if (trimmedQuery && !isComposing) recordRecentSearch(trimmedQuery);
  };
  const openSuggestion = (item: MediaItem) => {
    recordQuery();
    prefetchDetailsOnOpen(queryClient, { mediaId: item.id, mediaType: item.type });
    navigateApp(buildDetailsRoute(item.type, item.id), {
      state: { from: currentPathWithSearch(), previewItem: item },
    });
  };
  const selectRecentSearch = (entry: string) => {
    setQuery(entry);
    recordRecentSearch(entry);
    searchInputRef.current?.focus({ preventScroll: true });
    resetScroll();
  };
  const removeRecentEntry = (entry: string) => {
    searchInputRef.current?.focus({ preventScroll: true });
    void removeRecentSearch(entry).catch(() => undefined);
  };

  const handleResetFilters = () => {
    if (!hasActiveFilters) return;
    resetFilters();
    searchInputRef.current?.focus({ preventScroll: true });
    resetScroll();
  };

  const isBrowsing = !trimmedQuery;
  const HeadingIcon = isBrowsing ? Compass : SearchIcon;
  const isRefining = isTyping || isPlaceholderData;
  const isRetryingInitialLoad = isFetched && isLoading;
  const showSkeleton = (isLoading || isRefining) && !isRetryingInitialLoad && results.length === 0;
  const isUpdating = isOnline && isFetching && !isFetchingNextPage;
  const [updatingRevealed, setUpdatingRevealed] = useState(false);
  useEffect(() => {
    if (!isUpdating) {
      setUpdatingRevealed(false);
      return;
    }
    const timer = window.setTimeout(() => setUpdatingRevealed(true), 150);
    return () => window.clearTimeout(timer);
  }, [isUpdating]);
  const showUpdating = isUpdating && updatingRevealed;
  const showSuggestionProgress =
    canSuggest && !searchPanelDismissed && !showSuggestions && showUpdating;
  const activeFeedOption =
    SEARCH_FEED_OPTIONS.find((option) => option.id === activeFeed) ?? SEARCH_FEED_OPTIONS[0]!;
  const activeFeedLabel = activeFeedOption.label;
  const resultCountLabel = `${results.length}${hasNextPage ? '+' : ''} ${isBrowsing ? 'title' : 'result'}${results.length === 1 && !hasNextPage ? '' : 's'}`;

  const resultsRef = useRef<HTMLDivElement>(null);
  const focusFirstResult = () => {
    if (isRefining || showSkeleton || results.length === 0) return;
    resetScroll();
    whenRowMounted(
      () => resultsRef.current,
      '[data-search-result-index="0"] [data-media-card-poster]',
      (element) => element.focus({ preventScroll: true }),
    );
  };

  const moveResultFocus = (event: ReactKeyboardEvent) => {
    if (
      !isPlainKeyEvent(event) ||
      !event.key.startsWith('Arrow') ||
      !(event.target instanceof HTMLElement) ||
      !event.target.matches('[data-media-card-poster]')
    )
      return;
    const cell = event.target.closest<HTMLElement>('[data-search-result-index]');
    const row = cell?.parentElement;
    if (!cell || !row) return;
    const index = Number(cell.dataset.searchResultIndex);
    const columns = getComputedStyle(row).gridTemplateColumns.split(' ').length;
    if (event.key === 'ArrowUp' && index < columns) {
      event.preventDefault();
      searchInputRef.current?.focus({ preventScroll: true });
      resetScroll();
      return;
    }
    const lastIndex = results.length - 1;
    const target =
      event.key === 'ArrowLeft'
        ? index - 1
        : event.key === 'ArrowRight'
          ? index + 1
          : event.key === 'ArrowUp'
            ? index - columns
            : Math.floor(index / columns) < Math.floor(lastIndex / columns)
              ? Math.min(index + columns, lastIndex)
              : -1;
    const targetCell =
      target >= 0 && target <= lastIndex
        ? resultsRef.current?.querySelector<HTMLElement>(`[data-search-result-index="${target}"]`)
        : null;
    const poster = targetCell?.querySelector<HTMLElement>('[data-media-card-poster]');
    if (!targetCell || !poster) return;
    event.preventDefault();
    poster.focus({ preventScroll: true });
    targetCell.scrollIntoView({ block: 'nearest' });
  };

  const headerEndRef = useRef<HTMLDivElement>(null);
  const compactHeaderRef = useRef<HTMLDivElement>(null);
  const headerPassed = useScrolledPastTitlebar(headerEndRef, compactHeaderRef, searchInputRef);

  const showCompactHeader =
    headerPassed && (!!trimmedQuery || hasActiveFilters || results.length > 0);
  const compactFilters = [
    {
      id: 'type',
      label:
        activeType !== 'all'
          ? SEARCH_TYPE_OPTIONS.find((option) => option.id === activeType)?.label
          : undefined,
    },
    { id: 'genre', label: genreLabel },
    { id: 'feed', label: isBrowsing ? activeFeedLabel : undefined },
  ];
  const returnToSearch = () => {
    searchInputRef.current?.focus({ preventScroll: true });
    window.scrollTo({ top: 0, behavior: scrollBehavior() });
  };

  return (
    <div className='page-enter'>
      <div className={`mx-auto w-full max-w-[1800px] ${SIDEBAR_PAGE_COLUMN_INSETS} pb-16 pt-8`}>
        <div className='relative mx-auto w-full max-w-4xl'>
          <div className='mb-5 flex min-h-8 items-center justify-between gap-3'>
            <div className='flex min-w-0 items-center gap-3'>
              <HeadingIcon
                aria-hidden='true'
                className={cn(
                  TITLE_ICON_CLASS,
                  'size-5.5',
                  isBrowsing && !headerPassed && 'discover-compass-sway',
                )}
                strokeWidth={2}
              />
              <h1 className='page-heading-sheen min-w-0 text-[24px] font-semibold leading-[1.15] tracking-[-0.03em]'>
                {isBrowsing ? 'Discover' : 'Search'}
              </h1>
            </div>
            {/* Screen-reader status without cluttering the header. */}
            <output
              aria-live={isRefining || isUpdating || isFetchingNextPage ? 'off' : 'polite'}
              aria-atomic='true'
              className='sr-only'
            >
              {results.length > 0 ? (isRefining ? 'Updating…' : resultCountLabel) : null}
            </output>
          </div>

          <div
            className='relative w-full'
            onFocus={() => setSearchFieldFocused(true)}
            onBlur={(event) => {
              if (
                !(
                  event.relatedTarget instanceof Node &&
                  event.currentTarget.contains(event.relatedTarget)
                )
              ) {
                setSearchFieldFocused(false);
                setActiveSuggestion(null);
              }
            }}
          >
            {/* eslint-disable jsx-a11y/no-autofocus -- the field is this
                page's purpose; focusing it on land is the intended UX. */}
            <Input
              type='text'
              autoFocus={autoFocusSearch}
              autoComplete='off'
              autoCorrect='off'
              spellCheck={false}
              enterKeyHint='search'
              placeholder='Search movies, shows, anime...'
              aria-label='Search movies, shows, and anime'
              role='combobox'
              aria-autocomplete='list'
              aria-expanded={showSuggestions}
              aria-controls={showSuggestions ? 'search-suggestions' : undefined}
              aria-activedescendant={activeSuggestionId}
              aria-busy={(showUpdating && !!trimmedQuery) || undefined}
              aria-describedby='search-keyboard-hint'
              data-search-input
              ref={searchInputRef}
              className='peer h-11 w-full rounded-md border-white/[0.09] bg-[#0c0c0f] pl-11 pr-20 text-[15px] text-zinc-100 shadow-none transition-[background-color,border-color,box-shadow] duration-150 placeholder:text-zinc-500 hover:border-white/[0.15] hover:bg-[#101014] focus-visible:border-white/[0.24] focus-visible:bg-[#111115] focus-visible:shadow-[0_0_0_1px_rgb(255_255_255/0.06)] focus-visible:ring-0 motion-reduce:transition-none md:text-[15px]'
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                setSearchPanelDismissed(false);
                setActiveSuggestion(null);
              }}
              onPaste={(event) => {
                const pasted = event.clipboardData.getData('text');
                if (!isAppLinkText(pasted)) return;
                event.preventDefault();
                void openAppLinkText(pasted);
              }}
              onPointerDown={() => setSearchPanelDismissed(false)}
              onCompositionStart={() => setIsComposing(true)}
              onCompositionEnd={(event) => {
                setQuery(event.currentTarget.value);
                setIsComposing(false);
                setSearchPanelDismissed(false);
                setActiveSuggestion(null);
              }}
              onKeyDown={(event) => {
                if (
                  event.defaultPrevented ||
                  event.nativeEvent.isComposing ||
                  isComposing ||
                  event.ctrlKey ||
                  event.altKey ||
                  event.metaKey ||
                  (event.shiftKey && event.key.startsWith('Arrow'))
                )
                  return;
                if (
                  suggestions.length > 0 &&
                  (event.key === 'ArrowDown' || event.key === 'ArrowUp')
                ) {
                  event.preventDefault();
                  setSearchPanelDismissed(false);
                  const last = suggestions.length - 1;
                  const next =
                    event.key === 'ArrowDown'
                      ? Math.min(activeSuggestionIndex + 1, last)
                      : activeSuggestionIndex < 0
                        ? last
                        : activeSuggestionIndex - 1;
                  const item = suggestions[next];
                  setActiveSuggestion(item ? mediaCardRailKey(item) : null);
                  return;
                }
                if (
                  (event.key === 'ArrowDown' || event.key === 'ArrowUp') &&
                  !query &&
                  recentSearches.length > 0
                ) {
                  event.preventDefault();
                  setSearchPanelDismissed(false);
                  const target = event.key === 'ArrowDown' ? 0 : recentSearches.length - 1;
                  requestAnimationFrame(() => focusRecentEntry(target));
                  return;
                }
                if (event.key === 'Enter' || event.key === 'ArrowDown') {
                  event.preventDefault();
                  if (event.repeat) return;
                  if (event.key === 'Enter' && isAppLinkText(query)) {
                    // Links never reach catalog search: addon links can carry API keys.
                    setQuery('');
                    void openAppLinkText(query);
                    return;
                  }
                  if (event.key === 'Enter') {
                    const suggestion =
                      activeSuggestionIndex >= 0 && suggestions[activeSuggestionIndex];
                    if (suggestion) {
                      openSuggestion(suggestion);
                      return;
                    }
                    setSearchPanelDismissed(true);
                    flushQuery();
                    recordQuery();
                    resetScroll();
                  }
                  focusFirstResult();
                  return;
                }
                // Progressive dismissal: Esc clears text, then becomes back.
                if (event.key !== 'Escape') return;
                event.preventDefault();
                event.stopPropagation();
                if (event.repeat) return;
                if (showSuggestions || showSuggestionProgress || showRecentSearches) {
                  setSearchPanelDismissed(true);
                  setActiveSuggestion(null);
                } else if (query) {
                  handleClearSearch();
                } else {
                  navigateBack();
                }
              }}
            />
            {/* eslint-enable jsx-a11y/no-autofocus */}
            <SearchIcon className='pointer-events-none absolute left-4 top-1/2 h-[18px] w-[18px] -translate-y-1/2 text-zinc-500 transition-colors duration-150 peer-focus-visible:text-zinc-200 motion-reduce:transition-none' />
            {!query && (
              <kbd
                aria-hidden='true'
                className='pointer-events-none absolute right-3.5 top-1/2 hidden h-6 min-w-6 -translate-y-1/2 items-center justify-center rounded border border-white/[0.1] bg-white/[0.04] px-1.5 font-mono text-[12px] leading-none text-zinc-500 peer-focus:hidden sm:flex'
              >
                /
              </kbd>
            )}
            {showUpdating && (
              <div
                aria-hidden='true'
                className='pointer-events-none absolute inset-x-3 bottom-0 h-px overflow-hidden'
              >
                <IndeterminateBar className='bg-(--accent-nav)' />
              </div>
            )}
            <div className='absolute right-3 top-1/2 flex -translate-y-1/2 items-center gap-1.5'>
              {query ? (
                <button
                  type='button'
                  aria-label='Clear search'
                  className='flex h-8 w-8 items-center justify-center rounded-md text-zinc-400 transition-colors duration-150 hover:bg-white/[0.08] hover:text-zinc-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/25'
                  onClick={handleClearSearch}
                >
                  <X className='h-3.5 w-3.5' />
                </button>
              ) : null}
            </div>
            {(showSuggestions || showSuggestionProgress) && (
              <div className={cn(SEARCH_PANEL_CLASS, 'max-w-[30rem]')}>
                <div
                  aria-hidden='true'
                  className='flex h-8 items-center justify-between border-b border-white/[0.07] px-3.5 text-xs font-medium text-zinc-400'
                >
                  <span>Top matches</span>
                  {showSuggestions && <span className='text-zinc-500'>↑ ↓</span>}
                </div>
                {showSuggestionProgress ? (
                  <p role='status' className='px-3.5 py-2.5 text-[13px] text-zinc-400'>
                    Finding matches…
                  </p>
                ) : (
                  <div
                    id='search-suggestions'
                    role='listbox'
                    aria-label='Top matches'
                    className='max-h-[min(318px,44vh)] overflow-y-auto overscroll-contain p-1 scrollbar-hide'
                  >
                    {suggestions.map((item, index) => (
                      <button
                        key={mediaCardRailKey(item)}
                        id={`search-suggestion-${index}`}
                        type='button'
                        role='option'
                        aria-selected={index === activeSuggestionIndex}
                        tabIndex={-1}
                        onMouseDown={keepSearchInputFocus}
                        onClick={() => openSuggestion(item)}
                        className={cn(
                          SEARCH_PANEL_ROW_CLASS,
                          'group/match relative h-[62px] w-full cursor-pointer gap-3 px-2.5 text-left aria-selected:bg-white/[0.08] aria-selected:before:absolute aria-selected:before:inset-y-4 aria-selected:before:left-0 aria-selected:before:w-0.5 aria-selected:before:rounded-full aria-selected:before:bg-(--accent-nav)',
                        )}
                      >
                        <PosterThumb
                          poster={item.poster}
                          mediaType={item.type}
                          className='h-[54px] w-9 rounded-sm'
                        />
                        <span className='min-w-0 flex-1'>
                          <span
                            dir='auto'
                            className='line-clamp-2 text-sm leading-[17px] font-medium break-words text-zinc-100'
                          >
                            {item.title}
                          </span>
                          <span className='mt-0.5 block truncate text-xs leading-4 text-zinc-300/85'>
                            {mediaTypeLabel(item.type)}
                            {item.displayYear ? ` · ${item.displayYear}` : ''}
                          </span>
                        </span>
                        <span aria-hidden='true' className='flex w-11 shrink-0 justify-end'>
                          {index === activeSuggestionIndex ? (
                            <kbd className='rounded border border-white/10 bg-white/[0.06] px-1.5 py-0.5 font-mono text-[11px] leading-none text-zinc-300'>
                              Enter
                            </kbd>
                          ) : (
                            <ChevronRight className='size-4 text-zinc-300 opacity-0 transition-opacity duration-100 group-hover/match:opacity-100 motion-reduce:transition-none' />
                          )}
                        </span>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            )}
            {showRecentSearches && (
              <section
                data-key-capture
                aria-label='Recent searches'
                className={cn(SEARCH_PANEL_CLASS, 'max-w-sm')}
              >
                <div className='flex h-8 items-center justify-between border-b border-white/[0.07] px-3.5'>
                  <h2 className='text-xs font-medium text-zinc-400'>Recent searches</h2>
                  <button
                    type='button'
                    aria-label='Clear recent searches'
                    onMouseDown={keepSearchInputFocus}
                    onKeyDown={dismissRecentOnEscape}
                    onClick={() => {
                      void clearRecentSearches();
                      searchInputRef.current?.focus({ preventScroll: true });
                    }}
                    className='-mr-1 rounded-sm px-1.5 py-0.5 text-xs font-medium text-zinc-400 transition-colors duration-100 hover:bg-white/[0.07] hover:text-zinc-200 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/25 motion-reduce:transition-none'
                  >
                    Clear
                  </button>
                </div>
                <ul
                  ref={recentListRef}
                  className='max-h-[min(232px,38vh)] overflow-y-auto overscroll-contain scrollbar-hide p-1'
                >
                  {recentSearches.map((entry, index) => (
                    <li
                      key={entry}
                      className='group/recent flex items-center gap-0.5 rounded-sm hover:bg-white/[0.05] focus-within:bg-white/[0.05]'
                    >
                      <button
                        type='button'
                        onMouseDown={keepSearchInputFocus}
                        data-recent-entry
                        onClick={() => selectRecentSearch(entry)}
                        onContextMenu={(event) => {
                          event.preventDefault();
                          const pointer = event.nativeEvent;
                          if (
                            event.button === 2 &&
                            !('pointerType' in pointer && pointer.pointerType === 'touch')
                          ) {
                            removeRecentEntry(entry);
                          }
                        }}
                        onKeyDown={(event) => {
                          if (
                            event.defaultPrevented ||
                            event.nativeEvent.isComposing ||
                            event.altKey ||
                            event.ctrlKey ||
                            event.metaKey ||
                            event.shiftKey
                          )
                            return;
                          dismissRecentOnEscape(event);
                          if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
                          event.preventDefault();
                          if (event.key === 'ArrowDown' && index === recentSearches.length - 1)
                            focusFirstResult();
                          else focusRecentEntry(index + (event.key === 'ArrowDown' ? 1 : -1));
                        }}
                        className={cn(
                          SEARCH_PANEL_ROW_CLASS,
                          'h-8 min-w-0 flex-1 gap-2 px-2.5 text-left text-[13px] font-medium hover:bg-transparent focus-visible:ring-1 focus-visible:ring-white/15 focus-visible:ring-inset',
                        )}
                      >
                        <HistoryIcon
                          aria-hidden='true'
                          className='size-3.5 shrink-0 text-zinc-500 transition-colors duration-100 group-hover/recent:text-zinc-300 motion-reduce:transition-none'
                        />
                        <span className='truncate'>{entry}</span>
                      </button>
                      <button
                        type='button'
                        aria-label={`Remove ${entry} from recent searches`}
                        onMouseDown={keepSearchInputFocus}
                        onKeyDown={dismissRecentOnEscape}
                        onClick={() => removeRecentEntry(entry)}
                        className={cn(
                          SEARCH_PANEL_ROW_CLASS,
                          'mr-0.5 size-7 shrink-0 justify-center text-zinc-500 opacity-0 transition-opacity duration-100 group-hover/recent:opacity-100 group-focus-within/recent:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:opacity-100 motion-reduce:transition-none',
                        )}
                      >
                        <X aria-hidden='true' className='size-3.5' />
                      </button>
                    </li>
                  ))}
                </ul>
              </section>
            )}
          </div>
          <p id='search-keyboard-hint' className='sr-only'>
            Use the arrow keys to choose a match and Enter to open it. Enter without a selection
            searches all results. Escape dismisses suggestions.
          </p>

          <div className='mt-3 flex flex-wrap items-center justify-center gap-2 xl:grid xl:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)]'>
            <div
              role='radiogroup'
              aria-label='Content type'
              className='relative isolate grid h-10 w-full max-w-full grid-cols-4 rounded-md border border-white/[0.09] bg-[#0c0c0f] p-1 justify-self-center sm:w-auto xl:col-start-2 xl:row-start-1'
            >
              <SegmentPill
                index={SEARCH_TYPE_OPTIONS.findIndex((option) => option.id === activeType)}
                count={SEARCH_TYPE_OPTIONS.length}
                inset={4}
                className='rounded-[4px]'
              />
              {SEARCH_TYPE_OPTIONS.map((option) => (
                <button
                  key={option.id}
                  type='button'
                  role='radio'
                  aria-checked={activeType === option.id}
                  tabIndex={activeType === option.id ? 0 : -1}
                  onKeyDown={handleRovingGroupKeyDown}
                  onClick={() => selectType(option.id)}
                  onPointerEnter={() => prefetchType(option.id)}
                  onFocus={() => prefetchType(option.id)}
                  className={cn(
                    'nav-switch-item relative inline-flex h-8 min-w-0 items-center justify-center rounded-[4px] px-4 text-[13.5px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-white/25 sm:px-5',
                    activeType === option.id
                      ? 'font-semibold text-(--on-accent-nav)'
                      : 'font-medium text-zinc-400 hover:text-zinc-200',
                  )}
                >
                  {option.label}
                </button>
              ))}
            </div>

            <div className='flex min-w-0 items-center justify-self-start xl:col-start-1 xl:row-start-1'>
              <DropdownMenu modal={false}>
                <DropdownMenuTrigger asChild>
                  <button
                    type='button'
                    aria-label={
                      activeGenres.length > 1
                        ? `${activeGenres.length} genres: ${genreLabel}`
                        : undefined
                    }
                    className={cn(
                      SEARCH_FACET_BUTTON_CLASS,
                      'min-w-[160px]',
                      genreLabel ? SEARCH_FACET_ACTIVE_CLASS : SEARCH_FACET_IDLE_CLASS,
                    )}
                  >
                    <span className='flex min-w-0 items-center gap-2'>
                      <GenreIcon
                        genre={activeGenres.length === 1 ? activeGenres[0] : undefined}
                        className={cn(
                          FACET_ICON_CLASS,
                          !genreLabel &&
                            'text-zinc-500 transition-colors duration-150 group-hover:text-zinc-300 group-data-[state=open]:text-zinc-200',
                        )}
                      />
                      <span
                        className={cn(
                          'max-w-[120px] truncate',
                          !genreLabel && 'text-zinc-400 group-hover:text-zinc-200',
                        )}
                      >
                        {activeGenres.length > 1
                          ? `${activeGenres.length} genres`
                          : genreLabel || 'Genre'}
                      </span>
                    </span>
                    <ChevronsUpDown
                      aria-hidden='true'
                      className='size-3.5 shrink-0 text-zinc-500 transition-colors duration-150 group-hover:text-zinc-300 group-data-[state=open]:text-zinc-200 motion-reduce:transition-none'
                    />
                  </button>
                </DropdownMenuTrigger>
                <DropdownMenuContent
                  align='start'
                  sideOffset={6}
                  aria-label={`Genres (choose up to ${MAX_SEARCH_GENRES})`}
                  aria-labelledby={undefined}
                  className='max-h-[min(22rem,var(--radix-dropdown-menu-content-available-height))] w-56 scroll-py-1 scrollbar-hide'
                >
                  <FacetMenuItem checked={!genreLabel} onSelect={clearGenres}>
                    All genres
                  </FacetMenuItem>
                  <div aria-hidden='true' className='mx-1 my-1 h-px bg-white/[0.07]' />
                  {!isOnline && !browseGenres ? (
                    <p role='status' className='px-2.5 py-2 text-sm leading-relaxed text-zinc-400'>
                      Connect to the internet to load genres.
                    </p>
                  ) : hasGenreError ? (
                    <>
                      <p role='alert' className='px-2.5 pt-1 text-sm leading-relaxed text-zinc-300'>
                        Couldn't load genres.
                      </p>
                      <DropdownMenuItem
                        aria-disabled={browseGenresQuery.isFetching || !isOnline || undefined}
                        onSelect={(event) => {
                          event.preventDefault();
                          if (!browseGenresQuery.isFetching && isOnline) {
                            void browseGenresQuery.refetch();
                          }
                        }}
                        className='h-9 px-2.5 text-[13.5px] aria-disabled:opacity-50'
                      >
                        {browseGenresQuery.isFetching ? 'Retrying…' : 'Retry'}
                      </DropdownMenuItem>
                    </>
                  ) : browseGenresQuery.isPending && !browseGenres ? (
                    <div role='status' className='space-y-3 px-2.5 py-2'>
                      <span className='sr-only'>Loading genres</span>
                      <div aria-hidden='true' className='space-y-3'>
                        <Skeleton className='h-4 w-24 bg-white/[0.06]' />
                        <Skeleton className='h-4 w-32 bg-white/[0.06]' />
                        <Skeleton className='h-4 w-20 bg-white/[0.06]' />
                      </div>
                    </div>
                  ) : null}
                  {activeType === 'all' && addonGenres.length > 0 && (
                    <>
                      <DropdownMenuSub>
                        <DropdownMenuSubTrigger className='flex min-h-9 items-center gap-3 px-2.5 text-[14px] text-zinc-200'>
                          <Puzzle aria-hidden='true' className='size-4 shrink-0 text-zinc-400' />
                          <span>Addon genres</span>
                          <span className='ml-auto mr-1 text-[12px] leading-4 tabular-nums text-zinc-500'>
                            {addonGenres.length}
                          </span>
                        </DropdownMenuSubTrigger>
                        <DropdownMenuSubContent
                          sideOffset={6}
                          className='max-h-[min(22rem,var(--radix-dropdown-menu-content-available-height))] w-56 scroll-py-1 scrollbar-hide'
                        >
                          {addonGenres.map((genre) => renderGenre(genre))}
                        </DropdownMenuSubContent>
                      </DropdownMenuSub>
                      <div aria-hidden='true' className='mx-1 my-1 h-px bg-white/[0.07]' />
                    </>
                  )}
                  {menuGenres.map((genre) => renderGenre(genre, true))}
                </DropdownMenuContent>
              </DropdownMenu>
            </div>

            <div className='flex items-center justify-center justify-self-end lg:justify-end xl:col-start-3 xl:row-start-1'>
              <DropdownMenu modal={false}>
                {/* aria-disabled + guards, not `disabled`: native-disabled swallows
                  pointer events (tooltip would never show); Radix respects
                  defaultPrevented, so the guards keep it closed. */}
                <DropdownMenuTrigger asChild>
                  <button
                    type='button'
                    aria-label={
                      isBrowsing ? undefined : `${activeFeedLabel}: feeds apply when browsing`
                    }
                    aria-disabled={!isBrowsing || undefined}
                    onPointerDown={(event) => {
                      if (!isBrowsing) event.preventDefault();
                    }}
                    onKeyDown={(event) => {
                      if (
                        !isBrowsing &&
                        (event.key === 'Enter' ||
                          event.key === ' ' ||
                          event.key === 'ArrowDown' ||
                          event.key === 'ArrowUp')
                      ) {
                        event.preventDefault();
                      }
                    }}
                    className={cn(
                      SEARCH_FACET_BUTTON_CLASS,
                      'min-w-[144px] aria-disabled:cursor-default aria-disabled:opacity-40',
                      !isBrowsing
                        ? 'border-white/[0.07] bg-[#0c0c0f] text-zinc-500'
                        : activeFeed !== 'popular'
                          ? SEARCH_FACET_ACTIVE_CLASS
                          : SEARCH_FACET_IDLE_CLASS,
                    )}
                  >
                    <span className='flex items-center gap-2'>
                      <activeFeedOption.icon
                        aria-hidden='true'
                        className={cn(FACET_ICON_CLASS, activeFeedOption.tint)}
                      />
                      {/* Every label occupies one cell so the trigger keeps the widest width. */}
                      <span className='grid text-left'>
                        {SEARCH_FEED_OPTIONS.map((option) => (
                          <span
                            key={option.id}
                            className={cn(
                              'col-start-1 row-start-1',
                              option.id !== activeFeed && 'invisible',
                            )}
                          >
                            {option.label}
                          </span>
                        ))}
                      </span>
                    </span>
                    <ChevronsUpDown
                      aria-hidden='true'
                      className='size-3.5 shrink-0 text-zinc-500 transition-colors duration-150 group-not-aria-disabled:group-hover:text-zinc-300 group-data-[state=open]:text-zinc-200 motion-reduce:transition-none'
                    />
                  </button>
                </DropdownMenuTrigger>
                <DropdownMenuContent
                  align='end'
                  sideOffset={6}
                  className='w-48 scroll-py-1 scrollbar-hide'
                >
                  {SEARCH_FEED_OPTIONS.map((option) => (
                    <FacetMenuItem
                      key={option.id}
                      checked={activeFeed === option.id}
                      icon={
                        <option.icon
                          aria-hidden='true'
                          className={cn('size-4 shrink-0', option.tint)}
                        />
                      }
                      onSelect={() => handleFeedChange(option.id)}
                    >
                      {option.label}
                    </FacetMenuItem>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>

              {/* Smoothly slides open when any filter is active, nudging the feed control slightly left. */}
              <div
                inert={!hasActiveFilters || undefined}
                className={cn(
                  'grid transition-[grid-template-columns,opacity,margin] duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none',
                  hasActiveFilters
                    ? 'ml-1.5 grid-cols-[1fr] opacity-100'
                    : 'pointer-events-none ml-0 grid-cols-[0fr] opacity-0',
                )}
              >
                <div className='overflow-hidden'>
                  <button
                    type='button'
                    tabIndex={hasActiveFilters ? 0 : -1}
                    aria-hidden={!hasActiveFilters || undefined}
                    aria-label='Reset filters'
                    onClick={handleResetFilters}
                    className='flex h-10 w-10 items-center justify-center rounded-md border border-white/[0.09] bg-[#0c0c0f] text-zinc-400 transition-[color,background-color,border-color,transform] duration-150 hover:border-white/[0.16] hover:bg-[#121216] hover:text-zinc-100 active:scale-95 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/25 motion-reduce:transition-none motion-reduce:active:scale-100'
                  >
                    <X aria-hidden='true' className='size-4' />
                  </button>
                </div>
              </div>
            </div>
          </div>
          <div ref={headerEndRef} aria-hidden='true' className='absolute inset-x-0 bottom-0 h-px' />
        </div>

        <div
          id='search-results'
          ref={resultsRef}
          aria-busy={(isOnline && (isRefining || isFetching)) || undefined}
          className='pt-6'
          onClickCapture={(event) => {
            flushQuery();
            if (
              !isRefining &&
              event.target instanceof Element &&
              event.target.closest('[data-search-result-index]')
            )
              recordQuery();
          }}
          onKeyDownCapture={moveResultFocus}
        >
          <SearchResults
            activeGenres={activeGenres}
            errorObj={errorObj}
            fetchNextPage={() => fetchNextPage({ cancelRefetch: false })}
            hasActiveFilters={hasActiveFilters}
            hasNextPage={hasNextPage}
            isError={isError}
            isFetchNextPageError={isFetchNextPageError}
            isFetching={isFetching}
            isFetchingNextPage={isFetchingNextPage}
            isOnline={isOnline}
            isPlaceholderData={isPlaceholderData}
            isRefining={isRefining}
            isRetryingInitialLoad={isRetryingInitialLoad}
            onResetFilters={handleResetFilters}
            onClearSearch={handleClearSearch}
            refetch={() => refetch({ cancelRefetch: false })}
            results={results}
            partial={partial}
            showSkeleton={showSkeleton}
            trimmedDebouncedQuery={trimmedDebouncedQuery}
          />
        </div>
      </div>

      <CompactFloatingBar
        ref={compactHeaderRef}
        show={showCompactHeader}
        label='Search summary'
        maxWidthClass='max-w-[1800px]'
        className='mx-auto w-full max-w-4xl gap-1 rounded-lg py-1 pl-1 pr-1.5'
      >
        <button
          type='button'
          aria-label={trimmedQuery ? `Edit search: ${trimmedQuery}` : 'Search titles'}
          onClick={returnToSearch}
          className='flex h-full min-w-0 flex-1 items-center gap-2.5 rounded-md px-3 text-left text-[13px] font-medium transition-colors duration-150 hover:bg-white/[0.05] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-white/25'
        >
          <SearchIcon aria-hidden='true' className='h-4 w-4 shrink-0 text-zinc-500' />
          <span className={cn('truncate', trimmedQuery ? 'text-zinc-100' : 'text-zinc-400')}>
            {trimmedQuery || 'Search movies, shows, anime...'}
          </span>
        </button>
        <div className='flex min-w-0 max-w-[45%] items-center gap-1 overflow-x-auto scrollbar-hide'>
          {compactFilters.map(({ id, label }) =>
            label ? (
              <span
                key={id}
                className='max-w-36 shrink-0 truncate rounded-md bg-(--accent-nav)/[0.14] px-2 py-1 text-[12px] font-medium text-white'
              >
                {label}
              </span>
            ) : null,
          )}
        </div>
        {(results.length > 0 || showUpdating) && (
          <span
            aria-hidden='true'
            className='hidden shrink-0 px-2 text-[13px] tabular-nums text-zinc-400 sm:inline'
          >
            {isRefining || showUpdating ? 'Updating…' : resultCountLabel}
          </span>
        )}
        {hasActiveFilters && (
          <>
            <span aria-hidden='true' className='mx-0.5 h-4 w-px shrink-0 bg-white/10' />
            <button
              type='button'
              aria-label='Reset filters'
              onClick={handleResetFilters}
              className='flex h-8 w-8 shrink-0 items-center justify-center rounded-md text-zinc-400 transition-colors duration-150 hover:bg-white/[0.07] hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40'
            >
              <X aria-hidden='true' className='size-3.5' />
            </button>
          </>
        )}
      </CompactFloatingBar>
      <ScrollToTop />
    </div>
  );
}
