import type { LucideIcon } from 'lucide-react';
import type { ComponentProps, ReactNode } from 'react';
import { cn } from '@/lib/utils';

/** Elevated content surface for page panels. */
export function PageCard({ children, className, ...props }: ComponentProps<'div'>) {
  return (
    <div
      {...props}
      className={cn(
        'relative min-w-0 overflow-hidden rounded-lg border border-white/[0.085] bg-[#0c0c0f] transition-colors duration-200 hover:border-white/[0.12] motion-reduce:transition-none',
        className,
      )}
    >
      {children}
    </div>
  );
}

/** Flat section wrapper — the header hangs above the card instead of inside it. */
export function PageSection({ children, className, ...props }: ComponentProps<'section'>) {
  return (
    <section {...props} className={cn('min-w-0', className)}>
      {children}
    </section>
  );
}

export function PageSectionHeader({
  action,
  description,
  icon: Icon,
  iconClassName,
  title,
}: {
  action?: ReactNode;
  description?: string;
  icon?: LucideIcon;
  iconClassName?: string;
  title: string;
}) {
  return (
    <div className='flex flex-wrap items-start justify-between gap-3 px-0.5 pb-2.5'>
      <div className='flex min-w-0 flex-1 basis-48 items-start gap-2.5'>
        {Icon ? (
          <span
            aria-hidden='true'
            className={cn(
              'flex shrink-0 items-center justify-center',
              iconClassName ? cn('size-9', iconClassName) : 'mt-[3px] size-5',
            )}
          >
            <Icon className='size-[18px] text-(--accent-nav)' strokeWidth={1.85} />
          </span>
        ) : null}
        <div className='min-w-0 flex-1 self-center'>
          <h3 className='text-[16.5px] font-semibold tracking-tight text-white'>{title}</h3>
          {description ? (
            <p className='mt-0.5 block max-w-[64ch] text-[13.5px] leading-relaxed text-zinc-400'>
              {description}
            </p>
          ) : null}
        </div>
      </div>
      {action ? <div className='shrink-0'>{action}</div> : null}
    </div>
  );
}
