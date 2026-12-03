import type { ShortcutRow } from '@/lib/player-keybindings';
import { cn } from '@/lib/utils';

const SHORTCUT_KEY_CLASS =
  'inline-flex h-8 min-w-8 items-center justify-center rounded-[5px] border border-white/[0.1] bg-[#141418] px-2.5 font-mono text-[12.5px] font-medium leading-none text-zinc-200';

export function ShortcutTable({
  shortcuts,
  className,
  idPrefix,
}: {
  shortcuts: ShortcutRow[];
  className?: string;
  idPrefix?: string;
}) {
  return (
    <dl className={cn('grid gap-x-8 @xl:grid-cols-2', className)}>
      {shortcuts.map(({ label, keys }, index) => (
        <div
          key={label}
          id={idPrefix ? `${idPrefix}-${index}` : undefined}
          className='flex min-h-10 items-center justify-between gap-4 py-1.5'
        >
          <dt className='truncate text-[14px] font-normal text-zinc-300'>{label}</dt>
          <dd className='flex shrink-0 items-center gap-1.5'>
            {keys.map((key) => (
              <kbd key={key} className={SHORTCUT_KEY_CLASS}>
                {key}
              </kbd>
            ))}
          </dd>
        </div>
      ))}
    </dl>
  );
}
