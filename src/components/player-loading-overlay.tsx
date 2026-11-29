import { useEffect, useState } from 'react';
import { RemoteImage } from '@/components/remote-image';
import { IndeterminateBar } from '@/components/ui/skeleton';
import { useFailedSrc } from '@/hooks/use-failed-src';
import { cn, isHttpUrl } from '@/lib/utils';

const PLAYER_LOADING_STAGES = [
  { id: 'starting', label: 'Starting player' },
  { id: 'finding', label: 'Finding source' },
  { id: 'connecting', label: 'Connecting' },
  { id: 'buffering', label: 'Buffering' },
] as const;

interface PlayerLoadingOverlayProps {
  headline: string;
  detail?: string;
  /** Index into the starting → finding → connecting → buffering ladder. */
  stageIndex?: number;
  /** Title logo carried on the route state — brands the card while the resolve/buffer pipeline runs. */
  logo?: string;
  /** Details that may still supply a logo are loading — hold the logo slot instead of flashing the plain title. */
  logoPending?: boolean;
  /** Plain-text fallback when no logo is known, so the card always says what is opening. */
  title?: string;
  /** Short "S2:E4 · From 23:14" line naming where playback will land. */
  context?: string;
  /** Parent holds the mount briefly after the flag clears so the card dissolves out instead of popping off. */
  exiting?: boolean;
  onChooseStream: () => void;
  onBack: () => void;
}

export function PlayerLoadingOverlay({
  headline,
  detail,
  stageIndex = 0,
  logo,
  logoPending,
  title,
  context,
  exiting,
  onChooseStream,
  onBack,
}: PlayerLoadingOverlayProps) {
  const [logoSrc, onLogoError] = useFailedSrc(isHttpUrl(logo) ? logo : null);
  // The session host keeps one instance for the whole launch, so the reveal never restarts mid-load.
  const [revealed, setRevealed] = useState(false);
  useEffect(() => {
    if (exiting || revealed) return;
    // A CSS exit animation would paint a warm load that never finished its delayed entrance.
    const timer = window.setTimeout(() => setRevealed(true), 250);
    return () => window.clearTimeout(timer);
  }, [exiting, revealed]);
  if (!revealed) return null;

  return (
    <div className='pointer-events-none fixed inset-0 z-50 flex items-center justify-center p-4'>
      <div
        inert={exiting}
        className={cn(
          'pointer-events-auto relative max-h-[calc(100dvh-2rem)] w-full max-w-sm overflow-y-auto overscroll-contain rounded-xl border border-white/10 bg-zinc-950/95 p-5 shadow-2xl shadow-black/50 backdrop-blur-md motion-reduce:animate-none',
          exiting
            ? 'animate-out fade-out duration-150 ease-in fill-mode-forwards'
            : 'animate-in fade-in duration-200 ease-out',
        )}
      >
        {(logoSrc || logoPending || title || context) && (
          <div className='mb-5'>
            {logoSrc ? (
              <RemoteImage
                src={logoSrc}
                alt={title ?? ''}
                fadeIn
                onError={onLogoError}
                className='h-9 max-w-52 object-contain object-left'
              />
            ) : logoPending ? (
              <div aria-hidden='true' className='h-9' />
            ) : (
              title && (
                <p className='line-clamp-2 text-[17px] font-semibold leading-6 tracking-tight text-white'>
                  {title}
                </p>
              )
            )}
            {context && (
              <p className='mt-1.5 truncate text-xs font-medium tabular-nums leading-5 text-zinc-400'>
                {context}
              </p>
            )}
          </div>
        )}

        <p
          role='status'
          aria-live={exiting ? 'off' : 'polite'}
          aria-atomic='true'
          className='sr-only'
        >
          {[PLAYER_LOADING_STAGES[stageIndex]!.label, headline, detail].filter(Boolean).join('. ')}
        </p>
        <div aria-hidden='true'>
          <div className='flex items-center gap-2'>
            <span
              key={stageIndex}
              className='min-w-0 truncate text-sm font-medium leading-5 text-white animate-in fade-in duration-150 motion-reduce:animate-none'
            >
              {PLAYER_LOADING_STAGES[stageIndex]!.label}
            </span>
            <span className='ml-auto shrink-0 text-xs tabular-nums leading-5 text-zinc-400'>
              {stageIndex + 1} / {PLAYER_LOADING_STAGES.length}
            </span>
          </div>
          <div className='mt-2.5 flex gap-1.5'>
            {PLAYER_LOADING_STAGES.map((step, index) => (
              <div
                key={step.id}
                className={cn(
                  'relative h-0.5 flex-1 overflow-hidden rounded-full',
                  index < stageIndex
                    ? 'bg-(--accent-prog)/70'
                    : index === stageIndex
                      ? 'bg-[rgb(var(--accent-prog-rgb)/0.2)]'
                      : 'bg-white/10',
                )}
              >
                {index === stageIndex && (
                  <IndeterminateBar className='absolute inset-y-0 left-0 rounded-full bg-(--accent-prog) motion-reduce:hidden' />
                )}
              </div>
            ))}
          </div>
        </div>
        <p
          aria-hidden='true'
          className='mt-3 line-clamp-3 wrap-anywhere text-[13px] leading-5 text-zinc-300'
        >
          {[headline, detail].filter(Boolean).join(' · ')}
        </p>

        <div className='mt-5 flex flex-wrap items-center gap-2'>
          <button
            type='button'
            onClick={onChooseStream}
            className='min-h-9 rounded-md border border-white/10 bg-white/[0.06] px-3 text-[13px] font-medium text-white transition-colors hover:border-white/20 hover:bg-white/[0.1] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/50'
          >
            Choose stream
          </button>
          <button
            type='button'
            onClick={onBack}
            className='min-h-9 rounded-md px-3 text-[13px] font-medium text-zinc-400 transition-colors hover:bg-white/[0.05] hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/50'
          >
            Go back
          </button>
        </div>
      </div>
    </div>
  );
}
