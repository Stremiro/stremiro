import { useCallback, useEffect, useState } from 'react';
import { useLocation, useSearchParams } from 'react-router';

import { ITEM_SEARCH_DEBOUNCE_MS } from '@/hooks/use-item-search';
import { foldAsciiCase } from '@/lib/api-cache';
import { isAppLinkText } from '@/lib/app-links';
import {
  MAX_SEARCH_GENRES,
  readSearchFacets,
  rememberSearchParams,
  type SearchFeed,
  type SearchMediaType,
} from '@/lib/search-page-state';

// The URL owns committed queries and facets; only typing stays local.
export function useSearchPageState() {
  const { pathname } = useLocation();
  const [searchParams, setSearchParams] = useSearchParams();
  const {
    query: urlQuery,
    type: activeType,
    feed: activeFeed,
    genres: activeGenres,
  } = readSearchFacets(searchParams);

  const [input, setInput] = useState({ urlQuery, query: urlQuery });
  const [reflectedQuery, setReflectedQuery] = useState<string | null>(null);
  const [isComposing, setIsComposing] = useState(false);
  const { query } = input;
  const isLinkDraft = isAppLinkText(query);

  // Navigation is already committed input; don't debounce it or render the old query.
  if (input.urlQuery !== urlQuery) {
    const isReflection = reflectedQuery === urlQuery;
    const nextQuery = isReflection || query.trim() === urlQuery ? query : urlQuery;
    setInput({ urlQuery, query: nextQuery });
    setReflectedQuery(null);
    if (!isReflection) setIsComposing(false);
  }

  const setQuery = (nextQuery: string) => setInput({ urlQuery, query: nextQuery });
  const trimmedQuery = query.trim();
  const trimmedDebouncedQuery =
    !isLinkDraft && !isAppLinkText(urlQuery) && (isComposing || trimmedQuery)
      ? urlQuery.trim()
      : '';

  const updateSearchParams = useCallback(
    (update?: (params: URLSearchParams) => void) => {
      const nextParams = new URLSearchParams(searchParams);
      if (!isComposing && !isLinkDraft) {
        setReflectedQuery(trimmedQuery);
        if (trimmedQuery) nextParams.set('q', trimmedQuery);
        else nextParams.delete('q');
      }
      update?.(nextParams);
      if (searchParams.toString() !== nextParams.toString()) {
        setSearchParams(nextParams, { replace: true });
      }
    },
    [isComposing, isLinkDraft, searchParams, setReflectedQuery, setSearchParams, trimmedQuery],
  );
  const flushQuery = useCallback(() => {
    if (isComposing || isLinkDraft || window.location.pathname !== pathname) return;
    updateSearchParams();
  }, [isComposing, isLinkDraft, pathname, updateSearchParams]);

  // Remember drafts immediately; commit typing without adding history.
  useEffect(() => {
    const rememberedParams = new URLSearchParams(searchParams);
    if (isLinkDraft) {
      // A link draft leaves the committed query alone unless it is itself a link.
      if (isAppLinkText(urlQuery)) rememberedParams.delete('q');
    } else if (query) {
      rememberedParams.set('q', query);
    } else {
      rememberedParams.delete('q');
    }
    rememberSearchParams(rememberedParams);

    if (isComposing || isLinkDraft || trimmedQuery === urlQuery) return;
    if (!trimmedQuery) {
      flushQuery();
      return;
    }
    const timer = window.setTimeout(flushQuery, ITEM_SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [flushQuery, isComposing, isLinkDraft, query, searchParams, trimmedQuery, urlQuery]);

  const handleTypeChange = (nextType: SearchMediaType, genres = activeGenres) => {
    updateSearchParams((params) => {
      if (nextType === 'all') params.delete('type');
      else params.set('type', nextType);
      if (genres === activeGenres) return;
      params.delete('genre');
      for (const genre of genres) params.append('genre', genre);
    });
  };

  const handleFeedChange = (nextFeed: SearchFeed) => {
    updateSearchParams((params) => {
      if (nextFeed === 'popular') params.delete('feed');
      else params.set('feed', nextFeed);
    });
  };

  const toggleGenre = (genre: string) => {
    const key = foldAsciiCase(genre);
    const remaining = activeGenres.filter((selected) => foldAsciiCase(selected) !== key);
    if (remaining.length === activeGenres.length) {
      if (remaining.length >= MAX_SEARCH_GENRES) return;
      remaining.push(genre);
    }
    updateSearchParams((params) => {
      params.delete('genre');
      for (const selected of remaining) params.append('genre', selected);
    });
  };

  const clearGenres = () => updateSearchParams((params) => params.delete('genre'));

  const hasActiveFilters =
    activeType !== 'all' ||
    (!trimmedDebouncedQuery && activeFeed !== 'popular') ||
    activeGenres.length > 0;

  const resetFilters = () => {
    updateSearchParams((params) => {
      params.delete('type');
      params.delete('feed');
      params.delete('genre');
    });
  };

  return {
    activeFeed,
    activeGenres,
    activeType,
    clearGenres,
    flushQuery,
    handleFeedChange,
    handleTypeChange,
    hasActiveFilters,
    isComposing,
    query,
    resetFilters,
    setQuery,
    setIsComposing,
    trimmedDebouncedQuery,
    trimmedQuery,
    toggleGenre,
  };
}
