import { Keyboard, Lock, Plus, RotateCcw } from 'lucide-react';
import { type KeyboardEvent, useRef, useState } from 'react';
import { toast } from 'sonner';
import { ShortcutTable } from '@/components/shortcut-table';
import { Button } from '@/components/ui/button';
import { useAppUiPreferences } from '@/hooks/use-app-ui-preferences';
import { useMountedRef } from '@/hooks/use-mounted-ref';
import { api, getErrorMessage } from '@/lib/api';
import {
  createPlayerKeymap,
  FIXED_PLAYER_SHORTCUTS,
  formatBindingKey,
  MAX_KEYS_PER_PLAYER_ACTION,
  PLAYER_ACTION_GROUPS,
  PLAYER_ACTION_LABELS,
  PLAYER_ACTIONS,
  type PlayerActionId,
  type PlayerKeymap,
  type ShortcutRow,
} from '@/lib/player-keybindings';
import { cn } from '@/lib/utils';
import {
  SETTINGS_CAPTION_CLASS,
  SettingsBody,
  SettingsCard,
  SettingsGroup,
  SettingsGroupHeader,
  SettingsQueryError,
} from './chrome';

const SLOT_IDS = ['primary', 'secondary'] as const;
const MODIFIER_KEYS = new Set(['shift', 'control', 'alt', 'altgraph', 'meta', 'os']);

const KEY_SLOT_CLASS =
  'inline-flex h-8 min-w-8 cursor-pointer items-center justify-center whitespace-nowrap rounded-[5px] border px-2.5 font-mono text-[12.5px] font-medium leading-none transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--accent-nav)/45 disabled:cursor-not-allowed disabled:opacity-50 aria-disabled:cursor-not-allowed aria-disabled:opacity-50 motion-reduce:transition-none';
const SHORTCUT_CAPTION_CLASS = `mb-2 border-b border-white/[0.06] pb-2 ${SETTINGS_CAPTION_CLASS}`;
// Outside the player: global keys from `use-browse-hotkeys`, then the Home hero and collection selection.
const BROWSE_SHORTCUTS: ShortcutRow[] = [
  { label: 'Search', keys: ['/', 'Ctrl+K'] },
  { label: 'Switch section', keys: ['Alt+1–5'] },
  { label: 'Back', keys: ['Esc', 'Alt+←'] },
  { label: 'Forward', keys: ['Alt+→'] },
  { label: 'Previous / next featured title', keys: ['←', '→'] },
  { label: 'Find in collection or settings', keys: ['Ctrl+F'] },
  { label: 'Select all while selecting', keys: ['Ctrl+A'] },
];

// Page-local bindings from the Calendar page's keydown handler.
const CALENDAR_SHORTCUTS: ShortcutRow[] = [
  { label: 'Previous / next month', keys: ['←', '→'] },
  { label: 'This month', keys: ['T'] },
];

export const FIXED_SHORTCUT_SECTIONS = [
  ['Player', FIXED_PLAYER_SHORTCUTS],
  ['Browsing', BROWSE_SHORTCUTS],
  ['Calendar', CALENDAR_SHORTCUTS],
] as const;

interface Capture {
  action: PlayerActionId;
  slot: number;
}

export function ShortcutsSection() {
  const {
    preferences: { effectivePlayerKeybindings, playerKeybindings },
    isHydrating,
    preferencesQuery,
    savePreferences,
  } = useAppUiPreferences((prefs) => ({
    effectivePlayerKeybindings: prefs.effectivePlayerKeybindings,
    playerKeybindings: prefs.playerKeybindings,
  }));
  const keymap = createPlayerKeymap(effectivePlayerKeybindings, playerKeybindings);
  const [isSaving, setIsSaving] = useState(false);
  const [capture, setCapture] = useState<Capture | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const captureSequence = useRef(0);
  const bindingRevision = useRef(0);
  const mountedRef = useMountedRef();
  const hasOverrides = Object.keys(playerKeybindings).length > 0;

  const save = (next: Record<string, string[]>): Promise<boolean> => {
    bindingRevision.current += 1;
    setNotice(null);
    setIsSaving(true);
    return savePreferences({ playerKeybindings: next })
      .then(
        () => true,
        () => false,
      )
      .finally(() => {
        if (mountedRef.current) setIsSaving(false);
      });
  };

  const handleResetAll = () => {
    if (isSaving || !hasOverrides) return;
    cancelCapture();
    const previous = playerKeybindings;
    const saving = save({});
    const resetRevision = bindingRevision.current;
    void saving.then((saved) => {
      if (!saved || !mountedRef.current || bindingRevision.current !== resetRevision) return;
      toast.success('Player shortcuts reset to defaults.', {
        duration: 6000,
        action: {
          label: 'Undo',
          onClick: () => {
            if (!mountedRef.current || bindingRevision.current !== resetRevision) return;
            cancelCapture();
            void save(previous).then((restored) => {
              if (restored) toast.success('Player shortcuts restored');
            });
          },
        },
      });
    });
  };

  const startCapture = (next: Capture) => {
    if (isHydrating || isSaving) return;
    captureSequence.current += 1;
    setNotice(null);
    setCapture(next);
  };

  const cancelCapture = () => {
    captureSequence.current += 1;
    setCapture(null);
  };

  const handleCaptureKey = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (!capture || event.nativeEvent.isComposing) return;
    const raw = event.key.toLowerCase();
    // Tab keeps moving focus (blur ends the capture); bare modifiers wait for the real key.
    if (raw === 'tab' || MODIFIER_KEYS.has(raw)) return;
    // Claim the key so browse hotkeys (Esc/Backspace = Back) don't also fire.
    event.preventDefault();
    event.stopPropagation();
    if (event.repeat) return;
    const sequence = ++captureSequence.current;
    const label = PLAYER_ACTION_LABELS[capture.action];

    if (raw === 'escape') {
      cancelCapture();
      return;
    }
    const clearing = raw === 'backspace' || raw === 'delete';
    if (clearing && capture.slot >= keymap.keys[capture.action].length) {
      cancelCapture();
      return;
    }
    if (!clearing && (event.ctrlKey || event.altKey || event.metaKey)) {
      setNotice('Ctrl, Alt and Win combinations can’t be used in the player.');
      return;
    }
    // A pending or rejected rebind still supersedes an older reset's Undo.
    bindingRevision.current += 1;
    void api
      .bindPlayerKeybinding(
        keymap.overrides,
        capture.action,
        capture.slot,
        clearing ? null : event.key,
      )
      .then(
        async (next) => {
          if (!mountedRef.current || sequence !== captureSequence.current) return;
          const previousOwner = keymap.byKey.get(raw);
          const saving = save(next);
          cancelCapture();
          const saveSequence = captureSequence.current;
          const saved = await saving;
          if (!saved || !mountedRef.current || saveSequence !== captureSequence.current) return;
          setNotice(
            clearing
              ? `Removed a key from ${label}.`
              : previousOwner && previousOwner !== capture.action
                ? `${formatBindingKey(raw)} moved from ${PLAYER_ACTION_LABELS[previousOwner]} to ${label}.`
                : null,
          );
        },
        (error: unknown) => {
          if (!mountedRef.current || sequence !== captureSequence.current) return;
          setNotice(getErrorMessage(error));
        },
      );
  };

  return (
    <div className='space-y-6'>
      <SettingsQueryError query={preferencesQuery} message="Couldn't load your shortcuts." />
      <SettingsGroup>
        <SettingsGroupHeader
          icon={Keyboard}
          title='Player shortcuts'
          description={`Click a key to rebind it, up to ${MAX_KEYS_PER_PLAYER_ACTION} per action. Esc cancels, Backspace removes.`}
          action={
            <Button
              size='sm'
              variant='ghost'
              disabled={isHydrating}
              aria-disabled={isSaving || !hasOverrides || undefined}
              onClick={handleResetAll}
              className='h-9 gap-1.5 rounded-md px-3 text-[13.5px] font-medium text-zinc-400 hover:bg-white/[0.06] hover:text-white aria-disabled:pointer-events-none aria-disabled:opacity-35'
            >
              <RotateCcw aria-hidden='true' className='size-3.5' />
              Reset all
            </Button>
          }
        />
        <SettingsCard id='setting-player-shortcuts'>
          <p
            aria-live='polite'
            className={cn(
              'border-b border-white/[0.06] px-4 sm:px-5 text-[13px] text-zinc-300',
              notice ? 'py-2.5' : 'hidden',
            )}
          >
            {notice}
          </p>
          <SettingsBody className='@container/shortcuts'>
            <div className='grid gap-x-8 gap-y-6 @min-[42rem]/shortcuts:grid-cols-2 @min-[68rem]/shortcuts:grid-cols-3'>
              {PLAYER_ACTION_GROUPS.map((group) => (
                <section key={group} aria-label={group} className='min-w-0'>
                  <h3 className={SHORTCUT_CAPTION_CLASS}>{group}</h3>
                  <ul className='divide-y divide-white/[0.05]'>
                    {PLAYER_ACTIONS.filter((action) => action.group === group).map((action) => (
                      <PlayerBindingRow
                        key={action.id}
                        action={action.id}
                        label={action.label}
                        keymap={keymap}
                        capture={capture}
                        disabled={isHydrating}
                        isSaving={isSaving}
                        onStartCapture={startCapture}
                        onCaptureKey={handleCaptureKey}
                        onCancelCapture={cancelCapture}
                        onReset={() => {
                          cancelCapture();
                          const next = { ...keymap.overrides };
                          delete next[action.id];
                          void save(next);
                        }}
                      />
                    ))}
                  </ul>
                </section>
              ))}
            </div>
          </SettingsBody>
        </SettingsCard>
      </SettingsGroup>
      <SettingsGroup>
        <SettingsGroupHeader
          icon={Lock}
          title='Fixed shortcuts'
          description='Built-in player, browsing and Calendar keys that cannot be reassigned.'
        />
        <SettingsCard>
          <SettingsBody className='@container/shortcuts'>
            <div className='grid gap-x-8 gap-y-6 @min-[42rem]/shortcuts:grid-cols-2 @min-[68rem]/shortcuts:grid-cols-3'>
              {FIXED_SHORTCUT_SECTIONS.map(([title, shortcuts]) => (
                <section key={title} aria-label={title} className='min-w-0'>
                  <h3 className={SHORTCUT_CAPTION_CLASS}>{title}</h3>
                  <ShortcutTable
                    shortcuts={shortcuts}
                    idPrefix={`setting-fixed-${title}`}
                    className='grid-cols-1 divide-y divide-white/[0.05] @xl:grid-cols-1 [&>div]:min-h-10 [&>div]:py-2 [&_dt]:whitespace-normal [&_dt]:overflow-visible [&_dd]:max-w-[60%] [&_dd]:flex-wrap [&_dd]:justify-end'
                  />
                </section>
              ))}
            </div>
          </SettingsBody>
        </SettingsCard>
      </SettingsGroup>
    </div>
  );
}

function PlayerBindingRow({
  action,
  label,
  keymap,
  capture,
  disabled,
  isSaving,
  onStartCapture,
  onCaptureKey,
  onCancelCapture,
  onReset,
}: {
  action: PlayerActionId;
  label: string;
  keymap: PlayerKeymap;
  capture: Capture | null;
  disabled: boolean;
  isSaving: boolean;
  onStartCapture: (capture: Capture) => void;
  onCaptureKey: (event: KeyboardEvent<HTMLButtonElement>) => void;
  onCancelCapture: () => void;
  onReset: () => void;
}) {
  const primarySlotRef = useRef<HTMLButtonElement>(null);
  const keys = keymap.keys[action];
  const customized = keymap.overrides[action] !== undefined;
  const visibleSlots = SLOT_IDS.slice(0, Math.min(keys.length + 1, MAX_KEYS_PER_PLAYER_ACTION));

  return (
    <li
      id={`setting-shortcut-${action}`}
      className='group/shortcut -mx-2 flex min-h-11 items-center justify-between gap-3 rounded-md px-2 py-2 transition-colors duration-150 hover:bg-white/[0.03] motion-reduce:transition-none'
    >
      <span className='flex min-w-0 flex-1 items-center gap-2 text-[14.5px] font-medium leading-snug text-zinc-200 transition-colors duration-150 group-hover/shortcut:text-white motion-reduce:transition-none'>
        <span className='truncate'>{label}</span>
        {customized ? (
          <span className='size-1.5 shrink-0 rounded-full bg-(--accent-nav)'>
            <span className='sr-only'>Customized</span>
          </span>
        ) : null}
      </span>
      <div className='flex max-w-[65%] shrink-0 flex-wrap items-center justify-end gap-1.5'>
        {customized ? (
          <button
            type='button'
            aria-label={`Reset ${label} to default`}
            disabled={disabled}
            aria-disabled={isSaving || undefined}
            onClick={() => {
              if (isSaving) return;
              primarySlotRef.current?.focus({ preventScroll: true });
              onReset();
            }}
            className='flex size-8 items-center justify-center rounded-[5px] text-zinc-500 transition-colors duration-150 hover:bg-white/[0.07] hover:text-zinc-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-(--accent-nav)/45 aria-disabled:pointer-events-none motion-reduce:transition-none'
          >
            <RotateCcw aria-hidden='true' className='size-3.5' />
          </button>
        ) : null}
        {visibleSlots.map((slotId, slot) => {
          const key = keys[slot] ?? null;
          const listening = capture?.action === action && capture.slot === slot;
          const keyLabel = key === null ? null : formatBindingKey(key);
          return (
            <button
              // Stable per-slot identity: rebinding keeps focus on the same button.
              key={slotId}
              ref={slot === 0 ? primarySlotRef : undefined}
              type='button'
              disabled={disabled}
              aria-disabled={isSaving || undefined}
              data-key-capture={listening ? '' : undefined}
              aria-label={
                listening
                  ? `Press a key for ${label}`
                  : keyLabel
                    ? `${label}: ${keyLabel}. Change key`
                    : `Add a key for ${label}`
              }
              onClick={() => {
                if (isSaving) return;
                if (listening) onCancelCapture();
                else onStartCapture({ action, slot });
              }}
              onKeyDown={listening ? onCaptureKey : undefined}
              onBlur={listening ? onCancelCapture : undefined}
              className={cn(
                KEY_SLOT_CLASS,
                listening
                  ? 'border-(--accent-nav)/70 bg-(--accent-nav)/14 text-white'
                  : key === null
                    ? 'border-transparent bg-transparent px-1.5 text-zinc-500 opacity-0 transition-[opacity,color,background-color] duration-150 group-hover/shortcut:opacity-100 group-focus-within/shortcut:opacity-100 focus-visible:opacity-100 hover:bg-white/[0.07] hover:text-zinc-200 [@media(hover:none)]:opacity-100'
                    : 'border-white/[0.11] bg-[#141418] text-zinc-100 hover:border-white/[0.24] hover:bg-[#1c1c22] hover:text-white',
              )}
            >
              {listening ? (
                <span className='animate-pulse font-sans text-[12px] motion-reduce:animate-none'>
                  Press key…
                </span>
              ) : keyLabel ? (
                keyLabel
              ) : (
                <Plus aria-hidden='true' className='size-3.5' />
              )}
            </button>
          );
        })}
      </div>
    </li>
  );
}
