import { boundedMapSet } from '@/lib/utils';

export const DATE_FORMATTER = new Intl.DateTimeFormat('en-US', {
  month: 'short',
  day: 'numeric',
  year: 'numeric',
});
export const SHORT_DATE_FORMATTER = new Intl.DateTimeFormat('en-US', {
  month: 'short',
  day: 'numeric',
});
const RELATIVE_TIME_FORMATTER = new Intl.RelativeTimeFormat('en-US', { numeric: 'auto' });

// Episode lists and the calendar re-parse the same release dates every render;
// the PlainDate parse is the cost, so memoize on the day prefix (PlainDate is immutable).
const scheduleDayCache = new Map<string, Temporal.PlainDate | null>();
const SCHEDULE_DAY_CACHE_MAX = 256;

/** Rust normalizes release dates; an ISO timestamp's prefix still means its named local day. */
export function parseScheduleDay(value?: string | null): Temporal.PlainDate | null {
  const prefix = value?.trim().match(/^\d{4}-\d{2}-\d{2}/)?.[0];
  if (!prefix) return null;
  const cached = scheduleDayCache.get(prefix);
  if (cached !== undefined) return cached;
  let day: Temporal.PlainDate | null = null;
  try {
    day = Temporal.PlainDate.from(prefix);
  } catch {
    // Bad calendar dates stay misses too.
  }
  boundedMapSet(scheduleDayCache, prefix, day, SCHEDULE_DAY_CACHE_MAX);
  return day;
}

/** Air-date line: absolute for aired ("Apr 7, 2013"), compact countdown ("in 3d") for unaired. */
export function formatAirDate(
  value: string | null | undefined,
  today: Temporal.PlainDate,
): string | null {
  const day = parseScheduleDay(value);
  if (!day) return null;
  if (Temporal.PlainDate.compare(day, today) <= 0) return DATE_FORMATTER.format(day);
  const daysAhead = today.until(day).days;
  if (daysAhead === 1) return 'Tomorrow';
  if (daysAhead < 14) return `in ${daysAhead}d`;
  if (daysAhead < 63) return `in ${Math.round(daysAhead / 7)}w`;
  return SHORT_DATE_FORMATTER.format(day);
}

const RELATIVE_TIME_UNITS: readonly [Intl.RelativeTimeFormatUnit, number][] = [
  ['year', 31_536_000_000],
  ['month', 2_592_000_000],
  ['week', 604_800_000],
  ['day', 86_400_000],
  ['hour', 3_600_000],
  ['minute', 60_000],
];

export function formatRelativeTime(value: number): string {
  const delta = value - Date.now();
  for (const [unit, ms] of RELATIVE_TIME_UNITS) {
    if (Math.abs(delta) >= ms) return RELATIVE_TIME_FORMATTER.format(Math.trunc(delta / ms), unit);
  }
  return 'just now';
}
