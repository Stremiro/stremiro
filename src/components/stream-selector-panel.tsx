import {
  Check,
  ChevronLeft,
  ChevronRight,
  FileVideo,
  Loader2,
  Magnet,
  RotateCcw,
  SlidersHorizontal,
  TriangleAlert,
  X,
} from 'lucide-react';
import { type Range, useVirtualizer } from '@tanstack/react-virtual';
import {
  Fragment,
  type Dispatch,
  type ReactNode,
  type RefObject,
  type SetStateAction,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { RemoteImage } from '@/components/remote-image';
import { EpisodeThumb } from '@/components/episode-thumb';
import { StatePanel } from '@/components/state-panel';
import { Button } from '@/components/ui/button';
import { DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { SearchInput } from '@/components/ui/search-input';
import { IndeterminateBar } from '@/components/ui/skeleton';
import { focusedRowRange } from '@/components/window-virtualized-stack';
import { useFailedSrc } from '@/hooks/use-failed-src';
import { useAppUiPreferences } from '@/hooks/use-app-ui-preferences';
import { useLocalDay } from '@/hooks/use-local-day';
import { useSlidingIndicator } from '@/hooks/use-sliding-indicator';
import {
  type AddonStream,
  type AddonStreamResolution,
  type Episode,
  type StreamSelectorBatch,
  type StreamSelectorPreferences,
  type StreamSelectorQuality,
  type StreamSelectorSort,
  type StreamSelectorStats,
  type StreamSourceSummary,
  type WatchProgress,
  type TitleWatchProgress,
} from '@/lib/api';
import { handleRovingGroupKeyDown, isPlainKeyEvent, whenRowMounted } from '@/lib/dom';
import {
  episodeMatchesCoordinates,
  isEpisodeSpoiler,
  type NextEpisodeStreamCoordinates,
} from '@/lib/episode-stream-target';
import { getWatchProgressPercent, MIN_RESUME_POSITION_SECS } from '@/lib/history-playback';
import { RESOLUTION_LABELS, type StreamBatchCounts } from '@/lib/stream-selector-utils';
import { formatAirDate } from '@/lib/schedule-dates';
import {
  cn,
  formatSeasonEpisode,
  formatTime,
  getEpisodeTitle,
  isHttpUrl,
  pluralize,
} from '@/lib/utils';

const SELECTOR_SEGMENT_BASE_CLASS =
  'h-8 px-2.5 rounded-md text-[13px] font-semibold transition-[background-color,color,box-shadow] duration-150 leading-none whitespace-nowrap focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/30 motion-reduce:transition-none';
const SELECTOR_SEGMENT_INACTIVE_CLASS =
  'text-zinc-400 not-aria-disabled:hover:bg-white/[0.04] not-aria-disabled:hover:text-zinc-200';

// Filters use the app accent; only Quality keeps its own hue, echoing the violet 4K badge it sorts by.
const SORT_OPTIONS: SegmentOption<StreamSelectorSort>[] = [
  { value: 'smart', label: 'Smart' },
  {
    value: 'quality',
    label: 'Quality',
    activeClass: 'bg-violet-500/25',
    activeTextClass: 'text-violet-300',
  },
  { value: 'seeds', label: 'Seeds' },
];
const QUALITY_OPTIONS: ReadonlyArray<[StreamSelectorQuality, string]> = [
  ['all', 'All'],
  ...(Object.entries(RESOLUTION_LABELS) as [AddonStreamResolution, string][]),
];

interface SegmentOption<T extends string> {
  value: T;
  label: string;
  count?: number;
  /** Defaults to the app-accent filter treatment. */
  activeClass?: string;
  activeTextClass?: string;
}

function SegmentGroup<T extends string>({
  label,
  leading,
  onChange,
  options,
  isResolving,
  value,
}: {
  label: string;
  leading?: ReactNode;
  onChange: (value: T) => void;
  options: SegmentOption<T>[];
  isResolving: boolean;
  value: T;
}) {
  const groupRef = useRef<HTMLDivElement>(null);
  const optionRefs = useRef(new Map<T, HTMLButtonElement>());
  const indicator = useSlidingIndicator(value, groupRef, optionRefs);
  const selectedOption = options.find((option) => option.value === value);

  return (
    <div
      ref={groupRef}
      role='radiogroup'
      aria-label={label}
      className='relative isolate flex shrink-0 items-center gap-px rounded-lg border border-white/[0.06] bg-black/45 p-0.5'
    >
      {indicator && (
        <span
          aria-hidden='true'
          className={cn(
            'nav-sliding-pill pointer-events-none absolute left-0 top-0 rounded-md shadow-xs',
            selectedOption?.activeClass ?? 'bg-[rgb(var(--accent-nav-rgb)/0.16)]',
          )}
          style={{
            width: indicator.width,
            height: indicator.height,
            transform: `translate3d(${indicator.left}px, ${indicator.top}px, 0)`,
          }}
        />
      )}
      {leading}
      {options.map((option) => (
        <button
          key={option.value}
          ref={(node) => {
            if (node) optionRefs.current.set(option.value, node);
            else optionRefs.current.delete(option.value);
          }}
          type='button'
          role='radio'
          aria-checked={value === option.value}
          tabIndex={value === option.value ? 0 : -1}
          aria-disabled={isResolving || undefined}
          onKeyDown={handleRovingGroupKeyDown}
          onFocus={(event) => {
            if (event.currentTarget.matches(':focus-visible')) {
              event.currentTarget.scrollIntoView({ block: 'nearest', inline: 'nearest' });
            }
          }}
          onClick={() => {
            if (isResolving || value === option.value) return;
            onChange(option.value);
          }}
          className={cn(
            SELECTOR_SEGMENT_BASE_CLASS,
            'relative z-10',
            value === option.value
              ? cn(
                  option.activeTextClass ?? 'text-(--accent-nav)',
                  !indicator && (option.activeClass ?? 'bg-[rgb(var(--accent-nav-rgb)/0.16)]'),
                )
              : SELECTOR_SEGMENT_INACTIVE_CLASS,
          )}
        >
          {option.label}
          {option.count !== undefined && (
            <span className='ml-1 opacity-80 font-normal text-[13px] tabular-nums'>
              {option.count}
            </span>
          )}
        </button>
      ))}
    </div>
  );
}

const ROVING_STEP_KEYS = new Map<string, [distance: number, direction: 1 | -1]>([
  ['ArrowDown', [1, 1]],
  ['ArrowUp', [1, -1]],
  ['PageDown', [8, 1]],
  ['PageUp', [8, -1]],
]);

/** Arrow/Page/Home/End target for a roving-tabindex list; null leaves the event untouched. */
export function rovingListTarget(
  event: React.KeyboardEvent,
  bounds: { count: number; first: number; last: number },
  step: (distance: number, direction: 1 | -1) => number,
): number | null {
  if (bounds.count === 0 || !isPlainKeyEvent(event)) return null;
  const move = ROVING_STEP_KEYS.get(event.key);
  if (!move && event.key !== 'Home' && event.key !== 'End') return null;
  event.preventDefault();
  event.stopPropagation();
  return move ? step(...move) : event.key === 'Home' ? bounds.first : bounds.last;
}

function SegmentDivider() {
  return <div className='w-px h-4 bg-white/[0.12] shrink-0' />;
}

interface StreamSelectorHeaderProps {
  backdrop?: string;
  compactOverview: string;
  /** Canonical display coordinates — the kicker's S/E label. */
  episode?: number;
  episodeTitle?: string;
  logo?: string;
  /** `mediaTypeLabel` of the target — the movie kicker fallback. */
  mediaLabel: string;
  onRequestClose: () => void;
  poster?: string;
  season?: number;
  startTime?: number;
  title: string;
}

const HEADER_KICKER_CLASS =
  'text-[11px] font-semibold uppercase tracking-[0.18em] leading-none text-white/50';

export function StreamSelectorHeader({
  backdrop,
  compactOverview,
  episode,
  episodeTitle,
  logo,
  mediaLabel,
  onRequestClose,
  poster,
  season,
  startTime,
  title,
}: StreamSelectorHeaderProps) {
  const [logoSrc, onLogoError] = useFailedSrc(isHttpUrl(logo) ? logo : null);
  const episodeLabel = formatSeasonEpisode(season, episode);
  const srContext = episodeLabel || mediaLabel;
  const playbackLabel =
    startTime !== undefined && Number.isFinite(startTime) && startTime >= 0
      ? startTime < MIN_RESUME_POSITION_SECS
        ? 'Start from the beginning'
        : `Resume from ${formatTime(startTime)}`
      : 'Choose a stream to play';
  return (
    <div className='relative min-h-56 shrink-0 overflow-hidden [@media(max-height:800px)]:min-h-44'>
      {backdrop ? (
        <div className='absolute inset-0 z-0'>
          <RemoteImage
            src={backdrop}
            loading='eager'
            fadeIn
            className='w-full h-full object-cover opacity-40'
            alt=''
          />
          <div
            aria-hidden='true'
            className='absolute inset-0'
            style={{
              background:
                'radial-gradient(65% 95% at 16% 0%, rgb(var(--accent-art-rgb) / 0.12), transparent 72%)',
            }}
          />
          <div className='absolute inset-0 bg-linear-to-t from-zinc-950 via-zinc-950/65 to-zinc-950/15' />
          <div className='absolute inset-0 bg-linear-to-r from-zinc-950/85 via-zinc-950/35 to-transparent' />
        </div>
      ) : (
        <div
          className='absolute inset-0 z-0 bg-zinc-950'
          style={{
            backgroundImage:
              'radial-gradient(65% 95% at 16% 0%, rgb(var(--accent-art-rgb) / 0.1), transparent 72%)',
          }}
        />
      )}

      <button
        type='button'
        onClick={onRequestClose}
        aria-label='Close stream selector'
        aria-keyshortcuts='Escape'
        title='Close (Esc)'
        className='absolute right-4 top-4 z-20 inline-flex h-8 w-8 items-center justify-center rounded-lg border border-white/[0.1] bg-black/50 text-white/70 shadow-[inset_0_1px_0_rgb(255_255_255/0.06)] backdrop-blur-md transition-colors hover:border-white/[0.18] hover:bg-black/70 hover:text-white focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-white/30 motion-reduce:transition-none'
      >
        <X aria-hidden='true' className='h-4 w-4' strokeWidth={2.25} />
      </button>

      <DialogHeader className='relative z-10 flex h-full min-h-56 flex-col justify-end px-6 pb-5 pt-9 text-left [@media(max-height:800px)]:min-h-44 [@media(max-height:800px)]:px-5 [@media(max-height:800px)]:pb-4 [@media(max-height:800px)]:pt-6'>
        <div className='flex items-end gap-5'>
          {poster && (
            <RemoteImage
              src={poster}
              loading='eager'
              fadeIn
              className='hidden h-[132px] w-[88px] shrink-0 rounded-md object-cover shadow-[0_18px_36px_-14px_rgb(0_0_0/0.92)] ring-1 ring-white/15 sm:block [@media(max-height:800px)]:h-[108px] [@media(max-height:800px)]:w-[72px]'
              alt=''
            />
          )}
          <div className='flex min-w-0 flex-1 flex-col gap-1.5 pr-10'>
            {episodeLabel && <p className={HEADER_KICKER_CLASS}>{episodeLabel}</p>}
            <div className='flex min-w-0 items-center'>
              {logoSrc ? (
                <>
                  <RemoteImage
                    src={logoSrc}
                    fadeIn
                    className='max-h-13 w-auto max-w-full object-contain object-left drop-shadow-[0_6px_24px_rgba(0,0,0,0.65)] sm:max-w-80 [@media(max-height:800px)]:max-h-10'
                    alt=''
                    onError={onLogoError}
                  />
                  <DialogTitle className='sr-only'>{title}</DialogTitle>
                </>
              ) : (
                <DialogTitle
                  title={title}
                  className='line-clamp-2 text-[28px] font-bold leading-[1.08] tracking-[-0.025em] text-white [@media(max-height:800px)]:line-clamp-1 [@media(max-height:800px)]:text-[23px]'
                >
                  {title}
                </DialogTitle>
              )}
            </div>
            {episodeTitle && (
              <p
                title={episodeTitle}
                className='truncate text-[15px] font-medium leading-snug text-white/80'
              >
                {episodeTitle}
              </p>
            )}
            <DialogDescription className='text-[13px] font-medium leading-snug text-zinc-300'>
              <span className='sr-only'>Choose a stream source. {srContext}. </span>
              {playbackLabel}
            </DialogDescription>
            {compactOverview && (
              <p className='hidden max-w-2xl line-clamp-2 text-[12.5px] leading-relaxed text-zinc-400 sm:block [@media(max-height:800px)]:line-clamp-1'>
                {compactOverview}
              </p>
            )}
          </div>
        </div>
      </DialogHeader>
    </div>
  );
}

// Matches StreamItem's silhouette so the swap to real rows is a fill-in, not a layout jump.
function StreamRowSkeleton() {
  return (
    <div className='flex items-center gap-3 rounded-lg border border-white/[0.05] bg-white/[0.02] px-3 py-2.5'>
      <div className='h-9 w-9 shrink-0 animate-pulse motion-reduce:animate-none rounded-lg bg-white/[0.05]' />
      <div className='min-w-0 flex-1 space-y-1.5'>
        <div className='flex items-center gap-1.5'>
          <div className='h-3 w-28 animate-pulse motion-reduce:animate-none rounded bg-white/[0.06]' />
          <div className='h-[18px] w-9 animate-pulse motion-reduce:animate-none rounded-md bg-white/[0.05]' />
          <div className='h-[18px] w-12 animate-pulse motion-reduce:animate-none rounded-md bg-white/[0.05]' />
        </div>
        <div className='h-2.5 w-2/3 animate-pulse motion-reduce:animate-none rounded bg-white/[0.04]' />
        <div className='h-2 w-1/3 animate-pulse motion-reduce:animate-none rounded bg-white/[0.03]' />
      </div>
    </div>
  );
}

export function StreamResultsStatus({
  resultCount,
  pendingSourceCount,
  searching,
}: {
  resultCount: number;
  pendingSourceCount: number;
  searching: boolean;
}) {
  const summary = `${pluralize(resultCount, 'stream')} found. ${
    searching
      ? pendingSourceCount > 0
        ? `${pluralize(pendingSourceCount, 'source')} still searching.`
        : 'Searching sources.'
      : 'Source search complete.'
  }`;
  const [announcement, setAnnouncement] = useState('');
  const lastAnnouncementAtRef = useRef(0);
  useEffect(() => {
    if (summary === announcement) return;
    const timer = setTimeout(
      () => {
        lastAnnouncementAtRef.current = Date.now();
        setAnnouncement(summary);
      },
      Math.max(0, 1000 - (Date.now() - lastAnnouncementAtRef.current)),
    );
    return () => clearTimeout(timer);
  }, [announcement, summary]);

  return (
    <p role='status' aria-live='polite' aria-atomic='true' className='sr-only'>
      {announcement}
    </p>
  );
}

export function StreamListLoadingState({
  sourceCount,
  healthStrip,
}: {
  sourceCount: number;
  healthStrip?: ReactNode;
}) {
  return (
    <div className='flex h-full min-h-0 flex-col px-3 pt-3'>
      {healthStrip}
      <div className='mb-3 flex items-center gap-2 px-1 py-1'>
        <Loader2
          aria-hidden='true'
          className='h-3.5 w-3.5 animate-spin motion-reduce:animate-none text-white/45'
        />
        <p className='text-[13px] font-medium leading-5 text-zinc-400'>
          {sourceCount > 0
            ? `Searching ${pluralize(sourceCount, 'source')}…`
            : 'Preparing sources…'}
        </p>
      </div>
      <div aria-hidden='true' className='min-h-0 flex-1 space-y-1.5 overflow-hidden'>
        {Array.from({ length: 6 }, (_, i) => (
          <StreamRowSkeleton key={i} />
        ))}
      </div>
    </div>
  );
}

function StreamRetryButton({ isRetrying, onRetry }: { isRetrying: boolean; onRetry: () => void }) {
  return (
    <Button
      variant='outline'
      size='sm'
      onClick={() => {
        if (!isRetrying) onRetry();
      }}
      aria-disabled={isRetrying || undefined}
      aria-busy={isRetrying}
      className='aria-disabled:cursor-default'
    >
      <RotateCcw
        aria-hidden='true'
        className={cn(
          'h-3.5 w-3.5',
          isRetrying && 'motion-safe:animate-spin motion-safe:[animation-delay:250ms]',
        )}
      />
      Retry
    </Button>
  );
}

export function StreamListErrorState({
  healthStrip,
  isRetrying = false,
  message,
  onRetry,
}: {
  healthStrip?: ReactNode;
  isRetrying?: boolean;
  message: string;
  onRetry: () => void;
}) {
  return (
    <StreamListMessage
      healthStrip={healthStrip}
      role='alert'
      icon={<TriangleAlert className='w-10 h-10 text-amber-400/60' strokeWidth={1.5} />}
      title="Couldn't load streams."
      body={message}
      action={<StreamRetryButton isRetrying={isRetrying} onRetry={onRetry} />}
    />
  );
}

const STREAM_LIST_MESSAGE_ICON = <FileVideo aria-hidden='true' className='w-10 h-10 opacity-15' />;

function StreamListMessage({
  action,
  body,
  healthStrip,
  icon = STREAM_LIST_MESSAGE_ICON,
  role,
  title,
}: {
  action?: ReactNode;
  body: string;
  healthStrip?: ReactNode;
  icon?: ReactNode;
  role?: 'alert' | 'status';
  title: string;
}) {
  return (
    <div className='flex h-full min-h-0 flex-col overflow-y-auto overscroll-contain px-3 py-3'>
      {healthStrip}
      <StatePanel
        role={role ?? 'presentation'}
        icon={icon}
        iconClassName='h-auto w-auto'
        title={title}
        titleClassName='text-sm font-normal text-muted-foreground'
        description={body}
        descriptionClassName='max-w-sm break-words text-[13px]'
        action={action}
        className='flex-1 shrink-0 gap-2 text-muted-foreground'
      />
    </div>
  );
}

export function StreamListOfflineState() {
  return <StreamListMessage title="You're offline." body='Reconnect to load stream sources.' />;
}

export function StreamListNoAddonsState({
  addonsEnabled,
  mediaLabel,
  onManageAddons,
}: {
  addonsEnabled: boolean;
  mediaLabel: string;
  onManageAddons: () => void;
}) {
  return (
    <StreamListMessage
      title={
        addonsEnabled ? `No addon provides ${mediaLabel} streams.` : 'No enabled stream sources.'
      }
      body={
        addonsEnabled
          ? 'None of your enabled addons serve streams for this media type. Add a stream-capable addon for it in Settings → Addons.'
          : 'Enable at least one addon in Settings → Addons, then try again.'
      }
      action={
        <Button variant='outline' size='sm' onClick={onManageAddons}>
          Manage addons
        </Button>
      }
    />
  );
}

export function StreamListEmptyState({
  healthStrip,
  isRetrying = false,
  onRetry,
  onManageAddons,
}: {
  healthStrip?: ReactNode;
  isRetrying?: boolean;
  onRetry: () => void;
  onManageAddons: () => void;
}) {
  return (
    <StreamListMessage
      healthStrip={healthStrip}
      title='No streams found.'
      body='Your stream sources returned nothing for this title. Try again shortly or add another stream addon.'
      action={
        <div className='flex flex-wrap items-center justify-center gap-2'>
          <StreamRetryButton isRetrying={isRetrying} onRetry={onRetry} />
          <Button variant='outline' size='sm' onClick={onManageAddons}>
            Manage addons
          </Button>
        </div>
      }
    />
  );
}

export function StreamListFilteredEmptyState({
  isSearchPending = false,
  isResolving,
  onClearFilters,
  searchQuery = '',
}: {
  isSearchPending?: boolean;
  isResolving: boolean;
  onClearFilters: () => void;
  searchQuery?: string;
}) {
  return (
    <StreamListMessage
      icon={<FileVideo className='w-8 h-8 opacity-15' />}
      title={
        isSearchPending
          ? 'Searching streams…'
          : searchQuery.trim()
            ? 'No matching streams'
            : 'No streams match these filters'
      }
      body={
        isSearchPending
          ? 'Updating results for your search.'
          : searchQuery.trim()
            ? `No releases match “${searchQuery.trim()}” with the current filters.`
            : 'Try another filter or show all streams.'
      }
      action={
        !isSearchPending && (
          <Button
            variant='outline'
            size='sm'
            aria-disabled={isResolving || undefined}
            onClick={() => {
              if (isResolving) return;
              onClearFilters();
            }}
          >
            Show all streams
          </Button>
        )
      }
    />
  );
}

interface StreamAddonHealthStripProps {
  effectiveAddonFilter: string;
  hasStreams?: boolean;
  healthSummary: { degraded: number; offline: number; pending: number };
  isRetrying?: boolean;
  isResolving: boolean;
  metrics: StreamSourceSummary[];
  onFiltersChange: Dispatch<SetStateAction<StreamSelectorPreferences>>;
  onRetry?: () => void;
  refreshFailed?: boolean;
  sourcesStillLoading: boolean;
}

const SOURCE_TONE_CLASS = {
  searching: 'bg-zinc-500',
  healthy: 'bg-emerald-400',
  slow: 'bg-amber-400',
  empty: 'bg-zinc-600',
  offline: 'bg-rose-400',
} as const;

export function StreamAddonHealthStrip({
  effectiveAddonFilter,
  hasStreams: hasAnyStreams = false,
  healthSummary,
  isRetrying = false,
  isResolving,
  metrics,
  onFiltersChange,
  onRetry,
  refreshFailed = false,
  sourcesStillLoading,
}: StreamAddonHealthStripProps) {
  const returnedSourceCount = metrics.reduce(
    (count, metric) => count + Number(metric.streamCount > 0),
    0,
  );
  const summary = `${returnedSourceCount} of ${metrics.length} sources returned streams${
    healthSummary.pending > 0 && sourcesStillLoading ? `, ${healthSummary.pending} searching` : ''
  }${healthSummary.degraded > 0 ? `, ${healthSummary.degraded} slow` : ''}${
    healthSummary.offline > 0 ? `, ${healthSummary.offline} unavailable` : ''
  }`;

  return (
    <div className='mb-3 flex shrink-0 items-center gap-3'>
      <div
        role='group'
        aria-label={`Sources: ${summary}`}
        className='flex min-w-0 flex-1 overflow-x-auto overscroll-contain rounded-lg border border-white/[0.07] bg-black/35 scrollbar-hide'
      >
        {metrics.map((metric) => {
          // Filters key on the addon config id stamped on each stream as `sourceId`, not the display name.
          const isSelected = effectiveAddonFilter === metric.id;
          const isPending = sourcesStillLoading && metric.status === 'pending';
          const hasStreams = metric.streamCount > 0;
          const streamCountLabel = pluralize(metric.streamCount, 'stream');
          const tone = isPending
            ? 'searching'
            : metric.status === 'offline'
              ? 'offline'
              : metric.status === 'degraded'
                ? 'slow'
                : hasStreams
                  ? 'healthy'
                  : 'empty';
          const sourceStatus = isPending
            ? 'Searching…'
            : metric.status === 'no_results'
              ? 'No results for this title'
              : metric.status === 'degraded'
                ? `Slow response · ${streamCountLabel}`
                : metric.status === 'offline'
                  ? 'Unavailable'
                  : streamCountLabel;
          const latency =
            typeof metric.latencyMs === 'number'
              ? metric.latencyMs < 1000
                ? `${metric.latencyMs}ms`
                : `${(metric.latencyMs / 1000).toFixed(1)}s`
              : null;
          const description = `${metric.name}: ${sourceStatus}${
            metric.errorMessage ? ` · ${metric.errorMessage}` : ''
          }${latency ? ` · ${latency}` : ''}`;
          // A selected source whose count drops to 0 stays clickable; `disabled` would drop focus mid-fetch.
          const isUnavailable = isResolving || (!hasStreams && !isSelected);

          return (
            <button
              key={metric.id}
              type='button'
              title={description}
              aria-disabled={isUnavailable || undefined}
              aria-pressed={isSelected}
              aria-label={description}
              onClick={() => {
                if (isUnavailable) return;
                onFiltersChange((prev) => ({
                  ...prev,
                  addon: isSelected ? 'all' : metric.id,
                }));
              }}
              className={cn(
                'relative flex h-8 flex-[1_0_auto] items-center justify-center gap-1.5 border-r border-white/[0.06] px-3 text-[13px] font-medium transition-colors duration-150 last:border-r-0 aria-disabled:cursor-default focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-white/40 motion-reduce:transition-none',
                isSelected
                  ? 'bg-white/[0.07] text-white'
                  : hasStreams
                    ? 'text-zinc-300 not-aria-disabled:hover:bg-white/[0.04] not-aria-disabled:hover:text-white'
                    : 'text-zinc-500',
              )}
            >
              <span className='max-w-[120px] truncate'>{metric.name}</span>
              <span
                aria-hidden='true'
                className={cn(
                  'tabular-nums',
                  isSelected ? 'text-zinc-300' : hasStreams ? 'text-zinc-400' : 'text-zinc-500',
                )}
              >
                {isPending ? '…' : metric.streamCount}
              </span>
              <span
                aria-hidden='true'
                className={cn(
                  'absolute inset-x-0 bottom-0 h-[2px] transition-opacity duration-150',
                  SOURCE_TONE_CLASS[tone],
                  isSelected ? 'opacity-100' : 'opacity-55',
                )}
              />
            </button>
          );
        })}
      </div>

      <span
        aria-hidden='true'
        title={summary}
        className='shrink-0 whitespace-nowrap text-[13px] tabular-nums text-zinc-400'
      >
        {returnedSourceCount}/{metrics.length}
      </span>

      {hasAnyStreams && (healthSummary.offline > 0 || refreshFailed || isRetrying) && onRetry && (
        <Button
          variant='ghost'
          size='sm'
          onClick={() => {
            if (isResolving || isRetrying || sourcesStillLoading) return;
            onRetry();
          }}
          aria-disabled={isResolving || isRetrying || sourcesStillLoading || undefined}
          aria-busy={isRetrying}
          aria-label='Retry failed sources'
          title='Retry failed sources'
          className='h-8 shrink-0 gap-1.5 rounded-md px-2 text-[13px] text-zinc-300 hover:bg-white/[0.06] hover:text-white aria-disabled:cursor-default'
        >
          <RotateCcw
            aria-hidden='true'
            className={cn(
              'h-3 w-3',
              isRetrying && 'motion-safe:animate-spin motion-safe:[animation-delay:250ms]',
            )}
          />
          Retry
        </Button>
      )}
    </div>
  );
}

interface StreamFilterToolbarProps {
  batchCounts: StreamBatchCounts;
  filteredCount: number;
  filters: StreamSelectorPreferences;
  hasActiveFilter: boolean;
  isResolving: boolean;
  isSearchPending?: boolean;
  onFiltersChange: Dispatch<SetStateAction<StreamSelectorPreferences>>;
  onResetFilters: () => void;
  onSearchQueryChange: (value: string) => void;
  onSearchSubmit: () => void;
  searchInputRef?: RefObject<HTMLInputElement | null>;
  searchQuery: string;
  showBatchFilter: boolean;
  stats: StreamSelectorStats;
  totalCount: number;
}

export function StreamFilterToolbar({
  batchCounts,
  filteredCount,
  filters,
  hasActiveFilter,
  isResolving,
  isSearchPending = false,
  onFiltersChange,
  onResetFilters,
  onSearchQueryChange,
  onSearchSubmit,
  searchInputRef,
  searchQuery,
  showBatchFilter,
  stats,
  totalCount,
}: StreamFilterToolbarProps) {
  return (
    <div
      role='group'
      aria-label='Stream filters'
      aria-disabled={isResolving || undefined}
      className='mb-3 shrink-0 border-b border-white/[0.06] pb-3'
    >
      <div className='mb-2 flex flex-wrap items-center gap-2'>
        <SearchInput
          inputRef={searchInputRef}
          pending={isSearchPending}
          value={searchQuery}
          onValueChange={(value) => {
            if (isResolving) return;
            onSearchQueryChange(value);
          }}
          onSubmit={onSearchSubmit}
          aria-label='Search streams by release, codec or keyword'
          placeholder='Find a release, codec or keyword…'
          className='h-8 rounded-lg bg-black/40 border-white/[0.08] text-[13px] text-white placeholder:text-zinc-500 focus-visible:border-(--accent-nav) focus-visible:ring-(--accent-nav)/25'
          wrapperClassName='min-w-0 flex-1 basis-48'
        />
        <span className='shrink-0 text-[13px] font-semibold leading-5 text-zinc-400 tabular-nums whitespace-nowrap'>
          {filteredCount === totalCount
            ? pluralize(totalCount, 'stream')
            : `${filteredCount} / ${totalCount}`}
          {stats.p2pCount > 0 && (
            <span className='hidden sm:inline'>{` · ${stats.playableCount} playable`}</span>
          )}
        </span>
        <button
          type='button'
          aria-disabled={isResolving || !hasActiveFilter || undefined}
          onClick={() => {
            if (isResolving || !hasActiveFilter) return;
            onResetFilters();
          }}
          className={cn(
            'inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg border px-2.5 text-[13px] font-medium transition-colors duration-150 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/40 aria-disabled:pointer-events-none aria-disabled:opacity-45',
            hasActiveFilter && !isResolving
              ? 'accent-lattice-soft hover:bg-[rgb(var(--accent-act-rgb)/0.14)]'
              : 'border-white/[0.07] text-zinc-500',
          )}
        >
          <RotateCcw className='h-3.5 w-3.5' strokeWidth={2.25} />
          Reset
        </button>
      </div>
      <div className='flex items-center gap-2'>
        <div className='-my-1 flex min-w-0 flex-1 items-center gap-2 overflow-x-auto overscroll-x-contain py-1 pr-5 scrollbar-hide [mask-image:linear-gradient(to_right,black_calc(100%_-_20px),transparent)]'>
          <SegmentGroup
            label='Quality filter'
            isResolving={isResolving}
            value={filters.quality}
            onChange={(quality) => onFiltersChange((f) => ({ ...f, quality }))}
            options={QUALITY_OPTIONS.flatMap<SegmentOption<StreamSelectorQuality>>(
              ([value, label]) => {
                if (value === 'all') return [{ value, label }];
                const count = stats.resCounts[value];
                // The active option stays visible at 0 — hiding it would leave an invisible filter emptying the list.
                return count > 0 || filters.quality === value ? [{ value, label, count }] : [];
              },
            )}
          />

          {(stats.cachedCount > 0 || filters.source === 'cached') && (
            <>
              <SegmentDivider />
              <SegmentGroup
                label='Source filter'
                isResolving={isResolving}
                value={filters.source}
                onChange={(source) => onFiltersChange((f) => ({ ...f, source }))}
                options={[
                  { value: 'all', label: 'All' },
                  { value: 'cached', label: `Cached ${stats.cachedCount}` },
                ]}
              />
            </>
          )}

          {showBatchFilter &&
            (stats.batchCount > 0 || stats.episodeLikeCount > 0 || filters.batch !== 'all') && (
              <>
                <SegmentDivider />
                <SegmentGroup
                  label='Episode or season-pack filter'
                  isResolving={isResolving}
                  value={filters.batch}
                  onChange={(batch) => onFiltersChange((f) => ({ ...f, batch }))}
                  options={(
                    [
                      { value: 'episodes', label: 'Episodes', count: batchCounts.episodes },
                      { value: 'packs', label: 'Packs', count: batchCounts.packs },
                      { value: 'all', label: 'All' },
                    ] satisfies SegmentOption<StreamSelectorBatch>[]
                  ).filter((option) => option.count !== 0 || option.value === filters.batch)}
                />
              </>
            )}

          <SegmentDivider />

          <SegmentGroup
            label='Sort order'
            isResolving={isResolving}
            value={filters.sort}
            onChange={(sort) => onFiltersChange((f) => ({ ...f, sort }))}
            leading={
              <SlidersHorizontal
                className={cn(
                  'w-3 h-3 ml-1.5 mr-0.5 shrink-0 transition-colors',
                  filters.sort === 'quality' ? 'text-violet-300/80' : 'text-[var(--accent-nav)]',
                )}
              />
            }
            options={SORT_OPTIONS}
          />
        </div>
      </div>
    </div>
  );
}

export function StreamP2pNotice({
  p2pCount,
  onManageAddons,
}: {
  p2pCount: number;
  onManageAddons: () => void;
}) {
  return (
    <div className='mb-3 flex items-center gap-2 rounded-lg border border-amber-400/15 bg-amber-400/[0.06] px-3 py-2'>
      <Magnet className='mt-px h-3.5 w-3.5 shrink-0 self-start text-amber-300/70' />
      <p className='flex-1 text-[13px] leading-5 text-amber-200/90'>
        {pluralize(p2pCount, 'P2P source')} found, but none are playable in this build — it plays
        cached and direct links only. Copy a magnet link to open it in a torrent client, or add
        another stream addon.
      </p>
      <Button variant='ghost' size='sm' onClick={onManageAddons} className='shrink-0'>
        Manage addons
      </Button>
    </div>
  );
}

interface StreamResolveFeedbackToastProps {
  feedback: { title: string; subtitle: string };
  onCancel: () => void;
  /** Title poster — brands the wait the same way the action pill does. */
  poster?: string;
}

export function StreamResolveFeedbackToast({
  feedback,
  onCancel,
  poster,
}: StreamResolveFeedbackToastProps) {
  return (
    <div className='pointer-events-none absolute inset-x-3 bottom-3 z-30 flex justify-center'>
      <div
        role='status'
        className='animate-in fade-in slide-in-from-bottom-2 duration-200 motion-reduce:animate-none relative w-full max-w-xs overflow-hidden rounded-lg border border-white/[0.09] bg-zinc-950/94 shadow-[0_14px_36px_-12px_rgb(0_0_0/0.8)] backdrop-blur-xl'
      >
        <div className='flex items-center gap-2.5 py-2 pl-2 pr-1.5'>
          {poster ? (
            <RemoteImage
              src={poster}
              className='h-9 w-6 shrink-0 rounded-[5px] object-cover ring-1 ring-white/10'
              alt=''
            />
          ) : (
            <Loader2
              aria-hidden='true'
              className='ml-1 h-3.5 w-3.5 shrink-0 animate-spin motion-reduce:animate-none text-[rgb(var(--accent-prog-rgb)/0.8)]'
            />
          )}

          <div className='min-w-0 flex-1'>
            <p className='text-[14px] font-medium leading-5 text-zinc-100'>Opening stream</p>
            <p className='mt-0.5 line-clamp-2 wrap-break-word text-[13px] leading-4 text-zinc-400'>
              {[feedback.title, feedback.subtitle].filter(Boolean).join(' · ')}
            </p>
          </div>

          <button
            type='button'
            onClick={onCancel}
            title='Cancel opening stream (Esc)'
            aria-keyshortcuts='Escape'
            className='pointer-events-auto h-8 shrink-0 rounded-md px-2.5 text-[14px] font-medium text-zinc-300 transition-colors duration-150 hover:bg-white/[0.06] hover:text-white focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/40'
          >
            Cancel
          </button>
        </div>

        <div className='absolute inset-x-0 bottom-0 h-[2px] overflow-hidden bg-white/[0.06]'>
          <IndeterminateBar className='bg-[rgb(var(--accent-prog-rgb)/0.85)]' />
        </div>
      </div>
    </div>
  );
}

interface StreamPackEpisodeListProps {
  /** Thumb fallback when an episode carries no still of its own. */
  backdrop?: string;
  disabled: boolean;
  error: string | null;
  isLoading: boolean;
  onBack: () => void;
  onPick: (episode: Episode) => void;
  onPlayTarget: () => void;
  onRetry: () => void;
  progressFor: (episode: Episode) => WatchProgress | undefined;
  pendingEpisode?: Pick<NextEpisodeStreamCoordinates, 'absoluteSeason' | 'absoluteEpisode'>;
  watchedEpisodeCeiling?: TitleWatchProgress['watchedEpisodeCeiling'];
  /** Covered episodes with season headers from Rust, in (season, episode) order. */
  rows: PackListRow[];
  stream: AddonStream;
  /** Canonical coordinates of the selector's target — the "Selected" marker. */
  targetEpisode?: number;
  targetMasked?: boolean;
  targetSeason?: number;
}

// Flattened header|episode row model — the virtualizer keeps long packs cheap with season headers in the same scroll.
export type PackListRow =
  | { type: 'header'; season: number }
  | { type: 'episode'; episode: Episode };

const PACK_EPISODE_ROW_ESTIMATE_PX = 70;
const PACK_HEADER_ROW_ESTIMATE_PX = 30;
const PACK_ROW_GAP_PX = 6;
const PACK_LIST_VIRTUALIZE_THRESHOLD = 40;

function packRowKey(row: PackListRow): string {
  return row.type === 'header'
    ? `season-${row.season}`
    : `${row.episode.id}:${row.episode.season}:${row.episode.episode}`;
}

// In-selector "inside the pack" view — same row vocabulary (thumb, E-tag, progress strip) as the player episodes panel.
export function StreamPackEpisodeList({
  backdrop,
  disabled,
  error,
  isLoading,
  onBack,
  onPick,
  onPlayTarget,
  onRetry,
  progressFor,
  pendingEpisode,
  watchedEpisodeCeiling,
  rows,
  stream,
  targetEpisode,
  targetMasked,
  targetSeason,
}: StreamPackEpisodeListProps) {
  // The compiler caches getVirtualItems() on the stable virtualizer instance, freezing rows on scroll.
  'use no memo';
  const localDay = useLocalDay();
  const { preferences: spoilerProtection, isHydrating: isSpoilerPreferencePending } =
    useAppUiPreferences((preferences) => preferences.spoilerProtection);
  const panelRef = useRef<HTMLDivElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const initialFocusDoneRef = useRef(false);
  const lastFocusedElementRef = useRef<HTMLElement | null>(null);
  const packTitle = stream.presentation.streamTitle || stream.presentation.sourceName;
  const packMeta = [
    stream.sourceName,
    stream.presentation.deliveryLabel,
    stream.presentation.sizeLabel,
  ]
    .filter(Boolean)
    .join(' · ');

  const isVirtualized = rows.length >= PACK_LIST_VIRTUALIZE_THRESHOLD;

  const { firstEpisodeIndex, lastEpisodeIndex, episodeCount, targetIndex } = useMemo(
    () => ({
      firstEpisodeIndex: rows.findIndex((row) => row.type === 'episode'),
      lastEpisodeIndex: rows.findLastIndex((row) => row.type === 'episode'),
      episodeCount: rows.reduce((count, row) => (row.type === 'episode' ? count + 1 : count), 0),
      targetIndex: rows.findIndex(
        (row) =>
          row.type === 'episode' &&
          episodeMatchesCoordinates(row.episode, targetSeason, targetEpisode),
      ),
    }),
    [rows, targetSeason, targetEpisode],
  );

  // Roving tabindex mirroring the stream list — headers never take the stop.
  const [requestedFocusedKey, setFocusedKey] = useState<string | null>(null);
  const requestedFocusedIndex = rows.findIndex(
    (row) => row.type === 'episode' && packRowKey(row) === requestedFocusedKey,
  );
  const focusedIndex =
    rows[requestedFocusedIndex]?.type === 'episode'
      ? requestedFocusedIndex
      : targetIndex >= 0
        ? targetIndex
        : firstEpisodeIndex;
  const rangeExtractor = useCallback(
    (range: Range) => focusedRowRange(range, focusedIndex),
    [focusedIndex],
  );
  const getItemKey = useCallback((index: number) => packRowKey(rows[index]!), [rows]);
  const virtualizer = useVirtualizer({
    count: rows.length,
    getItemKey,
    getScrollElement: () => listRef.current,
    estimateSize: (index) =>
      rows[index]?.type === 'header' ? PACK_HEADER_ROW_ESTIMATE_PX : PACK_EPISODE_ROW_ESTIMATE_PX,
    rangeExtractor,
    overscan: 8,
    enabled: isVirtualized,
  });

  // A virtual row mounts only after the scroll commit — retry one frame before giving up.
  const scheduleRowFocus = useCallback((key: string, initial = false) => {
    whenRowMounted(
      () => listRef.current,
      `[data-pack-row="${CSS.escape(key)}"]`,
      (row) => {
        if (initial && document.activeElement !== panelRef.current) return;
        const list = listRef.current;
        if (!list) return;
        const rowBounds = row.getBoundingClientRect();
        const listBounds = list.getBoundingClientRect();
        if (initial) {
          list.scrollTop +=
            rowBounds.top - listBounds.top - (list.clientHeight - rowBounds.height) / 2;
        } else if (rowBounds.top < listBounds.top) {
          list.scrollTop += rowBounds.top - listBounds.top;
        } else if (rowBounds.bottom > listBounds.bottom) {
          list.scrollTop += rowBounds.bottom - listBounds.bottom;
        }
        row.focus({ preventScroll: true });
      },
    );
  }, []);

  const focusRow = useCallback(
    (index: number) => {
      const key = packRowKey(rows[index]!);
      setFocusedKey(key);
      if (isVirtualized) {
        virtualizer.scrollToIndex(index, { align: 'auto' });
      }
      scheduleRowFocus(key);
    },
    [isVirtualized, rows, scheduleRowFocus, virtualizer],
  );

  // Arrow nav steps over header rows — they never hold the roving stop.
  const handleListKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>) => {
      const count = rows.length;
      const next = rovingListTarget(
        event,
        { count, first: firstEpisodeIndex, last: lastEpisodeIndex },
        (distance, direction) => {
          let position = focusedIndex;
          for (let remaining = distance; remaining > 0; remaining -= 1) {
            let candidate = position + direction;
            while (candidate >= 0 && candidate < count && rows[candidate]?.type === 'header') {
              candidate += direction;
            }
            if (candidate < 0 || candidate >= count) return position;
            position = candidate;
          }
          return position;
        },
      );
      if (next !== null && next >= 0 && next !== focusedIndex) focusRow(next);
    },
    [firstEpisodeIndex, focusRow, focusedIndex, lastEpisodeIndex, rows],
  );

  useEffect(() => {
    panelRef.current?.focus({ preventScroll: true });
  }, []);

  useLayoutEffect(() => {
    const lastFocused = lastFocusedElementRef.current;
    if (lastFocused && !lastFocused.isConnected && document.activeElement === document.body) {
      panelRef.current?.focus({ preventScroll: true });
    }
  }, [error, isLoading, rows]);

  useEffect(() => {
    if (initialFocusDoneRef.current || isLoading || error) return;
    const anchor = targetIndex >= 0 ? targetIndex : firstEpisodeIndex;
    if (anchor < 0) return;
    initialFocusDoneRef.current = true;
    const key = packRowKey(rows[anchor]!);
    setFocusedKey(key);
    if (isVirtualized) {
      virtualizer.scrollToIndex(anchor, { align: 'center' });
    }
    scheduleRowFocus(key, true);
  }, [
    error,
    firstEpisodeIndex,
    isLoading,
    isVirtualized,
    rows,
    scheduleRowFocus,
    targetIndex,
    virtualizer,
  ]);

  const renderRow = (row: PackListRow, index: number) => {
    if (row.type === 'header') {
      return (
        <p
          className={cn(
            'px-1 text-[11px] font-semibold uppercase tracking-[0.14em] text-zinc-500',
            index === 0 ? 'pt-0' : 'pt-2',
          )}
        >
          {row.season === 0 ? 'Specials' : `Season ${row.season}`}
        </p>
      );
    }

    const ep = row.episode;
    const isTarget = episodeMatchesCoordinates(ep, targetSeason, targetEpisode);
    const watchEntry = progressFor(ep);
    const isSpoiler = isEpisodeSpoiler(
      ep,
      spoilerProtection || isSpoilerPreferencePending,
      watchedEpisodeCeiling,
      watchEntry,
      isTarget && !targetMasked,
    );
    const episodeTitle = getEpisodeTitle(isSpoiler ? undefined : ep.title, ep.episode);
    const progressPercent = watchEntry
      ? getWatchProgressPercent(watchEntry.position, watchEntry.duration)
      : 0;
    const airDate = formatAirDate(ep.releaseDate, localDay);
    const isPending =
      disabled &&
      episodeMatchesCoordinates(
        ep,
        pendingEpisode?.absoluteSeason,
        pendingEpisode?.absoluteEpisode,
      );

    return (
      <div role='listitem'>
        <button
          type='button'
          data-pack-row={packRowKey(row)}
          data-current-episode={isTarget ? '' : undefined}
          aria-current={isTarget ? 'true' : undefined}
          aria-label={`Play ${formatSeasonEpisode(ep.season, ep.episode)} — ${episodeTitle}${watchEntry?.is_watched ? ', watched' : ''}`}
          // aria-disabled, not disabled — a resolving pick must not drop the row out of the roving tabindex (focus → <body>).
          aria-disabled={disabled || undefined}
          aria-busy={isPending || undefined}
          tabIndex={index === focusedIndex ? 0 : -1}
          onFocus={() => setFocusedKey(packRowKey(row))}
          onClick={() => {
            if (!disabled) onPick(ep);
          }}
          className={cn(
            'group relative flex w-full items-center gap-3 overflow-hidden rounded-lg border px-2.5 py-2 text-left',
            'bg-white/[0.02] border-white/[0.05] transition-[background-color,border-color,opacity] duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none cursor-pointer',
            'hover:bg-white/[0.045] hover:border-white/[0.1]',
            'focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-white/25',
            isTarget &&
              'border-[rgb(var(--accent-act-rgb)/0.22)] bg-[rgb(var(--accent-act-rgb)/0.05)]',
            disabled && 'cursor-default',
            disabled && !isPending && 'opacity-60',
            isPending &&
              'border-[rgb(var(--accent-act-rgb)/0.3)] bg-[rgb(var(--accent-act-rgb)/0.06)]',
          )}
        >
          {(isTarget || isPending) && (
            <span
              aria-hidden='true'
              className='absolute left-0 inset-y-2.5 w-0.5 bg-(--accent-act)'
            />
          )}
          {isPending && (
            <div
              aria-hidden='true'
              className='pointer-events-none absolute inset-x-0 bottom-0 h-px overflow-hidden bg-white/[0.06]'
            >
              <IndeterminateBar className='bg-(--accent-prog)' />
            </div>
          )}
          <EpisodeThumb
            episode={ep.episode}
            src={ep.thumbnail}
            fallbackSrc={backdrop}
            isSpoiler={isSpoiler}
            progressPercent={progressPercent}
            className='h-12 w-[84px] rounded-md'
            fallbackClassName='text-[11px] font-bold tracking-wide text-white/15 bg-zinc-800/50'
            imageClassName='opacity-80 transition-opacity duration-200 group-hover:opacity-100'
          />

          <div className='min-w-0 flex-1'>
            <div className='flex items-center gap-1.5'>
              <span className='shrink-0 text-[11px] font-semibold uppercase tracking-wider tabular-nums text-zinc-500'>
                {formatSeasonEpisode(ep.season, ep.episode)}
              </span>
              {(isTarget || isPending) && (
                <span className='shrink-0 text-[11px] font-medium leading-none text-(--accent-act)'>
                  {isPending ? 'Opening…' : 'Selected'}
                </span>
              )}
              {watchEntry?.is_watched && (
                <Check
                  aria-hidden='true'
                  className='h-3 w-3 shrink-0 text-zinc-400'
                  strokeWidth={3}
                />
              )}
            </div>
            <p
              title={episodeTitle}
              className='mt-0.5 truncate text-[13px] font-medium leading-snug text-zinc-200 transition-colors group-hover:text-white'
            >
              {episodeTitle}
            </p>
            {airDate && <p className='mt-1 text-[12px] leading-none text-zinc-400'>{airDate}</p>}
          </div>
          <ChevronRight
            aria-hidden='true'
            className={cn(
              'h-4 w-4 shrink-0 transition-opacity duration-150 motion-reduce:transition-none',
              isPending
                ? 'text-(--accent-act)'
                : 'text-white/30 opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100',
            )}
            strokeWidth={2}
          />
        </button>
      </div>
    );
  };

  return (
    <div
      ref={panelRef}
      role='region'
      aria-label='Episodes in pack'
      tabIndex={-1}
      onFocusCapture={(event) => {
        if (event.target instanceof HTMLElement) lastFocusedElementRef.current = event.target;
      }}
      className='flex h-full min-h-0 flex-col outline-hidden animate-in fade-in duration-150 motion-reduce:animate-none'
    >
      <div className='shrink-0 px-3 pt-3'>
        <div className='mb-2 flex items-center gap-3 rounded-lg border border-white/[0.07] bg-white/[0.025] px-3 py-2.5'>
          <button
            type='button'
            onClick={onBack}
            aria-label='Back to streams'
            title='Back to streams (Esc / Backspace)'
            aria-keyshortcuts='Escape Backspace'
            className='flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-white/10 bg-black/40 text-white/70 transition-colors hover:bg-black/60 hover:text-white focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/30'
          >
            <ChevronLeft aria-hidden='true' className='h-4 w-4' strokeWidth={2.25} />
          </button>
          <div className='min-w-0 flex-1'>
            <p className='flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-[0.18em] leading-none text-white/50'>
              <span className='h-1 w-1 rounded-full bg-amber-400/80' />
              Episode pack
            </p>
            <p
              className='mt-1.5 truncate text-[13px] font-semibold leading-tight text-zinc-100'
              title={packTitle}
            >
              {packTitle}
            </p>
            {packMeta && (
              <p
                className='mt-0.5 truncate text-[11px] leading-snug text-zinc-400'
                title={packMeta}
              >
                {packMeta}
              </p>
            )}
          </div>
        </div>
        <p role='status' className='mb-2 px-1 text-[11px] font-medium text-zinc-400'>
          {isLoading
            ? 'Finding episodes in this pack…'
            : error
              ? 'Episodes unavailable'
              : `Choose an episode · ${pluralize(episodeCount, 'episode')}`}
        </p>
      </div>

      {error ? (
        <StreamListMessage
          role='alert'
          title="Couldn't load pack episodes."
          body={error}
          action={<StreamRetryButton isRetrying={isLoading} onRetry={onRetry} />}
        />
      ) : isLoading ? (
        <div aria-hidden='true' className='min-h-0 flex-1 space-y-1.5 overflow-hidden px-3 pb-6'>
          {Array.from({ length: 4 }, (_, index) => (
            <div
              key={index}
              className='flex items-center gap-3 rounded-lg border border-white/[0.05] px-2.5 py-2'
            >
              <div className='h-12 w-[84px] shrink-0 animate-pulse rounded-md bg-white/[0.05] motion-reduce:animate-none' />
              <div className='flex-1 space-y-2'>
                <div className='h-2 w-16 animate-pulse rounded bg-white/[0.04] motion-reduce:animate-none' />
                <div className='h-3 w-2/3 animate-pulse rounded bg-white/[0.06] motion-reduce:animate-none' />
              </div>
            </div>
          ))}
        </div>
      ) : episodeCount === 0 ? (
        <StreamListMessage
          title='No matching episodes in this pack.'
          body="This release doesn't match the available episode list. Choose another stream or try playing your original selection."
          action={
            <Button
              variant='outline'
              size='sm'
              aria-disabled={disabled || undefined}
              className='aria-disabled:pointer-events-none aria-disabled:opacity-50'
              onClick={() => {
                if (!disabled) onPlayTarget();
              }}
            >
              Try this stream
            </Button>
          }
        />
      ) : (
        // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
        <div
          ref={listRef}
          role='list'
          aria-label='Episodes'
          className={cn(
            'min-h-0 flex-1 overflow-y-auto overscroll-contain px-3',
            isVirtualized ? 'pb-6' : 'space-y-1.5 pb-6',
            disabled && 'pointer-events-none',
          )}
          onKeyDown={handleListKeyDown}
        >
          {isVirtualized ? (
            <div className='relative w-full' style={{ height: `${virtualizer.getTotalSize()}px` }}>
              {virtualizer.getVirtualItems().map((virtualRow) => {
                const row = rows[virtualRow.index];
                if (!row) return null;
                return (
                  <div
                    key={packRowKey(row)}
                    data-index={virtualRow.index}
                    ref={virtualizer.measureElement}
                    className='absolute left-0 right-0 top-0'
                    style={{
                      transform: `translateY(${virtualRow.start}px)`,
                      paddingBottom: `${PACK_ROW_GAP_PX}px`,
                    }}
                  >
                    {renderRow(row, virtualRow.index)}
                  </div>
                );
              })}
            </div>
          ) : (
            rows.map((row, index) => (
              <Fragment key={packRowKey(row)}>{renderRow(row, index)}</Fragment>
            ))
          )}
        </div>
      )}
    </div>
  );
}
