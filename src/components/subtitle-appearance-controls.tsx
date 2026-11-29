import { Check, ChevronDown, ChevronsUpDown } from 'lucide-react';
import { type CSSProperties, useRef, useState } from 'react';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
  RadioDropdownItem,
} from '@/components/ui/dropdown-menu';
import type { SubtitleColor, SubtitleEdge, SubtitleFont } from '@/lib/api';
import {
  SUBTITLE_COLOR_OPTIONS,
  SUBTITLE_EDGE_OPTIONS,
  SUBTITLE_FONT_OPTIONS,
} from '@/lib/player-track-utils';
import { cn } from '@/lib/utils';

interface SubtitleAppearancePatch {
  subtitleFont?: SubtitleFont;
  subtitleColor?: SubtitleColor;
  subtitleEdge?: SubtitleEdge;
  subtitleBold?: boolean;
  subtitleItalic?: boolean;
}

// One geometry for the two pickers and the B/I toggles — the row reads as a single strip.
const CONTROL_CLASS =
  'flex shrink-0 cursor-pointer items-center justify-center gap-1 rounded-lg border border-white/[0.09] bg-white/[0.03] text-zinc-400 shadow-[inset_0_1px_0_rgb(255_255_255/0.04)] transition-colors duration-150 hover:border-white/[0.15] hover:bg-white/[0.07] hover:text-white focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-(--accent-nav) disabled:cursor-wait disabled:opacity-35 motion-reduce:transition-none';
const CONTROL_OPEN_CLASS = 'border-white/[0.16] bg-white/[0.08] text-white hover:bg-white/[0.08]';
const CONTROL_PRESSED_CLASS =
  'border-white/[0.18] bg-white/[0.12] text-white hover:bg-white/[0.15] hover:text-white';
const LIST_ITEM_CLASS =
  'flex min-w-0 cursor-pointer items-center gap-1.5 rounded-md px-2 text-left transition-colors duration-150 hover:bg-white/[0.07] focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-(--accent-nav) motion-reduce:transition-none';

function previewStyle(
  font: SubtitleFont,
  color: SubtitleColor,
  edge: SubtitleEdge,
  bold: boolean,
  italic: boolean,
): CSSProperties {
  const style: CSSProperties = {
    color: SUBTITLE_COLOR_OPTIONS.find((option) => option.value === color)?.hex ?? '#ffffff',
  };
  const fontFamily = SUBTITLE_FONT_OPTIONS.find((option) => option.value === font)?.fontFamily;
  if (fontFamily) style.fontFamily = fontFamily;
  if (bold) style.fontWeight = 700;
  if (italic) style.fontStyle = 'italic';
  if (edge === 'outline') {
    style.textShadow =
      '1px 0 0 rgba(0,0,0,0.9), -1px 0 0 rgba(0,0,0,0.9), 0 1px 0 rgba(0,0,0,0.9), 0 -1px 0 rgba(0,0,0,0.9)';
  } else if (edge === 'thick') {
    style.textShadow =
      '2px 0 0 #000, -2px 0 0 #000, 0 2px 0 #000, 0 -2px 0 #000, 1.4px 1.4px 0 #000, -1.4px 1.4px 0 #000, 1.4px -1.4px 0 #000, -1.4px -1.4px 0 #000';
  } else if (edge === 'shadow') {
    style.textShadow = '2px 2px 4px rgba(0,0,0,0.9)';
  } else if (edge === 'box') {
    style.backgroundColor = 'rgba(0,0,0,0.7)';
    style.borderRadius = 4;
    style.padding = '0.08em 0.4em';
    style.boxDecorationBreak = 'clone';
    style.WebkitBoxDecorationBreak = 'clone';
  }
  return style;
}

/**
 * Inline drill-down instead of a native `<select>` (WebView2 paints its popup white and
 * unstyleable) or a nested popper (which would dismiss the player popover it sits in).
 */
function OptionList<Value extends string>({
  label,
  onChange,
  options,
  value,
}: {
  label: string;
  onChange: (value: Value) => void;
  options: readonly { value: Value; label: string; fontFamily?: string }[];
  value: Value;
}) {
  return (
    <div
      role='group'
      aria-label={label}
      className='player-menu-swap scrollbar-hide grid max-h-32 grid-cols-2 gap-0.5 overflow-y-auto rounded-lg border border-white/[0.07] bg-black/25 p-1'
    >
      {options.map((option) => {
        const isSelected = option.value === value;
        return (
          <button
            key={option.value}
            type='button'
            aria-pressed={isSelected}
            style={{ fontFamily: option.fontFamily }}
            onClick={() => onChange(option.value)}
            className={cn(
              LIST_ITEM_CLASS,
              'h-8 text-[13px]',
              isSelected ? 'bg-white/[0.1] text-white' : 'text-zinc-300',
            )}
          >
            <Check
              aria-hidden='true'
              strokeWidth={2.5}
              className={cn('h-3 w-3 shrink-0 text-(--accent-nav)', !isSelected && 'invisible')}
            />
            <span className='truncate'>{option.label}</span>
          </button>
        );
      })}
    </div>
  );
}

function SubtitleSelect<Value extends string>({
  label,
  ariaLabel,
  value,
  options,
  disabled,
  onChange,
}: {
  label: string;
  ariaLabel: string;
  value: Value;
  options: readonly { value: Value; label: string; fontFamily?: string; hex?: string }[];
  disabled: boolean;
  onChange: (value: Value) => void;
}) {
  const selected = options.find((option) => option.value === value);
  const valueLabel = selected?.label ?? value;
  return (
    <div className='min-w-0 space-y-1.5'>
      <span className='block text-[12px] font-medium text-zinc-400'>{label}</span>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button
            type='button'
            aria-label={`${ariaLabel}: ${valueLabel}`}
            title={valueLabel}
            disabled={disabled}
            className='flex h-10 w-full min-w-0 items-center gap-2 rounded-md border border-white/[0.09] bg-[#0c0c0f] px-3 text-left text-[13.5px] font-medium text-zinc-200 transition-colors hover:border-white/[0.17] hover:bg-[#141418] hover:text-white focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-(--accent-nav) disabled:opacity-40 data-[state=open]:border-white/[0.2] data-[state=open]:bg-[#141418] motion-reduce:transition-none'
          >
            {selected?.hex && (
              <span
                aria-hidden='true'
                className='size-2.5 shrink-0 rounded-full ring-1 ring-white/20'
                style={{ backgroundColor: selected.hex }}
              />
            )}
            <span className='min-w-0 flex-1 truncate'>{valueLabel}</span>
            <ChevronsUpDown aria-hidden='true' className='size-4 shrink-0 text-zinc-500' />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align='start'
          className='max-h-[min(18rem,var(--radix-dropdown-menu-content-available-height))] min-w-36'
        >
          {options.map((option) => (
            <RadioDropdownItem
              key={option.value}
              checked={option.value === value}
              style={{ fontFamily: option.fontFamily }}
              onSelect={() => {
                if (option.value !== value) onChange(option.value);
              }}
              className='gap-2 rounded-sm text-[13px]'
            >
              {option.hex && (
                <span
                  aria-hidden='true'
                  className='size-3 shrink-0 rounded-full ring-1 ring-white/20'
                  style={{ backgroundColor: option.hex }}
                />
              )}
              {option.label}
            </RadioDropdownItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}

export function SubtitleAppearanceControls({
  subtitleFont,
  subtitleColor,
  subtitleEdge,
  subtitleBold,
  subtitleItalic,
  disabled = false,
  compact = false,
  onPatch,
}: {
  subtitleFont: SubtitleFont;
  subtitleColor: SubtitleColor;
  subtitleEdge: SubtitleEdge;
  subtitleBold: boolean;
  subtitleItalic: boolean;
  disabled?: boolean;
  compact?: boolean;
  onPatch: (patch: SubtitleAppearancePatch) => void;
}) {
  const [menu, setMenu] = useState<'font' | 'edge'>('font');
  const [menuOpen, setMenuOpen] = useState(false);
  const pickerRef = useRef<HTMLButtonElement>(null);
  const selectedFont = SUBTITLE_FONT_OPTIONS.find((option) => option.value === subtitleFont);
  const selectedEdge = SUBTITLE_EDGE_OPTIONS.find((option) => option.value === subtitleEdge);
  // The panel keeps its last menu mounted so collapsing animates instead of popping.
  const toggle = (next: 'font' | 'edge') => {
    if (menuOpen && menu === next) {
      setMenuOpen(false);
      return;
    }
    setMenu(next);
    setMenuOpen(true);
  };

  const picker = (target: 'font' | 'edge', label: string, valueLabel: string) => (
    <button
      type='button'
      ref={menu === target ? pickerRef : undefined}
      aria-expanded={menuOpen && menu === target}
      aria-label={`${label}: ${valueLabel}`}
      disabled={disabled}
      onClick={() => toggle(target)}
      className={cn(
        CONTROL_CLASS,
        'h-8 min-w-0 justify-between border-transparent bg-white/[0.06] pl-3 pr-1.5 text-[13px] text-zinc-100',
        menuOpen && menu === target && CONTROL_OPEN_CLASS,
      )}
    >
      <span className='truncate'>{valueLabel}</span>
      <ChevronDown
        aria-hidden='true'
        className={cn(
          'h-3.5 w-3.5 shrink-0 text-zinc-500 transition-transform duration-200 motion-reduce:transition-none',
          menuOpen && menu === target && 'rotate-180',
        )}
      />
    </button>
  );

  const closeMenu = () => {
    pickerRef.current?.focus();
    setMenuOpen(false);
  };
  const emphasisOptions = [
    ['Bold subtitles', subtitleBold, { subtitleBold: !subtitleBold }, 'font-bold', 'B'],
    [
      'Italic subtitles',
      subtitleItalic,
      { subtitleItalic: !subtitleItalic },
      'font-serif italic',
      'I',
    ],
  ] as const;
  const emphasisButtons = emphasisOptions.map(([label, pressed, patch, glyphClass, glyph]) => (
    <button
      key={label}
      type='button'
      aria-pressed={pressed}
      aria-label={label}
      disabled={disabled}
      onClick={() => onPatch(patch)}
      className={
        compact
          ? cn(
              CONTROL_CLASS,
              'size-8 border-transparent bg-white/[0.06] text-[13px]',
              pressed && CONTROL_PRESSED_CLASS,
            )
          : cn(
              'flex size-10 items-center justify-center text-[14px] text-zinc-400 transition-colors hover:bg-white/[0.06] hover:text-white focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-(--accent-nav) disabled:opacity-40 motion-reduce:transition-none',
              pressed && 'bg-(--accent-nav)/16 text-white',
            )
      }
    >
      <span aria-hidden='true' className={glyphClass}>
        {glyph}
      </span>
    </button>
  ));
  const fontPicker = picker('font', 'Subtitle font', selectedFont?.label ?? subtitleFont);
  const edgePicker = picker('edge', 'Subtitle edge style', selectedEdge?.label ?? subtitleEdge);
  const sampleStyle = previewStyle(
    subtitleFont,
    subtitleColor,
    subtitleEdge,
    subtitleBold,
    subtitleItalic,
  );

  if (!compact) {
    return (
      <div className='space-y-2.5'>
        <div
          aria-hidden='true'
          className='relative flex h-14 w-full items-center justify-center overflow-hidden rounded-md border border-white/[0.08] bg-linear-to-b from-[#13151c] to-[#07080b] px-4'
        >
          <span
            className='relative truncate text-center text-[15px] leading-snug'
            style={sampleStyle}
          >
            We are running out of time.
          </span>
        </div>
        <div className='grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)_auto] items-end gap-2'>
          <SubtitleSelect
            label='Font'
            ariaLabel='Subtitle font'
            value={subtitleFont}
            options={SUBTITLE_FONT_OPTIONS}
            disabled={disabled}
            onChange={(value) => onPatch({ subtitleFont: value })}
          />
          <SubtitleSelect
            label='Edge'
            ariaLabel='Subtitle edge style'
            value={subtitleEdge}
            options={SUBTITLE_EDGE_OPTIONS}
            disabled={disabled}
            onChange={(value) => onPatch({ subtitleEdge: value })}
          />
          <SubtitleSelect
            label='Color'
            ariaLabel='Subtitle color'
            value={subtitleColor}
            options={SUBTITLE_COLOR_OPTIONS}
            disabled={disabled}
            onChange={(value) => onPatch({ subtitleColor: value })}
          />
          <div className='shrink-0 space-y-1.5'>
            <span className='block text-[12px] font-medium text-zinc-400'>Style</span>
            <div
              role='group'
              aria-label='Subtitle emphasis'
              className='flex shrink-0 divide-x divide-white/[0.09] overflow-hidden rounded-md border border-white/[0.09] bg-[#0c0c0f]'
            >
              {emphasisButtons}
            </div>
          </div>
        </div>
        <p className='text-[12px] leading-snug text-zinc-500'>
          Styled (ASS) subtitles keep their original appearance.
        </p>
      </div>
    );
  }

  return (
    <div className='space-y-2'>
      <div
        aria-hidden='true'
        className='relative flex h-12 items-center justify-center overflow-hidden rounded-lg border border-white/[0.06] bg-[#050608] px-3'
      >
        <span
          className='pointer-events-none absolute inset-0'
          style={{
            background: 'linear-gradient(180deg, rgba(24,28,36,0.55) 0%, rgba(7,8,11,0.92) 100%)',
          }}
        />
        <span className='pointer-events-none absolute inset-x-0 bottom-0 h-2/3 bg-linear-to-t from-black/75 via-black/25 to-transparent' />
        <span
          className='relative truncate text-center text-[14.5px] leading-snug'
          style={sampleStyle}
        >
          We are running out of time.
        </span>
      </div>
      <div className='grid grid-cols-[minmax(0,1.25fr)_minmax(0,0.85fr)_auto_auto] items-center gap-1.5'>
        {fontPicker}
        {edgePicker}
        {emphasisButtons}
      </div>
      <div
        className={cn(
          'grid transition-[grid-template-rows,margin-top] duration-200 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none',
          menuOpen ? 'mt-2 grid-rows-[1fr]' : 'mt-0 grid-rows-[0fr]',
        )}
      >
        <div className='min-h-0 overflow-hidden' inert={!menuOpen || disabled}>
          {menu === 'font' ? (
            <OptionList
              label='Subtitle font'
              value={subtitleFont}
              options={SUBTITLE_FONT_OPTIONS}
              onChange={(value) => {
                onPatch({ subtitleFont: value });
                closeMenu();
              }}
            />
          ) : (
            <OptionList
              label='Subtitle edge style'
              value={subtitleEdge}
              options={SUBTITLE_EDGE_OPTIONS}
              onChange={(value) => {
                onPatch({ subtitleEdge: value });
                closeMenu();
              }}
            />
          )}
        </div>
      </div>
      <div>
        <div
          role='group'
          aria-label='Subtitle color'
          className='flex flex-wrap items-center gap-1.5'
        >
          {SUBTITLE_COLOR_OPTIONS.map((option) => {
            const isSelected = subtitleColor === option.value;
            return (
              <button
                key={option.value}
                type='button'
                aria-label={`Subtitle color: ${option.label}`}
                title={option.label}
                aria-pressed={isSelected}
                disabled={disabled}
                onClick={() => onPatch({ subtitleColor: option.value })}
                className={cn(
                  'size-4 cursor-pointer rounded-full shadow-[inset_0_0_0_1px_rgba(0,0,0,0.35)] transition-[filter,box-shadow] duration-100 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-(--accent-nav) disabled:cursor-wait disabled:opacity-35 motion-reduce:transition-none',
                  isSelected
                    ? 'ring-2 ring-white/85 ring-offset-2 ring-offset-zinc-950'
                    : 'hover:brightness-125',
                )}
                style={{ backgroundColor: option.hex }}
              />
            );
          })}
        </div>
      </div>
      <p className='text-[11px] leading-snug text-zinc-500'>
        Plain-text subtitles only. Styled (ASS) subtitles keep their own look.
      </p>
    </div>
  );
}
