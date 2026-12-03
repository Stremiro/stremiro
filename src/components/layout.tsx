import { Component, type ReactNode } from 'react';
import { Outlet, useLocation } from 'react-router';
import { Button } from '@/components/ui/button';
import { useBrowseHotkeys } from '@/hooks/use-browse-hotkeys';
import { navigateApp } from '@/lib/navigation';
import { DesktopTitlebar } from './desktop-titlebar';
import { Sidebar } from './sidebar';

// A route render crash must not unmount PlayerHost and the docked mini player —
// contain failure to the page; navigation resets the boundary via location key.
class RouteErrorBoundary extends Component<
  { resetKey: string; children: ReactNode; onRetry: () => void },
  { hasError: boolean; resetKey: string }
> {
  state = { hasError: false, resetKey: this.props.resetKey };

  static getDerivedStateFromError() {
    return { hasError: true };
  }

  static getDerivedStateFromProps(
    props: { resetKey: string },
    state: { hasError: boolean; resetKey: string },
  ) {
    if (props.resetKey === state.resetKey) return null;
    return { resetKey: props.resetKey, hasError: false };
  }

  componentDidCatch(error: unknown) {
    if (import.meta.env.DEV) console.error('[route] render error', error);
  }

  render() {
    if (this.state.hasError) {
      return (
        <div
          role='alert'
          className='flex min-h-[60vh] w-full flex-col items-center justify-center gap-4 px-6 text-center'
        >
          <div className='flex flex-col items-center gap-1.5'>
            <p className='text-lg font-semibold text-white'>This page couldn't be displayed.</p>
            <p className='text-sm text-white/50'>
              Playback and the rest of the app are unaffected.
            </p>
          </div>
          <div className='flex items-center gap-3'>
            <Button
              onClick={() => {
                this.props.onRetry();
                this.setState({ hasError: false });
              }}
            >
              Try again
            </Button>
            <Button variant='outline' onClick={() => navigateApp('/')}>
              Go home
            </Button>
          </div>
        </div>
      );
    }

    return this.props.children;
  }
}

function RouteOutlet({ onRetry }: { onRetry: () => void }) {
  const { key } = useLocation();
  return (
    <RouteErrorBoundary resetKey={key} onRetry={onRetry}>
      <Outlet />
    </RouteErrorBoundary>
  );
}

export function Layout({ onRouteRetry }: { onRouteRetry: () => void }) {
  // Browse-page keys: `/`/`Ctrl+K` to search, Esc/Backspace/Alt+← for back.
  // Player routes never mount Layout — its own hotkey map owns the keyboard.
  useBrowseHotkeys();

  return (
    <>
      <a
        href='#app-main'
        onClick={(event) => {
          event.preventDefault();
          document.getElementById('app-main')?.focus({ preventScroll: true });
        }}
        className='fixed left-16 top-10 z-90 -translate-y-32 rounded-lg bg-white px-4 py-2 text-sm font-medium text-black focus:translate-y-0 focus:outline-none focus:ring-2 focus:ring-(--accent-nav)'
      >
        Skip to content
      </a>
      <DesktopTitlebar historyControls className='vt-pin-titlebar' />
      {/* Single full-viewport backdrop layer: base surface + accent glow + dithering grain.
          --app-glow previews the intensity slider live without spawning extra compositor surfaces. */}
      <div
        aria-hidden='true'
        data-mini-mask
        className='app-shell-backdrop pointer-events-none fixed inset-0 z-0'
      />
      <div className='relative z-10 min-h-screen text-foreground font-sans antialiased'>
        <Sidebar className='vt-pin-sidebar fixed left-0 top-0 z-50 flex' />
        <div
          data-mini-mask
          className='relative flex min-h-screen min-w-0 flex-col pt-8 overflow-x-clip'
        >
          {/* Route pushes land keyboard focus here (see RouteScrollManager). */}
          <main id='app-main' tabIndex={-1} className='flex-1 focus:outline-none'>
            <div className='min-h-full'>
              <RouteOutlet onRetry={onRouteRetry} />
            </div>
          </main>
        </div>
      </div>
    </>
  );
}
