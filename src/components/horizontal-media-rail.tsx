import { type Range, useVirtualizer } from '@tanstack/react-virtual';
import { ChevronLeft, ChevronRight, type LucideIcon } from 'lucide-react';
import {
  type Key,
  type ReactNode,
  useCallback,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { focusedRowRange } from '@/components/window-virtualized-stack';
import { scrollEdgeMask, useScrollEdgeIndicators } from '@/hooks/use-scroll-edge-indicators';
import { isPlainKeyEvent } from '@/lib/dom';
import { boundedMapSet, cn, scrollBehavior, TITLE_ICON_CLASS } from '@/lib/utils';
import {
  MediaCardSkeleton,
  MEDIA_CARD_SLOT_CLASS_NAME,
  MEDIA_CARD_SLOT_WIDTH_PX,
} from './media-card';

export const HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS =
  'pr-6 pl-[84px] md:px-12 md:pl-24 lg:px-14 lg:pl-28';

const SCROLL_BUTTON_CLASS_NAME =
  'flex h-8 w-8 items-center justify-center rounded-md text-zinc-400 transition-[color,background-color,transform,opacity] duration-150 ease-out not-aria-disabled:hover:bg-white/[0.08] not-aria-disabled:hover:text-white not-aria-disabled:active:scale-95 aria-disabled:cursor-default aria-disabled:opacity-25 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--accent-nav)/60 motion-reduce:transition-none motion-reduce:active:scale-100';
const DEFAULT_ITEM_CLASS_NAME = `flex-none ${MEDIA_CARD_SLOT_CLASS_NAME} snap-start`;
const DEFAULT_SCROLLER_CLASS_NAME =
  'flex overflow-x-auto gap-4 px-1 pt-1 pb-8 scrollbar-hide snap-x snap-proximity';
// Bounded scroll memory survives route changes.
const RAIL_SCROLL_MEMORY_MAX = 64;
const railScrollPositions = new Map<string, number>();

function rememberRailScrollPosition(railId: string, position: number): void {
  boundedMapSet(railScrollPositions, railId, position, RAIL_SCROLL_MEMORY_MAX);
}

const RAIL_VIRTUALIZATION_THRESHOLD = 48;

/** The rail's card-skeleton items, shared by placeholders that must not mount the rail. */
export function RailSkeleton({ skeletonCount = 8 }: { skeletonCount?: number }) {
  return Array.from({ length: skeletonCount }, (_, index) => (
    <div key={`rail-skeleton-${index + 1}`} className={DEFAULT_ITEM_CLASS_NAME}>
      <MediaCardSkeleton />
    </div>
  ));
}

interface HorizontalMediaRailProps<T> {
  /** Concatenated, never `cn()`-merged — tailwind-merge would collapse `lg:pl-*`+`lg:px-*` pairs. */
  contentInsetsClassName?: string;
  getItemKey: (item: T, index: number) => Key;
  headerContent?: ReactNode;
  icon?: LucideIcon;
  isLoading: boolean;
  isPlaceholderData?: boolean;
  items: readonly T[];
  notice?: ReactNode;
  /** Stable identity for cross-remount scroll memory (e.g. 'continue-watching'). */
  railId?: string;
  renderItem: (item: T, index: number) => ReactNode;
  scrollerClassName?: string;
  sectionClassName?: string;
  skeletonCount?: number;
  title: ReactNode;
  viewportClassName?: string;
}

export function HorizontalMediaRail<T>({
  contentInsetsClassName = HORIZONTAL_MEDIA_RAIL_CONTENT_INSETS,
  getItemKey,
  headerContent,
  icon: Icon,
  isLoading,
  isPlaceholderData = false,
  items,
  notice,
  railId,
  renderItem,
  scrollerClassName,
  sectionClassName,
  skeletonCount = 8,
  title,
  viewportClassName,
}: HorizontalMediaRailProps<T>) {
  // See WindowVirtualizedStack: compiler memoization would freeze virtual items.
  'use no memo';
  const hasNotice = notice !== undefined;
  const titleId = useId();
  const scrollerId = `${titleId}-scroller`;
  const scrollContainerRef = useRef<HTMLDivElement>(null);
  const slotRef = useRef<HTMLDivElement>(null);
  const lastScrollLeftRef = useRef(0);
  const pendingFocusKeyRef = useRef<Key | null>(null);
  const [focusedKey, setFocusedKey] = useState<Key | null>(null);
  const [slotWidth, setSlotWidth] = useState(MEDIA_CARD_SLOT_WIDTH_PX);
  const shouldVirtualize = !isLoading && !hasNotice && items.length > RAIL_VIRTUALIZATION_THRESHOLD;
  const itemIndices = useMemo(
    () => new Map(items.map((item, index) => [getItemKey(item, index), index])),
    [getItemKey, items],
  );
  const focusedIndex = focusedKey === null ? -1 : (itemIndices.get(focusedKey) ?? -1);
  const rangeExtractor = useCallback(
    (range: Range) => focusedRowRange(range, focusedIndex),
    [focusedIndex],
  );
  const getVirtualItemKey = useCallback(
    (index: number) => getItemKey(items[index]!, index),
    [getItemKey, items],
  );
  const virtualizer = useVirtualizer({
    horizontal: true,
    count: items.length,
    enabled: shouldVirtualize,
    getScrollElement: () => scrollContainerRef.current,
    estimateSize: () => slotWidth,
    gap: 16,
    overscan: 3,
    initialRect: { width: 1280, height: 0 },
    initialOffset: () => (railId ? (railScrollPositions.get(railId) ?? 0) : 0),
    getItemKey: getVirtualItemKey,
    rangeExtractor,
  });

  const focusItem = useCallback(
    (key: Key) => {
      const index = itemIndices.get(key);
      if (index === undefined) return false;
      const slot = scrollContainerRef.current?.querySelector<HTMLElement>(
        `[data-media-rail-index="${index}"]`,
      );
      const target = slot?.querySelector<HTMLElement>(
        '[data-media-card-poster], a[href], button:not([disabled])',
      );
      if (!target) return false;
      target.focus({ preventScroll: true });
      return true;
    },
    [itemIndices],
  );

  useLayoutEffect(() => {
    const key = pendingFocusKeyRef.current;
    if (key !== null && focusItem(key)) pendingFocusKeyRef.current = null;
  }, [focusItem, focusedIndex]);

  useLayoutEffect(() => {
    if (shouldVirtualize) virtualizer.measure();
  }, [shouldVirtualize, slotWidth, virtualizer]);

  useLayoutEffect(() => {
    const slot = slotRef.current;
    if (!slot || !shouldVirtualize) return;
    const measure = () => setSlotWidth(slot.getBoundingClientRect().width);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(slot);
    return () => observer.disconnect();
  }, [shouldVirtualize]);
  const {
    bind: bindScrollContainer,
    syncScrollState,
    ...scrollState
  } = useScrollEdgeIndicators(scrollContainerRef, lastScrollLeftRef);

  const previousKeysRef = useRef<ReadonlyMap<Key, number> | null>(null);
  const activeRailIdRef = useRef<string | undefined>(undefined);

  useLayoutEffect(() => {
    const scrollContainer = scrollContainerRef.current;
    if (!scrollContainer) {
      if (activeRailIdRef.current) {
        rememberRailScrollPosition(activeRailIdRef.current, lastScrollLeftRef.current);
      }
      activeRailIdRef.current = undefined;
      previousKeysRef.current = null;
      syncScrollState();
      return;
    }
    if (isPlaceholderData || isLoading) {
      syncScrollState();
      return;
    }
    const previousRailId = activeRailIdRef.current;
    const identityChanged = previousRailId !== railId;
    if (identityChanged && previousRailId) {
      rememberRailScrollPosition(previousRailId, lastScrollLeftRef.current);
    }
    activeRailIdRef.current = railId;
    if (identityChanged) previousKeysRef.current = null;
    // Empty phases must not re-arm restoration within the same catalog.
    if (itemIndices.size === 0) {
      syncScrollState();
      return;
    }
    const previousKeys = previousKeysRef.current;
    previousKeysRef.current = itemIndices;
    if (!previousKeys) {
      if (railId) {
        const remembered = railScrollPositions.get(railId);
        scrollContainer.scrollLeft = remembered ?? 0;
      }
      syncScrollState();
      return;
    }
    // Reorders and pure insertions/removals preserve the user's position.
    let sharedKeys = 0;
    for (const key of itemIndices.keys()) {
      if (previousKeys.has(key)) sharedKeys += 1;
    }
    const insertOrRemoveOnly = sharedKeys === previousKeys.size || sharedKeys === itemIndices.size;
    if (!insertOrRemoveOnly) {
      scrollContainer.scrollLeft = 0;
    }
    syncScrollState();
  }, [hasNotice, isLoading, isPlaceholderData, itemIndices, railId, syncScrollState]);

  useLayoutEffect(() => {
    const scrollContainer = scrollContainerRef;
    const position = lastScrollLeftRef;
    return () => {
      const activeRailId = activeRailIdRef.current;
      if (activeRailId) {
        rememberRailScrollPosition(
          activeRailId,
          scrollContainer.current?.scrollLeft ?? position.current,
        );
      }
    };
  }, []);

  const scroll = (direction: 'left' | 'right') => {
    if (!scrollContainerRef.current) {
      return;
    }

    const { current } = scrollContainerRef;
    const delta = direction === 'left' ? -current.offsetWidth * 0.8 : current.offsetWidth * 0.8;
    current.scrollBy({ left: delta, behavior: scrollBehavior() });
  };

  const edgeMask = scrollEdgeMask(scrollState);

  return (
    <section
      aria-busy={isLoading || isPlaceholderData || undefined}
      className={cn('relative py-4 md:py-5', sectionClassName)}
    >
      <div className={`${contentInsetsClassName} ${hasNotice ? 'mb-1' : 'mb-3'}`}>
        <div className='flex min-h-10 flex-wrap items-center gap-x-6 gap-y-3'>
          <h2
            id={titleId}
            className='flex min-w-0 max-w-full items-center gap-2.5 text-xl font-semibold leading-7 tracking-[-0.02em] text-zinc-100'
          >
            {Icon ? (
              <Icon
                aria-hidden='true'
                className={cn(TITLE_ICON_CLASS, 'size-4')}
                strokeWidth={2.25}
              />
            ) : null}
            <span
              className={cn(
                'min-w-0 line-clamp-2 wrap-break-word',
                typeof title === 'string' && 'page-heading-sheen',
              )}
            >
              {title}
            </span>
          </h2>
          <span
            aria-hidden='true'
            className='hidden h-px min-w-8 flex-1 bg-linear-to-r from-white/[0.1] to-transparent sm:block'
          />

          {!hasNotice && !isLoading && scrollState.hasOverflow && (
            <div className='ml-auto flex shrink-0 items-center gap-1'>
              <button
                type='button'
                aria-label='Scroll rail left'
                aria-describedby={titleId}
                aria-controls={scrollerId}
                className={SCROLL_BUTTON_CLASS_NAME}
                // Keep keyboard focus when reaching an edge.
                aria-disabled={!scrollState.canScrollLeft || undefined}
                onClick={() => {
                  if (scrollState.canScrollLeft) scroll('left');
                }}
              >
                <ChevronLeft aria-hidden='true' className='h-[18px] w-[18px]' />
              </button>
              <button
                type='button'
                aria-label='Scroll rail right'
                aria-describedby={titleId}
                aria-controls={scrollerId}
                className={SCROLL_BUTTON_CLASS_NAME}
                aria-disabled={!scrollState.canScrollRight || undefined}
                onClick={() => {
                  if (scrollState.canScrollRight) scroll('right');
                }}
              >
                <ChevronRight aria-hidden='true' className='h-[18px] w-[18px]' />
              </button>
            </div>
          )}
        </div>

        {headerContent}
      </div>

      {hasNotice ? (
        <div
          className={`${contentInsetsClassName} pt-4 flex flex-wrap items-center gap-3 text-sm leading-relaxed text-zinc-300`}
        >
          {notice}
        </div>
      ) : (
        <div
          className={`${contentInsetsClassName} ${cn('relative overflow-hidden', viewportClassName)}`}
        >
          {shouldVirtualize && (
            <div
              ref={slotRef}
              aria-hidden='true'
              className={`absolute invisible pointer-events-none ${MEDIA_CARD_SLOT_CLASS_NAME}`}
            />
          )}
          {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- Scroll regions handle their own navigation keys. */}
          <div
            ref={bindScrollContainer}
            id={scrollerId}
            data-media-scroller
            role='region'
            aria-labelledby={titleId}
            // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- Scroll regions must be keyboard reachable.
            tabIndex={isLoading ? -1 : 0}
            onFocusCapture={(event) => {
              if (!(event.target instanceof HTMLElement)) return;
              const slot = event.target.closest<HTMLElement>('[data-media-rail-index]');
              if (!slot) return;
              if (shouldVirtualize) {
                const index = Number(slot.dataset.mediaRailIndex);
                setFocusedKey(getItemKey(items[index]!, index));
              }
              if (!event.target.matches(':focus-visible')) return;
              const container = event.currentTarget;
              const bounds = container.getBoundingClientRect();
              const card = slot.getBoundingClientRect();
              const inset = Math.max(0, Math.min(28, (container.clientWidth - card.width) / 2));
              const left = card.left - bounds.left - inset;
              const right = card.right - bounds.right + inset;
              if (left < 0 || right > 0) {
                container.scrollBy({ left: left < 0 ? left : right, behavior: 'instant' });
              }
            }}
            onBlurCapture={(event) => {
              if (!event.currentTarget.contains(event.relatedTarget)) setFocusedKey(null);
            }}
            onKeyDown={(event) => {
              if (!isPlainKeyEvent(event)) return;
              if (event.target !== event.currentTarget) {
                if (!(event.target instanceof HTMLElement)) return;
                if (!event.target.matches('[data-media-card-poster]')) return;
                const slot = event.target.closest<HTMLElement>('[data-media-rail-index]');
                if (!slot) return;
                const index = Number(slot.dataset.mediaRailIndex);
                let nextIndex: number;
                if (event.key === 'ArrowLeft') nextIndex = Math.max(0, index - 1);
                else if (event.key === 'ArrowRight')
                  nextIndex = Math.min(items.length - 1, index + 1);
                else if (event.key === 'Home') nextIndex = 0;
                else if (event.key === 'End') nextIndex = items.length - 1;
                else return;
                event.preventDefault();
                if (nextIndex === index) return;
                const nextKey = getItemKey(items[nextIndex]!, nextIndex);
                if (!focusItem(nextKey) && shouldVirtualize) {
                  pendingFocusKeyRef.current = nextKey;
                  setFocusedKey(nextKey);
                }
                return;
              }
              if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
                event.preventDefault();
                scroll(event.key === 'ArrowLeft' ? 'left' : 'right');
              } else if (event.key === 'Home' || event.key === 'End') {
                event.preventDefault();
                event.currentTarget.scrollTo({
                  left: event.key === 'Home' ? 0 : event.currentTarget.scrollWidth,
                  behavior: scrollBehavior(),
                });
              }
            }}
            className={cn(
              DEFAULT_SCROLLER_CLASS_NAME,
              'focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-white/25',
              scrollerClassName,
              shouldVirtualize && 'grid',
            )}
            style={{
              ...(edgeMask ? { maskImage: edgeMask, WebkitMaskImage: edgeMask } : {}),
              ...(shouldVirtualize
                ? { gridTemplateColumns: `repeat(${items.length}, ${slotWidth}px)` }
                : {}),
            }}
          >
            {isLoading ? (
              <RailSkeleton skeletonCount={skeletonCount} />
            ) : shouldVirtualize ? (
              virtualizer.getVirtualItems().map((virtualItem) => (
                <div
                  key={virtualItem.key}
                  data-media-rail-index={virtualItem.index}
                  className={DEFAULT_ITEM_CLASS_NAME}
                  style={{ gridColumn: virtualItem.index + 1, gridRow: 1 }}
                >
                  {renderItem(items[virtualItem.index]!, virtualItem.index)}
                </div>
              ))
            ) : (
              items.map((item, index) => (
                <div
                  key={getItemKey(item, index)}
                  data-media-rail-index={index}
                  className={DEFAULT_ITEM_CLASS_NAME}
                >
                  {renderItem(item, index)}
                </div>
              ))
            )}
          </div>
        </div>
      )}
    </section>
  );
}
