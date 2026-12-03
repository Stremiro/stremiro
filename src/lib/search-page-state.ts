import { canonicalizeSearchText, foldAsciiCase } from '@/lib/api-cache';

export const MAX_SEARCH_GENRES = 3;

// `all` omits the IPC media type so Rust fetches both movie and series catalogs.
export type SearchMediaType = 'all' | 'movie' | 'series' | 'anime';
// `new` pins yearFrom/yearTo instead of naming a provider catalog.
export type SearchFeed = 'popular' | 'featured' | 'new';

export function searchGenrePath(mediaType: string, genre: string): string {
  return `/search?type=${mediaType}&genre=${encodeURIComponent(genre)}`;
}

export interface SearchFacets {
  query: string;
  type: SearchMediaType;
  feed: SearchFeed;
  genres: string[];
}

export function readSearchFacets(params: URLSearchParams): SearchFacets {
  const type = params.get('type');
  const feed = params.get('feed');
  const genres = new Map<string, string>();
  for (const value of params.getAll('genre')) {
    const genre = canonicalizeSearchText(value);
    if (!genre) continue;
    const key = foldAsciiCase(genre);
    if (!genres.has(key)) genres.set(key, genre);
    if (genres.size === MAX_SEARCH_GENRES) break;
  }
  return {
    query: params.get('q') ?? '',
    type: type === 'movie' || type === 'series' || type === 'anime' ? type : 'all',
    feed: feed === 'featured' || feed === 'new' ? feed : 'popular',
    genres: [...genres.values()],
  };
}

// Session-only memory of the last Search URL so the sidebar and `/` reopen it.
let lastSearchParams = '';

export function rememberSearchParams(params: URLSearchParams): void {
  lastSearchParams = params.toString();
}

export function lastSearchPath(): string {
  return lastSearchParams ? `/search?${lastSearchParams}` : '/search';
}

export function lastSearchFacets(): SearchFacets {
  return readSearchFacets(new URLSearchParams(lastSearchParams));
}
