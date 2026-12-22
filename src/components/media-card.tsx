import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Bookmark,
  Check,
  ChevronLeft,
  Heart,
  Library,
  Play,
  SkipForward,
  Star,
  Trash2,
} from 'lucide-react';
import {
  type FocusEvent as ReactFocusEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  lazy,
  memo,
  type MouseEvent as ReactMouseEvent,
  type RefObject,
  Suspense,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import {
  currentPathWithSearch,
  navigateOnAnchorClick,
  navigateToDetailsMorph,
} from '@/lib/navigation';
import { HoverTrailerPreview } from '@/components/hover-trailer-preview';
import { InlineMenu, INLINE_MENU_EXIT_MS } from '@/components/inline-menu';
import { RemoteImage, useSettledImageLayers } from '@/components/remote-image';
import { IndeterminateBar } from '@/components/ui/skeleton';
import { WatchProgressStrip } from '@/components/watch-progress-strip';
import { SelectionCheck, WatchStatusIcon } from '@/components/watch-status-icon';
import { useTrailerPreviews } from '@/hooks/use-app-ui-preferences';
import { useDelayedUnmount } from '@/hooks/use-delayed-unmount';
import {
  useIsItemInLibrary,
  useLibraryMembership,
  useItemWatchStatus,
  useMediaResumeEntry,
  useListSummaries,
  useMediaCollectionActions,
} from '@/hooks/use-media-library';
import { useMediaPrimaryPlayback } from '@/hooks/use-media-primary-playback';
import { useMountedRef } from '@/hooks/use-mounted-ref';
import { usePointerIdle } from '@/hooks/use-pointer-idle';
import {
  api,
  type MediaDetails,
  type MediaItem,
  WATCH_STATUS_LABELS,
  type WatchStatus,
} from '@/lib/api';
import { pendingDetailsPrefetch, prefetchDetailsOnOpen } from '@/lib/details-prefetch';
import {
  buildDetailsRoute,
  resolvePlayerRouteMediaType,
  type PlayerRouteMediaType,
} from '@/lib/player-navigation';
import { usePlayerSession } from '@/lib/player-session';
import {
  panelChunks,
  warmDetailsChunk,
  warmPlayerChunk,
  warmSaveToCollectionChunk,
} from '@/lib/route-chunks';
import { searchGenrePath } from '@/lib/search-page-state';
import {
  boundedMapSet,
  clearTimer,
  cn,
  isHttpUrl,
  mediaIdentityKey,
  mediaTypeLabel,
  prefersReducedMotion,
  primaryGenrePills,
  subscribeReducedMotion,
} from '@/lib/utils';

const SaveToCollectionPanel = lazy(panelChunks.saveToCollection);

const loadCreateListDialog = () => import('@/components/list/list-editor-dialog');
const CreateListDialog = lazy(() =>
  loadCreateListDialog().then((module) => ({ default: module.CreateListDialog })),
);

function warmCreateListDialog() {
  void loadCreateListDialog().catch(() => undefined);
}

function ratingToneClassName(score: number) {
  if (score >= 70) return 'text-emerald-300';
  if (score >= 50) return 'text-amber-200';
  return 'text-rose-300';
}

const HOVER_EXPAND_DELAY_MS = 105;
const HOVER_CHAIN_DELAY_MS = 24;
const HOVER_CHAIN_WINDOW_MS = 1200;
// Keep fast rail sweeps visual until the open card holds the pointer or focus.
const HOVER_DATA_DWELL_MS = 120;
// Module-scope by design: the chain window spans card instances and unmounts.
let lastCardCollapseAt = 0;
const MIN_PROGRESS_BAR_PERCENT = 2;
const POPOUT_WIDTH_PX = 296;
const POPOUT_EXIT_MS = 65;
// Bounds embeds spent on titles whose first trailers refuse embedding.
const MAX_TRAILER_ATTEMPTS = 3;
const TRAILER_ARM_MS = 100;
const successfulHoverTrailers = new Map<string, { candidates: string; videoId: string }>();

// Universal resting card width shared across Home, Details ("More like this"), and browse rails.
export const MEDIA_CARD_SLOT_CLASS_NAME = 'w-[174px] md:w-[192px]';
export const MEDIA_CARD_SLOT_WIDTH_PX = 192;

// Universal auto-fill grid sizing shared by Search, Profile Library/History, and Lists
// so cards stay consistent with rails and leave clean breathing room for the 280px hover popout.
export const MEDIA_CARD_GRID_GAP_PX = 16;
export const MEDIA_CARD_GRID_ROW_GAP_PX = 28;
const MEDIA_CARD_GRID_SM_BREAKPOINT_PX = 640;
const MEDIA_CARD_GRID_MIN_WIDTH_PX = 176;
const MEDIA_CARD_GRID_MIN_WIDTH_NARROW_PX = 150;
export const MEDIA_CARD_GRID_CLASS_NAME =
  'grid grid-cols-[repeat(auto-fill,minmax(150px,1fr))] gap-x-4 gap-y-7 sm:grid-cols-[repeat(auto-fill,minmax(176px,1fr))]';

export function getMediaCardGridColumnCount(viewportWidth: number, containerWidth: number): number {
  const minItemWidth =
    viewportWidth >= MEDIA_CARD_GRID_SM_BREAKPOINT_PX
      ? MEDIA_CARD_GRID_MIN_WIDTH_PX
      : MEDIA_CARD_GRID_MIN_WIDTH_NARROW_PX;
  const width = containerWidth > 0 ? containerWidth : viewportWidth;
  return Math.max(
    1,
    Math.floor((width + MEDIA_CARD_GRID_GAP_PX) / (minItemWidth + MEDIA_CARD_GRID_GAP_PX)),
  );
}

// Includes the 10px top margin; reserve room for status before its query resolves.
export const MEDIA_CARD_TEXT_BLOCK_HEIGHT_PX = 88;
const MEDIA_CARD_TEXT_BLOCK_CLASS_NAME = 'mt-2.5 min-h-[78px] px-0.5 space-y-1';
const CARD_ICON_BUTTON_CLASS_NAME =
  'group/collection flex h-9 w-9 shrink-0 items-center justify-center rounded-md transition-[color,background-color,transform] duration-150 ease-out focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/30 not-aria-disabled:active:scale-[0.94] not-aria-disabled:active:bg-white/[0.14] motion-reduce:transition-none motion-reduce:active:scale-100';
const CARD_INACTIVE_ICON_BUTTON_CLASS_NAME =
  'bg-transparent text-zinc-300 not-aria-disabled:hover:bg-white/[0.09] not-aria-disabled:hover:text-white';
type CardPanel = 'details' | 'menu' | 'lists';

// Shared rail callbacks for plain MediaCard rows — stable identities keep HorizontalMediaRail's memo from re-running.
export const mediaCardRailKey = (item: MediaItem) => mediaIdentityKey(item.type, item.id);
export const renderMediaCardRailItem = (item: MediaItem) => <MediaCard item={item} />;

type PopoverAlign = 'left' | 'center' | 'right';
export type PlaybackIntent = 'resume' | 'next-episode' | 'replay';

const PLAYBACK_INTENT_VERB: Record<PlaybackIntent, string> = {
  resume: 'Resume',
  'next-episode': 'Play',
  replay: 'Play again',
};

interface MediaCardProps {
  item: MediaItem;
  currentStatusOverride?: WatchStatus | null;
  isInLibraryOverride?: boolean;
  /** Resting "In Library" line for unstatused saved titles; opt-in so most cards skip the library observer. */
  showLibraryMark?: boolean;
  progress?: number;
  isNewEpisode?: boolean;
  /** Below-title resume line ("S1:E2 · 24m left") — plain string so memo holds. */
  metaLine?: string;
  onPlay?: (event: ReactMouseEvent) => void | Promise<void>;
  playbackIntent?: PlaybackIntent;
  isPlayPending?: boolean;
  onRemoveFromContinue?: (event: ReactMouseEvent) => void;
  /** Surface the remove action names ("Remove from …"). */
  removeFrom?: string;
  /** Resume-row menu extras; their presence replaces the library rows the panel already shows. */
  onPlayNext?: () => void;
  onMarkWatched?: () => void;
  subtitle?: string;
  selectionMode?: boolean;
  isSelected?: boolean;
  onToggleSelect?: (item: MediaItem, shiftKey?: boolean) => void;
}

function ResumeProgressBar({
  progress,
  animateEntrance = false,
  hidden = false,
  remaining,
}: {
  progress?: number;
  animateEntrance?: boolean;
  hidden?: boolean;
  /** Popout artwork hover thickens the strip and names the time left above it. */
  remaining?: { label: string; hidden: boolean };
}) {
  if (progress === undefined || progress < MIN_PROGRESS_BAR_PERCENT) return null;
  return (
    <>
      {remaining && (
        <span
          aria-hidden='true'
          className={cn(
            'pointer-events-none absolute bottom-3 right-2.5 z-20 rounded-[5px] bg-black/70 px-1.5 py-1 text-[11px] font-semibold leading-none tabular-nums text-white/90 opacity-0 transition-opacity duration-300 group-hover/artwork:opacity-100 group-hover/artwork:backdrop-blur-xs motion-reduce:transition-none',
            remaining.hidden &&
              'group-hover/artwork:opacity-0 group-hover/artwork:backdrop-blur-none',
          )}
        >
          {remaining.label}
        </span>
      )}
      <WatchProgressStrip
        percent={progress}
        animateEntrance={animateEntrance}
        className={cn(
          'z-20 h-1',
          remaining &&
            'transition-[height,opacity] duration-200 ease-out group-hover/artwork:h-1.5 motion-reduce:transition-none',
          hidden && 'opacity-0',
        )}
      />
    </>
  );
}

/** "X left" meta lines surface as the popout's remaining-time chip. */
const remainingLabel = (metaLine: string | undefined, hidden: boolean) =>
  metaLine?.endsWith('left') ? { label: metaLine, hidden } : undefined;

function NewEpisodeBadge({ hidden = false }: { hidden?: boolean }) {
  return (
    <span
      className={cn(
        'pointer-events-none absolute left-2 top-2 z-10 flex items-center gap-1.5 rounded-md border border-white/15 bg-zinc-950/92 px-2 py-1 text-[11px] font-medium leading-none text-zinc-100 shadow-sm transition-opacity duration-300 motion-reduce:transition-none',
        hidden && 'opacity-0',
      )}
    >
      <span aria-hidden='true' className='h-1 w-1 rounded-full bg-(--accent-nav)' />
      New episode
    </span>
  );
}

function PlaybackPendingOverlay() {
  return (
    <div
      role='status'
      aria-live='polite'
      className='pointer-events-none absolute inset-0 z-20 bg-linear-to-t from-black/90 via-black/35 to-transparent animate-in fade-in duration-150 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:animate-none'
    >
      <span className='absolute bottom-3 left-3 text-[11.5px] font-medium leading-none text-white/90'>
        Opening…
      </span>
      <div
        aria-hidden='true'
        className='absolute inset-x-0 bottom-0 h-px overflow-hidden bg-white/[0.08]'
      >
        <IndeterminateBar className='bg-(--accent-prog)' />
      </div>
    </div>
  );
}

interface MediaCardPosterProps {
  currentStatus: WatchStatus | null;
  inLibrary: boolean;
  detailsRouteType: PlayerRouteMediaType;
  expanded: boolean;
  expandedContentId: string;
  isNewEpisode?: boolean;
  isPlayPending?: boolean;
  item: MediaItem;
  metaLine?: string;
  onPlay?: (event: ReactMouseEvent) => void | Promise<void>;
  playbackIntent: PlaybackIntent;
  prefetchDetails: () => void;
  progress?: number;
  subtitle?: string;
  selectionMode?: boolean;
  isSelected?: boolean;
  onToggleSelect?: (item: MediaItem, shiftKey?: boolean) => void;
}

function MediaCardPoster({
  currentStatus,
  inLibrary,
  detailsRouteType,
  expanded,
  expandedContentId,
  isNewEpisode,
  isPlayPending = false,
  item,
  metaLine,
  onPlay,
  playbackIntent,
  prefetchDetails,
  progress,
  subtitle,
  selectionMode = false,
  isSelected = false,
  onToggleSelect,
}: MediaCardPosterProps) {
  const detailsPath = buildDetailsRoute(detailsRouteType, item.id);
  const anchorLabel = onPlay
    ? [
        `${playbackIntent === 'next-episode' ? 'Play next episode of' : PLAYBACK_INTENT_VERB[playbackIntent]} ${item.title}`,
        subtitle,
        metaLine,
        isNewEpisode ? 'New episode' : undefined,
      ]
        .filter(Boolean)
        .join(', ')
    : item.title;

  const poster = (
    <div
      className={cn(
        'relative rounded-md bg-zinc-900 shadow-[0_8px_20px_-12px_rgb(0_0_0/0.85)] ring-1 ring-white/[0.08] transition-[box-shadow] duration-100 ease-out motion-reduce:transition-none',
        !selectionMode &&
          'group-hover/card:shadow-[0_12px_26px_-12px_rgb(0_0_0/0.92)] group-hover/card:ring-white/[0.26] group-focus-within/card:ring-white/[0.26]',
        selectionMode &&
          isSelected &&
          'ring-2 ring-(--accent-nav) ring-offset-2 ring-offset-zinc-950',
      )}
    >
      <div
        data-details-artwork
        className='group/artwork relative aspect-2/3 overflow-hidden rounded-md bg-zinc-900 after:pointer-events-none after:absolute after:inset-0 after:z-10 after:rounded-md after:ring-1 after:ring-inset after:ring-white/[0.08] after:shadow-[inset_0_1px_0_rgb(255_255_255/0.12)]'
      >
        <div
          aria-hidden='true'
          className='absolute inset-0 flex items-center justify-center bg-linear-to-b from-zinc-900 to-zinc-950 px-4 text-center'
        >
          <span
            dir='auto'
            className='line-clamp-3 text-sm font-medium leading-relaxed text-zinc-500'
          >
            {item.title}
          </span>
        </div>
        {isHttpUrl(item.poster) ? (
          <RemoteImage
            src={item.poster}
            alt={item.title}
            className='relative h-full w-full bg-zinc-900 object-cover'
            loading='lazy'
            fadeIn
          />
        ) : null}
        <div
          aria-hidden='true'
          className='pointer-events-none absolute inset-x-0 bottom-0 h-1/4 bg-linear-to-t from-black/45 via-black/15 to-transparent'
        />
        {isNewEpisode && <NewEpisodeBadge />}
        {selectionMode && (
          <SelectionCheck
            selected={isSelected}
            className={cn(
              'absolute top-2.5 z-20 size-6 rounded-md transition-[color,background-color,border-color,box-shadow,scale] duration-150 [&_svg]:size-3.5',
              isNewEpisode ? 'right-2.5' : 'left-2.5',
              isSelected
                ? 'shadow-md scale-100'
                : 'border-white/30 bg-black/65 group-hover:border-white/60',
            )}
          />
        )}

        {subtitle && (
          <div className='absolute bottom-2 left-2 z-10 flex max-w-[calc(100%-16px)] items-center gap-1.5 rounded-[5px] border border-white/15 bg-black/88 px-2 py-1 text-xs font-semibold leading-none tabular-nums text-white'>
            {onPlay && <Play aria-hidden='true' className='size-3 shrink-0 fill-current' />}
            {subtitle}
          </div>
        )}

        <ResumeProgressBar
          progress={progress}
          animateEntrance={Boolean(onPlay) && !selectionMode}
          hidden={isPlayPending}
          remaining={remainingLabel(metaLine, false)}
        />
        {!selectionMode && !expanded && isPlayPending && <PlaybackPendingOverlay />}
      </div>
    </div>
  );
  // Fade-through: resting text never crossfades with the popout's differently sized text.
  const typeLabel = mediaTypeLabel(item.type);
  const textBlock = (
    <div
      className={cn(
        MEDIA_CARD_TEXT_BLOCK_CLASS_NAME,
        'transition-opacity motion-reduce:transition-none',
        expanded ? 'opacity-0 duration-0' : 'duration-120 delay-50 ease-out',
      )}
    >
      <p
        dir='auto'
        className='line-clamp-2 [overflow-wrap:anywhere] text-[14.5px] font-semibold leading-[19.5px] tracking-[-0.015em] text-zinc-100/95 transition-colors duration-100 group-hover/card:text-white group-focus-within/card:text-white motion-reduce:transition-none'
      >
        {item.title}
      </p>
      {metaLine ? (
        <p className='truncate text-[12.5px] font-medium leading-4 tabular-nums text-zinc-300/85'>
          {metaLine}
        </p>
      ) : (
        <p className='flex items-center gap-1.5 truncate text-[12.5px] leading-4'>
          {item.displayYear && (
            <>
              <span className='font-medium tabular-nums text-zinc-300/90'>{item.displayYear}</span>
              <span aria-hidden='true' className='text-zinc-600'>
                ·
              </span>
            </>
          )}
          <span className='font-normal text-zinc-400'>{typeLabel}</span>
        </p>
      )}
      {currentStatus ? (
        <p className='flex items-center gap-1.5 pt-0.5 text-[12px] font-medium leading-4 text-zinc-400'>
          <WatchStatusIcon status={currentStatus} className='size-3.5' strokeWidth={2.1} />
          {WATCH_STATUS_LABELS[currentStatus]}
        </p>
      ) : inLibrary ? (
        <p className='flex items-center gap-1.5 pt-0.5 text-[12px] font-medium leading-4 text-zinc-400'>
          <Library aria-hidden='true' className='size-3.5' strokeWidth={2.1} />
          In Library
        </p>
      ) : null}
    </div>
  );

  if (selectionMode) {
    return (
      <button
        type='button'
        aria-label={`${isSelected ? 'Deselect' : 'Select'} ${item.title}`}
        aria-pressed={isSelected}
        className='group block w-full rounded-lg text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40 focus-visible:ring-offset-2 focus-visible:ring-offset-background'
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          onToggleSelect?.(item, event.shiftKey);
        }}
      >
        {poster}
        {textBlock}
      </button>
    );
  }

  return (
    <>
      {/* Plain anchor avoids subscribing every resting card to navigation. */}
      <a
        href={detailsPath}
        data-media-card-poster
        tabIndex={expanded ? -1 : undefined}
        aria-label={anchorLabel}
        aria-controls={expanded ? expandedContentId : undefined}
        aria-busy={isPlayPending || undefined}
        className='block relative rounded-lg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40 focus-visible:ring-offset-2 focus-visible:ring-offset-background'
        onClick={(event) => {
          void onPlay?.(event);
          navigateToDetailsMorph(
            event,
            detailsPath,
            { state: { from: currentPathWithSearch(), previewItem: item } },
            event.currentTarget.querySelector<HTMLElement>('[data-details-artwork]'),
            prefetchDetails,
          );
        }}
        onPointerEnter={(event) => {
          if (!onPlay && event.pointerType !== 'touch') warmDetailsChunk();
        }}
      >
        {poster}
        {!onPlay && textBlock}
      </a>
      {onPlay && textBlock}
    </>
  );
}

function useSyncedState<T>(initialState: T) {
  const [state, setState] = useState(initialState);
  const stateRef = useRef(state);

  const setSyncedState = useCallback((nextState: T) => {
    stateRef.current = nextState;
    setState(nextState);
  }, []);

  return [state, setSyncedState, stateRef] as const;
}

interface MediaCardActionOptions {
  detailsRouteType: PlayerRouteMediaType;
  /** Set only when the caller already knows membership (library tab) — otherwise the surface resolves it on mount. */
  isInLibraryOverride?: boolean;
  isPlayPending?: boolean;
  item: MediaItem;
  launchOwnerMountedRef: RefObject<boolean>;
  onLibraryRemove: () => void;
  onPlay?: (event: ReactMouseEvent) => void | Promise<void>;
  playbackIntent: PlaybackIntent;
  subtitle?: string;
}

// Mounted with the overlay only, so resting cards stay free of the history/library observers and playback hook chain.
function useMediaCardActions(
  {
    detailsRouteType,
    isInLibraryOverride,
    isPlayPending = false,
    item,
    launchOwnerMountedRef,
    onLibraryRemove,
    onPlay,
    playbackIntent,
    subtitle,
  }: MediaCardActionOptions,
  loadHoverData: boolean,
) {
  const detailsPath = buildDetailsRoute(detailsRouteType, item.id);

  const historyQuery = useMediaResumeEntry(item.id, item.type, {
    enabled: !onPlay && loadHoverData,
  });

  const { isInLibrary, libraryActionLabel, libraryError, libraryReady } = useLibraryMembership(
    item.id,
    isInLibraryOverride,
  );

  const collectionActions = useMediaCollectionActions({
    item,
    isInLibrary,
  });
  const { toggleLibrary } = collectionActions;
  const primaryPlayback = useMediaPrimaryPlayback({
    historyEntry: historyQuery.data,
    item,
    launchOwnerMountedRef,
    surface: 'card',
  });

  const primaryActionLabel = onPlay
    ? subtitle
      ? `${PLAYBACK_INTENT_VERB[playbackIntent]} ${subtitle}`
      : playbackIntent === 'next-episode'
        ? 'Play next episode'
        : PLAYBACK_INTENT_VERB[playbackIntent]
    : primaryPlayback.primaryActionLabel;
  const needsHistory =
    !onPlay && !primaryPlayback.canReturnToActivePlayer && !historyQuery.isSuccess;
  const isPrimaryPending =
    isPlayPending ||
    primaryPlayback.isResolvingPrimaryAction ||
    (needsHistory && (historyQuery.isPending || historyQuery.isFetching));

  const handlePrimaryAction = (e: ReactMouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    if (isPrimaryPending) return;
    if (onPlay) {
      void onPlay(e);
      return;
    }

    if (needsHistory) {
      void historyQuery.refetch();
      return;
    }
    void primaryPlayback.handlePrimaryAction();
  };

  const handleToggleLibrary = (event: ReactMouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
    if (!libraryReady || toggleLibrary.isPending) return;
    if (isInLibrary && isInLibraryOverride) onLibraryRemove();
    toggleLibrary.mutate();
  };

  return {
    collectionActions,
    detailsPath,
    handlePrimaryAction,
    handleToggleLibrary,
    isInLibrary,
    isPrimaryPending,
    libraryActionLabel,
    libraryError,
    libraryReady,
    primaryActionLabel,
  };
}

interface MediaCardOverlayProps extends MediaCardActionOptions {
  exiting: boolean;
  expandedContentId: string;
  isNewEpisode?: boolean;
  createListOpen: boolean;
  currentStatus: WatchStatus | null;
  metaLine?: string;
  onCreateListOpenChange: (open: boolean) => void;
  onMarkWatched?: () => void;
  onPanelChange: (panel: CardPanel) => void;
  onPlayNext?: () => void;
  onRemoveFromContinue?: (event: ReactMouseEvent) => void;
  onToggleListPicker: (event: ReactMouseEvent) => void;
  panel: CardPanel;
  popoverAlign: PopoverAlign;
  prefetchDetails: () => void;
  progress?: number;
  removeFrom: string;
}

function useCardTrailer(
  titleKey: string,
  trailers: MediaDetails['trailers'],
  trailersEnabled: boolean,
) {
  const [trailerIndex, setTrailerIndex] = useState(0);
  const skipTrailer = useCallback(() => setTrailerIndex((index) => index + 1), []);
  // Snapshot on open so recording a success cannot reorder the active preview.
  const [successfulTrailer] = useState(() => successfulHoverTrailers.get(titleKey));
  const candidates = trailers?.slice(0, MAX_TRAILER_ATTEMPTS) ?? [];
  const candidateKey = candidates.map((trailer) => trailer.id).join(':');
  const firstTrailerId = candidates[0]?.id;
  if (successfulTrailer?.candidates === candidateKey) {
    const previousIndex = candidates.findIndex(
      (trailer) => trailer.id === successfulTrailer.videoId,
    );
    if (previousIndex > 0) candidates.unshift(...candidates.splice(previousIndex, 1));
  }
  const trailerVideoId = candidates[trailerIndex]?.id;
  const [trailerShowing, setTrailerShowing] = useState(false);
  const onTrailerReveal = useCallback(
    (revealed: boolean) => {
      setTrailerShowing(revealed);
      if (revealed && trailerVideoId) {
        if (trailerVideoId === firstTrailerId) {
          successfulHoverTrailers.delete(titleKey);
        } else {
          boundedMapSet(
            successfulHoverTrailers,
            titleKey,
            { candidates: candidateKey, videoId: trailerVideoId },
            128,
          );
        }
      }
    },
    [candidateKey, firstTrailerId, titleKey, trailerVideoId],
  );

  // A second dwell avoids mounting expensive embeds during quick card hops.
  const [armedVideoId, setArmedVideoId] = useState<string>();
  useEffect(() => {
    setArmedVideoId(undefined);
    setTrailerShowing(false);
    if (!trailerVideoId || !trailersEnabled) return;
    let timer = 0;
    const syncVisibility = () => {
      window.clearTimeout(timer);
      if (document.hidden) {
        setArmedVideoId(undefined);
        setTrailerShowing(false);
      } else {
        timer = window.setTimeout(() => setArmedVideoId(trailerVideoId), TRAILER_ARM_MS);
      }
    };
    syncVisibility();
    document.addEventListener('visibilitychange', syncVisibility);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', syncVisibility);
    };
  }, [trailerVideoId, trailersEnabled]);

  return {
    trailerVideoId: trailersEnabled && armedVideoId === trailerVideoId ? trailerVideoId : undefined,
    skipTrailer,
    trailerShowing,
    onTrailerReveal,
  };
}

// Expanded-only surface — resting cards stay free of the details/lists/history observers and playback hook chain.
function MediaCardOverlay({
  exiting,
  expandedContentId,
  isNewEpisode,
  createListOpen,
  currentStatus,
  metaLine,
  onCreateListOpenChange,
  onMarkWatched,
  onPanelChange,
  onPlayNext,
  onRemoveFromContinue,
  onToggleListPicker,
  panel,
  popoverAlign,
  prefetchDetails,
  progress,
  removeFrom,
  ...actionOptions
}: MediaCardOverlayProps) {
  const { detailsRouteType, item, onPlay } = actionOptions;
  const [dwelled, setDwelled] = useState(false);
  useEffect(() => {
    if (exiting || dwelled) return;
    const timer = window.setTimeout(() => setDwelled(true), HOVER_DATA_DWELL_MS);
    return () => window.clearTimeout(timer);
  }, [exiting, dwelled]);
  const loadHoverData = dwelled && !exiting;

  const {
    collectionActions,
    detailsPath,
    handlePrimaryAction,
    handleToggleLibrary,
    isInLibrary,
    isPrimaryPending,
    libraryActionLabel,
    libraryError,
    libraryReady,
    primaryActionLabel,
  } = useMediaCardActions(actionOptions, loadHoverData);
  const { addItemToNewList, toggleLibrary } = collectionActions;

  // The id guard avoids a doomed IPC (Rust rejects empty ids); card payload only — hover never needs episodes.
  const cardDetailsOptions = api.cardDetailsQueryOptions(detailsRouteType, item.id);
  const { data: details, isPending: isDetailsPending } = useQuery({
    ...cardDetailsOptions,
    queryFn: async (context) =>
      (await pendingDetailsPrefetch(detailsRouteType, item.id))?.details ??
      cardDetailsOptions.queryFn!(context),
    enabled: loadHoverData && !!item.id.trim(),
  });
  const artworkRef = useRef<HTMLDivElement>(null);

  const { data: lists } = useListSummaries(item.id, {
    enabled: !exiting && (dwelled || panel === 'lists'),
  });

  const ratingScore = details?.ratingPercent;
  // Hold the opening title width until the popout closes, even if details arrive unrated.
  const [reserveRatingSpace] = useState(isDetailsPending && !!item.id.trim());
  const runtime = details?.runtime;
  const genrePills = primaryGenrePills(item.genres, details?.genres);
  const synopsis = details?.description || item.description;
  // Catalog genres paint with the card; details-sourced ones arrive late like the rating badge.
  const lateGenrePills = genrePills.length > 0 && !item.genres?.length;

  // Reduced-motion CSS cannot stop playback inside an iframe.
  const { session } = usePlayerSession();
  const reducedMotion = useSyncExternalStore(subscribeReducedMotion, prefersReducedMotion);
  const trailersEnabled =
    useTrailerPreviews() && !session && !reducedMotion && !exiting && panel === 'details';

  const { trailerVideoId, skipTrailer, trailerShowing, onTrailerReveal } = useCardTrailer(
    mediaCardRailKey(item),
    details?.trailers,
    trailersEnabled,
  );
  // A still pointer over a playing trailer fades the remaining artwork chrome.
  const { idle: pointerIdle, wake: wakePointer } = usePointerIdle();
  const hideableTrailer = trailersEnabled && trailerShowing;
  useEffect(() => {
    if (hideableTrailer) wakePointer();
  }, [hideableTrailer, wakePointer]);
  const hideArtworkChrome = hideableTrailer && pointerIdle;
  const menu = useDelayedUnmount(panel === 'menu', INLINE_MENU_EXIT_MS);
  const closeMenu = () => onPanelChange('details');
  const hasResumeActions = !!(onPlayNext || onMarkWatched);

  // Show catalog poster immediately when no catalog backdrop exists, then crossfade details backdrop over it.
  const hasCatalogBackdrop = isHttpUrl(item.backdrop);
  const backdropLayers = [
    ...new Set(
      [item.backdrop, !hasCatalogBackdrop ? item.poster : undefined, details?.backdrop].filter(
        isHttpUrl,
      ),
    ),
  ];
  const { visibleLayers: visibleBackdropLayers, onTopLayerReady: onTopBackdropReady } =
    useSettledImageLayers(backdropLayers);

  // Hand Details the exact backdrop already cached on this hover card so frame 1 paints at full opacity.
  const openDetails = (event: ReactMouseEvent<HTMLAnchorElement>) =>
    navigateToDetailsMorph(
      event,
      detailsPath,
      {
        state: {
          from: currentPathWithSearch(),
          previewItem: {
            ...item,
            backdrop: backdropLayers[backdropLayers.length - 1] ?? item.backdrop,
          },
        },
      },
      artworkRef.current,
      prefetchDetails,
    );

  const isInAnyList = lists?.some((list) => list.contains_item) ?? false;

  return (
    <>
      {/* Center without transforming the text layer. */}
      <div
        id={expandedContentId}
        role='group'
        aria-label={`Actions for ${item.title}`}
        inert={exiting}
        className={cn(
          'absolute top-0 z-20 flex max-h-full max-w-[86vw] select-none flex-col overflow-hidden rounded-lg border border-white/[0.09] bg-[#101013] shadow-[0_24px_56px_-12px_rgb(0_0_0/0.94),0_6px_18px_-6px_rgb(0_0_0/0.75)] -outline-offset-2 group-has-[[data-media-card-poster]:focus-visible]/card:outline-2 group-has-[[data-media-card-poster]:focus-visible]/card:outline-white/40 motion-reduce:animate-none',
          exiting ? 'pointer-events-none animate-card-popout-out' : 'animate-card-popout-in',
          popoverAlign === 'left' && 'left-0',
          popoverAlign === 'right' && 'right-0',
          popoverAlign === 'center' && 'left-1/2',
        )}
        style={{
          width: POPOUT_WIDTH_PX,
          marginLeft:
            popoverAlign === 'center' ? `calc(min(${POPOUT_WIDTH_PX}px, 86vw) / -2)` : undefined,
        }}
        onPointerMove={hideableTrailer ? wakePointer : undefined}
      >
        <div
          ref={artworkRef}
          className={cn(
            'group/artwork relative aspect-16/9 w-full shrink-0 overflow-hidden bg-zinc-900 transition-[max-height] duration-200 ease-out after:pointer-events-none after:absolute after:inset-0 after:z-10 after:shadow-[inset_0_1px_0_rgb(255_255_255/0.12)] motion-reduce:transition-none',
            panel === 'lists' ? 'max-h-14 border-b border-white/[0.08]' : 'max-h-[166.5px]',
          )}
        >
          {visibleBackdropLayers.map((src, index) => (
            <RemoteImage
              key={src}
              src={src}
              fallbackSrc={
                src === backdropLayers[0] && isHttpUrl(item.poster) ? item.poster : undefined
              }
              alt=''
              className='absolute inset-0 h-full w-full object-cover'
              loading='eager'
              fadeIn
              onFadeReady={
                visibleBackdropLayers.length > 1 && index === visibleBackdropLayers.length - 1
                  ? onTopBackdropReady
                  : undefined
              }
            />
          ))}
          {trailerVideoId && (
            <HoverTrailerPreview
              key={trailerVideoId}
              videoId={trailerVideoId}
              onUnavailable={skipTrailer}
              onRevealChange={onTrailerReveal}
            />
          )}
          <div
            aria-hidden='true'
            className={cn(
              'pointer-events-none absolute inset-x-0 bottom-0 h-20 bg-linear-to-t from-[#101013] via-[#101013]/65 to-transparent transition-opacity duration-500 ease-out motion-reduce:transition-none',
              hideArtworkChrome && 'opacity-0',
            )}
          />
          {isNewEpisode && panel !== 'lists' && <NewEpisodeBadge hidden={hideArtworkChrome} />}
          <a
            href={detailsPath}
            className='absolute inset-0'
            tabIndex={-1}
            aria-hidden
            onClick={(event) => {
              void onPlay?.(event);
              openDetails(event);
            }}
          />
          {panel !== 'lists' &&
            (isPrimaryPending ? (
              <PlaybackPendingOverlay />
            ) : (
              <ResumeProgressBar
                progress={progress}
                remaining={remainingLabel(metaLine, hideArtworkChrome)}
              />
            ))}
          {onRemoveFromContinue && !menu.mounted && panel !== 'lists' && (
            <button
              type='button'
              aria-label={`Remove ${item.title} from ${removeFrom}`}
              className={cn(
                'absolute right-2 top-2 z-10 flex h-9 w-9 items-center justify-center rounded-md bg-black/55 text-zinc-300 backdrop-blur-xs transition-[color,background-color,opacity] duration-300 hover:bg-black/75 hover:text-red-300 focus-visible:opacity-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40 motion-reduce:transition-none',
                hideArtworkChrome && 'opacity-0',
              )}
              onClick={onRemoveFromContinue}
            >
              <Trash2 className='h-3.5 w-3.5' />
            </button>
          )}
        </div>

        <div
          className={cn(
            'relative flex min-h-0 flex-1 flex-col',
            panel === 'lists'
              ? 'overflow-hidden'
              : 'overflow-y-auto [scrollbar-gutter:stable_both-edges]',
          )}
        >
          {panel === 'lists' ? (
            <div
              data-media-card-picker
              className='page-enter relative z-10 flex min-h-0 flex-1 flex-col px-2.5 pb-2.5 pt-2'
            >
              <div className='mb-1.5 flex shrink-0 items-center gap-1.5'>
                <button
                  type='button'
                  aria-label='Back to actions'
                  className='flex h-8 w-8 shrink-0 items-center justify-center rounded-md text-zinc-400 transition-colors duration-150 hover:bg-white/10 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/30'
                  onClick={onToggleListPicker}
                >
                  <ChevronLeft className='h-4 w-4' />
                </button>
                <span className='text-[14px] font-semibold text-white'>Add to List</span>
              </div>

              <Suspense
                fallback={
                  <p role='status' className='p-3 text-[13px] leading-5 text-zinc-400'>
                    Loading lists…
                  </p>
                }
              >
                <SaveToCollectionPanel
                  item={item}
                  isInLibrary={isInLibrary}
                  actions={collectionActions}
                  onCreateList={() => onCreateListOpenChange(true)}
                />
              </Suspense>
            </div>
          ) : (
            <>
              <div className='sticky top-0 z-30 shrink-0 bg-[#101013] px-3.5 pb-2.5 pt-2'>
                {/* Facts hug the title so a one-line title leaves no dead band above the actions. */}
                <div className='flex flex-col gap-1'>
                  <div className='flex items-start justify-between gap-2'>
                    {menu.mounted && (
                      <button
                        type='button'
                        aria-label='Back to title summary'
                        onClick={closeMenu}
                        className='-ml-1 -mt-1 flex size-8 shrink-0 items-center justify-center rounded-md text-zinc-400 transition-colors hover:bg-white/[0.07] hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/30 motion-reduce:transition-none'
                      >
                        <ChevronLeft aria-hidden='true' className='size-4' />
                      </button>
                    )}
                    <h3
                      dir='auto'
                      className='min-w-0 flex-1 text-[15px] font-semibold leading-5 tracking-[-0.015em] text-white line-clamp-2 [overflow-wrap:anywhere]'
                    >
                      {currentStatus && (
                        <WatchStatusIcon
                          status={currentStatus}
                          className='me-1.5 inline-block size-3.5 align-[-2px]'
                          strokeWidth={2.1}
                        />
                      )}
                      {/* Every other target on a resume card plays — the title link is the non-play path to details. */}
                      <a
                        href={detailsPath}
                        className='rounded-xs decoration-white/30 underline-offset-4 hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/40'
                        onClick={openDetails}
                      >
                        {item.title}
                      </a>
                    </h3>
                    {(ratingScore !== undefined || reserveRatingSpace) && (
                      <div className='flex w-12 shrink-0 justify-end pt-0.5'>
                        {ratingScore !== undefined && (
                          <span
                            className={cn(
                              'flex items-center gap-1 text-[12px] font-semibold leading-none tabular-nums animate-in fade-in duration-200 motion-reduce:animate-none',
                              ratingToneClassName(ratingScore),
                            )}
                          >
                            <Star aria-hidden='true' className='size-3 fill-current' />
                            {ratingScore}%
                          </span>
                        )}
                      </div>
                    )}
                  </div>

                  {/* One fixed-height line: runtime/genres arrive async, so a growing row would shift
                    the actions out from under the cursor. A genre that doesn't fit wraps out of view whole. */}
                  <div className='flex h-[18px] flex-wrap content-start items-center gap-x-1.5 overflow-hidden text-[12.5px] font-normal leading-[18px] whitespace-nowrap text-zinc-400'>
                    <span className='font-medium text-zinc-200'>{mediaTypeLabel(item.type)}</span>
                    {item.displayYear && (
                      <>
                        <span className='text-zinc-600'>·</span>
                        <span className='tabular-nums text-zinc-300/90'>{item.displayYear}</span>
                      </>
                    )}
                    {runtime && (
                      <>
                        <span className='text-zinc-600'>·</span>
                        <span className='tabular-nums animate-in fade-in duration-300'>
                          {runtime}
                        </span>
                      </>
                    )}
                    {metaLine && (
                      <>
                        <span className='text-zinc-600'>·</span>
                        <span className='font-medium tabular-nums text-(--accent-prog)'>
                          {metaLine}
                        </span>
                      </>
                    )}
                    {genrePills.map((genre) => {
                      const genrePath = searchGenrePath(item.type, genre);
                      return (
                        <a
                          key={genre}
                          href={genrePath}
                          onClick={(event) => navigateOnAnchorClick(event, genrePath)}
                          className={cn(
                            'flex items-center gap-x-1.5 rounded-xs text-zinc-400 transition-colors duration-150 hover:text-zinc-100 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/40',
                            lateGenrePills && 'animate-in fade-in duration-300',
                          )}
                        >
                          <span aria-hidden='true' className='text-zinc-600'>
                            ·
                          </span>
                          {genre}
                        </a>
                      );
                    })}
                  </div>
                </div>
              </div>
              <div className='grid min-w-0'>
                <div
                  inert={menu.mounted}
                  className={cn(
                    'col-start-1 row-start-1 flex flex-col gap-2.5 px-3.5 pb-3.5 transition-opacity duration-150 ease-out motion-reduce:transition-none',
                    menu.mounted && 'invisible pointer-events-none opacity-0 duration-0',
                  )}
                >
                  <div className='flex items-center gap-2'>
                    <button
                      type='button'
                      data-media-card-primary
                      className='play-action-primary flex h-9 min-w-0 flex-1 items-center justify-center gap-1.5 rounded-md px-2.5 text-[13.5px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60 focus-visible:ring-offset-2 focus-visible:ring-offset-[#101013] aria-disabled:cursor-default aria-disabled:opacity-70 motion-reduce:transition-none'
                      onPointerEnter={warmPlayerChunk}
                      onFocus={warmPlayerChunk}
                      onClick={handlePrimaryAction}
                      aria-disabled={isPrimaryPending || undefined}
                      aria-busy={isPrimaryPending || undefined}
                    >
                      <Play aria-hidden='true' className='h-4 w-4 shrink-0 fill-current' />
                      <span className='truncate'>
                        {isPrimaryPending ? 'Opening…' : primaryActionLabel}
                      </span>
                    </button>

                    <button
                      type='button'
                      className={cn(
                        CARD_ICON_BUTTON_CLASS_NAME,
                        isInLibrary
                          ? 'accent-lattice-soft hover:bg-[rgb(var(--accent-act-rgb)/0.14)]'
                          : CARD_INACTIVE_ICON_BUTTON_CLASS_NAME,
                      )}
                      aria-label={libraryActionLabel}
                      aria-busy={
                        toggleLibrary.isPending || (!libraryReady && !libraryError) || undefined
                      }
                      // Disabling a focused control would blur and collapse the card.
                      aria-disabled={!libraryReady || toggleLibrary.isPending || undefined}
                      onClick={handleToggleLibrary}
                    >
                      <Heart
                        aria-hidden='true'
                        className={cn(
                          'size-4 transition-[fill,color] duration-150 motion-reduce:transition-none',
                          isInLibrary
                            ? 'fill-current'
                            : 'fill-transparent group-hover/collection:fill-white/10',
                        )}
                      />
                    </button>

                    <button
                      type='button'
                      className={cn(
                        CARD_ICON_BUTTON_CLASS_NAME,
                        isInAnyList
                          ? 'bg-white/[0.1] text-white hover:bg-white/[0.15]'
                          : CARD_INACTIVE_ICON_BUTTON_CLASS_NAME,
                      )}
                      aria-label='Add to List'
                      aria-pressed={isInAnyList}
                      onPointerEnter={warmSaveToCollectionChunk}
                      onFocus={warmSaveToCollectionChunk}
                      onClick={onToggleListPicker}
                    >
                      <Bookmark
                        aria-hidden='true'
                        className={cn(
                          'h-4 w-4 transition-[fill,color] duration-150 motion-reduce:transition-none',
                          isInAnyList
                            ? 'fill-current'
                            : 'fill-transparent group-hover/collection:fill-white/10',
                        )}
                      />
                    </button>
                  </div>

                  {synopsis && (
                    <p
                      dir='auto'
                      className='text-[12.5px] leading-[18.5px] text-zinc-400 line-clamp-2'
                    >
                      {synopsis}
                    </p>
                  )}
                </div>
                {/* Both panels share a grid cell so actions can grow without squeezing into the synopsis. */}
                <InlineMenu
                  presence={menu}
                  label={`More actions for ${item.title}`}
                  layout='flow'
                  className='col-start-1 row-start-1 self-start bg-[#101013] pt-0'
                  onAction={closeMenu}
                  actions={[
                    onPlayNext && {
                      key: 'play-next',
                      label: 'Play next episode',
                      icon: SkipForward,
                      disabled: isPrimaryPending,
                      onWarm: warmPlayerChunk,
                      onSelect: onPlayNext,
                    },
                    onMarkWatched && {
                      key: 'mark-watched',
                      label: 'Mark watched',
                      icon: Check,
                      onSelect: onMarkWatched,
                    },
                    !hasResumeActions && {
                      key: 'library',
                      label: libraryActionLabel,
                      icon: Library,
                      disabled: !libraryReady || toggleLibrary.isPending,
                      onSelect: handleToggleLibrary,
                    },
                    !hasResumeActions && {
                      key: 'lists',
                      label: 'Add to list',
                      icon: Bookmark,
                      keepOpen: true,
                      onWarm: warmSaveToCollectionChunk,
                      onSelect: onToggleListPicker,
                    },
                    onRemoveFromContinue && {
                      key: 'remove',
                      label: `Remove from ${removeFrom}`,
                      icon: Trash2,
                      destructive: true,
                      onSelect: onRemoveFromContinue,
                    },
                  ]}
                />
              </div>
            </>
          )}
        </div>
      </div>

      {/* Create-list dialog mounts only when opened so hover overlays skip Radix Dialog + mutation setup. */}
      {createListOpen && (
        <Suspense fallback={null}>
          <CreateListDialog
            open={createListOpen}
            onOpenChange={onCreateListOpenChange}
            onCreated={addItemToNewList}
          />
        </Suspense>
      )}
    </>
  );
}

// Virtualized parents recreate cards as the visible range moves. Skip retained cards with unchanged props.
export const MediaCard = memo(function MediaCard({
  item,
  currentStatusOverride,
  isInLibraryOverride,
  showLibraryMark = false,
  progress,
  isNewEpisode,
  metaLine,
  onPlay,
  playbackIntent = 'resume',
  onRemoveFromContinue,
  removeFrom = 'watch history',
  onPlayNext,
  onMarkWatched,
  subtitle,
  isPlayPending = false,
  selectionMode = false,
  isSelected = false,
  onToggleSelect,
}: MediaCardProps) {
  const expandedContentId = useId();
  const detailsRouteType = resolvePlayerRouteMediaType(item.type);
  const queryClient = useQueryClient();
  const prefetchDetails = () =>
    prefetchDetailsOnOpen(queryClient, { mediaId: item.id, mediaType: detailsRouteType });

  const [expanded, setExpanded, expandedRef] = useSyncedState(false);
  const [popoverAlign, setPopoverAlign] = useState<PopoverAlign>('center');
  const [panel, setPanelState, panelRef] = useSyncedState<CardPanel>('details');
  const [createListOpen, setCreateListOpenState, createListOpenRef] = useSyncedState(false);
  const previousPanelRef = useRef(panel);
  const cardRef = useRef<HTMLElement>(null);
  const launchOwnerMountedRef = useMountedRef();
  const expandTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const stopWaitingForHoverScroll = useRef<(() => void) | null>(null);
  const restoringFocusRef = useRef(false);
  const hoverFocusRef = useRef(false);

  const clearExpandTimer = useCallback(() => {
    clearTimer(expandTimer);
    stopWaitingForHoverScroll.current?.();
    stopWaitingForHoverScroll.current = null;
  }, []);

  const hasLockedCardInteraction = () =>
    panelRef.current !== 'details' || createListOpenRef.current;

  const collapseCard = useCallback(() => {
    clearExpandTimer();
    if (expandedRef.current) lastCardCollapseAt = Date.now();
    setExpanded(false);
    setPanelState('details');
  }, [clearExpandTimer, expandedRef, setExpanded, setPanelState]);

  const prepareRemovalFocus = () => {
    const card = cardRef.current;
    const collection = card?.closest<HTMLElement>(
      '[data-media-scroller], [data-collection-selection]',
    );
    if (!card || !collection || !card.contains(document.activeElement)) return;

    const cards = Array.from(collection.querySelectorAll('article'));
    const index = cards.indexOf(card);
    const section =
      collection.closest<HTMLElement>('[data-resume-section], [role="tabpanel"]') ?? collection;
    let target =
      cards[index + 1]?.querySelector<HTMLElement>('[data-media-card-poster]') ??
      cards[index - 1]?.querySelector<HTMLElement>('[data-media-card-poster]') ??
      collection.querySelector<HTMLElement>('input');
    for (let scope: HTMLElement | null = section; !target && scope; scope = scope.parentElement) {
      target = scope.querySelector<HTMLElement>('h1, h2');
    }
    const focusTarget = target ?? section;
    if (focusTarget.tabIndex < 0) focusTarget.tabIndex = -1;
    focusTarget.focus({ preventScroll: true });
  };

  const handleRemoveFromHistory = (event: ReactMouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
    prepareRemovalFocus();
    onRemoveFromContinue?.(event);
    collapseCard();
  };

  // A watched row leaves or advances in the rail, so focus moves on like a removal.
  const handleMarkWatched = () => {
    prepareRemovalFocus();
    onMarkWatched?.();
    collapseCard();
  };

  // Pin the popout toward the side with room, measured vs the rail scrollport or the window (grids).
  const resolvePopoverAlign = (): PopoverAlign => {
    const card = cardRef.current;
    if (!card) {
      return 'center';
    }

    const overlayWidth = Math.min(POPOUT_WIDTH_PX, window.innerWidth * 0.86);
    const overhang = Math.max(0, (overlayWidth - card.offsetWidth) / 2);
    const cardRect = card.getBoundingClientRect();
    const scroller = card.closest('[data-media-scroller]');
    const bounds = scroller
      ? scroller.getBoundingClientRect()
      : { left: 8, right: window.innerWidth - 8 };

    if (cardRect.left - overhang < bounds.left + 2) {
      return 'left';
    }

    if (cardRect.right + overhang > bounds.right - 2) {
      return 'right';
    }

    return 'center';
  };

  const expandCard = () => {
    clearExpandTimer();
    warmDetailsChunk();
    setPopoverAlign(resolvePopoverAlign());
    setExpanded(true);
  };

  const scheduleExpand = (fromPointer: boolean) => {
    // Escape restores poster focus without immediately reopening the card.
    if (selectionMode || expanded || restoringFocusRef.current) return;
    // Hover focus can inherit an earlier keyboard ring; track its owner here.
    hoverFocusRef.current = !cardRef.current?.contains(document.activeElement);
    clearExpandTimer();
    const delay =
      Date.now() - lastCardCollapseAt < HOVER_CHAIN_WINDOW_MS
        ? HOVER_CHAIN_DELAY_MS
        : HOVER_EXPAND_DELAY_MS;
    expandTimer.current = setTimeout(expandCard, delay);
    if (!fromPointer || !hoverFocusRef.current) return;

    // A stationary pointer crosses cards as their scroll container moves underneath it.
    const deferUntilStill = (event: Event) => {
      const card = cardRef.current;
      const scroller = event.target;
      if (
        scroller !== document &&
        !(card && scroller instanceof Element && scroller !== card && scroller.contains(card))
      )
        return;
      clearTimer(expandTimer);
      expandTimer.current = setTimeout(expandCard, HOVER_EXPAND_DELAY_MS);
    };
    document.addEventListener('scroll', deferUntilStill, { capture: true, passive: true });
    stopWaitingForHoverScroll.current = () =>
      document.removeEventListener('scroll', deferUntilStill, true);
  };

  // Right-click and the menu keys morph the popout's info panel into actions instead of a detached menu.
  const toggleCardMenu = () => {
    if (!expanded) expandCard();
    setPanelState(panelRef.current === 'menu' ? 'details' : 'menu');
  };

  // The menu is part of the hover surface; only the list picker outlives the pointer.
  const handleMouseLeave = () => {
    if (
      panelRef.current === 'lists' ||
      createListOpenRef.current ||
      (!hoverFocusRef.current && cardRef.current?.querySelector(':focus-visible'))
    )
      return;
    collapseCard();
  };

  const handleBlur = (event: ReactFocusEvent) => {
    if (hasLockedCardInteraction()) return;
    const nextFocus = event.relatedTarget;
    if (nextFocus instanceof Node && cardRef.current && cardRef.current.contains(nextFocus)) {
      hoverFocusRef.current = false;
      return;
    }
    // Pointer leave owns hovered cards: clicks on plain text hand focus to <main>, and unmounting or inert controls drop it.
    if (cardRef.current?.matches(':hover')) return;
    collapseCard();
  };

  useEffect(() => {
    return () => {
      clearExpandTimer();
    };
  }, [clearExpandTimer]);

  useEffect(() => {
    if (selectionMode) collapseCard();
  }, [selectionMode, collapseCard]);

  // The menu and picker lock blur collapse, so interaction elsewhere must dismiss them.
  useEffect(() => {
    if (panel === 'details') return;
    const dismissOutside = (event: Event) => {
      if (createListOpenRef.current) return;
      if (event.target instanceof Node && !cardRef.current?.contains(event.target)) collapseCard();
    };
    document.addEventListener('pointerdown', dismissOutside, true);
    document.addEventListener('focusin', dismissOutside);
    return () => {
      document.removeEventListener('pointerdown', dismissOutside, true);
      document.removeEventListener('focusin', dismissOutside);
    };
  }, [collapseCard, createListOpenRef, panel]);

  const toggleListPicker = (e: ReactMouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    const nextPanel = panelRef.current === 'lists' ? 'details' : 'lists';
    if (nextPanel === 'lists') warmCreateListDialog();
    setPanelState(nextPanel);
  };

  const handleCreateListOpenChange = (open: boolean) => {
    setCreateListOpenState(open);
    if (!open) {
      // Restore the picker lock so the card stays expanded.
      setPanelState('lists');
    }
  };

  // The card isn't a [role="dialog"] — without this a keyboard-opened overlay leaks Esc to the global back
  // gesture. Collapses the menu or picker first, then the card; the portaled create-list dialog owns its own Esc via Radix.
  const handleKeyDown = (event: ReactKeyboardEvent<HTMLElement>) => {
    if (event.defaultPrevented) return;
    if (
      !selectionMode &&
      (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10'))
    ) {
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat) toggleCardMenu();
      return;
    }
    if (event.key !== 'Escape' || !expanded) return;
    if (createListOpenRef.current) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.repeat) return;
    if (panelRef.current !== 'details') {
      setPanelState('details');
      return;
    }
    collapseCard();
    // The overlay unmounts with its focused control — hand focus back to the poster link, not <body>.
    window.requestAnimationFrame(() => {
      restoringFocusRef.current = true;
      cardRef.current?.querySelector<HTMLElement>('a[href]')?.focus({ preventScroll: true });
      restoringFocusRef.current = false;
    });
  };

  useLayoutEffect(() => {
    const panelChanged = previousPanelRef.current !== panel;
    previousPanelRef.current = panel;
    if (!expanded || !panelChanged) return;
    // Pointer-opened menus take focus on the container so no row reads as preselected.
    const target = cardRef.current?.querySelector<HTMLElement>(
      panel === 'lists'
        ? '[data-media-card-picker] button'
        : panel === 'details'
          ? '[data-media-card-primary]'
          : hoverFocusRef.current
            ? '[data-inline-menu]'
            : '[data-inline-menu] [role="menuitem"]:not([aria-disabled="true"])',
    );
    target?.focus({ preventScroll: true });
  }, [expanded, panel]);

  const { data: resolvedCurrentStatus = null } = useItemWatchStatus(item.id, {
    enabled: currentStatusOverride === undefined,
  });
  const currentStatus =
    currentStatusOverride !== undefined ? currentStatusOverride : resolvedCurrentStatus;
  const { data: inLibrary = false } = useIsItemInLibrary(item.id, { enabled: showLibraryMark });

  const overlay = useDelayedUnmount(!selectionMode && expanded, POPOUT_EXIT_MS);

  return (
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
    <article
      ref={cardRef}
      data-media-card-expanded={(!selectionMode && expanded) || undefined}
      className={cn('group/card relative', overlay.exiting ? 'z-20' : overlay.mounted && 'z-30')}
      aria-label={item.title}
      onPointerEnter={(event) => {
        if (event.pointerType !== 'touch') scheduleExpand(true);
      }}
      onPointerLeave={handleMouseLeave}
      onPointerCancel={handleMouseLeave}
      onFocus={(event) => {
        if (event.target instanceof HTMLElement && event.target.matches(':focus-visible'))
          scheduleExpand(false);
      }}
      onBlur={handleBlur}
      onKeyDownCapture={() => {
        hoverFocusRef.current = false;
      }}
      onKeyDown={handleKeyDown}
      onContextMenu={(event) => {
        // Portaled descendants (the create-list dialog) keep their own context menu.
        if (selectionMode || !event.currentTarget.contains(event.target as Node)) return;
        event.preventDefault();
        // Keyboard-raised context menus already toggled on keydown.
        if (event.button !== 2) return;
        hoverFocusRef.current = true;
        toggleCardMenu();
      }}
    >
      <div
        className={cn(
          'transition-opacity duration-75 ease-out motion-reduce:transition-none',
          !selectionMode && expanded && 'pointer-events-none opacity-0',
        )}
      >
        <MediaCardPoster
          currentStatus={currentStatus}
          inLibrary={showLibraryMark && inLibrary}
          detailsRouteType={detailsRouteType}
          expanded={!selectionMode && expanded}
          expandedContentId={expandedContentId}
          isNewEpisode={isNewEpisode}
          isPlayPending={isPlayPending}
          item={item}
          metaLine={metaLine}
          onPlay={onPlay}
          playbackIntent={playbackIntent}
          prefetchDetails={prefetchDetails}
          progress={progress}
          subtitle={subtitle}
          selectionMode={selectionMode}
          isSelected={isSelected}
          onToggleSelect={onToggleSelect}
        />
      </div>

      {overlay.mounted && (
        <MediaCardOverlay
          exiting={overlay.exiting}
          expandedContentId={expandedContentId}
          isNewEpisode={isNewEpisode}
          createListOpen={createListOpen}
          currentStatus={currentStatus}
          detailsRouteType={detailsRouteType}
          isInLibraryOverride={isInLibraryOverride}
          isPlayPending={isPlayPending}
          item={item}
          launchOwnerMountedRef={launchOwnerMountedRef}
          metaLine={metaLine}
          onCreateListOpenChange={handleCreateListOpenChange}
          onLibraryRemove={prepareRemovalFocus}
          onMarkWatched={onMarkWatched ? handleMarkWatched : undefined}
          onPanelChange={setPanelState}
          onPlay={onPlay}
          onPlayNext={onPlayNext}
          panel={panel}
          playbackIntent={playbackIntent}
          onRemoveFromContinue={onRemoveFromContinue ? handleRemoveFromHistory : undefined}
          onToggleListPicker={toggleListPicker}
          popoverAlign={popoverAlign}
          prefetchDetails={prefetchDetails}
          progress={progress}
          removeFrom={removeFrom}
          subtitle={subtitle}
        />
      )}
    </article>
  );
});

export function MediaCardSkeleton() {
  return (
    <div aria-hidden='true' className='animate-pulse motion-reduce:animate-none'>
      <div className='aspect-2/3 rounded-md border border-white/5 bg-zinc-900/50' />
      <div className={MEDIA_CARD_TEXT_BLOCK_CLASS_NAME}>
        <div className='h-4 w-3/4 rounded-md bg-zinc-900/45' />
        <div className='h-3.5 w-1/2 rounded-md bg-zinc-900/30' />
      </div>
    </div>
  );
}
