import type {
  Episode,
  EpisodeCoordinates,
  MediaDetails,
  TitleWatchProgress,
  WatchProgress,
} from '@/lib/api';

export function episodesInSeason(
  episodes: Episode[],
  seasons: NonNullable<MediaDetails['seasons']>,
  season: number | null,
): Episode[] {
  const range = seasons.find((entry) => entry.number === season);
  if (!range) return [];
  if (range.episodeCount === episodes.length) return episodes;
  return episodes.slice(range.startIndex, range.startIndex + range.episodeCount);
}

export interface NextEpisodeStreamCoordinates {
  streamLookupId: string;
  streamSeason: number;
  streamEpisode: number;
  absoluteSeason: number;
  absoluteEpisode: number;
}

export function buildEpisodeStreamTarget(episode: Episode): NextEpisodeStreamCoordinates {
  return {
    streamLookupId: episode.streamLookupId,
    streamSeason: episode.streamSeason,
    streamEpisode: episode.streamEpisode,
    absoluteSeason: episode.season,
    absoluteEpisode: episode.episode,
  };
}

/** Canonical `season`+`episode` match; undefined coordinates never match (episode numbers collide across seasons). */
export function episodeMatchesCoordinates(
  candidate: EpisodeCoordinates,
  season: number | undefined,
  episode: number | undefined,
): boolean {
  return (
    season !== undefined &&
    episode !== undefined &&
    candidate.season === season &&
    candidate.episode === episode
  );
}

/** Stream-target equality on all four coordinates (absolute user-facing + stream-space addon remap). */
export function sameEpisodeCoordinates(
  a: Partial<Omit<NextEpisodeStreamCoordinates, 'streamLookupId'>>,
  b: Partial<Omit<NextEpisodeStreamCoordinates, 'streamLookupId'>>,
): boolean {
  return (
    a.absoluteSeason === b.absoluteSeason &&
    a.absoluteEpisode === b.absoluteEpisode &&
    a.streamSeason === b.streamSeason &&
    a.streamEpisode === b.streamEpisode
  );
}

/** `episodes.find` by canonical coordinates — undefined returns undefined without scanning. */
export function findEpisodeByCoordinates(
  episodes: readonly Episode[] | undefined,
  season: number | undefined,
  episode: number | undefined,
): Episode | undefined {
  if (season === undefined || episode === undefined) return undefined;
  return episodes?.find((candidate) => episodeMatchesCoordinates(candidate, season, episode));
}

/** Spoiler predicate: episodes past the watched ceiling hide their metadata, unless Episode 1, in progress, or current. */
export function isEpisodeSpoiler(
  episode: Episode,
  spoilerProtection: boolean,
  watchedEpisodeCeiling: TitleWatchProgress['watchedEpisodeCeiling'] | undefined,
  progress: WatchProgress | undefined,
  isCurrent = false,
): boolean {
  const ceiling = watchedEpisodeCeiling?.[episode.season];
  return (
    spoilerProtection &&
    !isCurrent &&
    !(episode.season === 1 && episode.episode === 1) &&
    !progress?.has_started_watching &&
    (ceiling === undefined || episode.episode > ceiling)
  );
}
