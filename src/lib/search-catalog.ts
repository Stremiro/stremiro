import {
  infiniteQueryOptions,
  replaceEqualDeep,
  type InfiniteData,
  type QueryClient,
  type QueryFunctionContext,
} from '@tanstack/react-query';

import { api, type SearchCatalogContinuation, type SearchCatalogPage } from '@/lib/api';
import { canonicalizeSearchText, foldAsciiCase } from '@/lib/api-cache';
import { isAppLinkText } from '@/lib/app-links';
import {
  MEDIA_ROW_STALE_TIME_MS,
  SEARCH_CATALOG_GC_TIME_MS,
  SEARCH_CATALOG_QUERY_KEY,
  trendingRowQueryKey,
} from '@/lib/query-invalidation';
import type { SearchFacets } from '@/lib/search-page-state';

type CachedSearchCatalogPage = Omit<SearchCatalogPage, 'continuation'> & {
  continuation?: SearchCatalogContinuation;
};
type CachedSearchCatalogData = InfiniteData<
  CachedSearchCatalogPage,
  SearchCatalogContinuation | undefined
>;

export const homeTrendingQueryOptions = {
  queryKey: trendingRowQueryKey('all', 'All'),
  queryFn: ({ signal }: QueryFunctionContext) =>
    api.querySearchCatalogPage({}, signal).then((page) => page.items),
  staleTime: MEDIA_ROW_STALE_TIME_MS,
};

export function searchCatalogQueryOptions(facets: SearchFacets, localYear?: number) {
  // The UI key and request share the same bounded text; Rust validates it.
  const query = canonicalizeSearchText(facets.query);
  const normalizedQuery = query && foldAsciiCase(query);
  const genres = facets.genres.map((genre) => ({ genre, key: foldAsciiCase(genre) }));
  genres.sort((a, b) => (a.key < b.key ? -1 : Number(a.key > b.key)));
  // Feeds pick a browse catalog; text search always hits the search catalog,
  // so a feed must neither filter it nor split its cache key.
  const browseFeed = normalizedQuery ? undefined : facets.feed;
  const newFeedYear = browseFeed === 'new' ? (localYear ?? new Date().getFullYear()) : undefined;
  return infiniteQueryOptions<
    CachedSearchCatalogPage,
    Error,
    CachedSearchCatalogData,
    readonly unknown[],
    SearchCatalogContinuation | undefined
  >({
    queryKey: [
      ...SEARCH_CATALOG_QUERY_KEY,
      normalizedQuery ?? null,
      facets.type,
      browseFeed ?? null,
      genres.map(({ key }) => key),
      // `new` pins a year; key it so a rollover can't serve a stale catalog.
      newFeedYear ?? null,
    ],
    queryFn: ({ pageParam, signal }) =>
      api.querySearchCatalogPage(
        {
          query: normalizedQuery,
          mediaType: facets.type === 'all' ? undefined : facets.type,
          feed: browseFeed === 'featured' ? 'featured' : undefined,
          genres: genres.length ? genres.map(({ genre }) => genre) : undefined,
          yearFrom: newFeedYear,
          yearTo: newFeedYear,
          continuation: pageParam,
          allowPartialFirstPage: normalizedQuery ? undefined : true,
        },
        signal,
      ),
    initialPageParam: undefined,
    getNextPageParam: (lastPage) => (lastPage.exhausted ? undefined : lastPage.continuation),
    structuralSharing: (previous, next) => {
      const data = next as CachedSearchCatalogData | undefined;
      if (!Array.isArray(data?.pages)) return next;
      if (data.pages.length < 2 && !data.pages[0]?.exhausted)
        return replaceEqualDeep(previous, data);
      // Only a nonterminal last page needs seen keys and source cursors.
      const compacted = {
        ...data,
        pages: data.pages.map((page, index) =>
          (page.exhausted || index < data.pages.length - 1) && page.continuation
            ? { items: page.items, exhausted: page.exhausted, partial: page.partial }
            : page,
        ),
        pageParams: data.pageParams.map((param, index) => (index === 0 ? param : undefined)),
      };
      return replaceEqualDeep(previous, compacted);
    },
    staleTime: (cached) => {
      const pages = cached.state.data?.pages;
      const firstPage = pages?.[0];
      // Refresh cached cards in place without replaying an entire scrolled catalog.
      if (!firstPage || pages?.length !== 1) return Infinity;
      return firstPage.partial || firstPage.items.length === 0 ? 30_000 : 180_000;
    },
    gcTime: SEARCH_CATALOG_GC_TIME_MS,
  });
}

// Intent prefetch on hover/focus; staleTime keeps a fresh cached facet free.
export function prefetchSearchCatalog(
  queryClient: QueryClient,
  facets: SearchFacets,
): Promise<void> {
  if (isAppLinkText(facets.query)) return Promise.resolve();
  return queryClient.prefetchInfiniteQuery(searchCatalogQueryOptions(facets));
}
