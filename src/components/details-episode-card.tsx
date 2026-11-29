import { useId, useRef, type Ref } from 'react';
import { Check, CheckCheck, ChevronLeft, Link2, Play, RotateCcw } from 'lucide-react';
import type { Episode } from '@/lib/api';
import { InlineMenu } from '@/components/inline-menu';
import { RemoteImage } from '@/components/remote-image';
import { WatchProgressStrip } from '@/components/watch-progress-strip';
import { useFailedSrc } from '@/hooks/use-failed-src';
import { useInlineMenu } from '@/hooks/use-inline-menu';
import { useLocalDay } from '@/hooks/use-local-day';
import { copyText } from '@/lib/notify';
import { warmPlayerChunk } from '@/lib/route-chunks';
import { formatAirDate, parseLocalScheduleDate, SHORT_DATE_FORMATTER } from '@/lib/schedule-dates';
import { cn, formatSeasonEpisode, getEpisodeTitle } from '@/lib/utils';

export type EpisodeEmphasis = 'resume' | 'next' | null;

const EMPHASIS_LABELS = { resume: 'Resume', next: 'Up next' } as const;

interface EpisodeCardProps {
  episode: Episode;
  emphasis: EpisodeEmphasis;
  isSpoiler: boolean;
  isWatched: boolean;
  isAired: boolean;
  isWatchedDisabled: boolean;
  isWatchedPending: boolean;
  progressPercent: number;
  remainingText: string | null;
  resumeRef?: Ref<HTMLButtonElement>;
  shareLink: string;
  onPlay: (episode: Episode) => void;
  onPlayFromStart: (episode: Episode) => void;
  onToggleWatched?: (episode: Episode) => void;
  /** Present when earlier aired episodes of the season are still unwatched. */
  onMarkWatchedThrough?: (episode: Episode) => void;
}

export function EpisodeCard({
  episode,
  emphasis,
  isSpoiler,
  isWatched,
  isAired,
  isWatchedDisabled,
  isWatchedPending,
  progressPercent,
  remainingText,
  resumeRef,
  shareLink,
  onPlay,
  onPlayFromStart,
  onToggleWatched,
  onMarkWatchedThrough,
}: EpisodeCardProps) {
  const localDay = useLocalDay();
  const [thumbnail, onThumbnailError] = useFailedSrc(episode.thumbnail);
  const descriptionId = useId();
  const rootRef = useRef<HTMLDivElement>(null);
  const menu = useInlineMenu({
    rootRef,
    returnFocus: () => rootRef.current?.querySelector('button'),
  });
  const watchedLocked = isWatchedDisabled || isWatchedPending;

  const description = isSpoiler
    ? 'Description hidden to prevent spoilers.'
    : episode.overview?.trim() || null;
  const title = getEpisodeTitle(isSpoiler ? undefined : episode.title, episode.episode);
  const coordinates = formatSeasonEpisode(episode.season, episode.episode);
  const airDate = formatAirDate(episode.releaseDate, localDay);
  const releaseDate = !isAired ? parseLocalScheduleDate(episode.releaseDate) : null;
  const releaseLabel = isAired
    ? airDate
    : releaseDate
      ? `Not Yet Aired · ${SHORT_DATE_FORMATTER.format(releaseDate)}`
      : 'Not Yet Aired';
  const watchButtonLabel = `${emphasis === 'resume' ? 'Resume' : 'Play'} ${coordinates}: ${title}${releaseLabel ? `, ${releaseLabel}` : ''}${remainingText && !isWatched ? ` (${remainingText})` : ''}`;

  return (
    <div ref={rootRef} className='group/card relative min-w-0' {...menu.rootProps}>
      <button
        type='button'
        ref={resumeRef}
        data-episode-season={episode.season}
        data-episode-number={episode.episode}
        onPointerEnter={warmPlayerChunk}
        onFocus={warmPlayerChunk}
        onClick={() => onPlay(episode)}
        aria-label={watchButtonLabel}
        aria-describedby={description ? descriptionId : undefined}
        tabIndex={menu.presence.mounted ? -1 : undefined}
        className={cn(
          'block w-full rounded-lg text-left',
          'focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-(--accent-act)/60',
          menu.presence.mounted && 'pointer-events-none',
        )}
      >
        <span className='relative block aspect-video w-full overflow-hidden rounded-md bg-zinc-900'>
          {thumbnail ? (
            <RemoteImage
              src={thumbnail}
              alt=''
              className={cn(
                'absolute inset-0 h-full w-full object-cover',
                isSpoiler && 'scale-110 blur-md',
                isWatched && 'opacity-70!',
              )}
              loading='lazy'
              fadeIn
              onError={onThumbnailError}
            />
          ) : (
            <span className='absolute inset-0 flex items-center justify-center bg-zinc-900 text-2xl font-semibold text-white/20'>
              {episode.episode}
            </span>
          )}

          <span
            aria-hidden='true'
            className='pointer-events-none absolute inset-0 z-10 rounded-md bg-black/0 ring-1 ring-inset ring-white/[0.08] shadow-[inset_0_1px_0_rgb(255_255_255/0.1)] transition-[background-color,box-shadow] duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] group-hover/card:bg-black/22 group-hover/card:ring-white/[0.2] group-has-[:focus-visible]/card:bg-black/22 group-has-[:focus-visible]/card:ring-white/[0.2] motion-reduce:transition-none'
          />
          {/* Sleek hover reveal: bare play glyph + synopsis glide cleanly into place on a smooth curve. */}
          <span
            aria-hidden='true'
            className={cn(
              'pointer-events-none absolute inset-x-0 bottom-0 z-[15] flex items-center gap-2.5 px-3 pb-2.5 pt-12',
              remainingText && !isWatched && 'pr-20',
            )}
          >
            <span className='absolute inset-0 bg-linear-to-t from-black/92 via-black/62 to-transparent opacity-0 transition-opacity duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] group-hover/card:opacity-100 group-has-[:focus-visible]/card:opacity-100 motion-reduce:transition-none' />
            <span className='relative flex size-6 shrink-0 -translate-x-1 items-center justify-center text-transparent transition-[color,transform] duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] group-hover/card:translate-x-0 group-hover/card:text-white group-has-[:focus-visible]/card:translate-x-0 group-has-[:focus-visible]/card:text-white motion-reduce:translate-x-0 motion-reduce:transition-none'>
              <Play className='size-4 fill-current drop-shadow-[0_1px_4px_rgb(0_0_0/0.85)]' />
            </span>
            {description && (
              <span className='relative line-clamp-4 min-w-0 translate-y-1 text-[12.5px] leading-[18px] text-transparent transition-[color,transform] duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] group-hover/card:translate-y-0 group-hover/card:text-zinc-100 group-has-[:focus-visible]/card:translate-y-0 group-has-[:focus-visible]/card:text-zinc-100 motion-reduce:translate-y-0 motion-reduce:transition-none'>
                {description}
              </span>
            )}
          </span>
          {remainingText && !isWatched && (
            <span className='absolute bottom-2.5 right-2 z-20 rounded-md bg-black/70 px-1.5 py-0.5 text-[11px] font-medium tabular-nums text-white/90'>
              {remainingText}
            </span>
          )}
          <WatchProgressStrip percent={progressPercent} className='z-20' />
        </span>
        <span className={cn('block px-0.5 pb-1 pt-2.5', menu.presence.mounted && 'opacity-0')}>
          <span
            title={title}
            className='line-clamp-2 text-[15px] font-semibold leading-5 text-zinc-100 transition-colors duration-150 group-hover/card:text-white motion-reduce:transition-none'
          >
            {title}
          </span>
          <span className='mt-1 flex min-w-0 items-center gap-1.5 text-[12px] leading-4 tabular-nums text-zinc-400'>
            {emphasis && (
              <>
                <span className='shrink-0 font-semibold text-[color-mix(in_srgb,var(--accent-act)_75%,white)]'>
                  {EMPHASIS_LABELS[emphasis]}
                </span>
                <span aria-hidden='true'>·</span>
              </>
            )}
            <span className='shrink-0 font-semibold text-zinc-400'>Episode {episode.episode}</span>
            {releaseLabel && (
              <>
                <span aria-hidden='true'>·</span>
                <span className='truncate'>{releaseLabel}</span>
              </>
            )}
          </span>
          {description && (
            <span id={descriptionId} className='sr-only'>
              {description}
            </span>
          )}
        </span>
      </button>
      {onToggleWatched && (
        <button
          type='button'
          aria-disabled={watchedLocked || undefined}
          aria-busy={isWatchedPending || undefined}
          aria-label={`Mark ${coordinates} as ${isWatched ? 'unwatched' : 'watched'}`}
          tabIndex={menu.presence.mounted ? -1 : undefined}
          onClick={() => {
            if (!watchedLocked) onToggleWatched(episode);
          }}
          className={cn(
            'group/watch absolute right-1 top-1 z-30 flex h-11 w-11 items-center justify-center rounded-lg transition-opacity duration-150 focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-(--accent-act)/60 aria-disabled:cursor-default motion-reduce:transition-none',
            !isWatched &&
              'opacity-0 group-hover/card:opacity-100 group-focus-within/card:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:opacity-100',
            menu.presence.mounted && 'pointer-events-none opacity-0!',
          )}
        >
          <span
            className={cn(
              'flex h-7 w-7 items-center justify-center rounded-md border transition-colors duration-150',
              isWatched
                ? 'border-(--accent-act) bg-(--accent-act) text-(--on-accent-act)'
                : 'border-white/15 bg-black/65 text-white/65 backdrop-blur-xs group-not-aria-disabled/watch:group-hover/watch:border-white/30 group-not-aria-disabled/watch:group-hover/watch:text-white group-focus-visible/watch:text-white',
            )}
          >
            <Check aria-hidden='true' className='h-3.5 w-3.5' strokeWidth={2.5} />
          </span>
        </button>
      )}
      <InlineMenu
        presence={menu.presence}
        label={`More actions for ${coordinates}`}
        className='z-40 rounded-lg border border-white/[0.08] bg-zinc-950/85 backdrop-blur-md'
        onAction={menu.close}
        actions={[
          { key: 'back', label: 'Back', icon: ChevronLeft, muted: true, onSelect: menu.close },
          {
            key: 'play-from-start',
            label: 'Play from start',
            icon: RotateCcw,
            onSelect: () => onPlayFromStart(episode),
          },
          onToggleWatched && {
            key: 'toggle-watched',
            label: isWatched ? 'Mark unwatched' : 'Mark watched',
            icon: Check,
            disabled: watchedLocked,
            onSelect: () => onToggleWatched(episode),
          },
          onMarkWatchedThrough && {
            key: 'watched-through',
            label: 'Mark watched up to here',
            icon: CheckCheck,
            disabled: isWatchedDisabled,
            onSelect: () => onMarkWatchedThrough(episode),
          },
          {
            key: 'copy-link',
            label: 'Copy episode link',
            icon: Link2,
            onSelect: () =>
              void copyText(shareLink, {
                success: 'Episode link copied',
                successDetail: `${coordinates} · ${title}`,
                failure: 'Could not copy episode link',
              }),
          },
        ]}
      />
    </div>
  );
}
