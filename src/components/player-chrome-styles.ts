export const CHROME_ICON_CLASS = 'h-[22px] w-[22px]';
export const CHROME_ICON_STROKE = 2.25;

/** One owner so top chrome, controls row, and selector triggers cannot drift. */
export const CHROME_ICON_BUTTON_CLASS =
  'flex h-10 w-10 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white transition-colors hover:bg-white/12 aria-expanded:bg-white/15 aria-expanded:hover:bg-white/15 active:scale-95 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40 disabled:opacity-35 disabled:pointer-events-none motion-reduce:transition-none motion-reduce:active:scale-100 [&_svg]:drop-shadow-[0_1px_1px_rgba(0,0,0,0.45)]';

/** Neutral, calm icon trigger for controls-row popovers (Audio, Subtitles) without press bounce. */
export const CHROME_TRACK_TRIGGER_CLASS =
  'flex h-10 w-10 shrink-0 cursor-pointer items-center justify-center rounded-lg text-white transition-colors duration-150 hover:bg-white/12 aria-expanded:bg-white/15 aria-expanded:hover:bg-white/15 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40 disabled:opacity-35 disabled:pointer-events-none motion-reduce:transition-none [&_svg]:drop-shadow-[0_1px_1px_rgba(0,0,0,0.45)]';

/** Chrome reveal: a quick decelerating entrance and a slightly longer exit, so hiding reads as a dissolve, not a cut. */
export const CHROME_ENTER_TIMING_CLASS = 'duration-200 ease-[cubic-bezier(0.22,1,0.36,1)]';
export const CHROME_EXIT_TIMING_CLASS = 'duration-[420ms] ease-[cubic-bezier(0.4,0,0.2,1)]';

export const CHROME_PILL_CLASS = 'flex min-h-12 shrink-0 items-center gap-0.5 p-1';

/** Title-row controls stay legible against the video scrim. */
export const CHROME_CORNER_BUTTON_CLASS =
  'flex h-12 w-12 shrink-0 cursor-pointer items-center justify-center rounded-lg bg-black/25 text-white transition-colors duration-150 hover:bg-black/50 active:scale-95 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40 motion-reduce:transition-none motion-reduce:active:scale-100';

/** Obsidian surface for controls-row popovers (speed, audio, subtitles); callers add width. */
export const CHROME_POPOVER_CLASS =
  // Exit stays instant: a fading layer over the video would swallow the next click.
  // Solid near-opaque fill avoids wasted backdrop-blur over the native D3D11 HWND.
  'rounded-xl border border-white/[0.11] bg-[#0c0c10]/[0.98] p-1.5 text-zinc-100 shadow-[0_24px_60px_-12px_rgb(0_0_0/0.92),inset_0_1px_0_rgb(255_255_255/0.07)] data-[state=open]:duration-150 data-[state=closed]:animate-none! motion-reduce:animate-none! motion-reduce:transition-none';

export const CHROME_MENU_HEADING_CLASS =
  'px-2 py-1 text-[12px] font-semibold tracking-[0.01em] text-zinc-300';

export const CHROME_MENU_ROW_FOCUS_CLASS =
  'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-white/30';

export const CHROME_MENU_ITEM_SELECTED_CLASS =
  'bg-[rgb(var(--accent-act-rgb)/0.13)] text-white ring-1 ring-inset ring-[rgb(var(--accent-act-rgb)/0.28)]';
export const CHROME_MENU_ITEM_IDLE_CLASS = 'text-zinc-300 hover:bg-white/[0.06] hover:text-white';

/** Outlined square for menu steppers and resets, matching the Settings stepper. */
export const CHROME_MENU_STEP_BUTTON_CLASS = `${CHROME_MENU_ROW_FOCUS_CLASS} flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg border border-white/[0.09] bg-white/[0.03] text-zinc-300 transition-colors duration-150 hover:border-white/[0.18] hover:bg-white/[0.09] hover:text-white aria-disabled:cursor-default aria-disabled:opacity-35 aria-disabled:hover:border-white/[0.09] aria-disabled:hover:bg-white/[0.03] aria-disabled:hover:text-zinc-300 motion-reduce:transition-none`;

export const CHROME_MENU_INDICATOR_CLASS = 'flex h-5 w-5 shrink-0 items-center justify-center';

export const CHROME_VALUE_BUBBLE_CLASS =
  'whitespace-nowrap rounded-md bg-black/85 px-2 py-1 text-[12px] font-semibold leading-none tracking-tight tabular-nums text-white shadow-lg ring-1 ring-white/10';

/** Round close button for full-surface player overlays (shortcuts, episodes). */
export const CHROME_CLOSE_BUTTON_CLASS =
  'flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-full text-zinc-400 transition-colors hover:bg-white/10 hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/40 motion-reduce:transition-none';
