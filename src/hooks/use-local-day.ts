import { useSyncExternalStore } from 'react';

// Single shared midnight-rollover clock; consumers subscribe rather than arming their own timers.
function readLocalDay() {
  const timeZone = Temporal.Now.timeZoneId();
  const date = Temporal.Now.plainDateISO(timeZone);
  const midnightMs = date.toZonedDateTime(timeZone).epochMilliseconds;
  return { date, timeZone, midnightMs };
}

let currentDay = readLocalDay();
const listeners = new Set<() => void>();
let timer = 0;

function updateDay() {
  const next = readLocalDay();
  if (
    next.midnightMs !== currentDay.midnightMs ||
    next.timeZone !== currentDay.timeZone ||
    !next.date.equals(currentDay.date)
  ) {
    currentDay = next;
    listeners.forEach((listener) => listener());
  }
}

function scheduleMidnight() {
  timer = window.setTimeout(
    () => {
      updateDay();
      scheduleMidnight();
    },
    currentDay.date.add({ days: 1 }).toZonedDateTime(currentDay.timeZone).epochMilliseconds -
      Date.now(),
  );
}

function onReturnToView() {
  if (document.visibilityState !== 'visible') return;
  window.clearTimeout(timer);
  updateDay();
  scheduleMidnight();
}

function subscribe(listener: () => void) {
  if (listeners.size === 0) {
    // Catch up a missed rollover, then arm.
    updateDay();
    scheduleMidnight();
    document.addEventListener('visibilitychange', onReturnToView);
    window.addEventListener('focus', onReturnToView);
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', onReturnToView);
      window.removeEventListener('focus', onReturnToView);
    }
  };
}

export function useLocalDay() {
  return useSyncExternalStore(subscribe, () => currentDay);
}
