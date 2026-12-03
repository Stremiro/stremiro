import { useEffect, useRef, useState } from 'react';
import {
  YOUTUBE_PLAYER_STATE,
  buildYouTubeEmbedUrl,
  isYouTubePlayerOrigin,
  isYouTubeReadyEvent,
  parseYouTubeMessage,
  parseYouTubePlayerState,
  postYouTubeCommand,
  postYouTubeListening,
  retryYouTubeHandshake,
} from '@/lib/youtube-player';
import { cn } from '@/lib/utils';

interface HoverTrailerPreviewProps {
  videoId: string;
  onUnavailable: () => void;
  onRevealChange: (revealed: boolean) => void;
}

// Give YouTube's title and pause chrome time to hide after playback starts.
const REVEAL_SETTLE_MS = 4_200;
const PLAYBACK_START_TIMEOUT_MS = 8_000;

type PreviewPhase = 'hidden' | 'loading' | 'settling' | 'revealed';

// The card keys this component by video ID so each embed owns its timers and messages.
export function HoverTrailerPreview({
  videoId,
  onUnavailable,
  onRevealChange,
}: HoverTrailerPreviewProps) {
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const [phase, setPhase] = useState<PreviewPhase>('hidden');
  const revealed = phase === 'revealed';

  useEffect(() => {
    const iframe = iframeRef.current;
    const artwork = iframe?.parentElement;
    if (!iframe || !artwork) return;

    let intersects = false;
    let active = false;
    let connected = false;
    let failed = false;
    let hasPlayed = false;
    let currentPhase: PreviewPhase = 'hidden';
    let revealTimer: number | undefined;
    let startTimer: number | undefined;

    const shouldPlay = () => intersects && !document.hidden && document.hasFocus();
    const setPlayback = () => {
      if (shouldPlay()) {
        postYouTubeCommand(iframe, 'mute');
        postYouTubeCommand(iframe, 'playVideo');
      } else {
        postYouTubeCommand(iframe, 'pauseVideo');
      }
    };
    const updatePhase = (next: PreviewPhase) => {
      currentPhase = next;
      setPhase(next);
    };
    const hidePreview = () => {
      window.clearTimeout(startTimer);
      window.clearTimeout(revealTimer);
      updatePhase('hidden');
    };
    const fail = () => {
      if (failed) return;
      failed = true;
      hidePreview();
      onUnavailable();
    };
    const waitForPlayback = () => {
      if (currentPhase === 'loading') return;
      window.clearTimeout(revealTimer);
      updatePhase('loading');
      startTimer = window.setTimeout(fail, PLAYBACK_START_TIMEOUT_MS);
    };
    const syncVisibility = () => {
      const nextActive = shouldPlay();
      if (failed || active === nextActive) return;
      active = nextActive;
      if (active) {
        waitForPlayback();
      } else {
        hidePreview();
      }
      setPlayback();
    };
    const handshake = () => {
      if (failed) return;
      postYouTubeListening(iframe);
      postYouTubeCommand(iframe, 'addEventListener', ['onStateChange']);
      postYouTubeCommand(iframe, 'addEventListener', ['onError']);
      setPlayback();
    };

    const handleMessage = (event: MessageEvent) => {
      if (failed || event.source !== iframe.contentWindow || !isYouTubePlayerOrigin(event.origin)) {
        return;
      }

      const payload = parseYouTubeMessage(event.data);
      if (isYouTubeReadyEvent(payload)) {
        connected = true;
        handshake();
        return;
      }
      if (payload?.event === 'onError') {
        fail();
        return;
      }

      const state = parseYouTubePlayerState(payload);
      if (state === null) return;
      connected = true;

      if (!shouldPlay()) {
        if (state === YOUTUBE_PLAYER_STATE.PLAYING || state === YOUTUBE_PLAYER_STATE.BUFFERING) {
          postYouTubeCommand(iframe, 'pauseVideo');
        }
        return;
      }

      if (state === YOUTUBE_PLAYER_STATE.PLAYING) {
        hasPlayed = true;
        if (currentPhase !== 'loading') return;
        window.clearTimeout(startTimer);
        updatePhase('settling');
        revealTimer = window.setTimeout(() => {
          if (shouldPlay()) {
            updatePhase('revealed');
          } else {
            syncVisibility();
          }
        }, REVEAL_SETTLE_MS);
        return;
      }

      if (state === YOUTUBE_PLAYER_STATE.BUFFERING) {
        if (currentPhase === 'settling') waitForPlayback();
        return;
      }

      if (state === YOUTUBE_PLAYER_STATE.ENDED) {
        waitForPlayback();
        postYouTubeCommand(iframe, 'seekTo', [0, true]);
        setPlayback();
      } else if (state === YOUTUBE_PLAYER_STATE.PAUSED && hasPlayed) {
        waitForPlayback();
        setPlayback();
      }
    };

    const observer = new IntersectionObserver(([entry]) => {
      intersects = entry?.isIntersecting ?? false;
      syncVisibility();
    });
    observer.observe(artwork);
    iframe.addEventListener('load', handshake);
    window.addEventListener('message', handleMessage);
    document.addEventListener('visibilitychange', syncVisibility);
    window.addEventListener('blur', syncVisibility);
    window.addEventListener('focus', syncVisibility);
    const cancelHandshake = retryYouTubeHandshake(handshake, () => connected || failed);
    return () => {
      cancelHandshake();
      window.clearTimeout(startTimer);
      window.clearTimeout(revealTimer);
      observer.disconnect();
      iframe.removeEventListener('load', handshake);
      window.removeEventListener('message', handleMessage);
      document.removeEventListener('visibilitychange', syncVisibility);
      window.removeEventListener('blur', syncVisibility);
      window.removeEventListener('focus', syncVisibility);
    };
  }, [onUnavailable]);

  useEffect(() => onRevealChange(revealed), [onRevealChange, revealed]);

  // YouTube embeds require scripts+same-origin; the sandbox still bounds top-level navigation.
  /* eslint-disable react/iframe-missing-sandbox */
  return (
    <>
      {(phase === 'settling' || revealed) && (
        <div
          aria-hidden
          className={cn(
            'pointer-events-none absolute inset-x-0 top-0 z-20 h-[2px] origin-left bg-(--accent-prog)/90 shadow-[0_0_6px_rgb(var(--accent-prog-rgb)/0.45)] transition-opacity duration-300 motion-safe:animate-[watch-progress-entrance_linear_both] motion-reduce:transition-none',
            revealed && 'opacity-0',
          )}
          style={{ animationDuration: `${REVEAL_SETTLE_MS}ms` }}
        />
      )}
      {/* eslint-disable-next-line jsx-a11y/iframe-has-title -- the noninteractive preview is hidden from assistive technology. */}
      <iframe
        ref={iframeRef}
        src={buildYouTubeEmbedUrl(videoId, {
          controls: false,
          mute: true,
          jsApi: true,
          chromeless: true,
          origin: window.location.origin,
        })}
        className={cn(
          'pointer-events-none absolute inset-0 h-full w-full scale-[1.3] border-0 ease-out',
          revealed
            ? 'opacity-100 transition-opacity duration-500'
            : 'opacity-0 transition-opacity duration-75',
        )}
        sandbox='allow-scripts allow-same-origin allow-presentation allow-popups'
        allow='accelerometer; autoplay; encrypted-media; gyroscope; picture-in-picture'
        referrerPolicy='strict-origin-when-cross-origin'
        tabIndex={-1}
        aria-hidden
      />
    </>
  );
  /* eslint-enable react/iframe-missing-sandbox */
}
