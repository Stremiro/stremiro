import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { BootstrapSnapshot } from '@/lib/api';
import { canRestoreStartupRoute, warmRouteChunk } from '@/lib/route-chunks';

async function waitForTrayStartup() {
  if (!isTauri() || !(await invoke<boolean>('is_start_hidden'))) return;
  const { promise: revealed, resolve: reveal } = Promise.withResolvers<void>();
  // Subscribe before checking in case the tray reveals the window during startup.
  const unlisten = await listen('app://startup-revealed', () => reveal());
  try {
    if (await invoke<boolean>('is_start_hidden')) await revealed;
  } finally {
    unlisten();
  }
}

// Keep the app bundle unloaded when Windows launches directly into the tray.
void waitForTrayStartup()
  .catch(() => undefined)
  .then(async () => {
    const snapshot = isTauri() ? invoke<BootstrapSnapshot>('get_bootstrap_snapshot') : undefined;
    const { pathname } = window.location;
    if (snapshot && canRestoreStartupRoute()) {
      // Start the chosen page's chunk while the main bundle is still loading.
      const warmStartup = (data?: BootstrapSnapshot) => {
        if (canRestoreStartupRoute()) warmRouteChunk(data?.startupRoute ?? pathname);
      };
      void snapshot.then(warmStartup, () => warmStartup());
    } else {
      void snapshot?.catch(() => undefined);
      warmRouteChunk(pathname);
    }
    const { startApp } = await import('./main');
    startApp(snapshot);
  })
  .catch(() => {
    const reload = document.querySelector<HTMLButtonElement>('#startup-reload');
    if (reload) {
      reload.hidden = false;
      // Packaged assets only serve the root document.
      reload.addEventListener('click', () => window.location.assign('/'), { once: true });
    }
    if (isTauri()) void invoke('frontend_first_frame_ready').catch(() => undefined);
  });
