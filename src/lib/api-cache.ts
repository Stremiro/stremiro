import type { BestResolvedStream } from '@/lib/api';
import { trackPendingAppWrite } from '@/lib/pending-app-writes';
import { createGeneration } from '@/lib/utils';

const API_CACHE_MAX_ENTRIES = 200;

type CacheLifetime = { cacheTtlMs: number };
const resultExpirations = new WeakMap<CacheLifetime, { expiresAt: number; refreshAt: number }>();

export function getCachedResultRefreshDelayMs(result: CacheLifetime): number {
  return Math.max(0, (resultExpirations.get(result)?.refreshAt ?? 0) - performance.now());
}

// UI query keys use the Rust `normalize_query` bound.
const SEARCH_QUERY_MAX_CHARS = 120;

// Canonical search text shared by cache keys and IPC payload. Bound counts Unicode
// scalars like Rust `chars()` — a UTF-16 slice could split a surrogate pair.
export function canonicalizeSearchText(value: string | undefined): string | undefined {
  const trimmed = value?.trim();
  if (!trimmed) return undefined;
  if (trimmed.length <= SEARCH_QUERY_MAX_CHARS) return trimmed;
  let end = 0;
  let characters = 0;
  for (const character of trimmed) {
    end += character.length;
    if (++characters === SEARCH_QUERY_MAX_CHARS) break;
  }
  return trimmed.slice(0, end).trimEnd();
}

// ASCII-only fold matching the backend's `to_ascii_lowercase`/`eq_ignore_ascii_case`.
export function foldAsciiCase(value: string): string {
  return value.replace(/[A-Z]/g, (character) => character.toLowerCase());
}

const bestStreamValues = new Map<string, BestResolvedStream>();
const bestStreamInFlight = new Map<
  string,
  { promise: Promise<BestResolvedStream>; abortable?: AbortableInFlight }
>();

function pruneTimedCache() {
  const now = performance.now();

  for (const [key, result] of bestStreamValues) {
    if ((resultExpirations.get(result)?.expiresAt ?? 0) <= now) bestStreamValues.delete(key);
  }

  while (bestStreamValues.size > API_CACHE_MAX_ENTRIES) {
    const oldestKey = bestStreamValues.keys().next().value;
    if (!oldestKey) break;
    bestStreamValues.delete(oldestKey);
  }
}

interface CachedRequestAbort {
  signal: AbortSignal;
  /** Stops the backend work started under `requestId`. */
  cancel: (requestId: string) => void;
}

interface AbortableInFlight {
  requestId: string;
  /** Signalled callers still waiting on the shared request. */
  waiting: number;
  /** A caller without a signal joined — the request must run to completion. */
  pinned: boolean;
  /** Settled or cancelled — nothing left to cancel. */
  done: boolean;
}

/**
 * Shares one in-flight load per key. With `abort`, the backend work is cancelled
 * once every caller that joined has aborted; any caller without a signal pins it.
 */
export function runBestStreamRequest(
  cacheKey: string,
  load: (requestId?: string) => Promise<BestResolvedStream>,
  abort?: CachedRequestAbort,
): Promise<BestResolvedStream> {
  if (abort?.signal.aborted) return Promise.reject(abort.signal.reason);
  const cached = bestStreamValues.get(cacheKey);
  if (cached) {
    if ((resultExpirations.get(cached)?.expiresAt ?? 0) > performance.now()) {
      return Promise.resolve(cached);
    }
    bestStreamValues.delete(cacheKey);
  }

  let request = bestStreamInFlight.get(cacheKey);
  if (!request) {
    const abortable: AbortableInFlight | undefined = abort && {
      requestId: crypto.randomUUID(),
      waiting: 0,
      pinned: false,
      done: false,
    };
    // Rust measures the TTL before the response crosses IPC; anchor it at request start, never later.
    const requestedAt = performance.now();
    const started = load(abortable?.requestId)
      .then((result) => {
        if (!resultExpirations.has(result)) {
          resultExpirations.set(result, {
            expiresAt: requestedAt + result.cacheTtlMs,
            // Renewal waits for the source pool; cache validity stays conservative.
            refreshAt: performance.now() + result.cacheTtlMs,
          });
        }
        // Only the key's current owner publishes — a clear/prime since request start revokes it.
        if (
          bestStreamInFlight.get(cacheKey)?.promise === started &&
          Number.isFinite(result.cacheTtlMs) &&
          result.cacheTtlMs > 0
        ) {
          bestStreamValues.set(cacheKey, result);
          pruneTimedCache();
        }
        return result;
      })
      .finally(() => {
        if (abortable) abortable.done = true;
        if (bestStreamInFlight.get(cacheKey)?.promise === started) {
          bestStreamInFlight.delete(cacheKey);
        }
      });
    request = { promise: started, abortable };
    bestStreamInFlight.set(cacheKey, request);
  }

  const { promise, abortable } = request;
  if (!abort) {
    if (abortable) abortable.pinned = true;
    return promise;
  }
  return joinAbortable(cacheKey, promise, abortable, abort);
}

function joinAbortable(
  cacheKey: string,
  request: Promise<BestResolvedStream>,
  abortable: AbortableInFlight | undefined,
  { signal, cancel }: CachedRequestAbort,
): Promise<BestResolvedStream> {
  if (abortable) abortable.waiting += 1;
  return new Promise<BestResolvedStream>((resolve, reject) => {
    const onAbort = () => {
      reject(signal.reason);
      if (!abortable) return;
      abortable.waiting -= 1;
      // Deferred so a same-commit effect re-run can rejoin instead of restarting the work.
      queueMicrotask(() => {
        if (abortable.waiting > 0 || abortable.pinned || abortable.done) return;
        abortable.done = true;
        if (bestStreamInFlight.get(cacheKey)?.promise === request)
          bestStreamInFlight.delete(cacheKey);
        cancel(abortable.requestId);
      });
    };
    if (signal.aborted) onAbort();
    else signal.addEventListener('abort', onAbort, { once: true });
    request.then(
      (value) => {
        signal.removeEventListener('abort', onAbort);
        resolve(value);
      },
      (error: unknown) => {
        signal.removeEventListener('abort', onAbort);
        reject(error);
      },
    );
  });
}

let nextPlayerLaunchId = 0;
let pendingPlayerLaunch:
  | {
      id: number;
      result: BestResolvedStream;
      expires: ReturnType<typeof setTimeout>;
    }
  | undefined;

function clearPendingPlayerLaunch() {
  if (pendingPlayerLaunch) clearTimeout(pendingPlayerLaunch.expires);
  pendingPlayerLaunch = undefined;
}

// The player may consume the freshly probed winner even if its source pool's reuse TTL is spent.
export function stageResolvedPlayerLaunch(result: BestResolvedStream): number {
  clearPendingPlayerLaunch();
  const id = ++nextPlayerLaunchId;
  pendingPlayerLaunch = { id, result, expires: setTimeout(clearPendingPlayerLaunch, 10_000) };
  return id;
}

export function takeResolvedPlayerLaunch(id: number | undefined): BestResolvedStream | undefined {
  if (!pendingPlayerLaunch || pendingPlayerLaunch.id !== id) return undefined;
  const { result } = pendingPlayerLaunch;
  clearPendingPlayerLaunch();
  return result;
}

// Streaming writes always clear the best-stream cache — server re-ranks/cooldowns must not be re-served from TTL.
export function withStreamingCacheClear<T>(request: Promise<T>): Promise<T> {
  return request.finally(clearProviderDataCaches);
}

export function clearBestStreamCache() {
  // Dropping in-flight ownership stops late responses from repopulating.
  bestStreamValues.clear();
  bestStreamInFlight.clear();
}

export function clearProviderDataCaches() {
  clearBestStreamCache();
  clearPendingPlayerLaunch();
}

/** Drop expired stream cache entries without touching in-flight loads or staged launches. */
export function pruneExpiredStreamCache() {
  pruneTimedCache();
}

export function buildStreamCacheKey(
  type: string,
  id: string,
  season?: number,
  episode?: number,
  absoluteEpisode?: number,
): string {
  // Structural encoding, not a join — `normalize_media_id` permits `|` in ids, so joined keys can alias.
  return JSON.stringify([
    type.trim().toLowerCase(),
    id.trim(),
    season ?? null,
    episode ?? null,
    absoluteEpisode ?? null,
  ]);
}

export interface StreamRankingOptions {
  rankingMediaId?: string;
  rankingMediaType?: string;
  rankingSeason?: number;
  rankingEpisode?: number;
  rankingTitle?: string;
}

export function buildStreamRankingCacheKey(options?: StreamRankingOptions): string {
  return JSON.stringify([
    options?.rankingMediaType ?? null,
    options?.rankingMediaId ?? null,
    options?.rankingSeason ?? null,
    options?.rankingEpisode ?? null,
    // ASCII fold only: Rust title tokens keep non-ASCII case distinct.
    options?.rankingTitle ? foldAsciiCase(options.rankingTitle.trim()) : null,
  ]);
}

// Watch-history delete epoch mirroring the backend's history generation: a save queued before
// a remove/clear must not resurrect the row — the persistence hook snapshots at enqueue and skips crossed writes.
const watchProgressEpoch = createGeneration();
export const getWatchProgressEpoch = watchProgressEpoch.get;
export const bumpWatchProgressEpoch = watchProgressEpoch.bump;

// Save revisions fence stale snapshots without discarding queued progress writes.
const watchProgressSnapshotRevision = createGeneration();
export const getWatchProgressSnapshotRevision = watchProgressSnapshotRevision.get;

/** Bump the delete epoch before the IPC lands — a queued save must not resurrect the row. */
export function trackWatchProgressEpochWrite<T>(write: Promise<T>): Promise<T> {
  watchProgressEpoch.bump();
  return trackPendingAppWrite(write);
}

/** Saves bump the snapshot revision as they land so stale snapshots can't republish. */
export function trackWatchProgressSave<T>(write: Promise<T>): Promise<T> {
  return trackPendingAppWrite(
    write.then((saved) => {
      watchProgressSnapshotRevision.bump();
      return saved;
    }),
  );
}
