import { expect, mock, test } from 'bun:test';
import {
  captureWithClient,
  markupWithClient,
  queryClientFixture,
  restoreSpies,
  spyFixture,
} from './render-helpers';
import * as React from 'react';
import type { QueryClient } from '@tanstack/react-query';
import { toast } from 'sonner';
import { AccentControls } from '../src/components/accent-controls';
import { ConfirmDialog } from '../src/components/ui/dialog';
import { supportedLanguagesQueryOptions } from '../src/hooks/use-playback-language-preferences';
import { DEFAULT_PROFILE_PREFERENCES } from '../src/hooks/use-local-profile';
import * as localProfile from '../src/hooks/use-local-profile';
import * as appUiPreferences from '../src/hooks/use-app-ui-preferences';
import { api, DEFAULT_APP_UI_PREFERENCES } from '../src/lib/api';
import { claimOptimisticQueryWrite, runOptimisticQueryMutation } from '../src/lib/optimistic-query';
import {
  addonUrlInspectionQueryKey,
  APP_UI_PREFERENCES_QUERY_KEY,
  PLAYBACK_LANGUAGE_PREFERENCES_QUERY_KEY,
  PROFILE_PREFERENCES_QUERY_KEY,
} from '../src/lib/query-invalidation';
import { DataSection } from '../src/pages/settings/data';
import { PlaybackSettings } from '../src/pages/settings/playback';
import { AppearanceSettings } from '../src/pages/settings/appearance';
import { ShortcutsSection } from '../src/pages/settings/shortcuts';

type Element = React.ReactElement<Record<string, unknown> & { children?: React.ReactNode }>;

function findElement(tree: React.ReactNode, predicate: (element: Element) => boolean): Element {
  for (const child of React.Children.toArray(tree)) {
    if (!React.isValidElement(child)) continue;
    const element = child as Element;
    if (predicate(element)) return element;
    try {
      return findElement(element.props.children, predicate);
    } catch {
      // Continue with the next sibling.
    }
  }
  throw new Error('Missing settings control');
}

const spyOn = spyFixture();
const createClient = queryClientFixture();
test('addon inspection isolates drafts without putting manifest credentials in query keys', () => {
  const draft = { url: 'https://example.com/private-token/manifest.json' };
  const key = addonUrlInspectionQueryKey(draft, ['b', 'a']);
  expect(JSON.stringify(key)).not.toContain('private-token');
  expect(addonUrlInspectionQueryKey(draft, ['a', 'b'])).toEqual(key);
  expect(addonUrlInspectionQueryKey({ ...draft }, ['a', 'b'])).not.toEqual(key);
  expect(addonUrlInspectionQueryKey(draft, ['a', 'b'], 'a')).not.toEqual(key);
});

function testClient() {
  const client = createClient({
    defaultOptions: {
      queries: { retry: false, retryOnMount: false, gcTime: Infinity },
      mutations: { retry: false, gcTime: Infinity },
    },
  });
  client.setQueryData(APP_UI_PREFERENCES_QUERY_KEY, DEFAULT_APP_UI_PREFERENCES);
  client.setQueryData(api.dataStatsQueryOptions().queryKey, {
    history_count: 2,
    has_learned_playback_data: false,
    library_count: 2,
    lists_count: 1,
    watch_statuses_count: 2,
  });
  return client;
}

const captureComponent = <T,>(client: QueryClient, component: () => T) =>
  captureWithClient(client, component, '/settings');

// Keeps useState/useRef slots stable across repeated captures of `render`.
function statefulRender<T>(render: () => T): () => T {
  const states: unknown[] = [];
  const refs: { current: unknown }[] = [];
  let stateIndex = 0;
  let refIndex = 0;
  spyOn(React, 'useState').mockImplementation((initial) => {
    const index = stateIndex++;
    if (!(index in states)) states[index] = typeof initial === 'function' ? initial() : initial;
    return [
      states[index],
      (next: React.SetStateAction<unknown>) => {
        states[index] = typeof next === 'function' ? next(states[index]) : next;
      },
    ];
  });
  spyOn(React, 'useRef').mockImplementation((initial) => {
    const index = refIndex++;
    return (refs[index] ??= { current: initial });
  });
  return () => {
    stateIndex = 0;
    refIndex = 0;
    return render();
  };
}

test('A buffered preference edit owns the cache while its predecessor saves', async () => {
  const queryClient = testClient();
  const queryKey = ['buffered-preference-test'];
  const previous = Promise.withResolvers<number>();
  const mutate = mock(async (value: number) => (value === 1 ? previous.promise : value));
  const write = (value: number) =>
    runOptimisticQueryMutation({ mutate, queryClient, queryKey, variables: value });

  const first = write(1);
  claimOptimisticQueryWrite(queryKey);
  queryClient.setQueryData(queryKey, 2);
  previous.resolve(1);
  expect(await first).toBe(1);
  expect(queryClient.getQueryData(queryKey)).toBe(2);

  await Promise.all([write(2), write(3)]);
  expect(mutate.mock.calls).toEqual([[1], [2], [3]]);
  expect(queryClient.getQueryData(queryKey)).toBe(3);
});

test('An older preferences save leaves an optimistic shortcut edit alone', async () => {
  const client = testClient();
  const earlier = Promise.withResolvers<typeof DEFAULT_APP_UI_PREFERENCES>();
  const later = Promise.withResolvers<typeof DEFAULT_APP_UI_PREFERENCES>();
  spyOn(api, 'saveAppUiPreferences')
    .mockReturnValueOnce(earlier.promise)
    .mockReturnValueOnce(later.promise);
  const settings = captureComponent(client, appUiPreferences.useAppUiPreferences);
  const effectiveBeforeEdit = client.getQueryData<typeof DEFAULT_APP_UI_PREFERENCES>(
    APP_UI_PREFERENCES_QUERY_KEY,
  )?.effectivePlayerKeybindings;
  const saved = (key: string) => ({
    ...DEFAULT_APP_UI_PREFERENCES,
    playerKeybindings: { toggleMute: [key] },
    effectivePlayerKeybindings: {
      ...effectiveBeforeEdit,
      toggleMute: [key],
    },
  });
  const first = settings.savePreferences({ playerKeybindings: { toggleMute: ['x'] } });
  const second = settings.savePreferences({ playerKeybindings: { toggleMute: ['y'] } });

  earlier.resolve(saved('x'));
  await first;
  const current = client.getQueryData<typeof DEFAULT_APP_UI_PREFERENCES>(
    APP_UI_PREFERENCES_QUERY_KEY,
  );
  expect(current?.playerKeybindings).toEqual({ toggleMute: ['y'] });
  expect(current?.effectivePlayerKeybindings).toEqual(effectiveBeforeEdit);

  later.resolve(saved('y'));
  await second;
  expect(client.getQueryData(APP_UI_PREFERENCES_QUERY_KEY)).toEqual(saved('y'));
});

test.each(['unchanged', 'saved', 'pending', 'failed'] as const)(
  'Shortcut reset Undo never overwrites a later edit (%s)',
  async (edit) => {
    const client = testClient();
    const previous = { togglePlay: ['p'] };
    let preferences = { ...DEFAULT_APP_UI_PREFERENCES, playerKeybindings: previous };
    const base = captureComponent(client, appUiPreferences.useAppUiPreferences);
    const writes: Record<string, string[]>[] = [];
    const resetNotice = Promise.withResolvers<() => void>();
    const binding = Promise.withResolvers<Record<string, string[]>>();
    const save = mock(async (patch: { playerKeybindings?: Record<string, string[]> }) => {
      const next = patch.playerKeybindings!;
      writes.push(next);
      preferences = { ...preferences, playerKeybindings: next };
    });
    spyOn(appUiPreferences, 'useAppUiPreferences').mockImplementation(() => ({
      ...base,
      preferences,
      savePreferences: save,
    }));
    spyOn(api, 'bindPlayerKeybinding').mockImplementation(() => binding.promise);
    spyOn(toast, 'success').mockImplementation((_message, data) => {
      if (data?.action && typeof data.action !== 'function' && 'onClick' in data.action) {
        const action = data.action;
        resetNotice.resolve(() => action.onClick({}));
      }
      return 'shortcut-notice';
    });
    const render = statefulRender(() => captureComponent(client, ShortcutsSection));
    const row = () => findElement(render(), (node) => node.props.action === 'toggleMute');
    const header = findElement(render(), (node) => node.props.title === 'Player shortcuts');
    ((header.props.action as Element).props.onClick as () => void)();
    const undo = await resetNotice.promise;
    if (edit !== 'unchanged') {
      (row().props.onStartCapture as (capture: { action: string; slot: number }) => void)({
        action: 'toggleMute',
        slot: 0,
      });
      (row().props.onCaptureKey as (event: unknown) => void)({
        key: 'x',
        nativeEvent: { isComposing: false },
        preventDefault() {},
        stopPropagation() {},
      });
      if (edit === 'saved') {
        binding.resolve({ toggleMute: ['x'] });
        await binding.promise;
        await Promise.resolve();
        await Promise.resolve();
      } else if (edit === 'failed') {
        binding.reject(new Error('Binding rejected'));
        await binding.promise.catch(() => undefined);
      }
    }
    undo();
    undo();
    if (edit === 'pending') {
      binding.resolve({ toggleMute: ['x'] });
      await binding.promise;
      await Promise.resolve();
    }
    expect(writes).toEqual(
      edit === 'unchanged'
        ? [{}, previous]
        : edit === 'failed'
          ? [{}]
          : [{}, { toggleMute: ['x'] }],
    );
  },
);

function captureDataPart(client: QueryClient, name: 'BackupRestore' | 'DataManager') {
  const element = findElement(
    DataSection(),
    (node) => typeof node.type === 'function' && node.type.name === name,
  );
  const Component = element.type as React.FunctionComponent<typeof element.props>;
  return captureComponent(client, () => Component(element.props));
}

function click(tree: React.ReactNode, label: string) {
  const element = findElement(
    tree,
    (node) => node.props.children === label || node.props['aria-label'] === label,
  );
  (element.props.onClick as () => void)();
}

function expectDataControlsDisabled(client: QueryClient, disabled: boolean) {
  const tags = markupWithClient(client, <DataSection />).match(/<button\b[^>]*>/g) ?? [];
  for (const selector of [
    'id="setting-export"',
    'id="setting-import"',
    'aria-label="Clear watch history"',
    'aria-label="Clear library"',
  ]) {
    const tag = tags.find((value) => value.includes(selector));
    expect(tag).toBeDefined();
    expect(tag!.includes('disabled=""')).toBe(disabled);
  }
}

function waitForMutations(client: QueryClient): Promise<void> {
  if (!client.isMutating()) return Promise.resolve();
  return new Promise((resolve) => {
    const unsubscribe = client.getMutationCache().subscribe(() => {
      if (client.isMutating()) return;
      unsubscribe();
      resolve();
    });
  });
}

test('Backup actions remain exclusive across remounts and unlock after failure', async () => {
  const client = testClient();
  const started = Promise.withResolvers<void>();
  const result = Promise.withResolvers<boolean>();
  const exportFile = spyOn(api, 'exportAppDataToFile').mockImplementation(() => {
    started.resolve();
    return result.promise;
  });
  const importFile = spyOn(api, 'importAppDataFromFile').mockResolvedValue(null);
  const error = spyOn(toast, 'error').mockReturnValue('notice');
  try {
    expectDataControlsDisabled(client, false);
    const controls = captureDataPart(client, 'BackupRestore');
    click(controls, 'Export');
    click(controls, 'Export');
    const previousDialog = findElement(controls, (node) => node.type === ConfirmDialog);
    (previousDialog.props.onConfirm as () => void)();
    await started.promise;
    expectDataControlsDisabled(client, true);
    const remounted = captureDataPart(client, 'BackupRestore');
    click(remounted, 'Export');
    const dialog = findElement(remounted, (node) => node.type === ConfirmDialog);
    (dialog.props.onConfirm as () => void)();
    expect(exportFile).toHaveBeenCalledTimes(1);
    expect(importFile).not.toHaveBeenCalled();
    result.reject(new Error('Disk full'));
    await waitForMutations(client);
    expectDataControlsDisabled(client, false);
    expect(error).toHaveBeenCalledWith('Export failed: Disk full');
  } finally {
    result.resolve(false);
    await waitForMutations(client);
    restoreSpies(exportFile, importFile, error);
  }
});

test('A pending clear also blocks backups until its cache refresh finishes', async () => {
  const client = testClient();
  const started = Promise.withResolvers<void>();
  const result = Promise.withResolvers<void>();
  const clear = spyOn(api, 'clearWatchHistory').mockImplementation(() => {
    started.resolve();
    return result.promise;
  });
  const useState = React.useState;
  // Model the already-armed history row; other hooks retain their real state.
  const armed = spyOn(React, 'useState').mockImplementation((initial) =>
    initial === null ? ['history', () => {}] : useState(initial),
  );
  try {
    const controls = captureDataPart(client, 'DataManager');
    armed.mockRestore();
    click(controls, 'Clear permanently: watch history');
    click(controls, 'Clear permanently: watch history');
    await started.promise;
    expectDataControlsDisabled(client, true);
    result.resolve();
    await waitForMutations(client);
    expectDataControlsDisabled(client, false);
    expect(clear).toHaveBeenCalledTimes(1);
  } finally {
    armed.mockRestore();
    result.resolve();
    await waitForMutations(client);
    clear.mockRestore();
  }
});

test.each([
  ['preferences', true],
  ['languages', false],
] as const)(
  'Playback language controls survive a failed %s query (cached=%s)',
  async (failedQuery, cached) => {
    const client = testClient();
    if (cached) {
      client.setQueryData(PLAYBACK_LANGUAGE_PREFERENCES_QUERY_KEY, {
        preferredAudioLanguage: 'en',
        preferredSubtitleLanguage: 'off',
      });
      client.setQueryData(supportedLanguagesQueryOptions.queryKey, [
        { code: 'en', label: 'English' },
      ]);
    }
    const queryKey =
      failedQuery === 'preferences'
        ? PLAYBACK_LANGUAGE_PREFERENCES_QUERY_KEY
        : supportedLanguagesQueryOptions.queryKey;
    await client
      .fetchQuery({
        queryKey,
        queryFn: () => Promise.reject(new Error('Offline')),
        staleTime: 0,
      })
      .catch(() => {});
    const markup = markupWithClient(client, <PlaybackSettings />);
    expect(markup).toContain('Couldn&#x27;t load playback languages.');
    expect(markup).toContain('id="setting-audio"');
    expect(markup).toContain(`aria-label="Audio: ${cached ? 'English' : 'Unavailable'}"`);
    expect(markup).toContain(`aria-label="Subtitles: ${cached ? 'Off' : 'Unavailable'}"`);
    if (!cached) {
      const tags = markup.match(/<button\b[^>]*>/g) ?? [];
      expect(tags.find((tag) => tag.includes('aria-label="Audio: Unavailable"'))).toContain(
        'disabled=""',
      );
    }
  },
);

function accentControls(tree: React.ReactNode) {
  return findElement(tree, (node) => node.type === AccentControls).props as React.ComponentProps<
    typeof AccentControls
  >;
}

test('Reset and reselecting a color keeps the newer draft when an older save finishes', async () => {
  const client = testClient();
  client.setQueryData(PROFILE_PREFERENCES_QUERY_KEY, DEFAULT_PROFILE_PREFERENCES);
  let base = {} as ReturnType<typeof localProfile.useLocalProfile>;
  void captureWithClient(client, () => {
    base = localProfile.useLocalProfile();
    return null;
  });
  let profile = base.profile;
  const firstSave = Promise.withResolvers<void>();
  const colors: string[] = [];
  const save = mock((patch: Parameters<typeof base.updateProfile>[0]) => {
    profile = { ...profile, ...patch };
    if (patch.accentColor) colors.push(patch.accentColor);
    return colors.length === 1 ? firstSave.promise : Promise.resolve();
  });
  const profileHook = spyOn(localProfile, 'useLocalProfile').mockImplementation(() => ({
    ...base,
    profile,
    updateProfile: save,
  }));
  const render = statefulRender(() => captureComponent(client, AppearanceSettings));
  try {
    accentControls(render()).onAccentColorChange('#abc');
    const draftHeader = findElement(render(), (node) => node.props.title === 'Color & glow');
    expect((draftHeader.props.action as Element).props['aria-disabled']).toBeUndefined();
    accentControls(render()).onAccentColorChange('#123456');
    const olderSave = accentControls(render()).onAccentColorCommit!('#123456');
    const header = findElement(render(), (node) => node.props.title === 'Color & glow');
    const reset = header.props.action as Element;
    (reset.props.onClick as () => void)();
    await accentControls(render()).onAccentColorCommit!('#123456');
    expect(colors).toEqual(['#123456', '#ffffff']);
    accentControls(render()).onAccentColorChange('#123456');
    firstSave.resolve();
    await olderSave;
    await accentControls(render()).onAccentColorCommit!('#123456');
    expect(colors).toEqual(['#123456', '#ffffff', '#123456']);
  } finally {
    firstSave.resolve();
    restoreSpies(profileHook);
  }
});
