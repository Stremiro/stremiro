import {
  useCallback,
  type Dispatch,
  type RefObject,
  type SetStateAction,
  useEffect,
  useEffectEvent,
  useRef,
  useState,
} from 'react';
import { useAppUiPreferences } from '@/hooks/use-app-ui-preferences';
import type { PlayerStreamSession } from '@/hooks/use-player-stream-session';
import type { SubtitleAdjustmentSettings } from '@/hooks/use-subtitle-adjustments';
import { getErrorMessage, type PlaybackLanguagePreferences } from '@/lib/api';
import { notifyAction } from '@/lib/notify';
import type { PlaybackClock } from '@/lib/player-clock';
import {
  enqueuePlayerLifecycle,
  listenMpvEvents,
  mpvCommand,
  mpvDestroy,
  mpvInit,
  readPlaybackPositionProbe,
  type PlayerSeekTarget,
  setMpvAudioSettings,
  setMpvProperties,
  setMpvSubtitleAppearance,
} from '@/lib/player-mpv';
import { isNearMediaEnd } from '@/lib/player-skip';
import { usePlayerSession } from '@/lib/player-session';
import { formatTime, type TimerHandle } from '@/lib/utils';

const TIME_UPDATE_THROTTLE_MS = 350;
const HIDDEN_TIME_UPDATE_THROTTLE_MS = 1000;
// Position probe cadence: subscribers get ~3Hz while per-frame property events stay off.
const POSITION_POLL_MS = 300;
const POSITION_MAINTENANCE_POLL_MS = 1000;
// Post-pause probe grace covers optimistic-seek settle ticks and a quick resume click.
const PAUSED_POLL_GRACE_MS = 1500;
const POSITION_POLL_FAILURE_BUDGET_MS = 7500;
// The buffered-ahead band only needs to move when it visibly would.
const BUFFERED_PUBLISH_DELTA_SECS = 0.5;
const IDLE_GRACE_MS = 4000;
// Mid-playback `idle-active` = source dropped under a live playhead; if still dead after this window the failure must reach the user.
const IDLE_DEAD_VERDICT_MS = 10_000;
const TRACK_REFRESH_COALESCE_MS = 120;
const FORCE_SHOW_AFTER_MS = 6500;

type StreamFailureOutcome = 'load-failed' | 'disconnected';

export function getPlayerStreamLoadKey(stream: PlayerStreamSession): string {
  return JSON.stringify([
    stream.activeStreamUrl,
    stream.activeStreamKey,
    stream.activeStreamMpvHttpHeaderFields,
    stream.loadRevision ?? 0,
  ]);
}

interface UsePlayerMpvLifecycleArgs {
  stream: PlayerStreamSession;
  activeStreamLoadKey: string;
  isHistoryResume: boolean;
  /** Read at apply time — a mid-init pref change must not bind a stale speed. */
  playbackSpeedRef: RefObject<number>;
  /** Read at apply time — a mid-init pref hydration must not bind stale defaults. */
  subtitleSettingsRef: RefObject<SubtitleAdjustmentSettings>;
  playbackLanguagePreferencesRef: RefObject<PlaybackLanguagePreferences>;
  volumeRef: RefObject<number>;
  isMutedRef: RefObject<boolean>;
  mountedRef: RefObject<boolean>;
  isDestroyedRef: RefObject<boolean>;
  mpvInitializedRef: RefObject<boolean>;
  isLoading: boolean;
  isPlayingRef: RefObject<boolean>;
  clock: PlaybackClock;
  observedPositionRef: RefObject<number | null>;
  /** Buffered-ahead seconds store — feeds the seekbar band without player-tree renders. */
  bufferedClock: PlaybackClock;
  durationRef: RefObject<number>;
  playbackVerifiedAtRef: RefObject<number>;
  errorRef: RefObject<string | null>;
  recoverableStreamErrorRef: RefObject<string | null>;
  forceShowTimeoutRef: RefObject<TimerHandle | null>;
  saveProgressRef: RefObject<(() => Promise<void>) | undefined>;
  setIsLoading: Dispatch<SetStateAction<boolean>>;
  setError: (value: string | null) => void;
  setStreamError: (value: string) => void;
  setDuration: Dispatch<SetStateAction<number>>;
  setIsPlaying: Dispatch<SetStateAction<boolean>>;
  applyNativeVolume: (value: number) => void;
  applyNativeMute: (muted: boolean) => void;
  setPlaybackSpeed: Dispatch<SetStateAction<number>>;
  setMpvSurfaceReady: Dispatch<SetStateAction<boolean>>;
  /** Imperative margin re-apply — a reconfig event must not re-render the player tree. */
  requestSurfaceRefresh: () => void;
  isResolvingRef: RefObject<boolean>;
  // Callbacks read through `useEffectEvent` wrappers so the stream effect always invokes the latest props.
  clearUiTimers: () => void;
  clearResumeRetryTimer: () => void;
  clearRecoveryTimers: () => void;
  prepareForStreamLoad: () => boolean;
  markPlaybackReady: () => void;
  /** First advancing playhead tick; idempotent per stream. */
  markPlaybackVerified: () => void;
  applyResumeIfReady: () => Promise<void>;
  onEndedChange: (ended: boolean) => void;
  /** Optimistic-seek gate: true while a time-pos tick should be swallowed for the pending target. */
  observeTimeUpdate: (timePos: number, now: number) => boolean;
  /** True while an optimistic seek is pending — keeps the probe alive past the idle gate. */
  isSeekPending: () => boolean;
  getSeekTarget: () => PlayerSeekTarget | null;
  retryFailedSeek: (position: number) => boolean;
  /** Resume seeks bypass optimistic seeking and need observed positions while paused. */
  isResumePending: () => boolean;
  /** True when a native track change owns the confirmed snapshot. */
  onObservedTrackSelection: (type: 'audio' | 'sub', id: number | null) => boolean;
  refreshTracks: () => Promise<unknown>;
  reportStreamFailure: (
    outcome: StreamFailureOutcome,
    sourceUrl?: string,
    streamKey?: string,
  ) => void;
  recoverFromSlowStartup: (sourceUrl: string, outcome: StreamFailureOutcome) => Promise<boolean>;
  reopenSelectorForSavedStreamFailure: () => void;
  stopLoading: (makeTransparent?: boolean) => void;
  setTransparent: (transparent: boolean) => void;
  restorePlayerSurface: () => void;
  revealControls: () => void;
}

export function usePlayerMpvLifecycle({
  stream,
  activeStreamLoadKey,
  isHistoryResume,
  playbackSpeedRef,
  subtitleSettingsRef,
  playbackLanguagePreferencesRef,
  volumeRef,
  isMutedRef,
  mountedRef,
  isDestroyedRef,
  mpvInitializedRef,
  isLoading,
  isPlayingRef,
  clock,
  observedPositionRef,
  bufferedClock,
  durationRef,
  playbackVerifiedAtRef,
  errorRef,
  recoverableStreamErrorRef,
  forceShowTimeoutRef,
  saveProgressRef,
  setIsLoading,
  setError,
  setStreamError,
  setDuration,
  setIsPlaying,
  applyNativeVolume,
  applyNativeMute,
  setPlaybackSpeed,
  setMpvSurfaceReady,
  isResolvingRef,
  ...callbacks
}: UsePlayerMpvLifecycleArgs) {
  const { trayPause } = usePlayerSession();
  const {
    preferences: {
      audioDelay,
      nightMode,
      subtitleFont,
      subtitleColor,
      subtitleEdge,
      subtitleBold,
      subtitleItalic,
    },
  } = useAppUiPreferences((preferences) => ({
    audioDelay: preferences.audioDelay,
    nightMode: preferences.nightMode,
    subtitleFont: preferences.subtitleFont,
    subtitleColor: preferences.subtitleColor,
    subtitleEdge: preferences.subtitleEdge,
    subtitleBold: preferences.subtitleBold,
    subtitleItalic: preferences.subtitleItalic,
  }));
  const {
    activeStreamUrl,
    activeStreamMpvHttpHeaderFields,
    activeStreamKey,
    committedStreamUrlRef,
  } = stream;
  const isDev = import.meta.env.DEV;
  // Effect events keep callback changes from restarting the native player.
  const getCallbacks = useEffectEvent(() => callbacks);
  const isHistoryResumeNow = useEffectEvent(() => isHistoryResume);
  const isLoadingNow = useEffectEvent(() => isLoading);
  const [isBuffering, setIsBuffering] = useState(false);
  const isBufferingRef = useRef(false);
  const [nextEpisodePrefetchDue, setNextEpisodePrefetchDue] = useState(false);
  const nativeInstanceActiveRef = useRef(false);
  const refreshPositionRef = useRef<(() => void) | null>(null);
  const requestPositionRefresh = useCallback(() => refreshPositionRef.current?.(), []);
  const applyAudioSettings = useEffectEvent(
    (settings?: Parameters<typeof setMpvAudioSettings>[0]) => {
      const patch = settings ?? {
        audioDelay: audioDelay || undefined,
        nightMode: nightMode || undefined,
      };
      if (patch.audioDelay === undefined && patch.nightMode === undefined) return;
      return setMpvAudioSettings(patch).catch((error: unknown) => {
        if (!mountedRef.current || isDestroyedRef.current) return;
        notifyAction("Couldn't apply audio settings", {
          detail: getErrorMessage(error),
          tone: 'error',
        });
      });
    },
  );

  // Delay changes must not rebuild mpv's audio filter chain.
  useEffect(() => {
    if (mpvInitializedRef.current && !isDestroyedRef.current) {
      void applyAudioSettings({ audioDelay });
    }
  }, [audioDelay, mpvInitializedRef, isDestroyedRef]);

  useEffect(() => {
    if (mpvInitializedRef.current && !isDestroyedRef.current) {
      void applyAudioSettings({ nightMode });
    }
  }, [nightMode, mpvInitializedRef, isDestroyedRef]);

  const applySubtitleAppearance = useEffectEvent((freshCore = false) => {
    // These preferences already match the bundled mpv's config-free defaults.
    if (
      freshCore &&
      subtitleFont === 'default' &&
      subtitleColor === 'white' &&
      subtitleEdge === 'outline' &&
      !subtitleBold &&
      !subtitleItalic
    ) {
      return;
    }
    return setMpvSubtitleAppearance({
      font: subtitleFont,
      color: subtitleColor,
      edge: subtitleEdge,
      bold: subtitleBold,
      italic: subtitleItalic,
    }).catch((error: unknown) => {
      if (!mountedRef.current || isDestroyedRef.current) return;
      notifyAction("Couldn't apply subtitle appearance", {
        detail: getErrorMessage(error),
        tone: 'error',
      });
    });
  });

  useEffect(() => {
    if (mpvInitializedRef.current && !isDestroyedRef.current) {
      void applySubtitleAppearance();
    }
  }, [
    subtitleFont,
    subtitleColor,
    subtitleEdge,
    subtitleBold,
    subtitleItalic,
    mpvInitializedRef,
    isDestroyedRef,
  ]);

  useEffect(() => {
    const publishVisiblePosition = () => {
      if (document.hidden) return;
      // Paused polling may be idle when a hidden window becomes visible.
      clock.publish(clock.ref.current);
      bufferedClock.publish(bufferedClock.ref.current);
      requestPositionRefresh();
    };
    document.addEventListener('visibilitychange', publishVisiblePosition);
    return () => document.removeEventListener('visibilitychange', publishVisiblePosition);
  }, [clock, bufferedClock, requestPositionRefresh]);

  const startPlayer = useEffectEvent(() => {
    if (!activeStreamUrl) {
      // A direct swap stops in native init. A cleared source must stop while its replacement resolves.
      if (nativeInstanceActiveRef.current) {
        void enqueuePlayerLifecycle(() => mpvCommand({ kind: 'stop' })).catch(() => {
          if (isDev) console.warn('[player] mpv stop best-effort failed');
        });
      }
      return;
    }

    isDestroyedRef.current = false;
    mpvInitializedRef.current = false;

    let cancelled = false;
    let unlisten: (() => void) | undefined;
    let loadDispatched = false;
    let startFileSeen = false;
    let loadfileSent = false;
    let trackRefreshTimer: TimerHandle | null = null;
    let surfaceRefreshFrame: number | null = null;
    let idleGraceTimer: TimerHandle | null = null;
    let idleDeadTimer: TimerHandle | null = null;
    let idleActive = false;
    let positionPollTimer: TimerHandle | null = null;
    let positionPollInFlight = false;
    let positionPollRequested = false;
    let positionGeneration = 0;
    let previousNativePosition: { time: number; at: number; streamError: string | null } | null =
      null;
    let seeking = false;
    let playbackRestarted = false;
    let pendingEof = false;
    let eofGeneration = 0;
    let lastTimePublishAt = 0;
    let lastBufferedPublishAt = 0;
    let pausedPollGraceUntil = 0;
    let probeFailuresSince: number | null = null;
    let nearCompletionSaved = false;
    let lastPrefetchDue = false;

    // Cosmetic property writes must never fail init — a reject here would surface "Failed to initialize player" on a live mpv.
    const setMpvPropertiesBestEffort = (properties: Parameters<typeof setMpvProperties>[0]) =>
      setMpvProperties(properties).catch(() => {
        if (isDev) console.warn('[player] mpv property batch apply best-effort failed');
      });

    const streamGone = () => cancelled || !mountedRef.current || isDestroyedRef.current;

    const isPlayheadNearEnd = () => isNearMediaEnd(clock.ref.current, durationRef.current);

    const clearTimer = (handle: TimerHandle | null): null => {
      if (handle !== null) clearTimeout(handle);
      return null;
    };

    const clearTransientTimers = () => {
      pendingEof = false;
      eofGeneration += 1;
      trackRefreshTimer = clearTimer(trackRefreshTimer);
      if (surfaceRefreshFrame !== null) {
        window.cancelAnimationFrame(surfaceRefreshFrame);
        surfaceRefreshFrame = null;
      }
      idleGraceTimer = clearTimer(idleGraceTimer);
      idleDeadTimer = clearTimer(idleDeadTimer);
      positionPollTimer = clearTimer(positionPollTimer);
    };

    // mpv bursts file-loaded + reconfig + track notifications on every mount/recovery — coalesce to one refresh per quiet period.
    const scheduleTrackRefresh = () => {
      trackRefreshTimer = clearTimer(trackRefreshTimer);
      trackRefreshTimer = setTimeout(() => {
        trackRefreshTimer = null;
        if (!streamGone()) {
          void getCallbacks().refreshTracks();
        }
      }, TRACK_REFRESH_COALESCE_MS);
    };

    const scheduleSurfaceRefresh = () => {
      if (surfaceRefreshFrame !== null) return;
      surfaceRefreshFrame = window.requestAnimationFrame(() => {
        surfaceRefreshFrame = null;
        if (!streamGone()) getCallbacks().requestSurfaceRefresh();
      });
    };

    const handleIdleActive = () => {
      if (streamGone() || !idleActive || errorRef.current) return;
      if (isLoadingNow() && !loadfileSent) return;

      const verifiedAt = playbackVerifiedAtRef.current;
      const graceRemaining = IDLE_GRACE_MS - (performance.now() - verifiedAt);
      if (verifiedAt > 0 && graceRemaining > 0) {
        if (idleGraceTimer === null) {
          idleGraceTimer = setTimeout(() => {
            idleGraceTimer = null;
            handleIdleActive();
          }, graceRemaining);
        }
        return;
      }

      const hasProgressedMeaningfully = clock.ref.current > 2 && durationRef.current > 0;

      if (isPlayheadNearEnd()) return;

      const currentUrl = committedStreamUrlRef.current;
      if (!currentUrl) return;

      const duringInitialLoad = isLoadingNow();
      const outcome = duringInitialLoad ? 'load-failed' : 'disconnected';

      // Report only where recovery never runs — `recover_playback_stream` records the outcome itself.
      if (isHistoryResumeNow() && duringInitialLoad) {
        getCallbacks().reportStreamFailure(outcome, activeStreamUrl, activeStreamKey);
        getCallbacks().stopLoading();
        getCallbacks().reopenSelectorForSavedStreamFailure();
        return;
      }

      if (verifiedAt > 0 || hasProgressedMeaningfully) {
        getCallbacks().reportStreamFailure(outcome, activeStreamUrl, activeStreamKey);
        // Nothing reloads a mid-playback idle — arm a verdict; recovery, a swap, or position movement cancels it.
        if (idleDeadTimer === null) {
          const deadPosition = clock.ref.current;
          idleDeadTimer = setTimeout(() => {
            idleDeadTimer = null;
            if (streamGone()) return;
            if (errorRef.current || isResolvingRef.current || isLoadingNow()) {
              return;
            }
            if (clock.ref.current > deadPosition + 0.5) return;
            setStreamError('This stream disconnected. Try another stream.');
          }, IDLE_DEAD_VERDICT_MS);
        }
        return;
      }

      // idle-active can fire mid-playback: re-check near-end/verified before failing after recovery.
      void getCallbacks()
        .recoverFromSlowStartup(currentUrl, outcome)
        .then((didRecover) => {
          // A swap/unmount during the up-to-45s recovery must not fail the stream that replaced it.
          if (streamGone() || didRecover || errorRef.current || isResolvingRef.current) return;

          if (isPlayheadNearEnd()) return;

          if (playbackVerifiedAtRef.current > 0 && clock.ref.current > 0.5) return;

          setStreamError(
            duringInitialLoad
              ? 'Stream failed to load. Try another stream.'
              : 'This stream disconnected. Try another stream.',
          );
          if (duringInitialLoad) getCallbacks().stopLoading();
        });
    };

    // Playhead tick — driven by the position poll: optimistic-seek gate, publish, ready/resume signals.
    const handleTimePos = (
      data: number,
      nearCompletion: boolean,
      prefetchDue: boolean,
      generation: number,
      seekFailed: boolean,
      prematureEof: boolean,
    ) => {
      const now = performance.now();
      const seekPending = getCallbacks().isSeekPending();
      if (seekPending) {
        previousNativePosition = null;
      }
      // A pending optimistic seek owns the displayed position — swallow stale pre-seek ticks.
      if (getCallbacks().observeTimeUpdate(data, now) || seeking) return;
      if (seekFailed || prematureEof) {
        const target = getCallbacks().getSeekTarget();
        if (target && seekFailed) target.failed = true;
        pendingEof = false;
        eofGeneration += 1;
        if (target && getCallbacks().retryFailedSeek(target.seconds)) return;
        if (!errorRef.current)
          setStreamError(
            target
              ? `Could not resume at ${formatTime(target.seconds)}. Retry playback or choose another stream.`
              : 'This stream ended unexpectedly. Retry playback or choose another stream.',
          );
        if (prematureEof)
          getCallbacks().reportStreamFailure('disconnected', activeStreamUrl, activeStreamKey);
        return;
      }

      if (prefetchDue !== lastPrefetchDue) {
        lastPrefetchDue = prefetchDue;
        setNextEpisodePrefetchDue(prefetchDue);
      }
      observedPositionRef.current = data;
      clock.ref.current = data;
      // Hidden playback still needs policy ticks without full-rate UI updates.
      if (!document.hidden || now - lastTimePublishAt >= HIDDEN_TIME_UPDATE_THROTTLE_MS) {
        lastTimePublishAt = now;
        clock.publish(data);
      }
      if (
        playbackRestarted &&
        !isBufferingRef.current &&
        !getCallbacks().isResumePending() &&
        isLoadingNow()
      )
        getCallbacks().markPlaybackReady();
      const previous = previousNativePosition;
      const streamError = recoverableStreamErrorRef.current;
      if (
        generation === positionGeneration &&
        loadfileSent &&
        isPlayingRef.current &&
        !isBufferingRef.current &&
        !seekPending &&
        !getCallbacks().isResumePending()
      ) {
        // Seeks and native timeline jumps cannot prove playback.
        if (
          previous &&
          previous.streamError === streamError &&
          data - previous.time > 0.01 &&
          data - previous.time <= ((now - previous.at) / 1000) * playbackSpeedRef.current + 1
        ) {
          if (isLoadingNow()) getCallbacks().markPlaybackReady();
          getCallbacks().markPlaybackVerified();
        }
        previousNativePosition = { time: data, at: now, streamError };
      } else {
        previousNativePosition = null;
      }
      // Rust owns the completion threshold; save only accepted native ticks, never a stale pre-seek or optimistic value.
      if (nearCompletion && isPlayingRef.current && !nearCompletionSaved) {
        nearCompletionSaved = true;
        void saveProgressRef.current?.();
      }
      // Resume needs at most one check per poll.
      if (getCallbacks().isResumePending()) void getCallbacks().applyResumeIfReady();
    };

    // Seconds buffered ahead (seekbar adds live position, clamps on duration); skip publishing when the band hasn't visibly moved.
    const handleBufferedAhead = (data: number) => {
      const next = Math.max(0, data);
      const now = performance.now();
      if (
        now - lastBufferedPublishAt < TIME_UPDATE_THROTTLE_MS &&
        Math.abs(bufferedClock.ref.current - next) < BUFFERED_PUBLISH_DELTA_SECS
      ) {
        return;
      }
      lastBufferedPublishAt = now;
      if (!document.hidden) {
        bufferedClock.publish(next);
      } else {
        bufferedClock.ref.current = next;
      }
    };

    const nextPollDelay = () => {
      if (
        isLoadingNow() ||
        seeking ||
        getCallbacks().isSeekPending() ||
        getCallbacks().isResumePending() ||
        pendingEof ||
        isBufferingRef.current ||
        performance.now() <= pausedPollGraceUntil
      ) {
        return POSITION_POLL_MS;
      }
      return !isPlayingRef.current || (document.hidden && playbackVerifiedAtRef.current > 0)
        ? POSITION_MAINTENANCE_POLL_MS
        : POSITION_POLL_MS;
    };

    const shouldPollPosition = () => {
      if (streamGone() || !loadfileSent || !mpvInitializedRef.current) return false;
      if (
        !pendingEof &&
        errorRef.current &&
        !recoverableStreamErrorRef.current &&
        !isResolvingRef.current &&
        !isLoadingNow()
      )
        return false;
      // Idle gate: a paused/EOF stream can't move on its own; grace covers settle ticks and a pending optimistic seek.
      return (
        isPlayingRef.current ||
        isLoadingNow() ||
        pendingEof ||
        seeking ||
        getCallbacks().isSeekPending() ||
        getCallbacks().isResumePending() ||
        performance.now() <= pausedPollGraceUntil
      );
    };

    const schedulePositionPoll = (delay = nextPollDelay()) => {
      positionPollTimer = clearTimer(positionPollTimer);
      if (positionPollInFlight || !shouldPollPosition()) return;
      positionPollTimer = window.setTimeout(() => {
        positionPollTimer = null;
        void pollPlaybackPosition();
      }, delay);
    };

    const pollPlaybackPosition = async (force = false) => {
      if (positionPollInFlight) {
        if (force) positionPollRequested = true;
        return;
      }
      if (!shouldPollPosition()) {
        probeFailuresSince = null;
        return;
      }
      positionPollTimer = clearTimer(positionPollTimer);
      positionPollInFlight = true;
      const startedAt = performance.now();
      let retryPolling = true;
      const generation = positionGeneration;
      const eofReadGeneration = eofGeneration;
      const streamError = recoverableStreamErrorRef.current;
      const seekTarget = getCallbacks().getSeekTarget();
      return (async () => {
        const {
          timePos,
          bufferedAhead,
          nearCompletion,
          nextEpisodePrefetchDue: prefetchDue,
          seekFailed,
          prematureEof,
          eofReached,
        } = await readPlaybackPositionProbe(
          durationRef.current,
          seekTarget,
          pendingEof &&
            !isLoadingNow() &&
            !seekTarget?.commandPending &&
            !getCallbacks().isSeekPending() &&
            !getCallbacks().isResumePending(),
        );
        if (
          streamGone() ||
          generation !== positionGeneration ||
          eofReadGeneration !== eofGeneration ||
          seekTarget !== getCallbacks().getSeekTarget() ||
          committedStreamUrlRef.current !== activeStreamUrl ||
          streamError !== recoverableStreamErrorRef.current
        )
          return;
        if (eofReached) seeking = false;
        if (typeof timePos === 'number' && Number.isFinite(timePos)) {
          handleTimePos(timePos, nearCompletion, prefetchDue, generation, seekFailed, prematureEof);
        }
        if (typeof bufferedAhead === 'number') handleBufferedAhead(bufferedAhead);
        if (
          pendingEof &&
          eofReached &&
          !seekFailed &&
          generation === positionGeneration &&
          !isLoadingNow() &&
          !seeking &&
          !getCallbacks().isSeekPending() &&
          (durationRef.current <= 0 ||
            (typeof timePos === 'number' && timePos >= durationRef.current - 2))
        ) {
          pendingEof = false;
          getCallbacks().onEndedChange(true);
        }
        // Both fields null while NOT loading = dead IPC — a live-but-opening mpv legitimately reports null time-pos.
        const now = performance.now();
        probeFailuresSince =
          !isLoadingNow() && timePos === null && bufferedAhead === null
            ? (probeFailuresSince ?? now)
            : null;
        if (
          probeFailuresSince !== null &&
          now - probeFailuresSince >= POSITION_POLL_FAILURE_BUDGET_MS &&
          !errorRef.current &&
          !isResolvingRef.current
        ) {
          retryPolling = false;
          if (isDev) console.warn('[player] position probe stopped: mpv IPC unreachable');
          // Dead IPC is a player fault, not a stream fault: surface the dead end (retry re-inits via a fresh
          // resolve) without benching an innocent source. Gates match the idle-dead verdict's.
          setError('The player stopped responding. Try again.');
        }
      })().finally(() => {
        positionPollInFlight = false;
        const requested = positionPollRequested;
        positionPollRequested = false;
        if (retryPolling && requested) {
          void pollPlaybackPosition(true);
        } else if (retryPolling) {
          // Keep the normal cadence while leaving no timer running during a slow native read.
          schedulePositionPoll(Math.max(0, nextPollDelay() - (performance.now() - startedAt)));
        }
      });
    };

    refreshPositionRef.current = () => {
      pausedPollGraceUntil = performance.now() + PAUSED_POLL_GRACE_MS;
      void pollPlaybackPosition(true);
    };

    const initPlayer = async () => {
      // Dequeued after an enqueued cleanup — no writes once cancelled.
      if (cancelled) return;
      setIsLoading(true);
      setError(null);
      clock.publish(0);
      durationRef.current = 0;
      bufferedClock.publish(0);
      setDuration(0);
      isBufferingRef.current = false;
      setIsBuffering(false);
      setNextEpisodePrefetchDue(false);

      getCallbacks().setTransparent(false);

      return (async () => {
        setMpvSurfaceReady(false);

        const resumeStartPaused = getCallbacks().prepareForStreamLoad();
        const shouldStartPaused = resumeStartPaused || trayPause.getSnapshot();
        const initialVolume = volumeRef.current;
        const initialMuted = isMutedRef.current;
        const registration = listenMpvEvents((event) => {
          // Ignore initialization and any events still queued from the previous stream.
          if (streamGone() || !loadDispatched) return;
          if (event.event === 'start-file') {
            startFileSeen = true;
            loadfileSent = true;
            return;
          }
          if (!startFileSeen) return;

          if (event.event !== 'property-change') {
            if (event.event === 'seek') {
              previousNativePosition = null;
              positionGeneration += 1;
              seeking = true;
              pendingEof = false;
              eofGeneration += 1;
              refreshPositionRef.current?.();
            } else if (event.event === 'playback-restart') {
              previousNativePosition = null;
              positionGeneration += 1;
              seeking = false;
              playbackRestarted = true;
              refreshPositionRef.current?.();
              scheduleSurfaceRefresh();
            } else if (
              event.event === 'file-loaded' ||
              event.event === 'audio-reconfig' ||
              event.event === 'video-reconfig'
            ) {
              scheduleTrackRefresh();
              scheduleSurfaceRefresh();
            }
            return;
          }

          const { name, data } = event;
          if (!name) return;

          if (name === 'current-tracks/audio/id' || name === 'current-tracks/sub/id') {
            const switchWillRefresh = getCallbacks().onObservedTrackSelection(
              name === 'current-tracks/audio/id' ? 'audio' : 'sub',
              typeof data === 'number' ? data : null,
            );
            if (!switchWillRefresh) scheduleTrackRefresh();
            return;
          }

          switch (name) {
            case 'duration':
              if (typeof data === 'number') {
                setDuration(data);
                durationRef.current = data;
                void getCallbacks().applyResumeIfReady();
              }
              break;
            case 'pause':
              if (typeof data === 'boolean') {
                previousNativePosition = null;
                positionGeneration += 1;
                isPlayingRef.current = !data;
                setIsPlaying(!data);
                refreshPositionRef.current?.();
              }
              break;
            case 'paused-for-cache':
              if (typeof data === 'boolean') {
                previousNativePosition = null;
                positionGeneration += 1;
                isBufferingRef.current = data;
                setIsBuffering(data);
                refreshPositionRef.current?.();
              }
              break;
            case 'volume':
              if (typeof data === 'number') applyNativeVolume(data);
              break;
            case 'mute':
              if (typeof data === 'boolean') applyNativeMute(data);
              break;
            case 'speed':
              if (typeof data === 'number') setPlaybackSpeed(data);
              break;
            case 'eof-reached':
              if (data === false) {
                pendingEof = false;
                eofGeneration += 1;
                getCallbacks().onEndedChange(false);
                break;
              }
              if (data === true) {
                pendingEof = true;
                eofGeneration += 1;
                refreshPositionRef.current?.();
              }
              break;
            case 'idle-active':
              if (data === true) {
                idleActive = true;
                handleIdleActive();
              } else if (data === false) {
                idleActive = false;
                idleGraceTimer = clearTimer(idleGraceTimer);
                idleDeadTimer = clearTimer(idleDeadTimer);
              }
              break;
            case 'core-idle':
              if (data === false) {
                void getCallbacks().applyResumeIfReady();
              }
              break;
          }
        }).then((registeredUnlisten) => {
          if (cancelled) registeredUnlisten();
          else unlisten = registeredUnlisten;
        });

        nativeInstanceActiveRef.current = true;
        // Let both settle before error cleanup so a failed listener cannot race native creation.
        const [initialized, registered] = await Promise.allSettled([
          mpvInit({
            initialVolume,
            initialMuted,
            startPaused: shouldStartPaused,
            ...playbackLanguagePreferencesRef.current,
          }),
          registration,
        ]);
        if (cancelled) return;
        if (initialized.status === 'rejected') throw initialized.reason;
        if (registered.status === 'rejected') throw registered.reason;

        mpvInitializedRef.current = true;

        // Apply live preferences over the initialized defaults before loadfile.
        const liveProperties: [string, number | boolean][] = [];
        if (subtitleSettingsRef.current.delay !== 0)
          liveProperties.push(['sub-delay', subtitleSettingsRef.current.delay]);
        if (subtitleSettingsRef.current.pos !== 100)
          liveProperties.push(['sub-pos', subtitleSettingsRef.current.pos]);
        if (subtitleSettingsRef.current.scale !== 1)
          liveProperties.push(['sub-scale', subtitleSettingsRef.current.scale]);
        if (playbackSpeedRef.current !== 1.0)
          liveProperties.push(['speed', playbackSpeedRef.current]);
        if (volumeRef.current !== initialVolume) liveProperties.push(['volume', volumeRef.current]);
        if (isMutedRef.current !== initialMuted) liveProperties.push(['mute', isMutedRef.current]);
        await Promise.all([
          liveProperties.length > 0 ? setMpvPropertiesBestEffort(liveProperties) : undefined,
          applyAudioSettings(),
          applySubtitleAppearance(!initialized.value),
        ]);
        if (cancelled) return;

        // A tray hide during init may have paused an instance that did not exist yet.
        const startPaused = resumeStartPaused || trayPause.getSnapshot();
        isPlayingRef.current = !startPaused;
        setIsPlaying(!startPaused);
        if (startPaused !== shouldStartPaused) {
          await setMpvProperties([['pause', startPaused]]);
          if (cancelled) return;
        }
        getCallbacks().clearUiTimers();
        loadDispatched = true;
        await mpvCommand({
          kind: 'load',
          url: activeStreamUrl,
          headers: activeStreamMpvHttpHeaderFields,
        });
        loadfileSent = true;
        if (cancelled) return;
        // Reveal surface layout after loadfile queues so margin/sub-visibility IPCs don't delay stream open.
        setMpvSurfaceReady(true);
        schedulePositionPoll();
        void getCallbacks().applyResumeIfReady();

        forceShowTimeoutRef.current = setTimeout(() => {
          // Mid-recovery the old stream's timers must not flash an error for a swap already in flight.
          if (isResolvingRef.current) return;
          if (!streamGone() && isLoadingNow() && !errorRef.current) {
            if (isDev) console.warn('[player] load timed out; revealing controls');
            getCallbacks().stopLoading(true);
            // A stuck load must never strand the user on a black frame — surface chrome while the verdict is pending.
            getCallbacks().revealControls();
          }
        }, FORCE_SHOW_AFTER_MS);
      })().catch(async (error) => {
        // A cancelled run returns to the already-enqueued cleanup, which owns teardown — no late destroy.
        if (cancelled) return;
        if (isDev) console.error('[player] mpv init failed:', error);
        // A failure before `loadfile` is player setup, not a stream fault — reporting would bench a source never attempted.
        if (loadfileSent)
          getCallbacks().reportStreamFailure('load-failed', activeStreamUrl, activeStreamKey);
        // Still serialized on the lifecycle queue — tear the half-built instance down so a remount's init can't race it.
        clearTransientTimers();
        unlisten?.();
        unlisten = undefined;
        mpvInitializedRef.current = false;
        isPlayingRef.current = false;
        setIsPlaying(false);
        setMpvSurfaceReady(false);
        await mpvDestroy().then(
          () => {
            nativeInstanceActiveRef.current = false;
          },
          () => {
            if (isDev) console.warn('[player] mpv init-failure destroy best-effort failed');
          },
        );
        if (cancelled) return;
        if (mountedRef.current) {
          setError(`Failed to initialize player: ${getErrorMessage(error)}`);
          getCallbacks().stopLoading();
        }
      });
    };

    void enqueuePlayerLifecycle(initPlayer);

    return () => {
      cancelled = true;
      refreshPositionRef.current = null;
      isDestroyedRef.current = true;
      mpvInitializedRef.current = false;
      setMpvSurfaceReady(false);
      isBufferingRef.current = false;
      setIsBuffering(false);
      clearTransientTimers();
      if (unlisten) unlisten();
      getCallbacks().clearUiTimers();
      getCallbacks().clearResumeRetryTimer();
      getCallbacks().clearRecoveryTimers();
      getCallbacks().restorePlayerSurface();
      void saveProgressRef.current?.();
    };
  });

  useEffect(() => startPlayer(), [activeStreamLoadKey]);

  useEffect(() => {
    return () => {
      if (!nativeInstanceActiveRef.current) return;
      nativeInstanceActiveRef.current = false;
      void enqueuePlayerLifecycle(mpvDestroy).catch(() => {
        if (isDev) console.warn('[player] mpv unmount destroy best-effort failed');
      });
    };
  }, [isDev]);

  return { isBuffering, nextEpisodePrefetchDue };
}
