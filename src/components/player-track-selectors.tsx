import {
  AudioLines,
  Captions,
  CaptionsOff,
  Check,
  Loader2,
  Minus,
  Moon,
  Plus,
  RotateCcw,
} from 'lucide-react';
import { type ReactNode, useId, useState } from 'react';
import {
  CHROME_ICON_CLASS,
  CHROME_ICON_STROKE,
  CHROME_MENU_HEADING_CLASS,
  CHROME_MENU_INDICATOR_CLASS,
  CHROME_MENU_ITEM_IDLE_CLASS,
  CHROME_MENU_ROW_FOCUS_CLASS,
  CHROME_MENU_STEP_BUTTON_CLASS,
  CHROME_POPOVER_CLASS,
  CHROME_TRACK_TRIGGER_CLASS,
} from '@/components/player-chrome-styles';
import { AudioSyncStepper, StepButton } from '@/components/audio-sync-stepper';
import { PlayerSlider } from '@/components/player-slider';
import { SubtitleAppearanceControls } from '@/components/subtitle-appearance-controls';
import { RetryBanner } from '@/components/retry-banner';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { SegmentPill } from '@/components/ui/segmented-control';
import { Switch } from '@/components/ui/switch';
import { useAppUiPreferences, usePlayerKeymap } from '@/hooks/use-app-ui-preferences';
import { type AddonSubtitle, hasSubtitleAppearance, SUBTITLE_APPEARANCE_RESET } from '@/lib/api';
import { ariaKeyShortcuts } from '@/lib/player-keybindings';
import { preserveOpenPlayerMenuFocus } from '@/lib/player-dom';
import { formatAudioChannels, getTrackPrimaryLabel, type Track } from '@/lib/player-track-utils';
import { clamp, cn, queryNeedsRetry } from '@/lib/utils';

const SUBTITLE_VIEW_TAB_CLASS = cn(
  CHROME_MENU_ROW_FOCUS_CLASS,
  'relative z-10 flex h-7.5 items-center justify-center gap-1.5 rounded-md text-[12px] font-medium transition-colors duration-150 motion-reduce:transition-none',
);
const TRACK_ROW_CLASS = cn(
  CHROME_MENU_ROW_FOCUS_CLASS,
  'flex min-h-10 w-full cursor-pointer items-center justify-between gap-2.5 rounded-lg px-2.5 py-2 text-left text-[13.5px] leading-snug transition-[background-color,color] duration-120 aria-disabled:cursor-wait motion-reduce:transition-none',
);
const TRACK_ROW_SELECTED_CLASS = 'bg-white/[0.09] text-white';
const TRACK_FOOTER_ROW_CLASS = 'flex min-h-9 items-center justify-between gap-2';
const TRACK_NOTE_CLASS = 'px-3 py-4 text-center text-xs leading-relaxed text-zinc-500';
const TRACK_BADGE_BASE_CLASS =
  'inline-flex items-center rounded border border-white/[0.08] bg-white/[0.04] px-1.5 py-0.5 text-[10px] font-medium leading-none tracking-[0.02em] uppercase tabular-nums text-zinc-400';
const STEP_ICON_CLASS = 'size-3.5';
const RESET_ICON = <RotateCcw aria-hidden='true' className={STEP_ICON_CLASS} />;

function trackMetadataBadges(track: Track): string[] {
  const badges: string[] = [];
  if (track.type === 'audio') {
    const channels = formatAudioChannels(track.channelCount);
    if (channels) badges.push(channels);
  }
  if (track.codec) badges.push(track.codec);
  if (track.forced) badges.push('Forced');
  if (track.hearingImpaired) badges.push('SDH');
  if (track.commentary) badges.push('Commentary');
  if (track.original) badges.push('Original');
  if (track.external) badges.push('External');
  if (track.defaultTrack && !track.external) badges.push('Default');
  return badges;
}

interface TrackSelectRowProps {
  label: string;
  track?: Track;
  selected: boolean;
  /** Switch in flight for this track kind — dims and locks the row. */
  busy: boolean;
  /** Spinner in place of the check; defaults to the selected row while busy. */
  pending?: boolean;
  onSelect: () => void;
  /** Custom row body; defaults to the clamped label. */
  children?: ReactNode;
  className?: string;
}

/** One row for every track list (audio, subtitles, addon subtitles, Off). */
function TrackSelectRow({
  label,
  track,
  selected,
  busy,
  pending,
  onSelect,
  children,
  className,
}: TrackSelectRowProps) {
  const showSpinner = pending === undefined ? busy && selected : pending;
  const badges = track ? trackMetadataBadges(track) : [];
  return (
    <button
      type='button'
      className={cn(
        TRACK_ROW_CLASS,
        selected ? TRACK_ROW_SELECTED_CLASS : CHROME_MENU_ITEM_IDLE_CLASS,
        busy && 'opacity-60',
        className,
      )}
      aria-label={badges.length > 0 ? [label, ...badges].join(', ') : label}
      aria-pressed={selected}
      aria-disabled={busy || undefined}
      onClick={() => {
        if (!busy) onSelect();
      }}
    >
      {track ? (
        <RichTrackRowBody track={track} badges={badges} />
      ) : (
        (children ?? (
          <span className='min-w-0 flex-1 line-clamp-2 font-medium wrap-anywhere'>{label}</span>
        ))
      )}
      <span aria-hidden='true' className={CHROME_MENU_INDICATOR_CLASS}>
        {showSpinner ? (
          <Loader2 className='h-3.5 w-3.5 animate-spin text-white/75 motion-reduce:animate-none' />
        ) : selected ? (
          <Check className='h-3.5 w-3.5 text-white' strokeWidth={2.25} />
        ) : null}
      </span>
    </button>
  );
}

function RichTrackRowBody({ track, badges }: { track: Track; badges: string[] }) {
  const primary = badges.length > 0 ? getTrackPrimaryLabel(track) : track.displayLabel;
  return (
    <span className='min-w-0 flex-1 text-left'>
      <span className='block line-clamp-2 font-medium text-current wrap-anywhere'>{primary}</span>
      {badges.length > 0 && (
        <span className='mt-1 flex flex-wrap items-center gap-1'>
          {badges.map((badge) => (
            <span key={badge} className={TRACK_BADGE_BASE_CLASS}>
              {badge}
            </span>
          ))}
        </span>
      )}
    </span>
  );
}

interface AudioTrackSelectorProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  audioTracks: Track[];
  trackSwitching: { audio: boolean; sub: boolean };
  onSelectTrack: (id: number) => void;
}

export function AudioTrackSelector({
  open,
  onOpenChange,
  audioTracks,
  trackSwitching,
  onSelectTrack,
}: AudioTrackSelectorProps) {
  const keymap = usePlayerKeymap();
  const { preferences, preferencesQuery, isHydrating, updatePreferences } = useAppUiPreferences(
    ({ audioDelay, nightMode }) => ({ audioDelay, nightMode }),
  );
  const hasPreferencesError = queryNeedsRetry(preferencesQuery);
  const { audioDelay, nightMode } = preferences;
  const headingId = useId();
  const selectedAudioTrack = audioTracks.find((track) => track.selected);
  const selectedAudioLabel = selectedAudioTrack?.displayLabel;

  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverTrigger asChild>
        <button
          type='button'
          className={CHROME_TRACK_TRIGGER_CLASS}
          aria-label={`${selectedAudioLabel ? `Audio: ${selectedAudioLabel}` : 'Audio settings'}${nightMode ? ', Night mode on' : ''}`}
          aria-keyshortcuts={ariaKeyShortcuts(keymap, 'cycleAudio')}
          onClick={(e) => e.stopPropagation()}
        >
          <AudioLines
            aria-hidden='true'
            className={CHROME_ICON_CLASS}
            strokeWidth={CHROME_ICON_STROKE}
          />
        </button>
      </PopoverTrigger>
      <PopoverContent
        data-player-popover
        onCloseAutoFocus={preserveOpenPlayerMenuFocus}
        side='top'
        align='end'
        sideOffset={10}
        aria-labelledby={headingId}
        className={cn(
          CHROME_POPOVER_CLASS,
          'flex max-h-[min(32rem,var(--radix-popover-content-available-height))] w-[21rem] max-w-[calc(100vw-1rem)] flex-col overflow-hidden',
        )}
        onClick={(e) => e.stopPropagation()}
      >
        <div className='mb-1 flex shrink-0 items-center justify-between gap-2 px-1 pt-0.5'>
          <div className='flex items-center gap-1.5'>
            <AudioLines
              aria-hidden='true'
              className='h-3.5 w-3.5 text-zinc-400'
              strokeWidth={2.2}
            />
            <h4 id={headingId} className={cn(CHROME_MENU_HEADING_CLASS, 'px-0 py-0.5')}>
              Audio
            </h4>
            {audioTracks.length > 0 && (
              <span className='rounded-full bg-white/[0.06] px-1.5 py-0.5 text-[10.5px] font-medium tabular-nums text-zinc-400'>
                {audioTracks.length}
              </span>
            )}
          </div>
          {isHydrating && !hasPreferencesError && (
            <span role='status' className='px-1.5 text-[11px] text-zinc-500'>
              Loading…
            </span>
          )}
        </div>
        {hasPreferencesError && (
          <RetryBanner
            className='mx-0.5 mb-1.5 px-2.5 py-2'
            message="Couldn't load your preferences."
            isRetrying={preferencesQuery.isFetching}
            onRetry={() => void preferencesQuery.refetch()}
          />
        )}
        <div className='min-h-0 flex-1 space-y-1 overflow-y-auto overscroll-contain'>
          {audioTracks.map((track) => (
            <TrackSelectRow
              key={track.id}
              label={track.displayLabel}
              track={track}
              selected={!!track.selected}
              busy={trackSwitching.audio}
              onSelect={() => onSelectTrack(track.id)}
            />
          ))}
          {audioTracks.length === 0 && (
            <p className={TRACK_NOTE_CLASS}>No audio tracks in this stream.</p>
          )}
        </div>
        <div className='mt-1.5 shrink-0 space-y-1.5 rounded-lg border border-white/[0.07] bg-white/[0.025] px-2.5 py-2'>
          {/* eslint-disable-next-line jsx-a11y/label-has-associated-control -- Switch renders the single labelable button. */}
          <label
            className={cn(TRACK_FOOTER_ROW_CLASS, isHydrating ? 'cursor-wait' : 'cursor-pointer')}
          >
            <span className='flex min-w-0 items-start gap-2 py-0.5'>
              <Moon
                aria-hidden='true'
                className={cn(
                  'mt-0.5 h-3.5 w-3.5 shrink-0 transition-colors',
                  nightMode ? 'text-zinc-200' : 'text-zinc-500',
                )}
                strokeWidth={2.2}
              />
              <span className='min-w-0'>
                <span className='block text-[12.5px] font-medium leading-tight text-zinc-100'>
                  Night mode
                </span>
                <span
                  id={`${headingId}-night-description`}
                  className='mt-0.5 block text-[11.5px] leading-snug text-zinc-500'
                >
                  Lifts quiet dialogue, evens loud scenes.
                </span>
              </span>
            </span>
            <Switch
              ariaLabel='Night mode'
              ariaDescribedBy={`${headingId}-night-description`}
              checked={nightMode}
              pending={isHydrating}
              className='cursor-inherit'
              onChange={() => {
                if (!isHydrating) updatePreferences({ nightMode: !nightMode });
              }}
            />
          </label>
          <div className='border-t border-white/[0.06] pt-1.5'>
            <div
              className={cn(TRACK_FOOTER_ROW_CLASS, 'gap-1')}
              aria-description='Adjust only if sound and picture are out of sync.'
            >
              <span className='mr-auto text-[12.5px] font-medium text-zinc-200'>Audio sync</span>
              <AudioSyncStepper
                audioDelay={audioDelay}
                isHydrating={isHydrating}
                updatePreferences={updatePreferences}
                buttonClassName={CHROME_MENU_STEP_BUTTON_CLASS}
                resetClassName={cn(CHROME_MENU_STEP_BUTTON_CLASS, 'ml-0.5')}
                outputClassName='w-11 shrink-0 text-center text-[12px] font-semibold tabular-nums text-zinc-100'
                resetContent={RESET_ICON}
                live
              />
            </div>
          </div>
        </div>
      </PopoverContent>
    </Popover>
  );
}

interface SubtitleTrackSelectorProps {
  open: boolean;
  subTracks: Track[];
  trackSwitching: { audio: boolean; sub: boolean };
  subtitleDelay: number;
  subtitlePos: number;
  subtitleScale: number;
  onResetSubtitleSettings: () => void;
  onApplySubtitleDelay: (value: number) => void;
  onApplySubtitlePos: (value: number) => void;
  onApplySubtitleScale: (value: number) => void;
  onSelectSubTrack: (id: number | 'no') => void;
  addonSubtitles: AddonSubtitle[];
  addonSubtitlesLoading: boolean;
  addonSubtitlesFetching: boolean;
  addonSubtitlesError: string | undefined;
  onRetryAddonSubtitles: () => void;
  /** Query availability gates the empty-state hint. */
  addonSubtitlesAvailable: boolean;
  /** Rust-authored subtitle selection key. */
  activeAddonSubtitleId: string | null;
  addonSubtitleLoadingId: string | null;
  onSelectAddonSubtitle: (subtitle: AddonSubtitle) => void;
  onSubtitleMenuOpenChange: (open: boolean) => void;
}

export function SubtitleTrackSelector({
  open,
  subTracks,
  trackSwitching,
  subtitleDelay,
  subtitlePos,
  subtitleScale,
  onResetSubtitleSettings,
  onApplySubtitleDelay,
  onApplySubtitlePos,
  onApplySubtitleScale,
  onSelectSubTrack,
  addonSubtitles,
  addonSubtitlesLoading,
  addonSubtitlesFetching,
  addonSubtitlesError,
  onRetryAddonSubtitles,
  addonSubtitlesAvailable,
  activeAddonSubtitleId,
  addonSubtitleLoadingId,
  onSelectAddonSubtitle,
  onSubtitleMenuOpenChange,
}: SubtitleTrackSelectorProps) {
  const keymap = usePlayerKeymap();
  const { preferences, preferencesQuery, isHydrating, updatePreferences } = useAppUiPreferences(
    ({ subtitleFont, subtitleColor, subtitleEdge, subtitleBold, subtitleItalic }) => ({
      subtitleFont,
      subtitleColor,
      subtitleEdge,
      subtitleBold,
      subtitleItalic,
    }),
  );
  const hasPreferencesError = queryNeedsRetry(preferencesQuery);
  const { subtitleFont, subtitleColor, subtitleEdge, subtitleBold, subtitleItalic } = preferences;
  const headingId = useId();
  const selectedSubTrack = subTracks.find((track) => track.selected);
  const subtitlesShownOff = !selectedSubTrack;
  const subStateLabel = selectedSubTrack?.displayLabel ?? 'Off';
  const hasSubtitleAdjustments =
    subtitleDelay !== 0 || subtitlePos !== 100 || subtitleScale !== 1.0;
  const hasAppearanceChanges = hasSubtitleAppearance(preferences);
  const hasNonDefaultSettings = hasSubtitleAdjustments || hasAppearanceChanges;
  const canResetSubtitleSettings = !isHydrating && hasNonDefaultSettings;
  const subtitleSwitchBusy = trackSwitching.sub || !!addonSubtitleLoadingId;
  const [view, setView] = useState<'tracks' | 'addons' | 'style'>('tracks');
  const subtitleViewTabs = [
    ['tracks', 'Tracks'],
    ['addons', 'Addons'],
    ['style', 'Style'],
  ] as const;
  const activeViewIndex = subtitleViewTabs.findIndex(([tab]) => tab === view);

  const handleOpenChange = (nextOpen: boolean) => {
    if (nextOpen) setView(activeAddonSubtitleId ? 'addons' : 'tracks');
    onSubtitleMenuOpenChange(nextOpen);
  };

  const resetSubtitleSettings = () => {
    onResetSubtitleSettings();
    if (!isHydrating && hasAppearanceChanges) {
      updatePreferences(SUBTITLE_APPEARANCE_RESET);
    }
  };

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      <PopoverTrigger asChild>
        <button
          type='button'
          className={cn(
            CHROME_TRACK_TRIGGER_CLASS,
            subtitlesShownOff && 'text-white/65 hover:text-white aria-expanded:text-white',
          )}
          aria-label={`Subtitles: ${subStateLabel}`}
          aria-keyshortcuts={ariaKeyShortcuts(keymap, 'cycleSubtitles')}
          onClick={(e) => e.stopPropagation()}
        >
          <Captions
            aria-hidden='true'
            className={CHROME_ICON_CLASS}
            strokeWidth={CHROME_ICON_STROKE}
          />
        </button>
      </PopoverTrigger>
      <PopoverContent
        data-player-popover
        onCloseAutoFocus={preserveOpenPlayerMenuFocus}
        side='top'
        align='end'
        sideOffset={10}
        aria-labelledby={headingId}
        className={cn(
          CHROME_POPOVER_CLASS,
          'flex max-h-[min(35rem,var(--radix-popover-content-available-height))] w-[21rem] max-w-[calc(100vw-1rem)] flex-col overflow-hidden',
        )}
        onClick={(e) => e.stopPropagation()}
      >
        <div className='mb-1.5 flex shrink-0 items-center justify-between gap-2 px-1 pt-0.5'>
          <div className='flex items-center gap-1.5'>
            <Captions aria-hidden='true' className='h-3.5 w-3.5 text-zinc-400' strokeWidth={2.2} />
            <h4 id={headingId} className={cn(CHROME_MENU_HEADING_CLASS, 'px-0 py-0.5')}>
              Subtitles
            </h4>
            {subTracks.length > 0 && (
              <span className='rounded-full bg-white/[0.06] px-1.5 py-0.5 text-[10.5px] font-medium tabular-nums text-zinc-400'>
                {subTracks.length}
              </span>
            )}
          </div>
          <StepButton
            className={CHROME_MENU_STEP_BUTTON_CLASS}
            label='Reset subtitle settings'
            disabled={!canResetSubtitleSettings}
            onStep={resetSubtitleSettings}
          >
            {RESET_ICON}
          </StepButton>
        </div>

        {hasPreferencesError && (
          <RetryBanner
            className='mx-0.5 mb-1.5 px-2.5 py-2'
            message="Couldn't load your preferences."
            isRetrying={preferencesQuery.isFetching}
            onRetry={() => void preferencesQuery.refetch()}
          />
        )}
        <div
          role='group'
          aria-label='Subtitle view'
          className='relative isolate mb-1.5 grid shrink-0 grid-cols-3 rounded-lg border border-white/[0.08] bg-black/45 p-0.5'
        >
          <SegmentPill
            count={subtitleViewTabs.length}
            index={activeViewIndex}
            inset={2}
            className='rounded-md bg-white/[0.11] shadow-[inset_0_1px_0_rgb(255_255_255/0.1)]'
          />
          {subtitleViewTabs.map(([tab, label]) => (
            <button
              key={tab}
              type='button'
              aria-pressed={view === tab}
              className={cn(
                SUBTITLE_VIEW_TAB_CLASS,
                view === tab ? 'text-white' : 'text-zinc-400 hover:text-zinc-200',
              )}
              onClick={() => setView(tab)}
            >
              {label}
              {tab === 'addons' && (
                <>
                  {addonSubtitlesLoading ? (
                    <Loader2
                      aria-hidden='true'
                      className='h-3 w-3 animate-spin motion-reduce:animate-none'
                    />
                  ) : addonSubtitles.length > 0 ? (
                    <span className='rounded-full bg-white/[0.08] px-1.5 py-0.5 text-[10px] leading-none tabular-nums text-zinc-300'>
                      {addonSubtitles.length}
                    </span>
                  ) : null}
                </>
              )}
            </button>
          ))}
        </div>

        {/* Keep the list-view floor inside the scrollport so short windows can shrink it. */}
        <div
          key={view}
          className='player-menu-swap min-h-0 min-w-0 flex-1 overflow-y-auto overscroll-contain'
        >
          {view !== 'style' && (
            <div className='min-h-[8rem] space-y-1'>
              {subTracks.length > 0 && (
                <TrackSelectRow
                  label='Turn subtitles off'
                  selected={subtitlesShownOff}
                  busy={subtitleSwitchBusy}
                  onSelect={() => onSelectSubTrack('no')}
                >
                  <span className='flex min-w-0 flex-1 items-center gap-2 font-medium'>
                    <CaptionsOff
                      aria-hidden='true'
                      className={cn(
                        'h-4 w-4 shrink-0',
                        subtitlesShownOff ? 'text-white' : 'text-zinc-500',
                      )}
                      strokeWidth={2}
                    />
                    <span>Off</span>
                  </span>
                </TrackSelectRow>
              )}
              {view === 'addons' ? (
                <div className='space-y-1'>
                  {addonSubtitlesError && (
                    <RetryBanner
                      className='mx-0.5 px-2.5 py-2 wrap-anywhere'
                      message={addonSubtitlesError}
                      isRetrying={addonSubtitlesFetching}
                      onRetry={onRetryAddonSubtitles}
                    />
                  )}
                  {addonSubtitlesError &&
                  addonSubtitles.length === 0 ? null : addonSubtitlesLoading &&
                    addonSubtitles.length === 0 ? (
                    <p
                      role='status'
                      className={cn(TRACK_NOTE_CLASS, 'flex items-center justify-center gap-2')}
                    >
                      <Loader2
                        aria-hidden='true'
                        className='h-3.5 w-3.5 animate-spin motion-reduce:animate-none'
                      />
                      Loading addon subtitles…
                    </p>
                  ) : !addonSubtitlesAvailable ? (
                    <p className={TRACK_NOTE_CLASS}>
                      Addon subtitles are unavailable for this title.
                    </p>
                  ) : addonSubtitles.length === 0 ? (
                    <p className={TRACK_NOTE_CLASS}>No addon subtitles found for this title.</p>
                  ) : (
                    addonSubtitles.map((subtitle) => {
                      const langCode = subtitle.lang?.trim().toUpperCase();
                      const detail = subtitle.detail;
                      const subtitleKey = subtitle.selectionKey;
                      const titleText = `${langCode ? `${langCode} · ` : ''}${
                        subtitle.sourceName
                      }${detail ? ` — ${detail}` : ''}`;
                      return (
                        <TrackSelectRow
                          key={subtitleKey}
                          label={titleText}
                          selected={activeAddonSubtitleId === subtitleKey}
                          busy={subtitleSwitchBusy}
                          pending={addonSubtitleLoadingId === subtitleKey}
                          onSelect={() => onSelectAddonSubtitle(subtitle)}
                        >
                          <span className='min-w-0 flex-1 text-left'>
                            <span className='flex min-w-0 items-center gap-1.5'>
                              <span className='min-w-0 truncate font-medium text-current'>
                                {langCode || subtitle.label || 'External'}
                              </span>
                              <span
                                className={cn(
                                  TRACK_BADGE_BASE_CLASS,
                                  'ml-auto max-w-[55%] truncate normal-case tracking-normal',
                                )}
                              >
                                {subtitle.sourceName}
                              </span>
                            </span>
                            {detail && (
                              <span className='mt-0.5 block truncate text-[11.5px] font-normal leading-4 text-zinc-400'>
                                {detail}
                              </span>
                            )}
                          </span>
                        </TrackSelectRow>
                      );
                    })
                  )}
                </div>
              ) : (
                <div className='space-y-1'>
                  {subTracks.map((track) => (
                    <TrackSelectRow
                      key={track.id}
                      label={track.displayLabel}
                      track={track}
                      selected={!!track.selected}
                      busy={subtitleSwitchBusy}
                      onSelect={() => onSelectSubTrack(track.id)}
                    />
                  ))}
                  {subTracks.length === 0 && (
                    <p className={TRACK_NOTE_CLASS}>No subtitle tracks in this stream.</p>
                  )}
                </div>
              )}
            </div>
          )}

          {view === 'style' && (
            <div className='shrink-0 px-1 pb-0.5'>
              <SubtitleAppearanceControls
                subtitleFont={subtitleFont}
                subtitleColor={subtitleColor}
                subtitleEdge={subtitleEdge}
                subtitleBold={subtitleBold}
                subtitleItalic={subtitleItalic}
                disabled={isHydrating}
                compact
                onPatch={updatePreferences}
              />
              <div className='mt-2 space-y-1.5 rounded-lg border border-white/[0.07] bg-white/[0.025] p-2'>
                {(
                  [
                    {
                      key: 'scale',
                      label: 'Size',
                      value: `×${subtitleScale.toFixed(2)}`,
                      decreaseLabel: 'Decrease subtitle size',
                      increaseLabel: 'Increase subtitle size',
                      min: 0.25,
                      max: 3.0,
                      step: 0.05,
                      current: subtitleScale,
                      nudge: 0.1,
                      onApply: onApplySubtitleScale,
                    },
                    {
                      key: 'pos',
                      label: 'Position',
                      value: `${Math.round(subtitlePos)}%`,
                      decreaseLabel: 'Move subtitles up',
                      increaseLabel: 'Move subtitles down',
                      min: 0,
                      max: 100,
                      step: 1,
                      current: subtitlePos,
                      nudge: 2,
                      onApply: onApplySubtitlePos,
                    },
                    {
                      key: 'sync',
                      label: 'Delay',
                      value: `${subtitleDelay > 0 ? '+' : ''}${subtitleDelay.toFixed(1)}s`,
                      decreaseLabel: 'Show subtitles 0.5 seconds earlier',
                      increaseLabel: 'Show subtitles 0.5 seconds later',
                      min: -5,
                      max: 5,
                      step: 0.1,
                      current: subtitleDelay,
                      nudge: 0.5,
                      onApply: onApplySubtitleDelay,
                    },
                  ] as const
                ).map((row) => (
                  // Label + value on one line, the slider underneath: the control
                  // gets the full panel width instead of a squeezed middle third.
                  <div key={row.key}>
                    <div className='mb-0.5 flex items-baseline justify-between gap-2'>
                      <span className='text-[11.5px] font-medium text-zinc-400'>{row.label}</span>
                      <span className='text-[11.5px] font-semibold tabular-nums text-zinc-100'>
                        {row.value}
                      </span>
                    </div>
                    <div className='flex items-center gap-1.5'>
                      <StepButton
                        className={CHROME_MENU_STEP_BUTTON_CLASS}
                        label={row.decreaseLabel}
                        disabled={isHydrating || row.current <= row.min}
                        onStep={() => row.onApply(clamp(row.current - row.nudge, row.min, row.max))}
                      >
                        <Minus aria-hidden='true' className={STEP_ICON_CLASS} />
                      </StepButton>
                      <PlayerSlider
                        disabled={isHydrating}
                        value={[row.current]}
                        min={row.min}
                        max={row.max}
                        step={row.step}
                        aria-label={`Subtitle ${row.label.toLowerCase()}`}
                        aria-valuetext={row.value}
                        onValueChange={(values) => row.onApply(values[0]!)}
                        className='h-6 min-w-0 flex-1'
                      />
                      <StepButton
                        className={CHROME_MENU_STEP_BUTTON_CLASS}
                        label={row.increaseLabel}
                        disabled={isHydrating || row.current >= row.max}
                        onStep={() => row.onApply(clamp(row.current + row.nudge, row.min, row.max))}
                      >
                        <Plus aria-hidden='true' className={STEP_ICON_CLASS} />
                      </StepButton>
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      </PopoverContent>
    </Popover>
  );
}
