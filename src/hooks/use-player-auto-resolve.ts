import { type RefObject, useEffect, useEffectEvent, useRef } from 'react';

import type { PlayerStreamSession } from '@/hooks/use-player-stream-session';
import type { PlayerRouteMediaType } from '@/lib/player-navigation';
import { clearProviderDataCaches, takeResolvedPlayerLaunch } from '@/lib/api-cache';
import { applyResolvedStreamToSession, resolvePlayerStream } from '@/lib/resolve-player-stream';
import { withTimeout } from '@/lib/utils';

interface UsePlayerAutoResolveOptions {
  autoResolveGenRef: RefObject<number>;
  effectiveResolveMediaType: PlayerRouteMediaType;
  error: string | null;
  id?: string;
  isResolving: boolean;
  mountedRef: RefObject<boolean>;
  resolvedAbsoluteEpisode?: number;
  resolvedAbsoluteSeason?: number;
  resolvedLaunchId?: number;
  resolvedStreamEpisode?: number;
  resolvedStreamSeason?: number;
  routeSelectedStreamKey?: string;
  routeRequestedStreamKey?: string;
  stream: PlayerStreamSession;
  setError: (value: string | null) => void;
  setResolveStatus: (value: string | null) => void;
  shouldWaitForResolvedLookupId: boolean;
  showStreamSelector: boolean;
  stopLoading: (makeTransparent?: boolean) => void;
  streamLookupId?: string;
  title?: string;
  type?: string;
}

export function usePlayerAutoResolve({
  stream,
  autoResolveGenRef,
  effectiveResolveMediaType,
  error,
  id,
  isResolving,
  mountedRef,
  resolvedAbsoluteEpisode,
  resolvedAbsoluteSeason,
  resolvedLaunchId,
  resolvedStreamEpisode,
  resolvedStreamSeason,
  routeRequestedStreamKey,
  routeSelectedStreamKey,
  setError,
  setResolveStatus,
  shouldWaitForResolvedLookupId,
  showStreamSelector,
  stopLoading,
  streamLookupId,
  title,
  type,
}: UsePlayerAutoResolveOptions) {
  const lastAutoResolveLookupIdRef = useRef<string | null>(null);
  const activeStreamUrl = stream.activeStreamUrl;
  const getTitle = useEffectEvent(() => title);
  const getStream = useEffectEvent(() => stream);
  const onErrorChange = useEffectEvent(setError);
  const onResolveStatusChange = useEffectEvent(setResolveStatus);
  const onStopLoading = useEffectEvent(stopLoading);

  useEffect(() => {
    if (!error) return;
    if (activeStreamUrl || isResolving || !type || !id || !mountedRef.current) return;

    const nextLookupId = streamLookupId || id;
    const lastAttemptedLookupId = lastAutoResolveLookupIdRef.current;
    if (!lastAttemptedLookupId || nextLookupId === lastAttemptedLookupId) return;

    onErrorChange(null);
  }, [error, activeStreamUrl, isResolving, type, id, streamLookupId, mountedRef]);

  useEffect(() => {
    // While the manual selector is open the user owns stream choice.
    if (activeStreamUrl || error || !type || !id || !mountedRef.current) return;
    if (showStreamSelector) return;

    const abort = new AbortController();
    const attemptGen = ++autoResolveGenRef.current;

    const isCurrent = () =>
      !abort.signal.aborted && attemptGen === autoResolveGenRef.current && mountedRef.current;

    const resolve = async () => {
      // A replayed effect can clean up before taking this launch's one-shot result.
      await Promise.resolve();
      if (!isCurrent()) return;
      const currentStream = getStream();
      const staged = takeResolvedPlayerLaunch(resolvedLaunchId);
      if (staged) {
        applyResolvedStreamToSession(currentStream, staged);
        onResolveStatusChange(null);
        return;
      }
      if (shouldWaitForResolvedLookupId) return;
      onResolveStatusChange('');
      onErrorChange(null);
      const lookupId = streamLookupId || id;
      lastAutoResolveLookupIdRef.current = lookupId;
      const preferred = {
        streamKey: routeRequestedStreamKey ?? routeSelectedStreamKey,
        sourceId: routeRequestedStreamKey
          ? undefined
          : currentStream.activeStreamSourceIdRef.current,
        sourceName: routeRequestedStreamKey
          ? undefined
          : currentStream.activeStreamSourceNameRef.current,
        streamFamily: routeRequestedStreamKey
          ? undefined
          : currentStream.activeStreamFamilyRef.current,
      };

      try {
        const result = await withTimeout(
          resolvePlayerStream({
            mediaType: effectiveResolveMediaType,
            mediaId: id,
            streamLookupId: lookupId,
            streamSeason: resolvedStreamSeason,
            streamEpisode: resolvedStreamEpisode,
            absoluteSeason: resolvedAbsoluteSeason,
            absoluteEpisode: resolvedAbsoluteEpisode,
            title: getTitle(),
            preferred,
            signal: abort.signal,
          }),
          // Allow store reads, ranking and IPC beyond the 14s fetch + 10s probe.
          35_000,
          () => {
            throw new Error('Stream resolution timed out. The addon may be unreachable.');
          },
        );
        if (isCurrent()) {
          applyResolvedStreamToSession(getStream(), result);
          onResolveStatusChange(null);
        }
      } catch (err: unknown) {
        if (isCurrent()) {
          if (import.meta.env.DEV) console.warn('[player] auto-resolve failed');
          onErrorChange(
            err instanceof Error ? err.message : 'Failed to resolve stream automatically.',
          );
          onResolveStatusChange(null);
          onStopLoading();
        }
      }
    };

    void resolve();

    return () => {
      abort.abort();
    };
  }, [
    activeStreamUrl,
    type,
    effectiveResolveMediaType,
    id,
    resolvedStreamSeason,
    resolvedStreamEpisode,
    resolvedAbsoluteSeason,
    resolvedAbsoluteEpisode,
    resolvedLaunchId,
    error,
    shouldWaitForResolvedLookupId,
    showStreamSelector,
    streamLookupId,
    routeRequestedStreamKey,
    routeSelectedStreamKey,
    autoResolveGenRef,
    mountedRef,
  ]);

  return () => {
    autoResolveGenRef.current += 1;
    clearProviderDataCaches();
    stream.setActiveStreamUrl(undefined);
    setError(null);
  };
}
