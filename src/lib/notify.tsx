import { Check, CircleAlert, ClipboardCheck } from 'lucide-react';
import type { ReactNode } from 'react';
import { toast } from 'sonner';
import { RemoteImage } from '@/components/remote-image';
import { cn } from '@/lib/utils';

export interface ActionToastOptions {
  /** Secondary context rendered muted under the label (e.g. the title). */
  detail?: ReactNode;
  icon?: ReactNode;
  /** Poster for the acted-on title — usually still browser-warm, so it paints instantly. */
  thumb?: string;
  tone?: 'default' | 'error';
}

function ActionToast({
  label,
  detail,
  icon,
  thumb,
  tone = 'default',
}: ActionToastOptions & { label: ReactNode }) {
  const isError = tone === 'error';
  const feedbackIcon = isError ? (
    <CircleAlert aria-hidden='true' className='size-4 text-red-300' />
  ) : (
    (icon ?? <Check aria-hidden='true' className='size-4 text-emerald-300' />)
  );
  return (
    <div className='flex w-full items-center gap-2.5 rounded-[10px] border border-white/[0.1] bg-[#17171b]/98 p-2.5 shadow-[0_8px_24px_-10px_rgb(0_0_0/0.65),0_1px_2px_rgb(0_0_0/0.35),inset_0_1px_0_rgb(255_255_255/0.04)]'>
      {thumb ? (
        <RemoteImage
          src={thumb}
          alt=''
          className='h-10 w-7 shrink-0 rounded-[4px] object-cover ring-1 ring-white/10'
        />
      ) : (
        <span
          className={cn(
            'flex size-7 shrink-0 items-center justify-center rounded-md',
            isError ? 'bg-red-400/[0.1]' : 'bg-white/[0.05]',
          )}
        >
          {feedbackIcon}
        </span>
      )}
      <div className='min-w-0 flex-1'>
        <span className='flex items-center gap-2 text-[13px] font-medium leading-5 tracking-[-0.005em] text-white/95'>
          {thumb && <span className='shrink-0'>{feedbackIcon}</span>}
          <span className='truncate'>{label}</span>
        </span>
        {detail ? (
          <span
            className={cn(
              'mt-0.5 block text-[12px] leading-4 text-zinc-400',
              'break-words',
              isError ? 'line-clamp-3' : 'line-clamp-2',
            )}
          >
            {detail}
          </span>
        ) : null}
      </div>
    </div>
  );
}

interface CopyTextFeedback {
  /** Omit when the trigger shows its own copied state. */
  success?: string;
  successDetail?: string;
  failure?: string;
}

export async function copyText(
  text: string,
  { success, successDetail, failure = 'Could not copy link' }: CopyTextFeedback = {},
): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    if (success) {
      notifyAction(success, {
        detail: successDetail,
        icon: <ClipboardCheck aria-hidden='true' className='size-4 text-emerald-300' />,
      });
    }
    return true;
  } catch {
    notifyAction(failure, { tone: 'error' });
    return false;
  }
}

export function notifyAction(label: ReactNode, options?: ActionToastOptions) {
  return toast.custom(() => <ActionToast label={label} {...options} />, {
    // Failures carry a reason worth reading; confirmations should clear quickly.
    duration: options?.tone === 'error' ? 4500 : 2600,
    // Sonner owns entrance, exit, stacking and reduced motion; the card only paints chrome.
    unstyled: true,
    style: { left: 0, right: 0 },
  });
}
