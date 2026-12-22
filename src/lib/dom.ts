import type { KeyboardEvent } from 'react';

/** Elements that own text input — a focused one consumes keys itself. */
const EDITABLE_TARGET_SELECTOR = 'input, textarea, select, [contenteditable="true"]';

/** Radix popper content mounts under this wrapper attribute — a focused layer owns its keys. */
export const RADIX_POPPER_CONTENT_SELECTOR = '[data-radix-popper-content-wrapper]';

/** An open Radix dialog/popover. */
export const OPEN_DIALOG_SELECTOR = '[role="dialog"][data-state="open"]';

/** Focus + select the Search page box (`data-search-input`); no-op off it. */
export function focusSearchInput(): void {
  const input = document.querySelector<HTMLInputElement>('[data-search-input]');
  input?.focus();
  input?.select();
}

/** Editable-text check; `extraSelector` folds in site-specific interactive targets (popper layers, mini-player controls). */
export function isEditableTarget(target: EventTarget | null, extraSelector?: string): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return (
    target.isContentEditable ||
    !!target.closest(
      extraSelector ? `${EDITABLE_TARGET_SELECTOR}, ${extraSelector}` : EDITABLE_TARGET_SELECTOR,
    )
  );
}

export function isKeyCaptureTarget(target: EventTarget | null, key?: string): boolean {
  return (
    [target, document.activeElement].some(
      (element) => element instanceof Element && !!element.closest('[data-key-capture]'),
    ) ||
    (key === 'Escape' && document.querySelector('[data-escape-capture]') !== null)
  );
}

/** True when a key press is unmodified, unhandled, and outside an IME composition. */
export function isPlainKeyEvent(event: KeyboardEvent): boolean {
  return !(
    event.defaultPrevented ||
    event.altKey ||
    event.ctrlKey ||
    event.metaKey ||
    event.shiftKey ||
    event.nativeEvent.isComposing
  );
}

const LIST_STEPS = new Map([
  ['ArrowDown', 1],
  ['ArrowUp', -1],
  ['PageDown', 8],
  ['PageUp', -8],
]);

/** Navigate the full list, including unmounted rows. Pack headers never take focus. */
export function rovingListTarget(
  event: KeyboardEvent,
  index: number,
  count: number,
  canFocus?: (index: number) => boolean,
): number | null {
  if (!count || !isPlainKeyEvent(event)) return null;
  let step = LIST_STEPS.get(event.key);
  if (event.key === 'Home') {
    index = -1;
    step = 1;
  } else if (event.key === 'End') {
    index = count;
    step = -1;
  }
  if (!step) return null;
  event.preventDefault();
  event.stopPropagation();
  const direction = Math.sign(step);
  for (let next = index + direction; next >= 0 && next < count; next += direction) {
    if (canFocus && !canFocus(next)) continue;
    index = next;
    step -= direction;
    if (!step) break;
  }
  return index >= 0 && index < count ? index : null;
}

/** Shared arrow/Home/End navigation for roving radio groups and tabs. */
export function handleRovingGroupKeyDown(
  event: KeyboardEvent<HTMLButtonElement>,
  role: 'radio' | 'tab' = 'radio',
): void {
  if (!isPlainKeyEvent(event)) return;
  if (!['ArrowRight', 'ArrowDown', 'ArrowLeft', 'ArrowUp', 'Home', 'End'].includes(event.key))
    return;
  const buttons = Array.from(
    event.currentTarget
      .closest(role === 'tab' ? '[role="tablist"]' : '[role="radiogroup"]')
      ?.querySelectorAll<HTMLButtonElement>(
        `button[role="${role}"]:not(:disabled):not([aria-disabled="true"])`,
      ) ?? [],
  );
  const index = buttons.indexOf(event.currentTarget);
  if (index < 0) return;
  let nextIndex: number;
  if (event.key === 'ArrowRight' || event.key === 'ArrowDown')
    nextIndex = (index + 1) % buttons.length;
  else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp')
    nextIndex = (index - 1 + buttons.length) % buttons.length;
  else if (event.key === 'Home') nextIndex = 0;
  else if (event.key === 'End') nextIndex = buttons.length - 1;
  else return;
  event.preventDefault();
  if (nextIndex === index) return;
  buttons[nextIndex]!.focus({ preventScroll: true });
  buttons[nextIndex]!.click();
}

/** Run `onMounted` with the first `selector` match, retrying one frame for virtual rows. */
export function whenRowMounted(
  getContainer: () => ParentNode | null,
  selector: string,
  onMounted: (row: HTMLElement) => void,
): void {
  let retried = false;
  const attempt = () => {
    const row = getContainer()?.querySelector<HTMLElement>(selector);
    if (row) onMounted(row);
    else if (!retried) {
      retried = true;
      requestAnimationFrame(attempt);
    }
  };
  requestAnimationFrame(attempt);
}
