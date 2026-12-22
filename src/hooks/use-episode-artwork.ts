import { useQuery } from '@tanstack/react-query';
import { api, type Episode, type MediaDetails } from '@/lib/api';
import {
  DETAILS_GC_TIME_MS,
  DETAILS_QUERY_KEY,
  DETAILS_STALE_TIME_MS,
} from '@/lib/query-invalidation';
import { createObjectIdentity } from '@/lib/utils';

// Positional patches belong to the exact metadata snapshot that supplied their episode order.
const artworkSnapshotId = createObjectIdentity();

export function useEpisodeArtwork(details: MediaDetails | undefined, visible: boolean) {
  const snapshot = details?.episodeArtwork && details.episodes ? details : undefined;
  const enabled = visible && !!snapshot;
  const { data } = useQuery({
    queryKey: [
      ...DETAILS_QUERY_KEY,
      'episode-artwork',
      snapshot?.type,
      snapshot?.id,
      snapshot && artworkSnapshotId(snapshot),
    ],
    queryFn: async ({ signal }) => {
      if (!snapshot?.episodes) return null;
      const patches = await api.getEpisodeArtwork(snapshot, signal);
      if (!patches.length) return null;
      const thumbnails = new Map<Episode, string>();
      for (const [index, url] of patches) {
        const episode = snapshot.episodes[index];
        if (episode) thumbnails.set(episode, url);
      }
      return thumbnails;
    },
    enabled,
    subscribed: enabled,
    staleTime: DETAILS_STALE_TIME_MS,
    gcTime: DETAILS_GC_TIME_MS,
    retry: false,
  });
  return data ?? undefined;
}
