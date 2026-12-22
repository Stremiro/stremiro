import { useCallback, useEffect, useRef, useState } from 'react';
import { clearTimer } from '@/lib/utils';

const POINTER_IDLE_MS = 2_200;

export function usePointerIdle(delayMs = POINTER_IDLE_MS, enabled = true) {
  const [idle, setIdle] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const deadline = useRef(0);

  const wake = useCallback(() => {
    if (!enabled) return;
    // Continuous motion only moves the deadline. The running timer checks the final tail.
    deadline.current = performance.now() + delayMs;
    if (timerRef.current !== null) return;
    setIdle(false);
    const check = () => {
      const remaining = deadline.current - performance.now();
      if (remaining > 0) {
        timerRef.current = setTimeout(check, Math.ceil(remaining));
        return;
      }
      timerRef.current = null;
      setIdle(true);
    };
    timerRef.current = setTimeout(check, delayMs);
  }, [delayMs, enabled]);

  useEffect(() => {
    if (!enabled) setIdle(false);
    return () => clearTimer(timerRef);
  }, [enabled]);

  return { idle: enabled && idle, wake };
}
