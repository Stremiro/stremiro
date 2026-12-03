import { ArrowLeft, ChevronsRight, Play, RotateCcw, TriangleAlert, X } from 'lucide-react';
import { useEffect, useRef, useSyncExternalStore } from 'react';
import { CHROME_CLOSE_BUTTON_CLASS, CHROME_ICON_STROKE } from '@/components/player-chrome-styles';
import { RemoteImage } from '@/components/remote-image';
import { ShortcutTable } from '@/components/shortcut-table';
import { usePlayerKeymap } from '@/hooks/use-app-ui-preferences';
import { useDelayedUnmount } from '@/hooks/use-delayed-unmount';
import { useFailedSrc } from '@/hooks/use-failed-src';
import type { Episode } from '@/lib/api';
import type { PlaybackClock } from '@/lib/player-clock';
import {
  ariaKeyShortcuts,
  buildPlayerShortcutRows,
  formatBindingKey,
  type PlayerKeymap,
} from '@/lib/player-keybindings';
import type { SubscribableStore } from '@/lib/subscribable-store';
import { clamp, cn, formatEpisodeHeading, getEpisodeTitle, isHttpUrl } from '@/lib/utils';

const ERROR_SECONDARY_BUTTON_CLASS =
  'rounded-lg border border-white/20 bg-white/5 px-4 py-2 text-sm font-medium text-white hover:bg-white/10 transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/30';
/** The expanded player's action lane owns placement above its measured chrome. */
const EOF_CARD_SLOT_CLASS =
  'pointer-events-auto flex min-w-0 max-w-full items-center animate-in fade-in duration-150 motion-reduce:animate-none';
const EOF_GLASS_CLASS = 'border border-white/10 bg-zinc-950/85 shadow-2xl shadow-black/60';
const EOF_EYEBROW_CLASS = 'text-[11px] font-medium leading-none text-white/65';

function EofCardThumbnail({ src, fallbackSrc }: { src: string; fallbackSrc?: string }) {
  return (
    <RemoteImage
      src={src}
      fallbackSrc={fallbackSrc}
      alt=''
      className='h-14 w-24 shrink-0 rounded-lg object-cover'
      loading='lazy'
    />
  );
}

interface PlayerErrorOverlayProps {
  message: string;
  onRetry: () => void;
  onChooseStream: () => void;
  onBack: () => void;
}

export function PlayerErrorOverlay({
  message,
  onRetry,
  onChooseStream,
  onBack,
}: PlayerErrorOverlayProps) {
  return (
    <div
      role='alert'
      className='absolute inset-0 z-50 flex flex-col items-center justify-center bg-black/85 px-6 text-center animate-in fade-in duration-150 motion-reduce:animate-none'
    >
      <div className='max-h-full w-full overflow-y-auto overscroll-contain px-1 py-6'>
        <TriangleAlert
          aria-hidden='true'
          className='mx-auto w-12 h-12 text-red-400/90 mb-4'
          strokeWidth={1.5}
        />
        <h2 className='text-2xl font-bold mb-2 tracking-tight'>Playback interrupted</h2>
        <p className='mx-auto text-zinc-400 mb-6 max-w-sm wrap-anywhere text-sm leading-relaxed'>
          {message}
        </p>
        <div className='flex flex-wrap items-center justify-center gap-3'>
          <button
            type='button'
            onClick={onRetry}
            className='rounded-lg bg-white px-4 py-2 text-sm font-semibold text-black transition-colors hover:bg-white/85 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60'
          >
            Retry playback
          </button>
          <button type='button' onClick={onChooseStream} className={ERROR_SECONDARY_BUTTON_CLASS}>
            Choose stream
          </button>
          <button type='button' onClick={onBack} className={ERROR_SECONDARY_BUTTON_CLASS}>
            Go back
          </button>
        </div>
      </div>
    </div>
  );
}

interface PlayerIdleOverlayProps {
  visible: boolean;
  isFullscreen: boolean;
  /** Title logo — route state first, fetched details as fallback; falls back to plain title text. */
  logo?: string;
  title?: string;
  /** e.g. "S2:E10" — omitted for movies. */
  episodeLabel?: string;
  episodeTitle?: string;
  overview?: string;
}

// Idle "you're watching" card for zero-input stretches while paused; timing/dismissal live in usePlayerIdleOverlay.
export function PlayerIdleOverlay({
  visible,
  isFullscreen,
  logo,
  title,
  episodeLabel,
  episodeTitle,
  overview,
}: PlayerIdleOverlayProps) {
  const [logoSrc, onLogoError] = useFailedSrc(isHttpUrl(logo) ? logo : null);
  const { mounted } = useDelayedUnmount(visible, 150);
  if (!mounted) return null;
  return (
    <div
      aria-hidden={!visible}
      className={cn(
        'pointer-events-none absolute inset-0 z-30 transition-opacity duration-150 ease-out motion-reduce:transition-none',
        visible ? 'animate-in fade-in duration-150 motion-reduce:animate-none' : 'opacity-0',
      )}
    >
      <div className='absolute inset-0 bg-black/25' />
      <div className='absolute inset-0 bg-linear-to-r from-black/75 via-black/30 to-transparent' />
      <div className='absolute inset-x-0 bottom-0 h-1/2 bg-linear-to-t from-black/65 to-transparent' />

      <div
        className={cn(
          'absolute bottom-[clamp(2rem,14vh,8rem)] right-8 max-h-[calc(100%-6rem)] max-w-2xl overflow-hidden',
          // Clears the docked sidebar the same way the chrome overlay does.
          isFullscreen ? 'left-10' : 'left-[96px]',
        )}
        style={{ fontFamily: '"Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif' }}
      >
        <p className='text-[15px] font-medium leading-6 tracking-normal text-white/85'>
          You're watching
        </p>
        {logoSrc ? (
          <RemoteImage
            src={logoSrc}
            alt={title ?? ''}
            loading='lazy'
            onError={onLogoError}
            className='mt-4 max-h-28 w-auto max-w-full object-contain object-left drop-shadow-[0_2px_12px_rgba(0,0,0,0.5)]'
          />
        ) : (
          title && (
            <h2 className='mt-3 line-clamp-2 wrap-anywhere text-[clamp(1.75rem,3.6vw,3rem)] font-semibold leading-tight tracking-tight text-white'>
              {title}
            </h2>
          )
        )}
        {episodeLabel && (
          <p className='mt-5 text-sm font-medium leading-5 tracking-normal text-white/75'>
            {episodeLabel}
          </p>
        )}
        {episodeTitle && (
          <h3 className='mt-1 line-clamp-2 wrap-anywhere text-xl font-semibold leading-snug text-white'>
            {episodeTitle}
          </h3>
        )}
        {overview && (
          <p className='mt-4 line-clamp-3 max-w-xl wrap-anywhere text-[15px] leading-6 text-white/80'>
            {overview}
          </p>
        )}
      </div>
    </div>
  );
}

interface PlayerPauseResumeButtonProps {
  visible: boolean;
  onResume: () => Promise<void>;
}

// Only healthy paused playback shows this; segment/EOF actions use the toolbar.
export function PlayerPauseResumeButton({ visible, onResume }: PlayerPauseResumeButtonProps) {
  const keymap = usePlayerKeymap();
  return (
    <div
      aria-hidden={!visible}
      className='pointer-events-none absolute inset-0 z-45 flex items-center justify-center'
    >
      <button
        type='button'
        aria-label='Resume playback'
        aria-keyshortcuts={ariaKeyShortcuts(keymap, 'togglePlay')}
        tabIndex={visible ? 0 : -1}
        onClick={(e) => {
          e.stopPropagation();
          void onResume().catch(() => undefined);
        }}
        className={cn(
          'flex h-20 w-20 items-center justify-center rounded-full bg-transparent text-white/90 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60',
          'transition-opacity duration-150 ease-out motion-reduce:transition-none motion-reduce:animate-none',
          visible
            ? 'pointer-events-auto opacity-100 animate-in fade-in duration-150 fill-mode-backwards [animation-delay:150ms]'
            : 'pointer-events-none opacity-0',
        )}
      >
        <Play
          className='ml-1 h-12 w-12 fill-current drop-shadow-[0_2px_12px_rgba(0,0,0,0.6)]'
          strokeWidth={1.5}
        />
      </button>
    </div>
  );
}

interface PlayerUpNextCardProps {
  episode: Episode;
  thumbnail?: string;
  fallbackThumbnail?: string;
  hideSpoiler?: boolean;
  /** Null snapshots keep the card manual-only. */
  autoPlayCountdown: SubscribableStore<number | null>;
  autoPlayDurationSeconds: number;
  onCancelAutoPlay: () => void;
  onPlayNext: () => void;
}

const UP_NEXT_RING_RADIUS = 8.25;
const UP_NEXT_RING_CIRCUMFERENCE = 2 * Math.PI * UP_NEXT_RING_RADIUS;

// EOF "Up Next": one click (or the next-episode key) runs the silent auto-resolve. With auto-play on, a countdown ring arms the
// same action; the cancel chip disarms it.
export function PlayerUpNextCard({
  episode,
  thumbnail,
  fallbackThumbnail,
  hideSpoiler = false,
  autoPlayCountdown,
  autoPlayDurationSeconds,
  onCancelAutoPlay,
  onPlayNext,
}: PlayerUpNextCardProps) {
  const imageSrc = (hideSpoiler ? undefined : thumbnail) || fallbackThumbnail;
  const heading = formatEpisodeHeading(
    episode.season,
    episode.episode,
    hideSpoiler ? getEpisodeTitle(undefined, episode.episode) : episode.title,
  );
  const playNextButtonRef = useRef<HTMLButtonElement | null>(null);
  const cancelButtonRef = (button: HTMLButtonElement | null) => {
    if (!button) return;
    return () => {
      if (document.activeElement === button) playNextButtonRef.current?.focus();
    };
  };
  const autoPlaySecondsLeft = useSyncExternalStore(
    autoPlayCountdown.subscribe,
    autoPlayCountdown.getSnapshot,
  );
  const keymap = usePlayerKeymap();
  const nextEpisodeKey = keymap.keys.nextEpisode[0];
  const countingDown = autoPlaySecondsLeft !== null;
  const ringProgress = countingDown
    ? clamp(autoPlaySecondsLeft / autoPlayDurationSeconds, 0, 1)
    : 0;
  return (
    <div data-player-interactive className={cn(EOF_CARD_SLOT_CLASS, 'gap-2')}>
      <button
        ref={playNextButtonRef}
        type='button'
        aria-keyshortcuts={ariaKeyShortcuts(keymap, 'nextEpisode')}
        onClick={(e) => {
          e.stopPropagation();
          onPlayNext();
        }}
        className={cn(
          EOF_GLASS_CLASS,
          'group/upnext flex min-w-0 max-w-md items-center gap-3 rounded-xl p-2.5 text-left transition-colors hover:bg-zinc-900/90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40',
        )}
      >
        {imageSrc && <EofCardThumbnail src={imageSrc} fallbackSrc={fallbackThumbnail} />}
        <div className='min-w-0'>
          <p className={EOF_EYEBROW_CLASS}>Up Next</p>
          <p className='mt-1 truncate text-sm font-semibold leading-snug text-white'>{heading}</p>
          <p className='mt-1 text-xs leading-snug text-white/65'>
            {countingDown ? (
              <>
                Playing in <span aria-hidden='true'>{autoPlaySecondsLeft}s</span>
                <span className='sr-only'>
                  —{' '}
                  {nextEpisodeKey !== undefined
                    ? `press ${formatBindingKey(nextEpisodeKey)} or `
                    : ''}
                  click to play now
                </span>
              </>
            ) : (
              'Play next episode'
            )}
          </p>
        </div>
        <div className='relative flex h-8 w-8 shrink-0 items-center justify-center overflow-hidden rounded-lg border border-white/12 bg-white/[0.04] transition-colors group-hover/upnext:bg-white/10'>
          {countingDown && (
            <svg aria-hidden='true' className='absolute inset-[5px] -rotate-90' viewBox='0 0 22 22'>
              <circle
                cx='11'
                cy='11'
                r={UP_NEXT_RING_RADIUS}
                fill='none'
                stroke='currentColor'
                strokeWidth='1.5'
                strokeDasharray={UP_NEXT_RING_CIRCUMFERENCE}
                strokeDashoffset={UP_NEXT_RING_CIRCUMFERENCE * (1 - ringProgress)}
                className='text-white/75 transition-[stroke-dashoffset] duration-1000 ease-linear motion-reduce:transition-none'
              />
            </svg>
          )}
          <Play className='ml-0.5 h-3.5 w-3.5 fill-white text-white' />
        </div>
      </button>
      {countingDown && (
        <button
          ref={cancelButtonRef}
          type='button'
          aria-label='Cancel autoplay'
          onClick={(e) => {
            e.stopPropagation();
            onCancelAutoPlay();
          }}
          className={cn(
            EOF_GLASS_CLASS,
            'flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-white/60 transition-colors hover:bg-zinc-900/90 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40',
          )}
        >
          <X className='h-3.5 w-3.5' />
        </button>
      )}
    </div>
  );
}

interface PlayerEndCardProps {
  title: string;
  thumbnail?: string;
  fallbackThumbnail?: string;
  /** 'card' floats above the expanded chrome (the Up Next slot); 'strip' docks inside the mini video surface. */
  variant?: 'card' | 'strip';
  onReplay: () => void;
  onBackToTitle: () => void;
}

// EOF without a next episode (movies, finales): replay or head back instead of idling on a frozen last frame.
// The mini strip keeps it visible under hover — docked chrome has no replay control of its own.
export function PlayerEndCard({
  title,
  thumbnail,
  fallbackThumbnail,
  variant,
  onReplay,
  onBackToTitle,
}: PlayerEndCardProps) {
  const imageSrc = thumbnail || fallbackThumbnail;
  if (variant === 'strip') {
    return (
      <div
        data-player-interactive
        className='absolute inset-x-2 bottom-2.5 z-[25] flex items-center gap-1.5'
      >
        <button
          type='button'
          onClick={(e) => {
            e.stopPropagation();
            onReplay();
          }}
          className='flex min-h-10 min-w-0 flex-1 items-center gap-2 rounded-lg border border-white/15 bg-black/80 px-3 py-2 text-left transition-colors duration-200 hover:bg-black/90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60'
        >
          {imageSrc && (
            <RemoteImage
              src={imageSrc}
              fallbackSrc={fallbackThumbnail}
              alt=''
              className='h-7 w-12 shrink-0 rounded object-cover'
            />
          )}
          <span className='min-w-0 flex-1 truncate text-xs font-medium text-white'>
            Watch again
          </span>
          <RotateCcw className='ml-0.5 h-3.5 w-3.5 shrink-0 text-white/90' />
        </button>
        <button
          type='button'
          aria-label='Back to title'
          onClick={(e) => {
            e.stopPropagation();
            onBackToTitle();
          }}
          className='flex h-10 w-10 shrink-0 items-center justify-center rounded-lg border border-white/15 bg-black/80 text-white/80 transition-colors duration-200 hover:bg-black/90 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/60'
        >
          <ArrowLeft className='h-3.5 w-3.5' />
        </button>
      </div>
    );
  }

  return (
    <div
      data-player-interactive
      className={cn(EOF_CARD_SLOT_CLASS, EOF_GLASS_CLASS, 'w-[420px] gap-3 rounded-2xl p-4')}
    >
      {imageSrc && <EofCardThumbnail src={imageSrc} fallbackSrc={fallbackThumbnail} />}
      <div className='min-w-0 flex-1'>
        <p className={EOF_EYEBROW_CLASS}>Playback finished</p>
        <p className='mt-1.5 line-clamp-2 text-sm font-semibold leading-snug text-white'>{title}</p>
        <div className='mt-3 flex flex-wrap items-center gap-2'>
          <button
            type='button'
            onClick={(e) => {
              e.stopPropagation();
              onReplay();
            }}
            className='flex min-h-9 items-center gap-2 rounded-lg bg-white px-3 py-2 text-xs font-semibold text-black transition-colors hover:bg-white/85 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/70 focus-visible:ring-offset-2 focus-visible:ring-offset-zinc-950'
          >
            <RotateCcw className='h-3.5 w-3.5' />
            Watch again
          </button>
          <button
            type='button'
            onClick={(e) => {
              e.stopPropagation();
              onBackToTitle();
            }}
            className='min-h-9 rounded-lg px-3 py-2 text-xs font-medium text-white/75 transition-colors hover:bg-white/10 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/50'
          >
            Back to title
          </button>
        </div>
      </div>
    </div>
  );
}

const SKIP_BUTTON_SURFACE_CLASS =
  'border border-white/[0.12] bg-zinc-950/80 text-white/95 shadow-[0_10px_24px_-14px_rgb(0_0_0/0.8),inset_0_1px_0_rgb(255_255_255/0.08)] backdrop-blur-md transition-colors duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] hover:border-white/20 hover:bg-zinc-900/90 focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-(--accent-skip)/60 motion-reduce:transition-none';

interface PlayerSkipAction {
  label: string;
  onSkip: () => void;
}

export function PlayerSkipButton({
  action,
  keymap,
  variant = 'full',
  className,
  tabIndex,
  clock,
  segmentStart,
  segmentEnd,
}: {
  action: PlayerSkipAction;
  keymap: PlayerKeymap;
  variant?: 'full' | 'compact';
  className?: string;
  tabIndex?: number;
  clock?: PlaybackClock;
  segmentStart?: number;
  segmentEnd?: number;
}) {
  return (
    <button
      type='button'
      data-player-interactive
      tabIndex={tabIndex}
      onClick={(event) => {
        event.stopPropagation();
        action.onSkip();
      }}
      aria-label={action.label}
      aria-keyshortcuts={ariaKeyShortcuts(keymap, 'skipSegment')}
      className={cn(
        'relative flex min-w-0 max-w-full cursor-pointer items-center overflow-hidden',
        variant === 'compact'
          ? 'gap-1.5 rounded-lg px-2.5 py-1.5 text-xs'
          : 'min-h-10 gap-2 rounded-lg px-3.5 py-2 text-[13px] font-medium tracking-tight animate-in fade-in duration-200 motion-reduce:animate-none',
        SKIP_BUTTON_SURFACE_CLASS,
        className,
      )}
    >
      <ChevronsRight
        aria-hidden='true'
        className={cn(
          'shrink-0 text-(--accent-skip)',
          variant === 'compact' ? 'h-3.5 w-3.5' : 'h-4 w-4',
        )}
        strokeWidth={CHROME_ICON_STROKE}
      />
      <span className='truncate'>{action.label}</span>
      {clock &&
        segmentStart !== undefined &&
        segmentEnd !== undefined &&
        segmentEnd > segmentStart && (
          <SkipSegmentProgress clock={clock} start={segmentStart} end={segmentEnd} />
        )}
    </button>
  );
}

// Only this leaf subscribes to the clock, so ticks never re-render the button.
function SkipSegmentProgress({
  clock,
  start,
  end,
}: {
  clock: PlaybackClock;
  start: number;
  end: number;
}) {
  const time = useSyncExternalStore(clock.subscribe, clock.getSnapshot);
  const pct = clamp(((time - start) / (end - start)) * 100, 0, 100);
  return (
    <span
      aria-hidden='true'
      className='pointer-events-none absolute inset-x-2.5 bottom-1.5 h-[2px] overflow-hidden rounded-[1px] bg-white/15'
    >
      <span
        className='block h-full origin-left bg-(--accent-skip)'
        style={{ transform: `scaleX(${pct / 100})` }}
      />
    </span>
  );
}

interface PlayerShortcutsOverlayProps {
  keymap: PlayerKeymap;
  onClose: () => void;
}

// The shortcuts binding toggles this from the hotkey layer; the Escape chain in
// usePlayerHotkeys closes it before panels, fullscreen, or back-nav.
export function PlayerShortcutsOverlay({ keymap, onClose }: PlayerShortcutsOverlayProps) {
  const rows = buildPlayerShortcutRows(keymap);
  const dialogRef = useRef<HTMLDivElement>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);

  // `aria-modal` must be honest: grab focus on open so Tab starts inside the
  // dialog instead of reaching the chrome under it, and hand focus back to
  // whatever had it (the player chrome) when the overlay closes.
  useEffect(() => {
    const previouslyFocused =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialogRef.current?.focus();
    return () => previouslyFocused?.focus();
  }, []);

  return (
    <div
      data-player-interactive
      className='absolute inset-0 z-90 flex items-center justify-center px-6'
    >
      {/* Click-anywhere dismiss — the surface under it stays put. */}
      <button
        type='button'
        tabIndex={-1}
        aria-label='Close shortcuts'
        onClick={onClose}
        className='absolute inset-0 cursor-default bg-black/60 animate-in fade-in duration-200 motion-reduce:animate-none'
      />
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions */}
      <div
        ref={dialogRef}
        role='dialog'
        aria-modal='true'
        aria-label='Keyboard shortcuts'
        tabIndex={-1}
        onKeyDown={(event) => {
          if (event.key !== 'Tab') return;
          event.preventDefault();
          const target =
            document.activeElement === closeButtonRef.current ||
            (document.activeElement === dialogRef.current && event.shiftKey)
              ? viewportRef.current
              : closeButtonRef.current;
          target?.focus();
        }}
        className='relative flex min-h-0 max-h-[calc(100%-3rem)] w-full max-w-2xl flex-col overflow-hidden rounded-2xl border border-white/[0.08] bg-zinc-950/95 shadow-2xl shadow-black/70 animate-in fade-in zoom-in-95 duration-200 outline-hidden motion-reduce:animate-none'
      >
        <div className='flex shrink-0 items-center justify-between gap-3 border-b border-white/[0.07] px-5 pb-3 pt-4'>
          <h2 className='text-[15px] font-semibold tracking-tight text-white'>
            Keyboard shortcuts
          </h2>
          <button
            ref={closeButtonRef}
            type='button'
            onClick={onClose}
            aria-label='Close shortcuts'
            aria-keyshortcuts='Escape'
            className={CHROME_CLOSE_BUTTON_CLASS}
          >
            <X aria-hidden='true' className='h-4 w-4' strokeWidth={CHROME_ICON_STROKE} />
          </button>
        </div>
        {/* eslint-disable jsx-a11y/no-noninteractive-tabindex -- Keyboard-scrollable viewport. */}
        <div
          ref={viewportRef}
          role='region'
          aria-label='Player shortcuts'
          tabIndex={0}
          className='@container min-h-0 flex-1 overflow-y-auto overscroll-contain px-5 py-3 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-white/40'
        >
          <ShortcutTable shortcuts={rows} />
        </div>
        {/* eslint-enable jsx-a11y/no-noninteractive-tabindex */}
        <p className='shrink-0 border-t border-white/[0.07] px-5 py-3 text-[12px] text-zinc-500'>
          Change these keys in Settings → Shortcuts.
        </p>
      </div>
    </div>
  );
}
