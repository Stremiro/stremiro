import { ArrowLeft, Cloud } from 'lucide-react';
import { useEffect, useState } from 'react';
import { RemoteImage } from '@/components/remote-image';
import { Button } from '@/components/ui/button';
import { IndeterminateBar } from '@/components/ui/skeleton';
import { useFailedSrc } from '@/hooks/use-failed-src';
import { cn, isHttpUrl } from '@/lib/utils';

const PLAYER_LOADING_STAGES = ['starting', 'finding', 'connecting', 'buffering'] as const;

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
  const status = PLAYER_LOADING_STAGES[stageIndex] === 'buffering' ? 'Buffering' : headline;

  return (
    <div className='pointer-events-none fixed inset-0 z-50 flex items-center justify-center p-4'>
      <div
        inert={exiting}
        className={cn(
          'pointer-events-auto max-h-[calc(100dvh-2rem)] w-full max-w-[360px] overflow-y-auto overscroll-contain rounded-2xl border border-white/10 bg-[#121214]/98 p-5 shadow-[0_16px_48px_rgb(0_0_0/0.45)] motion-reduce:animate-none',
          exiting
            ? 'animate-out fade-out duration-150 ease-in fill-mode-forwards'
            : 'animate-in fade-in duration-150 ease-out',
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
                <p className='line-clamp-2 text-lg font-semibold leading-6 tracking-tight text-white'>
                  {title}
                </p>
              )
            )}
            {context && (
              <p className='mt-1 truncate text-xs font-medium tabular-nums leading-5 text-zinc-400'>
                {context}
              </p>
            )}
          </div>
        )}

        <div
          role='status'
          aria-live={exiting ? 'off' : 'polite'}
          aria-atomic='true'
          className='flex items-baseline justify-between gap-3 text-[13px] leading-5'
        >
          <span className='shrink-0 font-medium text-zinc-200'>{status}</span>
          {detail && (
            <span className='truncate text-xs text-zinc-400' title={detail}>
              {detail}
            </span>
          )}
        </div>
        <div aria-hidden='true' className='mt-2.5 flex gap-1'>
          {PLAYER_LOADING_STAGES.map((step, index) => (
            <div
              key={step}
              className={cn(
                'relative h-[3px] flex-1 overflow-hidden rounded-full',
                index < stageIndex
                  ? 'bg-(--accent-prog)/80'
                  : index === stageIndex
                    ? 'bg-[rgb(var(--accent-prog-rgb)/0.2)] motion-reduce:bg-(--accent-prog)/60'
                    : 'bg-white/10',
              )}
            >
              {index === stageIndex && (
                <IndeterminateBar className='absolute inset-y-0 left-0 rounded-full bg-(--accent-prog) motion-reduce:hidden' />
              )}
            </div>
          ))}
        </div>
        <div className='mt-5 flex flex-wrap items-center justify-between gap-2'>
          <Button
            type='button'
            size='sm'
            variant={null}
            onClick={onChooseStream}
            className='h-9 rounded-lg border border-white/10 bg-white/[0.06] text-[13px] text-zinc-100 hover:bg-white/10'
          >
            <Cloud aria-hidden='true' strokeWidth={1.7} />
            Choose stream
          </Button>
          <Button
            type='button'
            size='sm'
            variant={null}
            onClick={onBack}
            className='h-9 px-2 text-[13px] text-zinc-400 hover:text-white'
          >
            <ArrowLeft aria-hidden='true' strokeWidth={1.7} />
            Go back
          </Button>
        </div>
      </div>
    </div>
  );
}
