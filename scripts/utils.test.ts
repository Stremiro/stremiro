import { expect, mock, test } from 'bun:test';
import { focusedRowRange } from '../src/components/window-virtualized-stack';
import type { KeyboardEvent } from 'react';
import type { BootstrapSnapshot, MediaItem, UserList } from '../src/lib/api';
import { api } from '../src/lib/api';
import { handlePreviewInvoke as previewInvoke } from '../src/test/fixtures/preview-invoke';
import { handleRovingGroupKeyDown, rovingListTarget } from '../src/lib/dom';
import { buildDetailsRoute, resolvePlayerRouteMediaType } from '../src/lib/player-navigation';
import { mediaTypeLabel, orderByIds } from '../src/lib/utils';

test('orderByIds preserves row identity and duplicate, unknown, and omitted ID behavior', () => {
  const first = { id: 'a', title: 'Original' };
  const last = { id: 'a', title: 'Updated' };
  const second = { id: 'b', title: 'Second' };
  const third = { id: 'c', title: 'Third' };
  const source = [first, second, last, third];

  expect(orderByIds(source)).toBe(source);
  expect(orderByIds(source, null)).toBe(source);
  expect(orderByIds(source, [])).toEqual([last, second, third]);
  const ordered = orderByIds(source, ['c', 'missing', 'c']);
  expect(ordered).toEqual([third, last, second]);
  expect(ordered[0]).toBe(third);
  expect(ordered[1]).toBe(last);
  expect(source).toEqual([first, second, last, third]);
});

test('the early bootstrap request feeds pending preference reads until it settles', async () => {
  const snapshot = { startupRoute: null } as BootstrapSnapshot;
  const early = Promise.resolve(snapshot);
  const request = api.getBootstrapSnapshot(early);
  expect(request).toBe(early);
  const pending = api.pendingBootstrapSnapshot();
  expect(pending).toBeDefined();
  await expect(request).resolves.toBe(snapshot);
  await expect(pending).resolves.toBe(snapshot);
  expect(api.pendingBootstrapSnapshot()).toBeUndefined();

  const rejected = api.getBootstrapSnapshot(Promise.reject(new Error('snapshot unavailable')));
  const pendingFailure = api.pendingBootstrapSnapshot();
  await expect(rejected).rejects.toThrow('snapshot unavailable');
  await expect(pendingFailure).resolves.toBeUndefined();
  expect(api.pendingBootstrapSnapshot()).toBeUndefined();
});

test('mediaTypeLabel titlecases addon-declared types', () => {
  expect(mediaTypeLabel('channel')).toBe('Channel');
  expect(mediaTypeLabel(' movie ')).toBe('Movie');
  expect(mediaTypeLabel('series')).toBe('TV Series');
  expect(mediaTypeLabel('anime')).toBe('Anime');
  expect(mediaTypeLabel(undefined)).toBe('Movie');
});

test('resolvePlayerRouteMediaType passes addon-declared types through', () => {
  expect(buildDetailsRoute('Live/TV?#', 'a:b')).toBe('/details/live%2Ftv%3F%23/a%3Ab');
  expect(resolvePlayerRouteMediaType('Channel')).toBe('channel');
  expect(resolvePlayerRouteMediaType('movie')).toBe('movie');
  expect(resolvePlayerRouteMediaType('anime')).toBe('anime');
  expect(resolvePlayerRouteMediaType('series')).toBe('series');
  expect(resolvePlayerRouteMediaType(undefined)).toBe('series');
  expect(resolvePlayerRouteMediaType('  ')).toBe('series');
});

test.each([
  ['anime', 'preview-anime'],
  ['channel', '__proto__'],
])(
  'preview invoke preserves %s media type across library, lists, and details',
  async (type, id) => {
    const item: MediaItem = { id, title: type, type };
    const list = await previewInvoke<UserList>('create_list', { name: type });
    try {
      expect(await previewInvoke('add_to_library', { item })).toMatchObject(item);
      expect(await previewInvoke('get_library_ids')).toContain(item.id);
      expect(
        await previewInvoke('add_titles_to_list', { listId: list.id, items: [item] }),
      ).toMatchObject({
        summary: { item_count: 1 },
        added: 1,
        acceptedIndices: [0],
        failure: null,
      });
      expect(await previewInvoke('set_watch_status', { item, status: 'watching' })).toMatchObject(
        item,
      );
      const statuses = await previewInvoke<Record<string, string>>('get_all_watch_statuses');
      expect(Object.hasOwn(statuses, id)).toBe(true);
      expect(statuses[id]).toBe('watching');
      expect(
        await previewInvoke('get_media_details', {
          id: item.id,
          mediaType: ` ${type.toUpperCase()} `,
        }),
      ).toMatchObject({ id: item.id, type });
    } finally {
      await Promise.all([
        previewInvoke('remove_from_library', { id: item.id }),
        previewInvoke('delete_list', { listId: list.id }),
      ]);
    }
  },
);

test('preview invoke rejects blank library media types', async () => {
  await Promise.all(
    ['', '   ', 42, null].map((type) =>
      expect(
        previewInvoke('add_to_library', { item: { id: 'invalid', title: 'Invalid', type } }),
      ).rejects.toThrow('Invalid media item'),
    ),
  );
  expect(await previewInvoke('get_media_details', { id: 'title', mediaType: '   ' })).toMatchObject(
    {
      type: 'movie',
    },
  );
});

test('preview reports desktop-only actions as unavailable', async () => {
  await Promise.all(
    ['build_history_playback_plan', 'get_addon_subtitles', 'hide_main_window_to_tray'].map(
      (command) => expect(previewInvoke(command)).rejects.toThrow('unavailable in browser preview'),
    ),
  );
});

test('Virtual list navigation reaches unmounted ends and counts only focusable rows', () => {
  const headers = new Set([0, 5]);
  const target = (key: string, index: number) =>
    rovingListTarget(
      { key, nativeEvent: {}, preventDefault() {}, stopPropagation() {} } as KeyboardEvent,
      index,
      2_000,
      (row) => !headers.has(row),
    );
  expect(target('End', 1)).toBe(1999);
  expect(target('Home', 1999)).toBe(1);
  expect(target('ArrowUp', 6)).toBe(4);
  expect(target('PageDown', 1)).toBe(10);
  expect(target('PageUp', 4)).toBe(1);
  const range = { startIndex: 8, endIndex: 9, overscan: 1, count: 20 };
  expect(focusedRowRange(range, 0)).toEqual([0, 1, 7, 8, 9, 10]);
  expect(focusedRowRange(range, 10)).toEqual([7, 8, 9, 10, 11]);
  expect(focusedRowRange(range, 19)).toEqual([7, 8, 9, 10, 18, 19]);
});

for (const role of ['radio', 'tab'] as const) {
  test.each([
    [0, 'ArrowLeft', 2, {}],
    [2, 'ArrowRight', 0, {}],
    [0, 'ArrowDown', 1, {}],
    [2, 'ArrowUp', 1, {}],
    [2, 'Home', 0, {}],
    [0, 'End', 2, {}],
    [0, 'Home', 0, {}],
    [0, 'x', null, {}],
    [0, 'ArrowRight', null, { altKey: true }],
    [0, 'ArrowRight', null, { nativeEvent: { isComposing: true } }],
    [0, 'ArrowRight', null, { defaultPrevented: true }],
  ] as const)(
    `${role} navigation from %s with %s targets %s without scrolling`,
    (index, key, nextIndex, guard) => {
      const buttons = Array.from({ length: 3 }, () => ({
        focus: mock(() => {}),
        click: mock(() => {}),
      }));
      const querySelectorAll = mock((_selector: string) => buttons);
      const closest = mock((_selector: string) => ({ querySelectorAll }));
      const preventDefault = mock(() => {});
      const event = {
        key,
        nativeEvent: { isComposing: false },
        ...guard,
        currentTarget: Object.assign(buttons[index], { closest }),
        preventDefault,
      } as unknown as KeyboardEvent<HTMLButtonElement>;
      handleRovingGroupKeyDown(event, role);
      expect(preventDefault).toHaveBeenCalledTimes(nextIndex === null ? 0 : 1);
      const moves = nextIndex !== null && nextIndex !== index;
      expect(buttons.flatMap((button) => button.click.mock.calls)).toHaveLength(moves ? 1 : 0);
      if (moves) expect(buttons[nextIndex].focus).toHaveBeenCalledWith({ preventScroll: true });
      if (nextIndex !== null) {
        expect(closest).toHaveBeenCalledWith(
          role === 'tab' ? '[role="tablist"]' : '[role="radiogroup"]',
        );
        expect(querySelectorAll).toHaveBeenCalledWith(
          `button[role="${role}"]:not(:disabled):not([aria-disabled="true"])`,
        );
      } else {
        expect(closest).not.toHaveBeenCalled();
      }
    },
  );
}
