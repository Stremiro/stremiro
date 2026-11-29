import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  CalendarClock,
  CalendarDays,
  Check,
  ChevronLeft,
  ChevronRight,
  Eye,
  EyeOff,
  WifiOff,
} from 'lucide-react';
import { Fragment, type MouseEvent, useEffect, useEffectEvent, useRef } from 'react';
import { Link, useLocation, useSearchParams } from 'react-router';
import { PageCard, PageSection, PageSectionHeader } from '@/components/page-section';
import { PosterThumb } from '@/components/poster-thumb';
import { RetryBanner } from '@/components/retry-banner';
import { ScrollToTop } from '@/components/scroll-to-top';
import { Button } from '@/components/ui/button';
import { HoverCard, HoverCardContent, HoverCardTrigger } from '@/components/ui/hover-card';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Skeleton } from '@/components/ui/skeleton';
import { useAppUiPreferences } from '@/hooks/use-app-ui-preferences';
import { useDocumentTitle } from '@/hooks/use-document-title';
import { useLocalDay } from '@/hooks/use-local-day';
import { useOnlineStatus } from '@/hooks/use-online-status';
import { api, type AppUiPreferences, type CalendarScheduleEvent } from '@/lib/api';
import { prefetchDetailsOnOpen } from '@/lib/details-prefetch';
import { isEditableTarget, OPEN_DIALOG_SELECTOR, RADIX_POPPER_CONTENT_SELECTOR } from '@/lib/dom';
import { navigateOnAnchorClick } from '@/lib/navigation';
import { buildDetailsRoute } from '@/lib/player-navigation';
import {
  CALENDAR_EVENTS_STALE_TIME_MS,
  CALENDAR_PARTIAL_STALE_TIME_MS,
  calendarEventsQueryKey,
} from '@/lib/query-invalidation';
import { warmRouteChunk } from '@/lib/route-chunks';
import { parseScheduleDay, SHORT_DATE_FORMATTER, toLocalDate } from '@/lib/schedule-dates';
import {
  cn,
  formatEpisodeHeading,
  formatSeasonEpisode,
  PAGE_NOTICE_CLASS,
  pluralize,
  queryNeedsRetry,
  scrollBehavior,
  SIDEBAR_PAGE_COLUMN_INSETS,
  TITLE_ICON_CLASS,
} from '@/lib/utils';

interface CalendarEvent extends CalendarScheduleEvent {
  date: Temporal.PlainDate;
}

function calendarEventKey(event: CalendarEvent): string {
  return JSON.stringify([
    event.type,
    event.mediaId,
    event.id,
    event.season ?? null,
    event.episode ?? null,
  ]);
}

const MAX_VISIBLE_DAY_EVENTS = 3;
// Shared empty fallback — a fresh `[]` would defeat the memoized cells' prop comparison.
const EMPTY_DAY_EVENTS: CalendarEvent[] = [];
const WEEKDAY_LABELS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const WEEKDAY_FORMATTER = new Intl.DateTimeFormat('en-US', { weekday: 'long' });
const MONTH_YEAR_FORMATTER = new Intl.DateTimeFormat('en-US', { month: 'long', year: 'numeric' });
const FULL_DATE_FORMATTER = new Intl.DateTimeFormat('en-US', {
  weekday: 'long',
  month: 'long',
  day: 'numeric',
  year: 'numeric',
});
const WEEKDAY_DATE_FORMATTER = new Intl.DateTimeFormat('en-US', {
  weekday: 'long',
  month: 'short',
  day: 'numeric',
});
const CALENDAR_POPOVER_CLASS =
  'w-72 max-w-[calc(100vw-2rem)] bg-[#09090b] border-white/[0.09] text-white shadow-[0_16px_40px_-8px_rgb(0_0_0/0.9)] rounded-md';

function formatEventDayLabel(date: Temporal.PlainDate, today: Temporal.PlainDate): string {
  const diff = today.until(date).days;
  if (diff <= 0) return 'Today';
  if (diff === 1) return 'Tomorrow';
  if (diff < 7) return WEEKDAY_FORMATTER.format(date);
  return SHORT_DATE_FORMATTER.format(date);
}

const selectCalendarPreferences = (preferences: AppUiPreferences) => ({
  spoilerProtection: preferences.spoilerProtection,
  hideWatched: preferences.calendarHideWatched,
});

const visibleEpisodeTitle = (event: CalendarEvent, hideSpoilers: boolean) =>
  hideSpoilers && !event.seen ? undefined : event.title;

function WatchedMark() {
  return (
    <Check aria-hidden='true' className='size-3 shrink-0 text-(--accent-act)' strokeWidth={2.5} />
  );
}

const WATCHED_EVENT_CLASS =
  'opacity-55 hover:opacity-100 focus-visible:opacity-100 transition-opacity motion-reduce:transition-none';

function calendarEventLinkProps(
  event: CalendarEvent,
  from: string,
  onPrefetch: (event: CalendarEvent) => void,
  hideSpoilers: boolean,
) {
  const detail =
    event.type === 'episode'
      ? formatEpisodeHeading(
          event.season,
          event.episode,
          visibleEpisodeTitle(event, hideSpoilers),
        ) || 'Episode'
      : 'Movie';
  const label = `${event.seriesTitle} — ${detail} — ${FULL_DATE_FORMATTER.format(event.date)}${event.watched ? ' — Watched' : ''}`;
  const to = buildDetailsRoute(event.mediaType, event.mediaId);
  const state =
    event.type === 'episode' ? { from, season: event.season, episode: event.episode } : { from };
  const warmChunk = () => warmRouteChunk(to);
  return {
    to,
    state,
    onPointerEnter: warmChunk,
    onFocus: warmChunk,
    onClick: (click: MouseEvent<HTMLAnchorElement>) => {
      navigateOnAnchorClick(click, to, { state }, () => onPrefetch(event));
    },
    'aria-label': label,
    title: label,
  };
}

function focusCalendarToday(container: HTMLDivElement | null) {
  const today = container?.querySelector<HTMLElement>('[data-calendar-today]');
  today?.focus({ preventScroll: true });
  today?.scrollIntoView({ block: 'center', inline: 'nearest', behavior: scrollBehavior() });
}

export function Calendar() {
  const queryClient = useQueryClient();
  const isOnline = useOnlineStatus();
  const calendarRef = useRef<HTMLDivElement>(null);
  const pendingTodayJump = useRef(false);
  const [searchParams, setSearchParams] = useSearchParams();
  const now = toLocalDate(useLocalDay());
  const monthParam = searchParams.get('month');
  const selectedMonth =
    monthParam && /^\d{4}-\d{2}$/.test(monthParam) ? parseScheduleDay(`${monthParam}-01`) : null;
  const currentMonth = (selectedMonth ?? now).with({ day: 1 });
  const { pathname, search } = useLocation();
  const from = `${pathname}${search}`;
  useDocumentTitle('Calendar');
  const {
    preferences: { spoilerProtection, hideWatched },
    isHydrating: isHydratingPreferences,
    updatePreferences,
  } = useAppUiPreferences(selectCalendarPreferences);
  const hideSpoilers = spoilerProtection || isHydratingPreferences;

  const visibleStart = currentMonth.subtract({ days: currentMonth.dayOfWeek % 7 });
  const lastDay = currentMonth.with({ day: currentMonth.daysInMonth });
  const visibleEnd = lastDay.add({ days: 6 - (lastDay.dayOfWeek % 7) });
  const days = Array.from({ length: visibleStart.until(visibleEnd).days + 1 }, (_, index) =>
    visibleStart.add({ days: index }),
  );
  const range = {
    visibleStart: visibleStart.toString(),
    visibleEnd: visibleEnd.toString(),
    upcomingStart: now.toString(),
    hideWatched,
  };
  const {
    data: schedule,
    isError,
    isFetched,
    isPending,
    isLoading,
    isPlaceholderData,
    isFetching: isFetchingSchedules,
    refetch: refetchSchedules,
  } = useQuery({
    queryKey: calendarEventsQueryKey(range),
    queryFn: ({ queryKey, signal }) => {
      const acceptSnapshots = queryClient.getQueryData(queryKey) === undefined;
      return api.getCalendarEvents(
        range,
        (cached) => {
          if (acceptSnapshots && !signal.aborted) queryClient.setQueryData(queryKey, cached);
        },
        signal,
      );
    },
    placeholderData: (previous, previousQuery) =>
      previousQuery?.queryKey[3] === range.upcomingStart &&
      previousQuery.queryKey[4] === range.hideWatched &&
      previous
        ? { ...previous, days: [] }
        : undefined,
    staleTime: (query) =>
      (query.state.data?.missingCount ?? 0) > 0
        ? CALENDAR_PARTIAL_STALE_TIME_MS
        : CALENDAR_EVENTS_STALE_TIME_MS,
    enabled: isOnline,
  });
  const isScheduleError = queryNeedsRetry({ isError, isFetched, isPending });
  const isLoadingSchedules = (isLoading || isPlaceholderData) && !isScheduleError;
  const hasMissingSchedules = (schedule?.missingCount ?? 0) > 0;
  const upcomingEvents = (schedule?.upcoming ?? []).flatMap((event) => {
    const date = parseScheduleDay(event.releaseDate);
    return date ? [Object.assign({ date }, event)] : [];
  });
  const eventsByDay = new Map<string, CalendarEvent[]>();
  for (const day of schedule?.days ?? []) {
    const date = parseScheduleDay(day.date);
    if (date)
      eventsByDay.set(
        day.date,
        day.events.map((event) => Object.assign({ date }, event)),
      );
  }

  const airingTodayCount = eventsByDay.get(range.upcomingStart)?.length ?? 0;
  const monthKey = currentMonth.toPlainYearMonth().toString();
  const hasMonthReleases = schedule?.days.some(
    (day) => day.events.length > 0 && day.date.startsWith(monthKey),
  );
  useEffect(() => {
    if (!pendingTodayJump.current) return;
    pendingTodayJump.current = false;
    focusCalendarToday(calendarRef.current);
  }, [monthKey]);

  const prefetchEventDetails = (event: CalendarEvent) => {
    prefetchDetailsOnOpen(queryClient, {
      mediaId: event.mediaId,
      mediaType: event.mediaType,
    });
  };

  const setCurrentMonth = (month: Temporal.PlainDate) => {
    if (calendarRef.current?.contains(document.activeElement)) {
      calendarRef.current.focus({ preventScroll: true });
    }
    setSearchParams(
      (previous) => {
        const next = new URLSearchParams(previous);
        if (month.toPlainYearMonth().equals(now.toPlainYearMonth())) next.delete('month');
        else next.set('month', month.toPlainYearMonth().toString());
        return next;
      },
      { replace: true },
    );
  };
  const handlePrevMonth = () => setCurrentMonth(currentMonth.subtract({ months: 1 }));
  const handleNextMonth = () => setCurrentMonth(currentMonth.add({ months: 1 }));
  const currentYearMonth = currentMonth.toPlainYearMonth();
  const isCurrentMonthView = currentYearMonth.equals(now.toPlainYearMonth());
  const handleToday = () => {
    if (isCurrentMonthView) {
      focusCalendarToday(calendarRef.current);
    } else {
      pendingTodayJump.current = true;
      setCurrentMonth(now);
    }
  };

  // Dialogs, the mini player, and popovers own their navigation keys.
  const handleKeyDown = useEffectEvent((event: KeyboardEvent) => {
    if (event.defaultPrevented || event.isComposing) return;
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (isEditableTarget(event.target, '[role="dialog"], [data-mini-player]')) return;
    if (document.querySelector(OPEN_DIALOG_SELECTOR)) return;
    if (document.querySelector(RADIX_POPPER_CONTENT_SELECTOR)) return;
    if (!['ArrowLeft', 'ArrowRight', 't', 'T'].includes(event.key)) return;
    event.preventDefault();
    if (event.repeat) return;

    if (event.key === 'ArrowLeft') {
      handlePrevMonth();
    } else if (event.key === 'ArrowRight') {
      handleNextMonth();
    } else {
      handleToday();
    }
  });
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => handleKeyDown(event);
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  return (
    <div className={`mx-auto w-full max-w-7xl ${SIDEBAR_PAGE_COLUMN_INSETS} pt-8 pb-16 page-enter`}>
      <div className='flex flex-col md:flex-row items-start md:items-center justify-between mb-6 gap-4'>
        <div className='flex items-center gap-3'>
          <CalendarDays
            aria-hidden='true'
            className={cn(TITLE_ICON_CLASS, 'size-5.5')}
            strokeWidth={2}
          />
          <div>
            <h1 className='page-heading-sheen text-[24px] font-semibold leading-[1.15] tracking-[-0.03em]'>
              Calendar
            </h1>
            <p className='mt-1.5 text-[13px] text-zinc-400'>Releases from your library and lists</p>
          </div>
        </div>

        <div className='flex w-full md:w-auto items-center gap-2'>
          <Button
            variant='ghost'
            size='sm'
            aria-pressed={hideWatched}
            onClick={() => updatePreferences({ calendarHideWatched: !hideWatched })}
            title={hideWatched ? 'Show watched releases' : 'Hide watched releases'}
            className={cn(
              'h-9 shrink-0 gap-2 rounded-md border px-3 text-[13px] font-medium',
              hideWatched
                ? 'border-white/[0.2] bg-[#131317] text-white hover:border-white/[0.28] hover:bg-[#18181e]'
                : 'border-white/[0.09] bg-[#0c0c0f] text-zinc-300 hover:border-white/[0.17] hover:bg-[#141418] hover:text-white',
            )}
          >
            {hideWatched ? (
              <EyeOff aria-hidden='true' className='size-4 text-(--accent-nav)' />
            ) : (
              <Eye aria-hidden='true' className='size-4 text-zinc-400' />
            )}
            Hide watched
          </Button>
          <div
            role='group'
            aria-label='Calendar navigation'
            className='flex flex-1 md:flex-none items-center gap-0.5 rounded-md border border-white/[0.09] bg-[#0c0c0f] p-0.5'
          >
            <Button
              variant='ghost'
              size='icon'
              onClick={handlePrevMonth}
              aria-label='Previous month'
              aria-keyshortcuts='ArrowLeft'
              title='Previous month (←)'
              className='group/month h-8 w-8 shrink-0 rounded-[4px] text-zinc-400 hover:bg-white/[0.07] hover:text-white'
            >
              <ChevronLeft
                aria-hidden='true'
                className='size-4 transition-transform duration-150 motion-safe:group-hover/month:-translate-x-px motion-safe:group-focus-visible/month:-translate-x-px motion-reduce:transition-none'
              />
            </Button>
            <div
              className='px-2.5 font-medium text-[13.5px] flex-1 md:min-w-[146px] text-center text-zinc-100 tabular-nums'
              aria-live='polite'
            >
              {MONTH_YEAR_FORMATTER.format(currentMonth)}
            </div>
            <Button
              variant='ghost'
              size='icon'
              onClick={handleNextMonth}
              aria-label='Next month'
              aria-keyshortcuts='ArrowRight'
              title='Next month (→)'
              className='group/month h-8 w-8 shrink-0 rounded-[4px] text-zinc-400 hover:bg-white/[0.07] hover:text-white'
            >
              <ChevronRight
                aria-hidden='true'
                className='size-4 transition-transform duration-150 motion-safe:group-hover/month:translate-x-px motion-safe:group-focus-visible/month:translate-x-px motion-reduce:transition-none'
              />
            </Button>
            <span aria-hidden='true' className='mx-0.5 h-4 w-px bg-white/[0.08]' />
            <Button
              variant='ghost'
              size='sm'
              aria-label='Jump to today'
              aria-keyshortcuts='T'
              onClick={handleToday}
              title='Jump to today (T)'
              className={cn(
                'text-[12.5px] font-medium rounded-[4px] h-8 px-2.5',
                isCurrentMonthView
                  ? 'text-(--accent-nav) hover:bg-white/[0.06] hover:text-(--accent-nav)'
                  : 'text-zinc-400 hover:text-white hover:bg-white/[0.07]',
              )}
            >
              Today
            </Button>
          </div>
        </div>
      </div>

      {!isOnline && (
        <div role='status' className={cn(PAGE_NOTICE_CLASS, 'mb-4')}>
          <WifiOff aria-hidden='true' className='h-4 w-4 shrink-0 text-zinc-500' />
          {schedule
            ? "You're offline. Showing saved release schedules until you reconnect."
            : "You're offline. Connect to load release schedules for this month."}
        </div>
      )}

      {isOnline && (isScheduleError || (hasMissingSchedules && !isFetchingSchedules)) ? (
        <RetryBanner
          className='mb-4'
          title="Couldn't load all release schedules"
          message='Releases may be missing — try again.'
          onRetry={() => void refetchSchedules()}
          isRetrying={isFetchingSchedules}
        />
      ) : (
        schedule?.trackedCount === 0 && (
          <PageCard className='mb-5 flex flex-col items-center px-6 py-8 text-center'>
            <CalendarDays aria-hidden='true' className='mb-3 h-6 w-6 text-zinc-400' />
            <h2 className='text-[15px] font-semibold text-white'>Your schedule is empty</h2>
            <p className='mt-1 max-w-sm text-[13px] leading-relaxed text-zinc-500'>
              Add titles to your library or a list to track their release dates.
            </p>
            <Button asChild size='sm' className='mt-4 h-9 rounded-md px-3 text-[12px]'>
              <Link to='/search?type=series'>Find shows</Link>
            </Button>
          </PageCard>
        )
      )}

      {(schedule?.trackedCount !== 0 || isScheduleError) && (
        <PageSection className='mb-5'>
          <PageSectionHeader
            icon={CalendarClock}
            title='Upcoming'
            description='Next 14 days · up to 8 releases'
            action={
              <div className='flex items-center gap-3 pt-1'>
                {isFetchingSchedules && schedule && (
                  <span role='status' className='text-[11px] text-(--accent-nav)'>
                    Updating…
                  </span>
                )}
                {airingTodayCount > 0 && (
                  <button
                    type='button'
                    onClick={handleToday}
                    title='Jump to today'
                    className='rounded-md px-2 py-1 text-[12px] font-medium text-(--accent-nav) transition-colors duration-150 hover:bg-(--accent-nav)/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--accent-nav)/40 motion-reduce:transition-none'
                  >
                    {airingTodayCount} today
                  </button>
                )}
              </div>
            }
          />
          <PageCard className='p-2 sm:p-3'>
            {isLoadingSchedules && !schedule ? (
              <>
                <span role='status' className='sr-only'>
                  Loading upcoming releases
                </span>
                <div aria-hidden='true' className='grid gap-1 sm:grid-cols-2 lg:grid-cols-4'>
                  {[0, 1, 2, 3].map((key) => (
                    <div key={key} className='flex min-w-0 items-center gap-2.5 p-2'>
                      <Skeleton className='h-[54px] w-9 shrink-0 animate-none rounded-sm bg-white/[0.06]' />
                      <div className='min-w-0 flex-1 space-y-2'>
                        <Skeleton className='h-3.5 w-3/4 animate-none bg-white/[0.06]' />
                        <Skeleton className='h-3 w-1/2 animate-none bg-white/[0.06]' />
                      </div>
                    </div>
                  ))}
                </div>
              </>
            ) : upcomingEvents.length === 0 ? (
              <div className='flex items-center gap-2 text-[13px] text-zinc-500 py-3' role='status'>
                {!isOnline && !schedule
                  ? 'Upcoming releases will appear when you reconnect.'
                  : isFetchingSchedules
                    ? 'Loading release schedules…'
                    : isScheduleError || hasMissingSchedules
                      ? 'Release data is incomplete or unavailable.'
                      : 'No upcoming releases in the next two weeks.'}
              </div>
            ) : (
              <div className='grid gap-1 sm:grid-cols-2 lg:grid-cols-4'>
                {upcomingEvents.map((event, index) => (
                  <Fragment key={calendarEventKey(event)}>
                    {(index === 0 || !event.date.equals(upcomingEvents[index - 1]!.date)) && (
                      <h3
                        className={cn(
                          'col-span-full px-2 pb-1 pt-2 text-[11px] font-medium',
                          event.date.equals(now) ? 'text-(--accent-nav)' : 'text-zinc-400',
                        )}
                      >
                        <time dateTime={event.date.toString()}>
                          {formatEventDayLabel(event.date, now)}
                        </time>
                      </h3>
                    )}
                    <UpcomingEventCard
                      event={event}
                      from={from}
                      onPrefetch={prefetchEventDetails}
                      hideSpoilers={hideSpoilers}
                    />
                  </Fragment>
                ))}
              </div>
            )}
          </PageCard>
        </PageSection>
      )}

      {schedule &&
        schedule.trackedCount > 0 &&
        isOnline &&
        !isFetchingSchedules &&
        !isScheduleError &&
        !isPlaceholderData &&
        !hasMissingSchedules &&
        !hasMonthReleases && (
          <div
            role='status'
            className='mb-3 flex items-center justify-between gap-3 text-[13px] text-zinc-400'
          >
            <p>
              No {hideWatched ? 'unwatched ' : ''}releases in{' '}
              {MONTH_YEAR_FORMATTER.format(currentMonth)}
            </p>
            <Button
              variant='ghost'
              size='sm'
              onClick={handleToday}
              className='h-8 rounded-md px-3 text-[12px]'
            >
              Today
            </Button>
          </div>
        )}

      {(schedule?.trackedCount !== 0 || isScheduleError) && (
        <>
          {isLoadingSchedules && (
            <span role='status' className='sr-only'>
              Loading releases for {MONTH_YEAR_FORMATTER.format(currentMonth)}
            </span>
          )}
          {/* eslint-disable jsx-a11y/no-noninteractive-element-interactions, jsx-a11y/no-noninteractive-tabindex -- Keyboard scrolling needs a focusable region. */}
          <PageCard>
            <p className='border-b border-white/[0.06] px-4 py-2 text-xs text-zinc-400 md:hidden'>
              Scroll horizontally to see the full week.
            </p>
            <div
              ref={calendarRef}
              role='region'
              aria-label={`${MONTH_YEAR_FORMATTER.format(currentMonth)} releases`}
              aria-busy={isFetchingSchedules}
              tabIndex={0}
              onKeyDown={(event) => {
                if (
                  event.target === event.currentTarget &&
                  (event.key === 'ArrowLeft' || event.key === 'ArrowRight')
                ) {
                  event.stopPropagation();
                }
              }}
              className='overflow-x-auto focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-(--accent-nav)/40'
            >
              <div className='min-w-[640px]'>
                <div className='grid grid-cols-7 border-b border-white/[0.05] bg-white/[0.02]'>
                  {WEEKDAY_LABELS.map((day, dayIndex) => (
                    <div
                      key={day}
                      className={cn(
                        'py-3 text-center text-[12px] font-semibold uppercase tracking-[0.08em]',
                        isCurrentMonthView && dayIndex === now.dayOfWeek % 7
                          ? 'text-[var(--accent-nav)]'
                          : 'text-zinc-400',
                      )}
                    >
                      {day}
                    </div>
                  ))}
                </div>

                <div className='grid grid-cols-7 auto-rows-fr'>
                  {days.map((day, dayIdx) => {
                    const dayKey = day.toString();
                    return (
                      <CalendarDayCell
                        key={dayKey}
                        day={day}
                        dayEvents={eventsByDay.get(dayKey) ?? EMPTY_DAY_EVENTS}
                        isToday={day.equals(now)}
                        isCurrentMonth={day.toPlainYearMonth().equals(currentYearMonth)}
                        isLastColumn={dayIdx % 7 === 6}
                        isLoading={isLoadingSchedules}
                        isComplete={
                          !!schedule &&
                          !isPlaceholderData &&
                          !isScheduleError &&
                          !hasMissingSchedules &&
                          !isFetchingSchedules
                        }
                        from={from}
                        onPrefetch={prefetchEventDetails}
                        hideSpoilers={hideSpoilers}
                      />
                    );
                  })}
                </div>
              </div>
            </div>
          </PageCard>
          {/* eslint-enable jsx-a11y/no-noninteractive-element-interactions, jsx-a11y/no-noninteractive-tabindex */}
        </>
      )}
      <ScrollToTop />
    </div>
  );
}

function UpcomingEventCard({
  event,
  from,
  onPrefetch,
  hideSpoilers,
}: {
  event: CalendarEvent;
  from: string;
  onPrefetch: (event: CalendarEvent) => void;
  hideSpoilers: boolean;
}) {
  return (
    <Link
      {...calendarEventLinkProps(event, from, onPrefetch, hideSpoilers)}
      className={cn(
        'group min-w-0 rounded-md p-2 transition-colors duration-150 hover:bg-white/[0.04] focus-visible:bg-white/[0.04] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--accent-nav)/40',
        event.watched && WATCHED_EVENT_CLASS,
      )}
    >
      <div className='flex items-center gap-2.5'>
        <PosterThumb
          poster={event.poster}
          showFallback={false}
          className='w-9 h-[54px] rounded-sm bg-black/30 ring-0'
        />
        <div className='min-w-0 flex-1'>
          <div className='line-clamp-2 text-sm font-semibold leading-5 text-zinc-100'>
            {event.seriesTitle}
          </div>
          <div className='mt-1 flex items-center gap-1 text-xs text-zinc-400'>
            {event.watched && <WatchedMark />}
            <span className='truncate'>
              {event.type === 'episode'
                ? formatEpisodeHeading(
                    event.season,
                    event.episode,
                    visibleEpisodeTitle(event, hideSpoilers),
                  )
                : 'Movie'}
            </span>
          </div>
        </div>
      </div>
    </Link>
  );
}

function CalendarDayCell({
  day,
  dayEvents,
  isToday,
  isCurrentMonth,
  isLastColumn,
  isLoading,
  isComplete,
  from,
  onPrefetch,
  hideSpoilers,
}: {
  day: Temporal.PlainDate;
  dayEvents: CalendarEvent[];
  isToday: boolean;
  isCurrentMonth: boolean;
  isLastColumn: boolean;
  isLoading: boolean;
  isComplete: boolean;
  from: string;
  onPrefetch: (event: CalendarEvent) => void;
  hideSpoilers: boolean;
}) {
  const dayLabel = FULL_DATE_FORMATTER.format(day);
  const visibleDayEvents = dayEvents.slice(0, MAX_VISIBLE_DAY_EVENTS);
  const hiddenCount = dayEvents.length - visibleDayEvents.length;
  const daySummary = isLoading
    ? 'Loading releases'
    : dayEvents.length > 0
      ? pluralize(dayEvents.length, 'release')
      : isComplete
        ? 'No releases'
        : '';

  return (
    <div
      role='group'
      aria-label={`${dayLabel}${daySummary ? ` — ${daySummary}` : ''}`}
      data-calendar-today={isToday ? '' : undefined}
      tabIndex={isToday ? -1 : undefined}
      className={cn(
        'min-w-0 min-h-[132px] p-1.5 sm:p-2 border-b border-r border-white/[0.05] relative group transition-colors duration-150 hover:bg-white/[0.025] focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-(--accent-nav)/50 motion-reduce:transition-none',
        isToday && 'bg-white/[0.035] shadow-[inset_0_0_0_1px_rgb(255_255_255/0.12)]',
        !isCurrentMonth && 'bg-black/20',
        isLastColumn && 'border-r-0',
      )}
    >
      <div className='mb-2 flex h-7 items-center justify-between gap-1'>
        <time
          dateTime={day.toString()}
          aria-label={dayLabel}
          aria-current={isToday ? 'date' : undefined}
          className={cn(
            'text-[12px] font-medium tabular-nums w-7 h-7 flex shrink-0 items-center justify-center rounded-full',
            isToday
              ? 'bg-(--accent-nav) text-(--on-accent-nav) font-semibold'
              : isCurrentMonth
                ? 'text-zinc-300 group-hover:text-zinc-100'
                : 'text-zinc-500',
          )}
        >
          {day.day}
        </time>
        {isToday ? (
          <span aria-hidden='true' className='truncate text-[11px] font-medium text-(--accent-nav)'>
            Today
          </span>
        ) : dayEvents.length > 0 ? (
          <span aria-hidden='true' className='px-1 text-[11px] tabular-nums text-zinc-400'>
            {dayEvents.length}
          </span>
        ) : null}
      </div>

      <div className='space-y-1'>
        {isLoading && isCurrentMonth && (
          <div aria-hidden='true' className='space-y-1 px-1.5'>
            <div className='flex h-10 flex-col justify-center gap-1.5'>
              <div className='h-2.5 w-4/5 rounded-sm bg-white/[0.06]' />
              <div className='h-2 w-1/2 rounded-sm bg-white/[0.04]' />
            </div>
            <div className='h-2.5 w-3/5 rounded-sm bg-white/[0.04]' />
          </div>
        )}
        {isToday && isComplete && dayEvents.length === 0 && (
          <p className='px-1.5 py-2 text-[11px] leading-relaxed text-zinc-500'>No releases today</p>
        )}
        {visibleDayEvents.map((event) => {
          const episodeLabel = formatSeasonEpisode(event.season, event.episode);
          return (
            <HoverCard key={calendarEventKey(event)} openDelay={150} closeDelay={120}>
              <HoverCardTrigger asChild>
                <Link
                  {...calendarEventLinkProps(event, from, onPrefetch, hideSpoilers)}
                  title={undefined}
                  className={cn(
                    'min-h-11 w-full min-w-0 text-left hover:bg-white/[0.07] rounded-md border border-white/[0.06] bg-white/[0.03] px-2 py-1.5 transition-colors duration-150 flex items-center gap-2 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/30',
                    isToday && 'bg-white/[0.05]',
                    event.watched && WATCHED_EVENT_CLASS,
                  )}
                >
                  {event.poster && (
                    <PosterThumb
                      poster={event.poster}
                      showFallback={false}
                      className='hidden xl:flex w-5 h-7 bg-zinc-900 rounded-sm ring-0'
                      imageClassName='opacity-70'
                    />
                  )}
                  <span className='min-w-0 flex-1'>
                    <span className='block line-clamp-2 text-[12px] leading-4 text-zinc-100 font-medium'>
                      {event.seriesTitle}
                    </span>
                    <span className='flex items-center gap-1 text-[11px] tabular-nums text-zinc-400'>
                      {event.watched && <WatchedMark />}
                      <span className='truncate'>
                        {event.type === 'episode' ? episodeLabel || 'Episode' : 'Movie'}
                      </span>
                    </span>
                  </span>
                </Link>
              </HoverCardTrigger>
              <HoverCardContent
                className={cn(CALENDAR_POPOVER_CLASS, 'p-0')}
                align='start'
                sideOffset={6}
              >
                <div className='flex gap-2.5 p-2.5'>
                  <PosterThumb
                    poster={event.poster}
                    title={`${event.seriesTitle} poster`}
                    showFallback={false}
                    className='w-16 h-auto aspect-2/3 bg-black/30 ring-0'
                  />
                  <div className='flex-1 min-w-0'>
                    <h4 className='font-semibold text-[13px] leading-tight mb-1'>
                      {event.seriesTitle}
                    </h4>
                    {event.type === 'episode' ? (
                      <>
                        <p className='text-[11px] text-zinc-400 font-medium mb-0.5'>
                          {episodeLabel}
                        </p>
                        <p className='text-[11px] text-zinc-500 line-clamp-2 mb-1.5'>
                          {visibleEpisodeTitle(event, hideSpoilers) ??
                            'Title hidden to prevent spoilers.'}
                        </p>
                      </>
                    ) : (
                      <p className='text-[11px] text-zinc-400 font-medium mb-1.5'>Movie</p>
                    )}
                    <p className='text-[10px] text-zinc-500'>
                      {WEEKDAY_DATE_FORMATTER.format(event.date)}
                      {isToday && (
                        <span className='text-[var(--accent-nav)] font-semibold'> · Today</span>
                      )}
                      {event.watched && <span className='text-zinc-400'> · Watched</span>}
                    </p>
                  </div>
                </div>
              </HoverCardContent>
            </HoverCard>
          );
        })}

        {hiddenCount > 0 && (
          <Popover>
            <PopoverTrigger asChild>
              <button
                type='button'
                aria-label={`${hiddenCount} more releases on ${dayLabel}`}
                className='min-h-8 w-full text-left text-[11px] font-medium text-zinc-400 hover:text-zinc-200 px-1.5 py-1 rounded-md hover:bg-white/[0.05] transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/30'
              >
                +{hiddenCount} more
              </button>
            </PopoverTrigger>
            <PopoverContent
              className={cn(
                CALENDAR_POPOVER_CLASS,
                'flex max-h-(--radix-popover-content-available-height) flex-col overflow-hidden p-1.5',
              )}
              align='start'
              aria-label={`Releases on ${dayLabel}`}
            >
              <p className='shrink-0 px-2 pt-1 pb-1.5 text-[11px] font-semibold text-zinc-400'>
                {WEEKDAY_DATE_FORMATTER.format(day)}
              </p>
              <div className='min-h-0 max-h-72 overflow-y-auto overscroll-contain space-y-0.5 p-0.5'>
                {dayEvents.map((event) => (
                  <Link
                    key={calendarEventKey(event)}
                    {...calendarEventLinkProps(event, from, onPrefetch, hideSpoilers)}
                    className={cn(
                      'flex min-h-10 items-center gap-2 rounded-md px-2 py-1.5 hover:bg-white/[0.06] transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/30',
                      event.watched && WATCHED_EVENT_CLASS,
                    )}
                  >
                    {event.poster && (
                      <PosterThumb
                        poster={event.poster}
                        showFallback={false}
                        className='w-5 h-7 bg-zinc-900 rounded-[3px] ring-0'
                        imageClassName='opacity-70'
                      />
                    )}
                    <span className='min-w-0 flex-1 truncate text-[12px] text-zinc-200'>
                      {event.seriesTitle}
                    </span>
                    {event.watched && <WatchedMark />}
                    <span className='shrink-0 text-[11px] text-zinc-400 tabular-nums'>
                      {event.type === 'episode'
                        ? formatSeasonEpisode(event.season, event.episode)
                        : 'Movie'}
                    </span>
                  </Link>
                ))}
              </div>
            </PopoverContent>
          </Popover>
        )}
      </div>
    </div>
  );
}
