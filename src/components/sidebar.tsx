import { useQueryClient } from '@tanstack/react-query';
import {
  type ComponentType,
  type MouseEvent,
  type ReactNode,
  type SVGProps,
  useEffect,
  useRef,
} from 'react';
import { Link, useLocation } from 'react-router';
import { ProfileAvatar } from '@/components/profile-avatar';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { useAppUpdater } from '@/hooks/use-app-updater';
import { useProfileAvatar } from '@/hooks/use-local-profile';
import { useSlidingIndicator } from '@/hooks/use-sliding-indicator';
import { api } from '@/lib/api';
import { focusSearchInput } from '@/lib/dom';
import { currentPathWithSearch } from '@/lib/navigation';
import { warmRouteChunk } from '@/lib/route-chunks';
import { prefetchSearchCatalog } from '@/lib/search-catalog';
import { lastSearchFacets, lastSearchPath } from '@/lib/search-page-state';
import { cn, scrollBehavior } from '@/lib/utils';

type SidebarIconComponent = ComponentType<SVGProps<SVGSVGElement>>;

function HomeIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox='0 0 24 24' fill='currentColor' {...props}>
      <path d='M5 12 12 5l7 7v6a2 2 0 0 1-2 2h-3v-4a1 1 0 0 0-1-1h-2a1 1 0 0 0-1 1v4H7a2 2 0 0 1-2-2v-6Z' />
      <path
        d='M4 13 12 5l8 8'
        fill='none'
        stroke='currentColor'
        strokeWidth='2.5'
        strokeLinecap='round'
        strokeLinejoin='round'
      />
    </svg>
  );
}

function SearchIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg
      viewBox='0 0 24 24'
      fill='none'
      stroke='currentColor'
      strokeLinecap='round'
      strokeLinejoin='round'
      {...props}
    >
      <circle cx='10.5' cy='10.5' r='6.25' strokeWidth='2.5' />
      <path d='m15.25 15.25 4.5 4.5' strokeWidth='2.75' />
    </svg>
  );
}

function CalendarIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox='0 0 24 24' fill='currentColor' {...props}>
      <rect x='7' y='2.5' width='2.25' height='4' rx='1.125' />
      <rect x='14.75' y='2.5' width='2.25' height='4' rx='1.125' />
      <path d='M3 7.5A2.5 2.5 0 0 1 5.5 5h13A2.5 2.5 0 0 1 21 7.5V9.5H3V7.5Z' />
      <path
        fillRule='evenodd'
        clipRule='evenodd'
        d='M3 11h18v7.5A2.5 2.5 0 0 1 18.5 21h-13A2.5 2.5 0 0 1 3 18.5V11Zm11 2.75a1 1 0 0 0-1 1v2.5a1 1 0 0 0 1 1h2.5a1 1 0 0 0 1-1v-2.5a1 1 0 0 0-1-1H14Z'
      />
    </svg>
  );
}

function SettingsIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox='0 0 24 24' fill='currentColor' {...props}>
      <path
        fillRule='evenodd'
        clipRule='evenodd'
        d='M9.9 3.81Q10.1 2.59 11.34 2.59L12.66 2.59Q13.9 2.59 14.1 3.81L14.12 3.94Q14.31 5.13 15.35 5.73L15.76 5.96Q16.79 6.56 17.92 6.14L18.05 6.09Q19.2 5.65 19.82 6.72L20.48 7.87Q21.1 8.94 20.14 9.72L20.04 9.81Q19.11 10.57 19.11 11.77L19.11 12.23Q19.11 13.43 20.04 14.19L20.14 14.28Q21.1 15.06 20.48 16.13L19.82 17.28Q19.2 18.35 18.05 17.91L17.92 17.86Q16.79 17.44 15.76 18.04L15.35 18.27Q14.31 18.87 14.12 20.06L14.1 20.19Q13.9 21.41 12.66 21.41L11.34 21.41Q10.1 21.41 9.9 20.19L9.88 20.06Q9.69 18.87 8.65 18.27L8.24 18.04Q7.21 17.44 6.08 17.86L5.95 17.91Q4.8 18.35 4.18 17.28L3.52 16.13Q2.9 15.06 3.86 14.28L3.96 14.19Q4.89 13.43 4.89 12.23L4.89 11.77Q4.89 10.57 3.96 9.81L3.86 9.72Q2.9 8.94 3.52 7.87L4.18 6.72Q4.8 5.65 5.95 6.09L6.08 6.14Q7.21 6.56 8.24 5.96L8.65 5.73Q9.69 5.13 9.88 3.94ZM12 8.75a3.25 3.25 0 1 0 0 6.5 3.25 3.25 0 0 0 0-6.5Z'
      />
    </svg>
  );
}

function ProfileIcon(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox='0 0 24 24' fill='currentColor' {...props}>
      <circle cx='12' cy='7.5' r='4' />
      <path d='M4 19.25C4 16 7.58 13.5 12 13.5s8 2.5 8 5.75c0 .97-.78 1.75-1.75 1.75H5.75C4.78 21 4 20.22 4 19.25Z' />
    </svg>
  );
}

interface SidebarProps {
  className?: string;
}

interface SidebarNavItem {
  href: string;
  icon: SidebarIconComponent;
  label: string;
  /** Defaults to an exact pathname match on `href`. */
  matches?: (pathname: string) => boolean;
  /** Quick-switch key from `use-browse-hotkeys` (Alt+1–5 follow QUICK_SECTION_PATHS order). */
  shortcut: string;
}

const SETTINGS_HREF = '/settings';
const PROFILE_HREF = '/profile';
const SEARCH_HREF = '/search';
const NAV_ACTIVE_SURFACE_CLASS =
  'bg-linear-to-r from-[rgb(var(--accent-nav-rgb)/0.16)] via-[rgb(var(--accent-nav-rgb)/0.05)] to-transparent';

const PRIMARY_NAV_ITEMS: SidebarNavItem[] = [
  { icon: HomeIcon, label: 'Home', href: '/', shortcut: 'Alt+1' },
  { icon: SearchIcon, label: 'Search', href: SEARCH_HREF, shortcut: 'Alt+2' },
  { icon: CalendarIcon, label: 'Calendar', href: '/calendar', shortcut: 'Alt+3' },
];

const SECONDARY_NAV_ITEMS: SidebarNavItem[] = [
  { icon: SettingsIcon, label: 'Settings', href: SETTINGS_HREF, shortcut: 'Alt+5' },
  {
    icon: ProfileIcon,
    label: 'Profile',
    href: PROFILE_HREF,
    matches: (pathname) => pathname === PROFILE_HREF || pathname === '/library',
    shortcut: 'Alt+4',
  },
];

function isNavItemActive(item: SidebarNavItem, pathname: string) {
  const normalizedPathname = pathname.replace(/\/+$/, '') || '/';
  return item.matches?.(normalizedPathname) ?? normalizedPathname === item.href;
}

function useNavIndicator(items: SidebarNavItem[], pathname: string) {
  const navRef = useRef<HTMLElement>(null);
  const itemRefs = useRef(new Map<string, HTMLDivElement>());
  const activeHref = items.find((item) => isNavItemActive(item, pathname))?.href;
  const indicator = useSlidingIndicator(activeHref, navRef, itemRefs);

  return { navRef, itemRefs, activeHref, indicator };
}

function SidebarNavIndicator({
  indicator,
  activeHref,
}: Omit<ReturnType<typeof useNavIndicator>, 'navRef'>) {
  if (!indicator) return null;
  return (
    <span
      aria-hidden='true'
      className={cn(
        'nav-sliding-pill pointer-events-none absolute left-0 top-0 rounded-md',
        NAV_ACTIVE_SURFACE_CLASS,
      )}
      style={{
        width: indicator.width,
        height: indicator.height,
        transform: `translate3d(${indicator.left}px, ${indicator.top}px, 0)`,
        opacity: activeHref ? 1 : 0,
      }}
    />
  );
}

// One rendering for browse and player — the player mounts its own copy, so any
// visual difference reads as the rail jumping when playback opens.
export function Sidebar({ className }: SidebarProps) {
  const { pathname } = useLocation();
  const queryClient = useQueryClient();
  const { isUpdateAvailable, pendingUpdate } = useAppUpdater();
  const identity = useProfileAvatar();
  const updateTooltip = pendingUpdate?.version
    ? `Update v${pendingUpdate.version} available`
    : 'Update available';
  const { navRef: primaryNavRef, ...primaryNav } = useNavIndicator(PRIMARY_NAV_ITEMS, pathname);
  const { navRef: secondaryNavRef, ...secondaryNav } = useNavIndicator(
    SECONDARY_NAV_ITEMS,
    pathname,
  );
  // Discover is the usual second stop: warm its chunk once launch work goes idle.
  useEffect(() => {
    if (!('requestIdleCallback' in window)) return;
    const handle = window.requestIdleCallback(() => warmRouteChunk(SEARCH_HREF), {
      timeout: 5_000,
    });
    return () => window.cancelIdleCallback(handle);
  }, []);

  const renderItem = (
    item: SidebarNavItem,
    group: Omit<ReturnType<typeof useNavIndicator>, 'navRef'>,
  ) => {
    const showUpdate = item.href === SETTINGS_HREF && isUpdateAvailable;
    const avatar = item.href === PROFILE_HREF ? identity?.avatar : undefined;
    const isActive = group.activeHref === item.href;
    const isSearch = item.href === SEARCH_HREF;
    const to = isSearch ? lastSearchPath() : showUpdate ? '/settings?section=updates' : item.href;
    return (
      <SidebarNavButton
        key={item.href}
        item={item}
        to={to}
        isActive={isActive}
        sharedIndicator={group.indicator !== null}
        itemRef={(node) => {
          if (node) group.itemRefs.current.set(item.href, node);
          else group.itemRefs.current.delete(item.href);
        }}
        updateAvailable={showUpdate}
        tooltip={
          showUpdate
            ? updateTooltip
            : item.href === PROFILE_HREF && identity?.username && identity.username !== 'Guest User'
              ? identity.username
              : undefined
        }
        onIntent={() => {
          if (item.href !== '/') warmRouteChunk(to);
          if (item.href === SETTINGS_HREF && !showUpdate) {
            void queryClient.prefetchQuery(api.launchAtLoginQueryOptions());
          }
          if (isSearch && navigator.onLine) {
            void prefetchSearchCatalog(queryClient, lastSearchFacets());
          }
        }}
        onClick={
          // Already there: Search re-focuses its box; other pages scroll to top. Anything with
          // filters or sections in the URL still navigates, which resets them.
          isActive
            ? (event) => {
                if (isSearch) {
                  event.preventDefault();
                  focusSearchInput();
                } else if (currentPathWithSearch() === to) {
                  event.preventDefault();
                  const settingsScroll =
                    document.querySelector<HTMLElement>('[data-settings-scroll]');
                  const scroller = settingsScroll?.scrollTop ? settingsScroll : window;
                  scroller.scrollTo({ top: 0, behavior: scrollBehavior() });
                }
              }
            : undefined
        }
        icon={
          avatar && identity ? (
            <ProfileAvatar
              name={identity.username}
              avatar={avatar}
              className={cn(
                'h-[28px] w-[28px] ring-1 transition-shadow duration-150 motion-reduce:transition-none',
                isActive ? 'ring-(--accent-nav)/70' : 'ring-white/15',
              )}
              fallbackClassName='bg-zinc-800 text-[11px] font-bold'
            />
          ) : undefined
        }
      />
    );
  };

  return (
    <TooltipProvider delayDuration={200} skipDelayDuration={300}>
      <div
        className={cn(
          'w-[60px] h-screen shrink-0 cursor-auto flex flex-col items-center pt-8 pb-4 z-50 pointer-events-none',
          className,
        )}
      >
        <div className='w-full px-2 pb-5 pointer-events-auto'>
          <div className='flex h-11 w-full items-center justify-center'>
            <img
              src='/stremiro.png'
              alt='Stremiro'
              loading='eager'
              decoding='async'
              draggable={false}
              className='h-7 w-7'
            />
          </div>
        </div>

        <nav
          ref={primaryNavRef}
          aria-label='Primary'
          className='relative isolate flex-1 flex flex-col gap-2.5 w-full px-2 pointer-events-auto'
        >
          <SidebarNavIndicator {...primaryNav} />
          {PRIMARY_NAV_ITEMS.map((item) => renderItem(item, primaryNav))}
        </nav>

        <nav
          ref={secondaryNavRef}
          aria-label='Secondary'
          className='relative isolate flex flex-col gap-2.5 mt-auto w-full px-2 pointer-events-auto'
        >
          <SidebarNavIndicator {...secondaryNav} />
          {SECONDARY_NAV_ITEMS.map((item) => renderItem(item, secondaryNav))}
        </nav>
      </div>
    </TooltipProvider>
  );
}

const NAV_DOT_CLASS =
  'absolute right-2 top-2 h-1.5 w-1.5 rounded-full bg-[color-mix(in_srgb,var(--accent-nav)_72%,white)] shadow-[0_0_8px_color-mix(in_srgb,var(--accent-nav)_65%,white)] ring-2 ring-black';

interface SidebarNavButtonProps {
  icon?: ReactNode;
  isActive: boolean;
  item: SidebarNavItem;
  itemRef?: (node: HTMLDivElement | null) => void;
  onClick?: (event: MouseEvent) => void;
  onIntent: () => void;
  sharedIndicator?: boolean;
  to: string;
  tooltip?: string;
  updateAvailable?: boolean;
}

function SidebarNavButton({
  icon,
  isActive,
  item,
  itemRef,
  onClick,
  onIntent,
  sharedIndicator,
  to,
  tooltip,
  updateAvailable,
}: SidebarNavButtonProps) {
  return (
    <div ref={itemRef} className='relative flex w-full justify-center'>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            asChild
            variant='ghost'
            size='icon'
            className={cn(
              'nav-switch-item group/nav relative h-11 w-full overflow-hidden rounded-md hover:bg-transparent [&_svg]:size-[26px] [&_svg]:transition-transform [&_svg]:duration-150 [&_svg]:ease-out active:[&_svg]:scale-[0.94] motion-reduce:active:[&_svg]:scale-100',
              isActive && 'text-(--accent-nav) hover:text-(--accent-nav)',
              isActive && !sharedIndicator && NAV_ACTIVE_SURFACE_CLASS,
              !isActive &&
                'sidebar-accent-hover text-zinc-400 hover:text-zinc-100 focus-visible:text-white',
            )}
          >
            <Link
              to={to}
              aria-label={item.label}
              aria-current={isActive ? 'page' : undefined}
              onPointerEnter={onIntent}
              onFocus={onIntent}
              onClick={onClick}
            >
              {icon ?? <item.icon aria-hidden='true' />}
              {updateAvailable && <span className={NAV_DOT_CLASS} />}
            </Link>
          </Button>
        </TooltipTrigger>
        <TooltipContent side='right'>
          <span className='flex items-center gap-2.5'>
            {tooltip ?? item.label}
            <kbd className='rounded border border-white/10 bg-white/[0.06] px-1.5 py-0.5 font-mono text-[11px] leading-none text-zinc-400'>
              {item.shortcut}
            </kbd>
          </span>
        </TooltipContent>
      </Tooltip>
    </div>
  );
}
