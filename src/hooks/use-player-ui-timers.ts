import {
  useCallback,
  type Dispatch,
  type RefObject,
  type SetStateAction,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';

import type {
  PlayerOsdAction,
  PlayerOsdMessageIcon,
  PlayerOsdState,
} from '@/components/player-osd-overlay';
import { createSubscribableStore } from '@/lib/subscribable-store';
import { clearTimer, type TimerHandle } from '@/lib/utils';

const OSD_CLEAR_DELAY_MS = 120;
const CONTROLS_HOLD_RECHECK_MS = 250;
const OSD_HIDDEN: PlayerOsdState = { action: null, visible: false };

interface UsePlayerUiTimersArgs {
  controlsHideDelayMs: number;
  isPlayingRef: RefObject<boolean>;
  mountedRef: RefObject<boolean>;
  /** OSD overlay only mounts in the expanded player — docked gestures must not churn its state. */
  osdEnabled: boolean;
  setShowControls: Dispatch<SetStateAction<boolean>>;
  /** While true, re-arms auto-hide instead of hiding (pointer on chrome, popover open). */
  shouldHoldControls?: () => boolean;
}

export function usePlayerUiTimers({
  controlsHideDelayMs,
  isPlayingRef,
  mountedRef,
  osdEnabled,
  setShowControls,
  shouldHoldControls,
}: UsePlayerUiTimersArgs) {
  const controlsTimeoutRef = useRef<TimerHandle | null>(null);
  // The OSD renders from its own store so each event re-renders only the overlay, not the player.
  const [osdStore] = useState(() => createSubscribableStore(OSD_HIDDEN));
  // Refs, not effect events: an effect event gets a new identity every render, and so would every
  // returned helper closing over it, re-firing any effect that depends on one (hide → render → show).
  const shouldHoldControlsRef = useRef(shouldHoldControls);
  const osdEnabledRef = useRef(osdEnabled);
  useLayoutEffect(() => {
    shouldHoldControlsRef.current = shouldHoldControls;
    osdEnabledRef.current = osdEnabled;
  }, [shouldHoldControls, osdEnabled]);
  const osdTimerRef = useRef<TimerHandle | null>(null);
  const osdClearTimerRef = useRef<TimerHandle | null>(null);
  const osdAnimationFrameRef = useRef<number | null>(null);

  const clearControlsAutoHide = useCallback(() => {
    clearTimer(controlsTimeoutRef);
  }, []);

  const clearOsdTimers = useCallback(() => {
    clearTimer(osdTimerRef);
    clearTimer(osdClearTimerRef);

    if (osdAnimationFrameRef.current !== null) {
      cancelAnimationFrame(osdAnimationFrameRef.current);
      osdAnimationFrameRef.current = null;
    }
  }, []);

  const clearOsd = useCallback(() => {
    clearOsdTimers();
    osdStore.publish(OSD_HIDDEN);
  }, [clearOsdTimers, osdStore]);

  useEffect(() => {
    if (!osdEnabled) clearOsd();
    return clearOsdTimers;
  }, [clearOsd, clearOsdTimers, osdEnabled]);

  const scheduleControlsAutoHide = useCallback(
    (delayMs = controlsHideDelayMs) => {
      clearControlsAutoHide();

      if (!mountedRef.current || !isPlayingRef.current) {
        return;
      }

      const arm = (waitMs: number) => {
        controlsTimeoutRef.current = window.setTimeout(() => {
          controlsTimeoutRef.current = null;
          if (!mountedRef.current || !isPlayingRef.current) return;
          if (shouldHoldControlsRef.current?.()) {
            arm(CONTROLS_HOLD_RECHECK_MS);
            return;
          }
          setShowControls(false);
        }, waitMs);
      };
      arm(delayMs);
    },
    [clearControlsAutoHide, controlsHideDelayMs, isPlayingRef, mountedRef, setShowControls],
  );

  const showControlsWithAutoHide = useCallback(
    (delayMs = controlsHideDelayMs) => {
      setShowControls(true);
      scheduleControlsAutoHide(delayMs);
    },
    [controlsHideDelayMs, scheduleControlsAutoHide, setShowControls],
  );

  const triggerOsd = useCallback(
    (action: PlayerOsdAction) => {
      // A seek/track acknowledgement can arrive after docking or opening a panel.
      if (!osdEnabledRef.current || !mountedRef.current) {
        return;
      }

      // Swap content in place while still visible — a hide/show cycle per wheel tick reads as flicker.
      const alreadyVisible = osdTimerRef.current !== null;
      clearOsdTimers();

      osdStore.publish({ action, visible: alreadyVisible });
      if (!alreadyVisible) {
        osdAnimationFrameRef.current = window.requestAnimationFrame(() => {
          osdAnimationFrameRef.current = null;
          osdStore.publish({ action, visible: true });
        });
      }

      const visibleMs = action.kind === 'message' ? 2800 : 900;

      osdTimerRef.current = window.setTimeout(() => {
        osdStore.publish({ action, visible: false });
        osdTimerRef.current = null;
        osdClearTimerRef.current = window.setTimeout(() => {
          osdClearTimerRef.current = null;
          osdStore.publish(OSD_HIDDEN);
        }, OSD_CLEAR_DELAY_MS);
      }, visibleMs);
    },
    [clearOsdTimers, mountedRef, osdStore],
  );

  // Every announcement is the same { kind: 'message', text, icon } literal.
  const announce = useCallback(
    (text: string, icon?: PlayerOsdMessageIcon) => {
      triggerOsd({ kind: 'message', text, icon });
    },
    [triggerOsd],
  );

  const clearUiTimers = useCallback(() => {
    clearControlsAutoHide();
    clearOsd();
  }, [clearControlsAutoHide, clearOsd]);

  return {
    announce,
    clearControlsAutoHide,
    clearUiTimers,
    osdStore,
    scheduleControlsAutoHide,
    showControlsWithAutoHide,
    triggerOsd,
  };
}

// Zero input for this delay surfaces the idle title card; any input dismisses it.
const PLAYER_IDLE_OVERLAY_DELAY_MS = 10_000;
// Throttles steady input streams — same rate as the controls wake path.
const IDLE_ACTIVITY_THROTTLE_MS = 300;
// Wake on 'click', not pointerdown — a pointerdown wake would let the ensuing click resume playback under the card.
const IDLE_ACTIVITY_EVENTS = ['pointermove', 'click', 'keydown', 'wheel'];
// A lone modifier press is intent-free input — it must not dismiss the card.
const IDLE_IGNORED_KEYS = new Set(['Shift', 'Control', 'Alt', 'Meta', 'AltGraph']);

interface UsePlayerIdleOverlayOptions {
  /** True only during healthy paused playback with no interactive layer open. */
  enabled: boolean;
  mountedRef: RefObject<boolean>;
}

export function usePlayerIdleOverlay({ enabled, mountedRef }: UsePlayerIdleOverlayOptions) {
  const [idle, setIdle] = useState(false);
  const idleTimerRef = useRef<TimerHandle | null>(null);
  const lastThrottledAtRef = useRef(0);

  const armIdleTimer = useCallback(() => {
    clearTimer(idleTimerRef);
    if (!mountedRef.current) return;
    idleTimerRef.current = window.setTimeout(() => {
      idleTimerRef.current = null;
      setIdle(true);
    }, PLAYER_IDLE_OVERLAY_DELAY_MS);
  }, [mountedRef]);

  const noteActivity = useCallback(
    (throttle: boolean) => {
      if (!enabled || !mountedRef.current) return;
      if (throttle) {
        const now = performance.now();
        if (now - lastThrottledAtRef.current < IDLE_ACTIVITY_THROTTLE_MS) return;
        lastThrottledAtRef.current = now;
      }
      setIdle(false);
      armIdleTimer();
    },
    [armIdleTimer, enabled, mountedRef],
  );

  // Surface clicks wake through this so the first click dismisses the card, not toggles pause.
  const wake = () => noteActivity(false);

  useEffect(() => {
    if (!enabled) {
      setIdle(false);
      clearTimer(idleTimerRef);
      // A stamp from the previous enabled stretch would swallow the first pointermove after re-enable.
      lastThrottledAtRef.current = 0;
      return;
    }

    const handleActivity = (event: Event) => {
      if (event instanceof KeyboardEvent && IDLE_IGNORED_KEYS.has(event.key)) return;
      noteActivity(event.type !== 'click');
    };
    armIdleTimer();
    for (const eventName of IDLE_ACTIVITY_EVENTS) {
      window.addEventListener(eventName, handleActivity, { passive: true });
    }
    return () => {
      for (const eventName of IDLE_ACTIVITY_EVENTS) {
        window.removeEventListener(eventName, handleActivity);
      }
      clearTimer(idleTimerRef);
    };
  }, [enabled, armIdleTimer, noteActivity]);

  return { idle: enabled && idle, wake };
}
