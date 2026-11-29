import { ChevronsUpDown, type LucideIcon } from 'lucide-react';
import type { ComponentProps, ReactNode } from 'react';
import { PageSectionHeader } from '@/components/page-section';
import { RetryBanner } from '@/components/retry-banner';
import { Button } from '@/components/ui/button';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
  RadioDropdownItem,
} from '@/components/ui/dropdown-menu';
import { cn } from '@/lib/utils';

export { Switch as SettingsSwitch } from '@/components/ui/switch';

export function SettingsQueryError({
  query,
  message,
  className,
}: {
  query: {
    isError: boolean;
    isFetching: boolean;
    isFetched: boolean;
    isPending: boolean;
    isPlaceholderData: boolean;
    refetch: () => Promise<unknown>;
  };
  message: string;
  className?: string;
}) {
  if (!query.isError && !(query.isFetched && (query.isPending || query.isPlaceholderData)))
    return null;
  return (
    <RetryBanner
      className={className}
      message={message}
      isRetrying={query.isFetching}
      onRetry={() => void query.refetch()}
    />
  );
}

/** Plain status text for a group header's action slot — no chip chrome. */
export const SETTINGS_HEADER_STATUS_CLASS =
  'block pt-0.5 text-[14px] font-medium leading-5 tabular-nums text-zinc-400';

/** Quiet outline treatment for Settings controls; callers own size. */
export const SETTINGS_OUTLINE_BUTTON_CLASS =
  'rounded-md border-white/[0.09] bg-[#0c0c0f] font-medium text-zinc-200 shadow-none hover:border-white/[0.17] hover:bg-[#141418] hover:text-white';

/** Small uppercase caption that groups rows inside one card. */
export const SETTINGS_CAPTION_CLASS =
  'text-[12px] font-semibold uppercase leading-4 tracking-[0.09em] text-zinc-400';

export const SETTINGS_INSET_SURFACE_CLASS = 'rounded-md border border-white/[0.08] bg-[#09090b]';

/** Shared `SettingsRow` shells — used directly by rows with a custom label slot (clear-records). */
export const SETTINGS_ROW_CLASS =
  'group/row flex flex-wrap items-center justify-between gap-x-4 gap-y-2.5 py-3 first:pt-0 last:pb-0';
export const SETTINGS_ROW_DESCRIPTION_CLASS =
  'mt-0.5 block max-w-[52ch] text-[13.5px] leading-relaxed text-zinc-400';

export function settingsControlId(label: string) {
  return `setting-${label.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`;
}

export { PageSection as SettingsGroup } from '@/components/page-section';

export function SettingsGroupHeader(props: ComponentProps<typeof PageSectionHeader>) {
  return <PageSectionHeader {...props} />;
}

export function SettingsCard({ className, ...props }: ComponentProps<'div'>) {
  return (
    <div
      {...props}
      className={cn(
        'relative min-w-0 overflow-hidden rounded-lg border border-white/[0.085] bg-[#0c0c0f]',
        className,
      )}
    />
  );
}

export function SettingsBody({
  children,
  className,
  rows = false,
}: {
  children: ReactNode;
  className?: string;
  rows?: boolean;
}) {
  return (
    <div className={cn('px-4 py-3.5 sm:px-5', rows && 'divide-y divide-white/[0.055]', className)}>
      {children}
    </div>
  );
}

/**
 * Row chrome only — deliberately not a <label>. A label wrapping the control
 * makes every click on the title or description activate it, which reads as an
 * over-sensitive row. Controls own their own accessible name instead.
 */
export function SettingsRow({
  children,
  className,
  description,
  descriptionId,
  icon: Icon,
  label,
}: {
  children: ReactNode;
  className?: string;
  description?: string;
  descriptionId?: string;
  icon?: LucideIcon;
  label: string;
}) {
  return (
    <div id={settingsControlId(label)} className={cn(SETTINGS_ROW_CLASS, className)}>
      <div className='flex min-w-0 flex-1 basis-32 items-center gap-3'>
        {Icon ? (
          <Icon
            aria-hidden='true'
            className='size-[18px] shrink-0 text-zinc-400 transition-colors duration-150 group-hover/row:text-zinc-200 motion-reduce:transition-none'
            strokeWidth={1.75}
          />
        ) : null}
        <div className='min-w-0'>
          <span className='block text-[15px] font-medium leading-snug text-zinc-100'>{label}</span>
          {description ? (
            <span id={descriptionId} className={SETTINGS_ROW_DESCRIPTION_CLASS}>
              {description}
            </span>
          ) : null}
        </div>
      </div>
      <div className='min-w-0 max-w-full shrink-0 [&>button]:max-w-full'>{children}</div>
    </div>
  );
}

export function SettingsSelect<Value extends string | number>({
  ariaLabel,
  disabled,
  onChange,
  options,
  value,
  valueLabel,
}: {
  ariaLabel: string;
  disabled?: boolean;
  onChange: (value: Value) => void;
  options: readonly { value: Value; label: string }[];
  value: Value;
  valueLabel: string;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant='outline'
          aria-label={`${ariaLabel}: ${valueLabel}`}
          disabled={disabled}
          className={cn(
            'group/select h-10 min-w-32 max-w-[min(11rem,100%)] justify-between gap-2.5 px-3.5 text-[14px] shadow-none',
            SETTINGS_OUTLINE_BUTTON_CLASS,
          )}
        >
          <span title={valueLabel} className='truncate'>
            {valueLabel}
          </span>
          <ChevronsUpDown
            aria-hidden='true'
            className='size-4 shrink-0 text-zinc-500 transition-colors duration-150 group-hover/select:text-zinc-300 group-data-[state=open]/select:text-zinc-200 motion-reduce:transition-none'
          />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align='end'
        className='max-h-[min(20rem,var(--radix-dropdown-menu-content-available-height))] min-w-40'
      >
        {options.map((option) => (
          <RadioDropdownItem
            key={option.value}
            checked={option.value === value}
            checkClassName='h-4 w-4 text-white'
            onSelect={() => {
              if (option.value !== value) onChange(option.value);
            }}
            className='cursor-pointer gap-2.5 px-3 py-2 text-sm text-zinc-200'
          >
            {option.label}
          </RadioDropdownItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
