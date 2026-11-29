import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Bookmark, ChevronLeft, ChevronRight, Loader2, Play, Star } from 'lucide-react';
import { type MouseEvent, useEffect, useRef, useState } from 'react';
import { Link } from 'react-router';
import { RemoteImage } from '@/components/remote-image';
import { GenreIcon } from '@/components/genre-icon';
import { Button } from '@/components/ui/button';
import { Skeleton } from '@/components/ui/skeleton';
import {
  useLibraryMembership,
  useMediaResumeEntry,
  useToggleLibraryItem,
} from '@/hooks/use-media-library';
import { useFailedSrc } from '@/hooks/use-failed-src';
import { useMediaPrimaryPlayback } from '@/hooks/use-media-primary-playback';
import { useOnlineStatus } from '@/hooks/use-online-status';
import { api, type MediaItem } from '@/lib/api';
import { prefetchDetailsOnOpen, prefetchDetailsRouteData } from '@/lib/details-prefetch';
import { currentPathWithSearch, navigateToDetailsMorph } from '@/lib/navigation';
import { buildDetailsRoute, resolvePlayerRouteMediaType } from '@/lib/player-navigation';
import { warmPlayerChunk, warmRouteChunk } from '@/lib/route-chunks';
import { searchGenrePath } from '@/lib/search-page-state';
import {
  clearTimer,
  cn,
  GENRE_LINK_CLASS,
  isHttpUrl,
  mediaTypeLabel,
  pad2,
  prefersReducedMotion,
  primaryGenrePills,
} from '@/lib/utils';

const HERO_TRANSITION_DURATION_MS = 180;
const HERO_CONTAINER_CLASS =
  'relative w-full h-[78vh] min-h-[560px] max-h-[860px] -mt-8 overflow-hidden';
const HERO_CONTENT_CLASS =
  'absolute inset-0 flex items-end px-6 pl-[84px] pb-36 md:pl-24 md:pr-12 md:pb-44 lg:pl-28 lg:pr-16';

const HERO_META_DOT = (
  <span aria-hidden='true' className='text-white/30'>
    ·
  </span>
);

const ARROW_BUTTON_CLASS_NAME =
  'group/step flex h-8 w-8 shrink-0 items-center justify-center rounded-md text-white/45 transition-[color,background-color,transform] duration-150 ease-out hover:bg-white/[0.08] hover:text-white active:scale-95 focus-visible:outline-none focus-visible:text-white focus-visible:ring-2 focus-visible:ring-white/40 motion-reduce:transition-none motion-reduce:active:scale-100';

function HeroCarouselIndicators({
  activeIndex,
  itemCount,
  onStep,
}: {
  activeIndex: number;
  itemCount: number;
  onStep: (delta: number) => void;
}) {
  if (itemCount <= 1) {
    return null;
  }

  return (
    <div
      role='group'
      aria-label='Featured title controls'
      className='hero-scroll-indicators absolute bottom-28 md:bottom-32 left-[calc(50%+30px)] z-20 flex w-max max-w-[calc(100vw-76px)] -translate-x-1/2 items-center gap-1 focus-within:opacity-100! focus-within:pointer-events-auto!'
    >
      <button
        type='button'
        aria-label='Previous feature'
        title='Previous feature'
        onClick={() => onStep(-1)}
        className={ARROW_BUTTON_CLASS_NAME}
      >
        <ChevronLeft aria-hidden='true' className='h-[18px] w-[18px]' />
      </button>
      <span
        aria-live='polite'
        aria-atomic='true'
        className='flex items-baseline gap-[5px] whitespace-nowrap px-2 text-[12px] tabular-nums'
      >
        <span className='font-semibold text-white'>{pad2(activeIndex + 1)}</span>
        <span className='font-light text-white/30'>/</span>
        <span className='font-medium text-white/45'>{pad2(itemCount)}</span>
      </span>
      <span role='group' aria-label='Featured titles' className='mx-1 flex items-center gap-0.5'>
        {Array.from({ length: itemCount }, (_, index) => (
          <button
            key={`feature-${index + 1}`}
            type='button'
            aria-label={`Show feature ${index + 1}`}
            aria-current={index === activeIndex || undefined}
            onClick={() => onStep(index - activeIndex)}
            className='group/segment flex h-6 w-6 items-center justify-center rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40'
          >
            <span
              className={cn(
                'h-[3px] w-full rounded-full transition-colors duration-200 motion-reduce:transition-none',
                index === activeIndex
                  ? 'bg-(--accent-art)'
                  : 'bg-white/25 group-hover/segment:bg-white/50',
              )}
            />
          </button>
        ))}
      </span>
      <button
        type='button'
        aria-label='Next feature'
        title='Next feature'
        onClick={() => onStep(1)}
        className={ARROW_BUTTON_CLASS_NAME}
      >
        <ChevronRight aria-hidden='true' className='h-[18px] w-[18px]' />
      </button>
    </div>
  );
}

function useHeroCarouselState(itemCount: number) {
  const [currentIndex, setCurrentIndex] = useState(0);
  const [isTransitioning, setIsTransitioning] = useState(false);
  const transitionTimeoutRef = useRef<number | null>(null);
  const pendingIndexRef = useRef<number | null>(null);
  const activeIndex = itemCount > 0 ? currentIndex % itemCount : 0;

  const cancelTransition = () => {
    clearTimer(transitionTimeoutRef);
    pendingIndexRef.current = null;
  };

  const goTo = (nextIndex: number) => {
    cancelTransition();
    if (prefersReducedMotion()) {
      setCurrentIndex(nextIndex);
      setIsTransitioning(false);
      return;
    }
    pendingIndexRef.current = nextIndex;
    setIsTransitioning(true);
    transitionTimeoutRef.current = window.setTimeout(() => {
      setCurrentIndex(nextIndex);
      setIsTransitioning(false);
      transitionTimeoutRef.current = null;
      pendingIndexRef.current = null;
    }, HERO_TRANSITION_DURATION_MS);
  };

  // Rapid steps retarget the in-flight transition instead of being dropped.
  const handleStep = (delta: number) => {
    if (itemCount <= 1) return;
    const index = ((pendingIndexRef.current ?? activeIndex) + delta + itemCount) % itemCount;
    if (index === activeIndex) {
      cancelTransition();
      setIsTransitioning(false);
      return;
    }
    goTo(index);
  };

  useEffect(
    () => () => {
      clearTimer(transitionTimeoutRef);
      pendingIndexRef.current = null;
    },
    [],
  );

  return {
    activeIndex,
    handleStep,
    isTransitioning,
  };
}

interface HeroProps {
  items: MediaItem[];
}

function HeroTitle({
  title,
  logo,
  pending,
}: {
  title: string;
  logo: string | undefined;
  pending: boolean;
}) {
  // The presentation is chosen once metadata settles; later responses never swap it.
  const [settledLogo, setSettledLogo] = useState<string | null | undefined>(() =>
    pending ? undefined : isHttpUrl(logo) ? logo : null,
  );
  if (settledLogo === undefined && !pending) setSettledLogo(isHttpUrl(logo) ? logo : null);
  const [logoUrl, onLogoError] = useFailedSrc(settledLogo);
  const [loadedLogoUrl, setLoadedLogoUrl] = useState<string | null>(null);
  const showText = !logoUrl || loadedLogoUrl !== logoUrl;

  return (
    <>
      <h1
        className={
          showText
            ? 'line-clamp-3 text-4xl font-bold leading-[1.02] tracking-[-0.03em] text-white drop-shadow-[0_10px_30px_rgba(0,0,0,0.6)] animate-in fade-in slide-in-from-bottom-1.5 duration-200 motion-reduce:animate-none md:text-6xl'
            : 'sr-only'
        }
      >
        {title}
      </h1>
      {logoUrl && (
        <RemoteImage
          src={logoUrl}
          alt=''
          fadeIn
          loading='eager'
          fetchPriority='high'
          onLoad={() => setLoadedLogoUrl(logoUrl)}
          onError={onLogoError}
          className='absolute inset-0 h-full w-full object-contain object-[left_bottom] drop-shadow-[0_16px_40px_rgba(0,0,0,0.65)] data-[loaded]:animate-in data-[loaded]:fade-in data-[loaded]:slide-in-from-bottom-1.5 data-[loaded]:duration-200 motion-reduce:data-[loaded]:animate-none'
        />
      )}
    </>
  );
}

export function Hero({ items }: HeroProps) {
  const queryClient = useQueryClient();
  const isOnline = useOnlineStatus();
  const [isOffscreen, setIsOffscreen] = useState(false);
  const from = currentPathWithSearch();
  const sectionRef = useRef<HTMLElement | null>(null);
  const { activeIndex, handleStep, isTransitioning } = useHeroCarouselState(items.length);

  // Don't prefetch adjacent slides while the hero is scrolled off under the rails. The section mounts
  // only once items exist, so a cold load re-runs this when they land.
  const hasItems = items.length > 0;
  useEffect(() => {
    const node = sectionRef.current;
    if (!node) return;
    const observer = new IntersectionObserver(
      (entries) => setIsOffscreen(!entries[0]?.isIntersecting),
      { threshold: 0 },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [hasItems]);

  const item = items[activeIndex];
  const activeHeroItemId = item?.id;
  const activeHeroDetailsType = resolvePlayerRouteMediaType(item?.type);
  const {
    data: heroDetails,
    isFetched: isHeroDetailsFetched,
    isLoading: isHeroDetailsLoading,
  } = useQuery({
    // Card payload only (no episodes) — the hero never renders episode data and must not pay for it.
    ...api.cardDetailsQueryOptions(
      activeHeroDetailsType,
      activeHeroItemId,
      'Media ID is required for hero details lookup.',
    ),
    enabled: isOnline && !!activeHeroItemId,
  });

  useEffect(() => {
    if (!isOnline || items.length <= 1 || !isHeroDetailsFetched || isOffscreen || document.hidden) {
      return;
    }

    const nextItem = items[(activeIndex + 1) % items.length]!;
    const previousItem = items[(activeIndex - 1 + items.length) % items.length]!;
    // Two slides share one neighbor on both sides.
    const candidateItems = nextItem === previousItem ? [nextItem] : [nextItem, previousItem];

    const timer = window.setTimeout(() => {
      if (document.hidden) return;
      for (const candidate of candidateItems) {
        // Also warms watch-progress so the next slide's primary button lands with its Resume label settled.
        prefetchDetailsRouteData(queryClient, {
          mediaId: candidate.id,
          mediaType: candidate.type,
          warmChunk: false,
        });
        // Warm adjacent backdrops so rotation never flashes an empty frame — a plain Image probe, no React state.
        const backdrop = candidate.backdrop || candidate.poster;
        if (isHttpUrl(backdrop)) {
          const probe = new Image();
          probe.decoding = 'async';
          probe.fetchPriority = 'low';
          probe.referrerPolicy = 'no-referrer';
          probe.src = backdrop;
        }
      }
    }, 750);
    return () => window.clearTimeout(timer);
  }, [activeIndex, isHeroDetailsFetched, isOffscreen, isOnline, items, queryClient]);

  const heroRating = heroDetails?.rating ?? null;
  const heroRuntime = heroDetails?.runtime;
  const heroLogo = item?.logo || heroDetails?.logo;
  const { isInLibrary, libraryActionLabel, libraryError, libraryReady } = useLibraryMembership(
    item?.id,
  );
  const toggleLibrary = useToggleLibraryItem({ item, isInLibrary });
  const { data: historyEntry } = useMediaResumeEntry(activeHeroItemId, item?.type, {
    staleTime: 1000 * 60 * 5,
  });
  // Same primary-action pipeline as MediaCard: resume, resolve+play a movie, or land on details for a series.
  const primaryPlayback = useMediaPrimaryPlayback({
    from,
    historyEntry,
    item,
    surface: 'card',
  });

  if (!item) {
    return (
      <div className={cn(HERO_CONTAINER_CLASS, 'bg-zinc-950')} aria-busy='true'>
        <span role='status' className='sr-only'>
          Loading featured titles…
        </span>
        <div className='absolute inset-0 bg-linear-to-t from-black via-black/50 to-transparent' />
        <div aria-hidden='true' className={HERO_CONTENT_CLASS}>
          <div className='flex w-full items-end justify-between gap-10'>
            <div className='flex min-w-0 max-w-2xl flex-1 flex-col items-start'>
              <div className='mb-4 flex h-[128px] w-[440px] max-w-full items-end md:h-[160px]'>
                <Skeleton className='h-16 w-80 max-w-full bg-white/[0.08] md:h-20' />
              </div>
              <div className='flex h-4 items-center gap-3'>
                <Skeleton className='h-3 w-12 bg-white/[0.06]' />
                <Skeleton className='h-3 w-10 bg-white/[0.06]' />
                <Skeleton className='h-3 w-10 bg-white/[0.06]' />
              </div>
              <div className='mt-2.5 flex h-7 items-center gap-4'>
                <Skeleton className='h-3 w-16 bg-white/[0.05]' />
                <Skeleton className='h-3 w-20 bg-white/[0.05]' />
              </div>
              <div className='mt-3 w-full max-w-xl space-y-2.5 lg:hidden'>
                <Skeleton className='h-3.5 w-full bg-white/[0.05]' />
                <Skeleton className='h-3.5 w-4/5 bg-white/[0.05]' />
              </div>
              <div className='mt-4 flex gap-2.5'>
                <Skeleton className='h-11 w-[128px] rounded-lg bg-white/[0.08]' />
                <Skeleton className='h-11 w-11 rounded-lg bg-white/[0.06]' />
              </div>
            </div>
            <div className='hidden w-[36%] max-w-md shrink-0 space-y-3 lg:block'>
              <Skeleton className='ml-auto h-3.5 w-full bg-white/[0.05]' />
              <Skeleton className='ml-auto h-3.5 w-full bg-white/[0.05]' />
              <Skeleton className='ml-auto h-3.5 w-3/4 bg-white/[0.05]' />
            </div>
          </div>
        </div>
      </div>
    );
  }

  const backdropUrl = item.backdrop || heroDetails?.backdrop || item.poster;
  const description = item.description || heroDetails?.description;
  const typeLabel = mediaTypeLabel(item.type);
  const genrePills = primaryGenrePills(item.genres, heroDetails?.genres);
  const detailsPath = buildDetailsRoute(item.type, item.id);
  const warmActiveDetailsChunk = () => warmRouteChunk(detailsPath);
  const openDetails = (event: MouseEvent<HTMLAnchorElement>) =>
    navigateToDetailsMorph(
      event,
      detailsPath,
      { state: { from, previewItem: item } },
      sectionRef.current?.querySelector<HTMLElement>('[data-details-artwork]'),
      () => prefetchDetailsOnOpen(queryClient, { mediaId: item.id, mediaType: item.type }),
    );
  const slideTransitionClass = isTransitioning
    ? 'opacity-0 duration-180 ease-in'
    : 'opacity-100 duration-300 ease-out';

  return (
    <section
      ref={sectionRef}
      className={HERO_CONTAINER_CLASS}
      aria-label='Featured titles'
      aria-roledescription='carousel'
      onKeyDownCapture={(event) => {
        if (
          event.defaultPrevented ||
          event.altKey ||
          event.ctrlKey ||
          event.metaKey ||
          event.shiftKey ||
          (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight')
        ) {
          return;
        }
        event.preventDefault();
        handleStep(event.key === 'ArrowLeft' ? -1 : 1);
      }}
    >
      <div className='hero-scroll-dim absolute inset-0 bg-black/60 pointer-events-none z-[5]' />
      <div
        aria-hidden='true'
        className='hero-scroll-dim absolute inset-0 pointer-events-none z-[5]'
        style={{
          background:
            'radial-gradient(55% 38% at 50% 0%, rgb(var(--accent-art-rgb) / 0.10) 0%, transparent 70%)',
        }}
      />

      <div
        data-details-artwork
        className={cn(
          'absolute inset-0 transition-opacity motion-reduce:transition-none',
          slideTransitionClass,
        )}
      >
        {isHttpUrl(backdropUrl) && (
          <>
            <RemoteImage
              key={item.id}
              src={backdropUrl}
              fallbackSrc={isHttpUrl(item.poster) ? item.poster : undefined}
              fadeIn
              alt=''
              className='w-full h-full object-cover object-center'
              loading='eager'
              fetchPriority='high'
            />
            {/* Grade: left readability, full-height lift, top titlebar fade. */}
            <div className='absolute inset-0 bg-linear-to-r from-black/80 via-black/25 to-transparent' />
            <div className='absolute inset-0 bg-linear-to-t from-black via-black/35 to-transparent' />
            <div className='absolute inset-x-0 top-0 h-36 bg-linear-to-b from-black/70 to-transparent' />
            {/* Bottom dissolve: multi-stop fade plus a faint accent haze. */}
            <div
              aria-hidden='true'
              className='absolute inset-x-0 bottom-0 h-56 pointer-events-none'
              style={{
                background:
                  'linear-gradient(to top, black 0%, rgb(0 0 0 / 0.72) 32%, rgb(0 0 0 / 0.26) 62%, transparent 100%)',
              }}
            />
            <div
              aria-hidden='true'
              className='absolute inset-x-0 bottom-0 h-48 pointer-events-none'
              style={{
                background:
                  'radial-gradient(62% 95% at 50% 118%, rgb(var(--accent-art-rgb) / 0.05) 0%, transparent 70%)',
              }}
            />
          </>
        )}
      </div>

      {/* Visible area wrapper — content offset past sidebar, image bleeds behind it */}
      <div className='absolute inset-0 z-10'>
        <div className='relative w-full h-full'>
          {/* Bottom-padded past the rail overlap (-mt-* on home rails) so actions never sit under the first cards. */}
          <div
            className={cn(
              HERO_CONTENT_CLASS,
              'transition-opacity motion-reduce:transition-none',
              slideTransitionClass,
            )}
          >
            <div className='hero-scroll-content flex w-full items-end justify-between gap-10 focus-within:opacity-100!'>
              <div className='flex min-w-0 max-w-2xl flex-col items-start text-left'>
                <Link
                  to={detailsPath}
                  state={{ from }}
                  onClick={openDetails}
                  onFocus={warmActiveDetailsChunk}
                  onPointerEnter={warmActiveDetailsChunk}
                  className='relative mb-4 flex h-[128px] w-[440px] max-w-full items-end rounded-md transition-opacity duration-150 hover:opacity-85 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/50 focus-visible:ring-offset-4 focus-visible:ring-offset-black/40 motion-reduce:transition-none md:h-[160px]'
                >
                  <HeroTitle
                    key={`${item.type}:${item.id}`}
                    title={item.title}
                    logo={heroLogo}
                    pending={!isHttpUrl(item.logo) && isHeroDetailsLoading}
                  />
                </Link>

                <div className='flex items-center flex-wrap gap-x-2.5 gap-y-1.5 text-[13px] font-medium text-white/85'>
                  {item.displayYear && (
                    <>
                      <span>{item.displayYear}</span>
                      {HERO_META_DOT}
                    </>
                  )}
                  <span>{typeLabel}</span>
                  {/* Late rating/runtime stay at the row's edge without shifting year/type. */}
                  {heroRating && (
                    <>
                      {HERO_META_DOT}
                      <span className='flex items-center gap-1.5 font-semibold text-white animate-in fade-in duration-300 motion-reduce:animate-none'>
                        <Star className='h-3 w-3 fill-amber-400 text-amber-400' />
                        {heroRating}
                      </span>
                    </>
                  )}
                  {heroRuntime && (
                    <>
                      {HERO_META_DOT}
                      <span className='tabular-nums animate-in fade-in duration-300 motion-reduce:animate-none'>
                        {heroRuntime}
                      </span>
                    </>
                  )}
                </div>

                {genrePills.length > 0 && (
                  <div className='mt-2.5 flex max-w-full flex-wrap items-center gap-x-4 gap-y-1'>
                    {genrePills.map((genre) => (
                      <Link
                        key={genre}
                        to={searchGenrePath(item.type, genre)}
                        title={`Browse ${genre}`}
                        className={GENRE_LINK_CLASS}
                      >
                        <GenreIcon genre={genre} />
                        {genre}
                      </Link>
                    ))}
                  </div>
                )}
                {description && (
                  <p className='mt-3 max-w-xl text-sm leading-[1.65] text-zinc-100/90 line-clamp-2 [text-shadow:0_1px_10px_rgba(0,0,0,0.75)] lg:hidden'>
                    {description}
                  </p>
                )}

                <div className='mt-4 flex flex-wrap items-center gap-2.5'>
                  <Button
                    size='sm'
                    variant={null}
                    onPointerEnter={warmPlayerChunk}
                    onFocus={warmPlayerChunk}
                    onClick={() => {
                      if (isOnline && !primaryPlayback.isResolvingPrimaryAction)
                        void primaryPlayback.handlePrimaryAction();
                    }}
                    aria-disabled={
                      !isOnline || primaryPlayback.isResolvingPrimaryAction || undefined
                    }
                    aria-busy={primaryPlayback.isResolvingPrimaryAction || undefined}
                    title={isOnline ? undefined : 'Reconnect to find streams'}
                    className='h-11 min-w-[128px] gap-2 rounded-lg bg-white px-5 text-sm font-semibold tracking-tight text-black shadow-[0_1px_2px_rgb(0_0_0/0.35),0_6px_18px_-10px_rgb(255_255_255/0.16),inset_0_1px_0_rgb(255_255_255/0.9),inset_0_-1px_0_rgb(0_0_0/0.08)] transition-[background-color,box-shadow,opacity] duration-200 ease-out not-aria-disabled:hover:bg-zinc-100 not-aria-disabled:hover:shadow-[0_1px_2px_rgb(0_0_0/0.35),0_10px_26px_-10px_rgb(var(--accent-act-rgb)/0.28),inset_0_1px_0_rgb(255_255_255/0.95),inset_0_-1px_0_rgb(0_0_0/0.08)] not-aria-disabled:active:bg-zinc-200 focus-visible:ring-white/60 aria-disabled:cursor-default aria-disabled:opacity-80 motion-reduce:transition-none'
                  >
                    {primaryPlayback.showResolvingFeedback ? (
                      <Loader2
                        aria-hidden='true'
                        className='h-4 w-4 animate-spin motion-reduce:animate-none'
                      />
                    ) : (
                      <Play aria-hidden='true' className='h-4 w-4 fill-current' />
                    )}
                    {primaryPlayback.primaryActionLabel}
                  </Button>
                  <button
                    type='button'
                    aria-label={libraryActionLabel}
                    title={libraryActionLabel}
                    aria-pressed={isInLibrary}
                    aria-busy={
                      (!libraryReady && !libraryError) || toggleLibrary.isPending || undefined
                    }
                    className={cn(
                      'group/save flex h-11 w-11 shrink-0 items-center justify-center rounded-lg transition-[color,transform] duration-150 ease-out not-aria-disabled:active:scale-90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60 aria-disabled:cursor-default motion-reduce:transition-none motion-reduce:active:scale-100',
                      isInLibrary
                        ? 'text-white not-aria-disabled:hover:text-white/85'
                        : 'text-white/75 not-aria-disabled:hover:text-white',
                    )}
                    // Guard, not `disabled` — disabling the focused button would blur it mid-click.
                    aria-disabled={!libraryReady || toggleLibrary.isPending || undefined}
                    onClick={() => {
                      if (!libraryReady || toggleLibrary.isPending) return;
                      toggleLibrary.mutate();
                    }}
                  >
                    <Bookmark
                      aria-hidden='true'
                      strokeWidth={1.9}
                      className={cn(
                        'size-6 [filter:drop-shadow(0_1px_8px_rgb(0_0_0/0.65))] transition-[fill,color] duration-150 motion-reduce:transition-none',
                        isInLibrary
                          ? 'fill-current'
                          : 'fill-transparent group-not-aria-disabled/save:group-hover/save:fill-white/15',
                      )}
                    />
                  </button>
                </div>
              </div>

              <div className='hidden w-[36%] max-w-md shrink-0 flex-col items-end text-right lg:flex'>
                {description && (
                  <p className='text-sm leading-[1.7] text-white/85 line-clamp-4 [text-shadow:0_1px_2px_rgba(0,0,0,0.9),0_2px_16px_rgba(0,0,0,0.7)]'>
                    {description}
                  </p>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>

      <HeroCarouselIndicators
        activeIndex={activeIndex}
        itemCount={items.length}
        onStep={handleStep}
      />
    </section>
  );
}
