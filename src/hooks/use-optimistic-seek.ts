import { type RefObject, useCallback, useEffect, useRef } from 'react';
import { seekAbsoluteSeconds, type PlayerSeekTarget } from '@/lib/player-mpv';

import type { PlayerOsdAction } from '@/components/player-osd-overlay';
import type { PlaybackClock } from '@/lib/player-clock';

// Optimistic-seek protocol: publish the target into the clock immediately; ticks still
// reporting the pre-seek position are swallowed until settle or hold lapse.
const OPTIMISTIC_SEEK_HOLD_MS = 450;
// The hold restarts on command ack; this caps it while the IPC is still in flight.
const OPTIMISTIC_SEEK_ACK_TIMEOUT_MS = 3000;
const OPTIMISTIC_SEEK_SETTLED_DELTA_SECS = 1.1;
// Same-direction relative seeks in this window report one running offset — matches the seek OSD's visible window.
const SEEK_STREAK_WINDOW_MS = 900;

interface SeekStreak {
  direction: number;
  origin: number;
  at: number;
}

interface UseOptimisticSeekArgs {
  clock: PlaybackClock;
  /** Mirrors every `setDuration` write so the seek chain keeps one identity all session. */
  durationRef: RefObject<number>;
  mpvInitializedRef: RefObject<boolean>;
  /** Stream-scoped reset — a swap abandons in-flight seeks, so pending targets must not swallow new-stream ticks. */
  resetKey?: string;
  onUserSeek: () => void;
  triggerOsd: (action: PlayerOsdAction) => void;
}

export function useOptimisticSeek({
  clock,
  durationRef,
  mpvInitializedRef,
  resetKey,
  onUserSeek,
  triggerOsd,
}: UseOptimisticSeekArgs) {
  const pendingRef = useRef<{
    seconds: number;
    deadline: number;
    rollbackSeconds: number;
    rollbackEpoch: number;
  } | null>(null);
  // Matching time-pos can precede a failed range read; retain the target until playback advances.
  const seekTargetRef = useRef<PlayerSeekTarget | null>(null);
  // Announcement epoch, bumped on prime/reset only — a late ack still earned its announcement, so a settle tick must NOT bump it.
  const seekAnnounceEpochRef = useRef(0);
  const seekStreakRef = useRef<SeekStreak | null>(null);
  const currentTimeRef = clock.ref;

  useEffect(() => {
    return () => {
      pendingRef.current = null;
      seekTargetRef.current = null;
      seekAnnounceEpochRef.current += 1;
      seekStreakRef.current = null;
    };
  }, [resetKey]);

  /** time-pos gate: true while the tick should be swallowed in favor of the pending target. */
  const observeTimeUpdate = useCallback((timePos: number, now: number): boolean => {
    const pending = pendingRef.current;
    if (!pending) return false;
    if (
      now < pending.deadline &&
      Math.abs(timePos - pending.seconds) > OPTIMISTIC_SEEK_SETTLED_DELTA_SECS
    ) {
      return true;
    }
    pendingRef.current = null;
    return false;
  }, []);

  const runSeek = useCallback(
    async (
      targetTime: number,
      osd: (boundedTarget: number) => PlayerOsdAction,
      source: 'user' | 'automatic' = 'user',
      onComplete?: () => void,
      allowUnknownDuration = false,
    ): Promise<boolean> => {
      const duration = durationRef.current;
      if (
        !mpvInitializedRef.current ||
        !Number.isFinite(targetTime) ||
        (!(duration > 0) && !allowUnknownDuration)
      ) {
        return false;
      }
      const boundedTarget = Math.max(0, duration > 0 ? Math.min(duration, targetTime) : targetTime);
      if (source !== 'automatic') onUserSeek();
      const announceEpoch = ++seekAnnounceEpochRef.current;
      const now = performance.now();
      // Overlapping seeks share the last acknowledged position, never an unconfirmed preview.
      const pending = {
        seconds: boundedTarget,
        deadline: now + OPTIMISTIC_SEEK_ACK_TIMEOUT_MS,
        rollbackSeconds: pendingRef.current?.rollbackSeconds ?? currentTimeRef.current,
        rollbackEpoch: pendingRef.current?.rollbackEpoch ?? announceEpoch - 1,
      };
      const seekTarget = { seconds: boundedTarget, startedAt: now, commandPending: true };
      pendingRef.current = pending;
      seekTargetRef.current = seekTarget;
      clock.publish(boundedTarget);
      try {
        await seekAbsoluteSeconds(boundedTarget).finally(() => {
          seekTarget.commandPending = false;
        });
      } catch (seekError) {
        if (seekTargetRef.current === seekTarget) seekTargetRef.current = null;
        if (seekAnnounceEpochRef.current === announceEpoch) seekStreakRef.current = null;
        if (pendingRef.current === pending) {
          pendingRef.current = null;
          clock.publish(pending.rollbackSeconds);
        }
        throw seekError;
      }
      const latest = pendingRef.current;
      if (latest && announceEpoch > latest.rollbackEpoch) {
        latest.rollbackSeconds = boundedTarget;
        latest.rollbackEpoch = announceEpoch;
      }
      if (latest === pending) {
        latest.deadline = performance.now() + OPTIMISTIC_SEEK_HOLD_MS;
      }

      // Announce only while this seek owns the epoch — an out-of-order ack must not flash a stale target.
      const stillActive = seekAnnounceEpochRef.current === announceEpoch;
      if (stillActive) {
        triggerOsd(osd(boundedTarget));
        onComplete?.();
      }
      return stillActive;
    },
    [clock, currentTimeRef, durationRef, mpvInitializedRef, onUserSeek, triggerOsd],
  );

  const seek = useCallback(
    (seconds: number, source: 'user' | 'automatic' = 'user', onComplete?: () => void) => {
      seekStreakRef.current = null;
      return runSeek(
        seconds,
        // Absolute jumps (percent keys, bar release, skips) had no feedback — show the landing point.
        (boundedTarget) => ({ kind: 'seek', target: boundedTarget }),
        source,
        onComplete,
        seconds === 0,
      );
    },
    [runSeek],
  );

  const seekRelative = useCallback(
    (seconds: number) => {
      const baseTime = currentTimeRef.current;
      const duration = durationRef.current;
      if (
        !Number.isFinite(seconds) ||
        !seconds ||
        !(duration > 0) ||
        (seconds < 0 ? baseTime <= 0 : baseTime >= duration)
      ) {
        return Promise.resolve(false);
      }
      const now = performance.now();
      const direction = Math.sign(seconds);
      const previousStreak = seekStreakRef.current;
      const streak: SeekStreak =
        previousStreak?.direction === direction && now - previousStreak.at < SEEK_STREAK_WINDOW_MS
          ? { ...previousStreak, at: now }
          : { direction, origin: baseTime, at: now };
      seekStreakRef.current = streak;
      return runSeek(baseTime + seconds, (boundedTarget) => ({
        kind: 'seek',
        direction: seconds > 0 ? 'forward' : 'backward',
        // Offset travelled since the streak began so end-clamping never reports seconds that didn't happen.
        seconds: Math.round(Math.abs(boundedTarget - streak.origin)),
        target: boundedTarget,
      }));
    },
    [runSeek, currentTimeRef, durationRef],
  );

  // Position-probe gate: a pending seek means position is about to move — the paused poll must keep ticking until settle or hold lapse.
  const isSeekPending = useCallback(() => {
    const pending = pendingRef.current;
    if (pending && performance.now() >= pending.deadline) pendingRef.current = null;
    return pendingRef.current !== null;
  }, []);
  const getSeekTarget = useCallback(() => seekTargetRef.current, []);
  const confirmSeek = useCallback(() => {
    seekTargetRef.current = null;
  }, []);

  return { confirmSeek, getSeekTarget, isSeekPending, observeTimeUpdate, seek, seekRelative };
}
