import { expect, mock, test } from 'bun:test';
import { QueryClient } from '@tanstack/react-query';
import * as React from 'react';
import type { ComponentProps } from 'react';
import { addonSubtitleFixture, captureWithClient, markupWithClient } from './render-helpers';
import {
  formatAudioChannels,
  getTrackPrimaryLabel,
  type Track,
} from '../src/lib/player-track-utils';

const radixPopover = await import('@radix-ui/react-popover');
const PopoverPortal = radixPopover.Portal;
let renderPopoverPortal = false;
mock.module('@radix-ui/react-popover', () => ({
  ...radixPopover,
  Portal: ({ children, ...props }: ComponentProps<typeof PopoverPortal>) =>
    renderPopoverPortal ? children : <PopoverPortal {...props}>{children}</PopoverPortal>,
}));

const { AudioTrackSelector, SubtitleTrackSelector } =
  await import('../src/components/player-track-selectors');
const { DEFAULT_APP_UI_PREFERENCES } = await import('../src/lib/api');
const { APP_UI_PREFERENCES_QUERY_KEY } = await import('../src/lib/query-invalidation');

type Element = React.ReactElement<Record<string, unknown> & { children?: React.ReactNode }>;

function findButtons(tree: React.ReactNode, results: Element[] = []): Element[] {
  for (const child of React.Children.toArray(tree)) {
    if (!React.isValidElement(child)) continue;
    const element = child as Element;
    if (element.type === 'button') {
      results.push(element);
    } else if (typeof element.type === 'function' && element.type.name === 'TrackSelectRow') {
      findButtons(
        (element.type as (p: Record<string, unknown>) => React.ReactNode)(element.props),
        results,
      );
      continue;
    }
    if (element.props?.children !== undefined) findButtons(element.props.children, results);
  }
  return results;
}

test('track channel and label formatting cover common audio and subtitle metadata', () => {
  expect(formatAudioChannels(1)).toBe('Mono');
  expect(formatAudioChannels(2)).toBe('2.0');
  expect(formatAudioChannels(6)).toBe('5.1');
  expect(formatAudioChannels(8)).toBe('7.1');
  expect(formatAudioChannels(12)).toBe('12ch');
  expect(formatAudioChannels(0)).toBeNull();
  expect(formatAudioChannels(undefined)).toBeNull();

  const enTrack: Track = {
    id: 1,
    type: 'audio',
    displayLabel: 'EN · English · Commentary',
    lang: 'en-US',
    title: 'English',
    codec: 'EAC3',
    channelCount: 6,
    commentary: true,
    selected: true,
  };
  expect(getTrackPrimaryLabel(enTrack)).toBe('EN-US · English');
  expect(getTrackPrimaryLabel({ ...enTrack, lang: 'en' })).toBe('English');

  const duplicate: Track = {
    id: 2,
    type: 'audio',
    displayLabel: 'EN #2',
    lang: 'en',
  };
  expect(getTrackPrimaryLabel(duplicate)).toBe('EN #2');
});

test('AudioTrackSelector renders a neutral 40x40 icon trigger and calm track menu', () => {
  const client = new QueryClient();
  client.setQueryData(APP_UI_PREFERENCES_QUERY_KEY, {
    ...DEFAULT_APP_UI_PREFERENCES,
    nightMode: true,
    audioDelay: 0.2,
  });
  const tracks: Track[] = [
    {
      id: 1,
      type: 'audio',
      displayLabel: 'JA · Original',
      lang: 'ja',
      title: 'Original',
      codec: 'TrueHD',
      channelCount: 8,
      original: true,
      defaultTrack: true,
      selected: true,
    },
    {
      id: 2,
      type: 'audio',
      displayLabel: 'EN · Director Commentary · Commentary',
      lang: 'en',
      title: 'Director Commentary',
      codec: 'EAC3',
      channelCount: 2,
      commentary: true,
    },
  ];

  const closedHtml = markupWithClient(
    client,
    <AudioTrackSelector
      open={false}
      onOpenChange={() => {}}
      audioTracks={tracks}
      trackSwitching={{ audio: false, sub: false }}
      onSelectTrack={() => {}}
    />,
  );
  expect(closedHtml).toContain('aria-label="Audio: JA · Original, Night mode on"');
  expect(closedHtml).toContain('aria-expanded="false"');
  expect(closedHtml).toContain('h-10 w-10');
  expect(closedHtml).not.toContain('>JA<');
  expect(closedHtml).not.toContain('>7.1<');

  renderPopoverPortal = true;
  try {
    const html = markupWithClient(
      client,
      <AudioTrackSelector
        open
        onOpenChange={() => {}}
        audioTracks={tracks}
        trackSwitching={{ audio: false, sub: false }}
        onSelectTrack={() => {}}
      />,
    );
    expect(html).toContain('aria-expanded="true"');
    expect(html).toContain('>7.1<');
    expect(html).toContain('>TrueHD<');
    expect(html).toContain('aria-label="JA · Original, 7.1, TrueHD, Original, Default"');
    expect(html).toContain('>Original<');
    expect(html).toContain('>Commentary<');
    expect(html).toContain('Night mode');
    expect(html).toContain('Audio sync');

    const selectedIds: number[] = [];
    const tree = captureWithClient(client, () =>
      AudioTrackSelector({
        open: true,
        onOpenChange: () => {},
        audioTracks: tracks,
        trackSwitching: { audio: false, sub: false },
        onSelectTrack: (id) => selectedIds.push(id),
      }),
    );
    const buttons = findButtons(tree);
    const commentaryRow = buttons.find(
      (btn) =>
        btn.props['aria-label'] === 'EN · Director Commentary · Commentary, 2.0, EAC3, Commentary',
    );
    expect(commentaryRow).toBeDefined();
    (commentaryRow!.props.onClick as () => void)();
    expect(selectedIds).toEqual([2]);

    const busyTree = captureWithClient(client, () =>
      AudioTrackSelector({
        open: true,
        onOpenChange: () => {},
        audioTracks: tracks,
        trackSwitching: { audio: true, sub: false },
        onSelectTrack: (id) => selectedIds.push(id),
      }),
    );
    const busyRow = findButtons(busyTree).find(
      (btn) =>
        btn.props['aria-label'] === 'EN · Director Commentary · Commentary, 2.0, EAC3, Commentary',
    );
    expect(busyRow?.props['aria-disabled']).toBe(true);
    (busyRow!.props.onClick as () => void)();
    expect(selectedIds).toEqual([2]);
  } finally {
    renderPopoverPortal = false;
    client.clear();
  }
});

test('SubtitleTrackSelector renders clean Off and active triggers without badges or dots', () => {
  const client = new QueryClient();
  client.setQueryData(APP_UI_PREFERENCES_QUERY_KEY, DEFAULT_APP_UI_PREFERENCES);
  const subTracks: Track[] = [
    {
      id: 1,
      type: 'sub',
      displayLabel: 'EN · English · SDH',
      lang: 'en',
      title: 'English',
      codec: 'ASS',
      hearingImpaired: true,
      selected: true,
    },
    {
      id: 2,
      type: 'sub',
      displayLabel: 'EN · Signs &amp; Songs · Forced',
      lang: 'en',
      title: 'Signs & Songs',
      codec: 'PGS',
      forced: true,
    },
  ];
  const offTracks: Track[] = [
    { id: 1, type: 'sub', displayLabel: 'EN · English · SDH', lang: 'en', selected: false },
  ];

  const offHtml = markupWithClient(
    client,
    <SubtitleTrackSelector
      open={false}
      subTracks={offTracks}
      trackSwitching={{ audio: false, sub: false }}
      subtitleDelay={0}
      subtitlePos={100}
      subtitleScale={1}
      onResetSubtitleSettings={() => {}}
      onApplySubtitleDelay={() => {}}
      onApplySubtitlePos={() => {}}
      onApplySubtitleScale={() => {}}
      onSelectSubTrack={() => {}}
      addonSubtitles={[]}
      addonSubtitlesLoading={false}
      addonSubtitlesFetching={false}
      addonSubtitlesError={undefined}
      onRetryAddonSubtitles={() => {}}
      addonSubtitlesAvailable
      activeAddonSubtitleId={null}
      addonSubtitleLoadingId={null}
      onSelectAddonSubtitle={() => {}}
      onSubtitleMenuOpenChange={() => {}}
    />,
  );
  expect(offHtml).toContain('aria-label="Subtitles: Off"');
  expect(offHtml).not.toMatch(/\stitle=/);
  expect(offHtml).toContain('aria-expanded="false"');
  expect(offHtml).toContain('h-10 w-10');
  expect(offHtml).not.toContain('>Off<');

  renderPopoverPortal = true;
  try {
    const activeHtml = markupWithClient(
      client,
      <SubtitleTrackSelector
        open
        subTracks={subTracks}
        trackSwitching={{ audio: false, sub: false }}
        subtitleDelay={0}
        subtitlePos={100}
        subtitleScale={1}
        onResetSubtitleSettings={() => {}}
        onApplySubtitleDelay={() => {}}
        onApplySubtitlePos={() => {}}
        onApplySubtitleScale={() => {}}
        onSelectSubTrack={() => {}}
        addonSubtitles={[addonSubtitleFixture('sub-1', 'https://example.com/en.srt')]}
        addonSubtitlesLoading={false}
        addonSubtitlesFetching={false}
        addonSubtitlesError={undefined}
        onRetryAddonSubtitles={() => {}}
        addonSubtitlesAvailable
        activeAddonSubtitleId='sub-1'
        addonSubtitleLoadingId={null}
        onSelectAddonSubtitle={() => {}}
        onSubtitleMenuOpenChange={() => {}}
      />,
    );
    expect(activeHtml).toContain('aria-label="Subtitles: EN · English · SDH"');
    expect(activeHtml).toContain('aria-expanded="true"');
    expect(activeHtml).not.toContain('>EN<');
    expect(activeHtml).not.toContain('>CC<');
    expect(activeHtml).toContain('>ASS<');
    expect(activeHtml).toContain('>SDH<');
    expect(activeHtml).toContain('>PGS<');
    expect(activeHtml).toContain('>Forced<');
    expect(activeHtml).toContain('Turn subtitles off');

    const selections: Array<number | 'no'> = [];
    const tree = captureWithClient(client, () =>
      SubtitleTrackSelector({
        open: true,
        subTracks,
        trackSwitching: { audio: false, sub: false },
        subtitleDelay: 0,
        subtitlePos: 100,
        subtitleScale: 1,
        onResetSubtitleSettings: () => {},
        onApplySubtitleDelay: () => {},
        onApplySubtitlePos: () => {},
        onApplySubtitleScale: () => {},
        onSelectSubTrack: (id) => selections.push(id),
        addonSubtitles: [],
        addonSubtitlesLoading: false,
        addonSubtitlesFetching: false,
        addonSubtitlesError: undefined,
        onRetryAddonSubtitles: () => {},
        addonSubtitlesAvailable: true,
        activeAddonSubtitleId: null,
        addonSubtitleLoadingId: null,
        onSelectAddonSubtitle: () => {},
        onSubtitleMenuOpenChange: () => {},
      }),
    );
    const buttons = findButtons(tree);
    const offRow = buttons.find((btn) => btn.props['aria-label'] === 'Turn subtitles off');
    expect(offRow).toBeDefined();
    (offRow!.props.onClick as () => void)();
    expect(selections).toEqual(['no']);
  } finally {
    renderPopoverPortal = false;
    client.clear();
  }
});
