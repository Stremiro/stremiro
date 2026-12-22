import {
  keepPreviousData,
  useInfiniteQuery,
  useMutation,
  useQueryClient,
} from '@tanstack/react-query';
import { type Range, useVirtualizer } from '@tanstack/react-virtual';
import { Check, Loader2, Plus } from 'lucide-react';
import { type RefObject, useCallback, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { PosterThumb } from '@/components/poster-thumb';
import { RetryBanner } from '@/components/retry-banner';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { SearchInput } from '@/components/ui/search-input';
import { SegmentedControl } from '@/components/ui/segmented-control';
import { focusedRowRange } from '@/components/window-virtualized-stack';
import { useDebouncedItemSearch } from '@/hooks/use-item-search';
import { useMountedRef } from '@/hooks/use-mounted-ref';
import { useBulkAddToList, useProfileLibrary } from '@/hooks/use-media-library';
import { api, getListErrorMessage, type MediaItem, type UserList } from '@/lib/api';
import { whenRowMounted } from '@/lib/dom';
import { notifyAction } from '@/lib/notify';
import { invalidateListQueries } from '@/lib/query-invalidation';
import { searchCatalogQueryOptions } from '@/lib/search-catalog';
import { cn, mediaTypeLabel, pluralize, withFinally } from '@/lib/utils';
import { ListIconTile } from './list-icons';

const VISIBLE_PAGE_SIZE = 150;
const FOOTER_ACTION_BUTTON_CLASS =
  'rounded-md text-xs font-medium text-zinc-300 transition-colors hover:text-white focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-white/40 disabled:opacity-40';
const EMPTY_ITEMS: MediaItem[] = [];
const TITLE_SOURCE_OPTIONS = [
  { value: 'library', label: 'Library' },
  { value: 'discover', label: 'Discover' },
] as const;
type TitleSource = (typeof TITLE_SOURCE_OPTIONS)[number]['value'];

export function AddTitlesDialog({
  list,
  onOpenChange,
  returnFocusRef,
}: {
  list: UserList;
  onOpenChange: (open: boolean) => void;
  returnFocusRef: RefObject<HTMLElement | null>;
}) {
  // The compiler caches getVirtualItems() on the stable virtualizer instance, freezing rows on scroll.
  'use no memo';
  const queryClient = useQueryClient();
  const mountedRef = useMountedRef();
  const searchInputRef = useRef<HTMLInputElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const [source, setSource] = useState<TitleSource>('library');
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const [search, setSearch] = useState('');
  const [visibleLimit, setVisibleLimit] = useState(VISIBLE_PAGE_SIZE);
  const [selectedItems, setSelectedItems] = useState<Map<string, MediaItem>>(new Map());
  const debouncedSearch = useDebouncedItemSearch(search);
  const discovering = source === 'discover';
  const matchingLibraryQuery = useProfileLibrary(
    { query: discovering ? '' : debouncedSearch, sort: 'title-asc' },
    { enabled: !discovering },
  );
  const discoverQuery = useInfiniteQuery({
    ...searchCatalogQueryOptions({
      query: discovering ? debouncedSearch : '',
      type: 'all',
      feed: 'popular',
      genres: [],
    }),
    enabled: discovering,
    subscribed: discovering,
    placeholderData: keepPreviousData,
  });
  const sourceQuery = discovering ? discoverQuery : matchingLibraryQuery;
  const discoverPages = discovering ? discoverQuery.data?.pages : undefined;
  const discoverPartial = discoverPages?.some((page) => page.partial) ?? false;
  const discoverHasMore = discovering && discoverQuery.hasNextPage;
  const discoverNextError = discovering && discoverQuery.isFetchNextPageError;
  const loadingMore = discovering && discoverQuery.isFetchingNextPage;
  const sourceError =
    sourceQuery.isError ||
    discoverPartial ||
    (!discovering &&
      sourceQuery.isFetched &&
      (sourceQuery.isPending || sourceQuery.isPlaceholderData));
  const isSearchPending = search !== debouncedSearch || sourceQuery.isPlaceholderData;
  const discoveredItems = useMemo(() => {
    if (!discoverPages?.length) return EMPTY_ITEMS;
    const items = new Map<string, MediaItem>();
    for (const page of discoverPages) {
      for (const item of page.items) {
        if (!items.has(item.id)) items.set(item.id, item);
      }
    }
    return Array.from(items.values());
  }, [discoverPages]);
  const matchingItems = discovering
    ? discoveredItems
    : (matchingLibraryQuery.data?.items ?? EMPTY_ITEMS);
  const existingIds = useMemo(() => new Set(list.item_ids), [list.item_ids]);
  // Selections survive filter changes: library mode intersects with the
  // unfiltered allIds set, discover keeps the whole item for addToList.
  const libraryIds = discovering ? undefined : matchingLibraryQuery.data?.allIds;
  const selectedItemIds = useMemo(() => {
    if (!selectedItems.size) return [];
    return discovering
      ? [...selectedItems.keys()].filter((id) => !existingIds.has(id))
      : (libraryIds ?? []).filter((id) => selectedItems.has(id) && !existingIds.has(id));
  }, [discovering, selectedItems, libraryIds, existingIds]);
  const hasSelectableItems = useMemo(
    () => matchingItems.some((item) => !existingIds.has(item.id)),
    [matchingItems, existingIds],
  );

  const addTitles = useBulkAddToList();
  const addDiscoveredTitles = useMutation({
    mutationFn: (items: MediaItem[]) =>
      withFinally(api.addTitlesToList(list.id, items), () => invalidateListQueries(queryClient)),
    onSuccess: ({ added, acceptedIndices, failure }, items) => {
      const failed = items.length - acceptedIndices.length;
      const error = getListErrorMessage(failure);
      if (mountedRef.current) {
        setSelectedItems((previous) => {
          const next = new Map(previous);
          for (const index of acceptedIndices) {
            const item = items[index];
            if (item) next.delete(item.id);
          }
          return next;
        });
      }
      if (failed && added === 0) {
        notifyAction(error ?? 'Failed to add titles', { tone: 'error' });
        return;
      }
      notifyAction(
        added > 0
          ? `Added ${pluralize(added, 'title')}${failed ? `, ${failed} failed` : ''}`
          : 'Selected titles are already in this list',
        { detail: error ?? list.name, tone: failed ? 'error' : undefined },
      );
      if (!failed && mountedRef.current) onOpenChange(false);
    },
    onError: (error) =>
      notifyAction(getListErrorMessage(error) ?? 'Failed to add titles', { tone: 'error' }),
  });
  const isAdding = addTitles.isPending || addDiscoveredTitles.isPending;
  const selectionDisabled = isAdding || isSearchPending || sourceQuery.isPending;

  const toggleSelection = (item: MediaItem) => {
    setSelectedItems((previous) => {
      const next = new Map(previous);
      if (next.has(item.id)) next.delete(item.id);
      else next.set(item.id, item);
      return next;
    });
  };

  const rowCount = Math.min(visibleLimit, matchingItems.length);
  const hasHiddenRows = rowCount < matchingItems.length;
  const fetchMoreTitles = () => {
    setVisibleLimit((limit) => Math.max(limit, rowCount + VISIBLE_PAGE_SIZE));
    void discoverQuery.fetchNextPage({ cancelRefetch: false });
  };
  const focusedIndex = useMemo(
    () => (focusedId === null ? -1 : matchingItems.findIndex((item) => item.id === focusedId)),
    [matchingItems, focusedId],
  );
  const virtualize = rowCount >= 40;
  const rangeExtractor = useCallback(
    (range: Range) => {
      const indices = focusedRowRange(range, focusedIndex);
      const initialCount = indices.length;
      if (focusedIndex >= 0 && existingIds.size) {
        for (const direction of [-1, 1]) {
          let index = focusedIndex + direction;
          while (index >= 0 && index < range.count && existingIds.has(matchingItems[index]!.id))
            index += direction;
          if (index >= 0 && index < range.count && !indices.includes(index)) indices.push(index);
        }
      }
      if (indices.length !== initialCount) indices.sort((left, right) => left - right);
      return indices;
    },
    [focusedIndex, existingIds, matchingItems],
  );
  const virtualizer = useVirtualizer({
    count: rowCount,
    enabled: virtualize,
    getScrollElement: () => scrollRef.current,
    getItemKey: (index) => matchingItems[index]!.id,
    estimateSize: () => 64,
    gap: 2,
    overscan: 5,
    rangeExtractor,
  });
  useLayoutEffect(() => {
    scrollRef.current?.scrollTo(0, 0);
    setFocusedId(null);
  }, [debouncedSearch, source]);
  const rows = virtualize
    ? virtualizer.getVirtualItems()
    : matchingItems.slice(0, rowCount).map((item, index) => ({ key: item.id, index, start: 0 }));

  return (
    <Dialog
      open
      onOpenChange={(nextOpen) => {
        if (!isAdding) onOpenChange(nextOpen);
      }}
    >
      <DialogContent
        className='flex max-h-[85vh] flex-col gap-4 rounded-xl border-white/10 bg-zinc-950 text-zinc-200 sm:max-w-lg'
        onOpenAutoFocus={(event) => {
          event.preventDefault();
          searchInputRef.current?.focus();
        }}
        onCloseAutoFocus={(event) => {
          const target = returnFocusRef.current;
          if (target?.isConnected) {
            event.preventDefault();
            target.focus({ preventScroll: true });
          }
        }}
      >
        <DialogHeader className='shrink-0 pr-6'>
          <div className='flex items-center gap-3'>
            <ListIconTile iconId={list.icon} />
            <div className='min-w-0'>
              <DialogTitle className='text-white'>Add titles</DialogTitle>
              <DialogDescription className='mt-1 truncate text-zinc-400'>
                {source === 'library' ? 'From your library to ' : 'Search and add to '}
                <span dir='auto'>{list.name}</span>
              </DialogDescription>
            </div>
          </div>
        </DialogHeader>

        <div className='flex shrink-0 items-center gap-2'>
          <SearchInput
            inputRef={searchInputRef}
            value={search}
            pending={isSearchPending}
            onValueChange={(value) => {
              setSearch(value);
              setVisibleLimit(VISIBLE_PAGE_SIZE);
            }}
            placeholder={source === 'library' ? 'Search your library…' : 'Search movies & series…'}
            clearLabel='Clear title search'
            wrapperClassName='min-w-0 flex-1'
            className='h-10 rounded-lg border-white/10 bg-white/[0.03] text-white placeholder:text-zinc-500 focus-visible:ring-white/20'
          />
          <SegmentedControl
            label='Title source'
            value={source}
            options={TITLE_SOURCE_OPTIONS}
            onChange={setSource}
          />
        </div>

        <span role='status' className='sr-only'>
          {isSearchPending ? 'Searching titles…' : ''}
        </span>
        {sourceError && (
          <RetryBanner
            message={
              source === 'library'
                ? "Couldn't load your library."
                : discoverNextError
                  ? "Couldn't load more titles."
                  : discoverPartial
                    ? 'Results may be incomplete.'
                    : "Couldn't load titles."
            }
            onRetry={discoverNextError ? fetchMoreTitles : () => void sourceQuery.refetch()}
            isRetrying={sourceQuery.isFetching}
          />
        )}
        <div
          ref={scrollRef}
          aria-busy={isSearchPending || sourceQuery.isPending || loadingMore}
          className={cn(
            'min-h-0 overflow-y-auto rounded-xl border border-white/[0.06] bg-white/[0.02] p-1.5 transition-opacity duration-200',
            sourceQuery.isPlaceholderData && 'opacity-60',
          )}
        >
          {sourceQuery.isPending ? (
            <div
              role='status'
              className='flex items-center justify-center gap-2 py-12 text-sm text-zinc-500'
            >
              <Loader2
                aria-hidden='true'
                className='h-4 w-4 animate-spin motion-reduce:animate-none'
              />
              {source === 'library' ? 'Loading your library…' : 'Loading titles…'}
            </div>
          ) : libraryIds?.length === 0 ? (
            <div className='space-y-3 px-4 py-10 text-center'>
              <p className='text-sm font-medium text-zinc-300'>Your library is empty</p>
              <p className='text-xs leading-relaxed text-zinc-500'>
                Switch to Discover to search for titles and add them straight to this list.
              </p>
              <Button
                variant='outline'
                size='sm'
                className='border-white/10 bg-white/[0.03] text-zinc-300 hover:bg-white/[0.06]'
                onClick={() => setSource('discover')}
              >
                Discover titles
              </Button>
            </div>
          ) : matchingItems.length === 0 && !discoverHasMore && !sourceError ? (
            <p className='py-10 text-center text-sm text-zinc-500'>No titles match your search.</p>
          ) : matchingItems.length > 0 ? (
            <div
              role='group'
              aria-label={source === 'library' ? 'Library titles' : 'Title results'}
            >
              <div
                className={cn('relative', !virtualize && 'space-y-0.5')}
                style={virtualize ? { height: virtualizer.getTotalSize() } : undefined}
              >
                {rows.map((row) => {
                  const item = matchingItems[row.index]!;
                  const inList = existingIds.has(item.id);
                  const selected = selectedItems.has(item.id) && !inList;
                  const year = item.displayYear || item.primaryYear || item.year;
                  return (
                    <button
                      key={row.key}
                      data-library-id={item.id}
                      type='button'
                      disabled={inList || selectionDisabled}
                      aria-label={inList ? `${item.title}, already in list` : item.title}
                      aria-pressed={inList || selected}
                      onClick={() => toggleSelection(item)}
                      onFocus={() => setFocusedId(item.id)}
                      onBlur={(event) => {
                        if (!scrollRef.current?.contains(event.relatedTarget)) setFocusedId(null);
                      }}
                      style={
                        virtualize ? { position: 'absolute', top: row.start, left: 0 } : undefined
                      }
                      className={cn(
                        'flex h-16 w-full items-center gap-3 rounded-lg p-2 text-left transition-colors focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-white/30',
                        inList
                          ? 'text-zinc-500'
                          : selected
                            ? 'bg-white/[0.06] text-white'
                            : 'text-zinc-300 hover:bg-white/[0.04]',
                      )}
                    >
                      <PosterThumb
                        poster={item.poster}
                        mediaType={item.type}
                        className='bg-zinc-900 ring-white/10'
                      />
                      <span className='min-w-0 flex-1'>
                        <span dir='auto' className='block truncate text-[13px] font-medium'>
                          {item.title}
                        </span>
                        <span className='mt-0.5 block text-[11px] text-zinc-500'>
                          {year && `${year} · `}
                          {mediaTypeLabel(item.type)}
                        </span>
                      </span>
                      {inList && <span className='text-[11px] text-zinc-500'>In list</span>}
                      <span
                        aria-hidden='true'
                        className={cn(
                          'flex h-5 w-5 shrink-0 items-center justify-center rounded-md',
                          selected
                            ? 'bg-[var(--accent-nav)] text-[var(--on-accent-nav)]'
                            : 'border border-white/10 text-zinc-500',
                        )}
                      >
                        {inList || selected ? (
                          <Check className='h-3 w-3' strokeWidth={2.5} />
                        ) : (
                          <Plus className='h-3 w-3' />
                        )}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          ) : null}
          {(hasHiddenRows || (discoverHasMore && !discoverNextError)) && (
            <div className='space-y-2 px-3 py-3 text-center'>
              {hasHiddenRows && (
                <p className='text-[11px] text-zinc-500'>
                  Showing {rowCount} of {matchingItems.length}
                </p>
              )}
              <Button
                variant='outline'
                size='sm'
                disabled={selectionDisabled || (!hasHiddenRows && discoverQuery.isFetching)}
                onClick={() => {
                  if (!hasHiddenRows) {
                    fetchMoreTitles();
                    return;
                  }
                  const nextLimit = Math.min(rowCount + VISIBLE_PAGE_SIZE, matchingItems.length);
                  let nextIndex = rowCount;
                  while (nextIndex < nextLimit && existingIds.has(matchingItems[nextIndex]!.id))
                    nextIndex += 1;
                  setVisibleLimit((limit) => limit + VISIBLE_PAGE_SIZE);
                  if (nextIndex < nextLimit) {
                    const id = matchingItems[nextIndex]!.id;
                    setFocusedId(id);
                    whenRowMounted(
                      () => scrollRef.current,
                      `[data-library-id="${CSS.escape(id)}"]`,
                      (row) => row.focus(),
                    );
                  } else searchInputRef.current?.focus();
                }}
              >
                {loadingMore ? 'Loading more…' : 'Load more'}
              </Button>
            </div>
          )}
        </div>

        <DialogFooter className='shrink-0 items-center gap-3 sm:justify-between'>
          <div className='flex flex-wrap items-center gap-3'>
            <span role='status' className='text-xs tabular-nums text-zinc-500'>
              {selectedItemIds.length} selected
            </span>
            <button
              type='button'
              disabled={selectionDisabled || !hasSelectableItems}
              onClick={() =>
                setSelectedItems((previous) => {
                  const next = new Map(previous);
                  for (const item of matchingItems) {
                    if (!existingIds.has(item.id)) next.set(item.id, item);
                  }
                  return next;
                })
              }
              className={FOOTER_ACTION_BUTTON_CLASS}
            >
              Select all
            </button>
            <button
              type='button'
              disabled={selectionDisabled || selectedItems.size === 0}
              onClick={() => setSelectedItems(new Map())}
              className={FOOTER_ACTION_BUTTON_CLASS}
            >
              Clear
            </button>
          </div>
          <div className='flex items-center gap-2'>
            <Button
              variant='ghost'
              disabled={isAdding}
              onClick={() => onOpenChange(false)}
              className='text-zinc-400'
            >
              Cancel
            </Button>
            <Button
              disabled={selectedItemIds.length === 0 || isAdding}
              onClick={() => {
                if (source === 'discover') {
                  addDiscoveredTitles.mutate(selectedItemIds.map((id) => selectedItems.get(id)!));
                  return;
                }
                addTitles.mutate(
                  { listId: list.id, itemIds: selectedItemIds, selectedItems },
                  {
                    onSuccess: (count) => {
                      notifyAction(`Added ${pluralize(count, 'title')}`, {
                        detail: list.name,
                      });
                      onOpenChange(false);
                    },
                    onError: (error) =>
                      notifyAction(getListErrorMessage(error) ?? 'Failed to add titles', {
                        tone: 'error',
                      }),
                  },
                );
              }}
              className='bg-white font-semibold text-black hover:bg-zinc-200'
            >
              {isAdding && (
                <Loader2
                  aria-hidden='true'
                  className='h-4 w-4 animate-spin motion-reduce:animate-none'
                />
              )}
              Add {pluralize(selectedItemIds.length, 'title')}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
