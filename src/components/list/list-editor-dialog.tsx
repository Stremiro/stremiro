import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Loader2 } from 'lucide-react';
import { type RefObject, useEffect, useEffectEvent, useId, useRef, useState } from 'react';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { useMountedRef } from '@/hooks/use-mounted-ref';
import { api, getListErrorMessage, type UserList } from '@/lib/api';
import { notifyAction } from '@/lib/notify';
import { invalidateListMetadataQueries, invalidateListQueries } from '@/lib/query-invalidation';
import { cn } from '@/lib/utils';
import { DEFAULT_LIST_ICON, LIST_ICONS, ListIconTile } from './list-icons';

interface ListEditorValues {
  icon: string;
  name: string;
}

interface ListEditorDialogProps {
  initialIcon?: string;
  initialName: string;
  isPending: boolean;
  onOpenChange: (open: boolean) => void;
  onSubmit: (values: ListEditorValues) => void;
  open: boolean;
  returnFocusRef?: RefObject<HTMLElement | null>;
  submitLabel: string;
  submitReady: (values: { icon: string; trimmedName: string }) => boolean;
  title: string;
}

function ListEditorDialog({
  initialIcon = DEFAULT_LIST_ICON,
  initialName,
  isPending,
  onOpenChange,
  onSubmit,
  open,
  returnFocusRef,
  submitLabel,
  submitReady,
  title,
}: ListEditorDialogProps) {
  const contentRef = useRef<HTMLDivElement>(null);
  const nameInputRef = useRef<HTMLInputElement>(null);
  const [name, setName] = useState(initialName);
  const [selectedIcon, setSelectedIcon] = useState(initialIcon);
  const nameInputId = useId();
  const resetDraft = useEffectEvent(() => {
    setName(initialName);
    setSelectedIcon(initialIcon);
  });

  useEffect(() => {
    if (!open) return;
    resetDraft();
  }, [open]);

  const trimmedName = name.trim();
  const nameLength = [...name].length;
  const canSubmit = nameLength <= 64 && submitReady({ icon: selectedIcon, trimmedName });

  const handleSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    if (!canSubmit || isPending) return;
    onSubmit({ icon: selectedIcon, name: trimmedName });
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(nextOpen) => {
        if (!isPending) onOpenChange(nextOpen);
      }}
    >
      <DialogContent
        ref={contentRef}
        hideCloseButton={isPending}
        className='sm:max-w-md max-h-[90vh] overflow-y-auto rounded-xl bg-zinc-950 border-white/10 text-zinc-200'
        onOpenAutoFocus={(event) => {
          event.preventDefault();
          (nameInputRef.current ?? contentRef.current)?.focus({ preventScroll: true });
        }}
        onCloseAutoFocus={(event) => {
          const target = returnFocusRef?.current;
          if (target?.isConnected) {
            event.preventDefault();
            target.focus({ preventScroll: true });
          }
        }}
      >
        <DialogHeader>
          <DialogTitle className='text-[15px] font-semibold tracking-tight text-white'>
            {title}
          </DialogTitle>
          <DialogDescription className='text-[13px] leading-relaxed text-zinc-400'>
            A home for your next obsession, favourites, or movie night.
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={handleSubmit} className='space-y-5'>
          <div className='flex items-center gap-3'>
            <ListIconTile iconId={selectedIcon} size='lg' />
            <p
              dir='auto'
              className={cn(
                'min-w-0 truncate text-[15px] font-semibold tracking-tight',
                trimmedName ? 'text-white' : 'text-zinc-500',
              )}
            >
              {trimmedName || 'Give it a name'}
            </p>
          </div>

          <div className='space-y-2'>
            <div className='flex h-4 items-center justify-between'>
              <label htmlFor={nameInputId} className='text-[13px] font-medium text-zinc-300'>
                List name
              </label>
              <span id={`${nameInputId}-count`} className='text-[12px] tabular-nums text-zinc-500'>
                {nameLength}/64
              </span>
            </div>
            <Input
              ref={nameInputRef}
              id={nameInputId}
              aria-describedby={`${nameInputId}-count`}
              value={name}
              onChange={(event) => setName([...event.target.value].slice(0, 64).join(''))}
              placeholder='Weekend cinema'
              className='h-10 rounded-lg bg-white/[0.03] border-white/10 text-[13px] text-white placeholder:text-zinc-600 focus-visible:ring-white/20'
              disabled={isPending}
            />
          </div>

          <div className='space-y-2'>
            <div className='h-4 text-[13px] font-medium leading-4 text-zinc-300'>Icon</div>
            <div role='group' aria-label='List icon' className='grid grid-cols-6 gap-1.5'>
              {LIST_ICONS.map(({ id, label }) => (
                <button
                  key={id}
                  type='button'
                  aria-label={label}
                  aria-pressed={selectedIcon === id}
                  onClick={() => setSelectedIcon(id)}
                  disabled={isPending}
                  className={cn(
                    'flex aspect-square items-center justify-center rounded-lg transition-colors duration-150 motion-reduce:transition-none focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-white/40 disabled:opacity-50',
                    selectedIcon === id
                      ? 'bg-white/[0.08] ring-1 ring-inset ring-white/25'
                      : 'hover:bg-white/[0.04]',
                  )}
                >
                  <ListIconTile iconId={id} />
                </button>
              ))}
            </div>
          </div>

          <DialogFooter className='mt-2 gap-2'>
            <Button
              type='button'
              variant='ghost'
              disabled={isPending}
              onClick={() => onOpenChange(false)}
              className='h-9 text-[13px] text-zinc-400 hover:bg-white/5 hover:text-white'
            >
              Cancel
            </Button>
            <Button
              type='submit'
              disabled={!canSubmit}
              aria-disabled={isPending || undefined}
              aria-busy={isPending || undefined}
              className='relative h-9 min-w-[8.25rem] bg-white text-[13px] font-semibold text-black hover:bg-zinc-200 aria-disabled:cursor-default'
            >
              {isPending && (
                <Loader2
                  aria-hidden='true'
                  className='absolute size-4 animate-spin motion-reduce:animate-none'
                />
              )}
              <span className={cn(isPending && 'opacity-0')}>{submitLabel}</span>
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
interface CreateListDialogProps {
  onCreated?: (list: UserList) => Promise<void> | void;
  onOpenChange: (open: boolean) => void;
  open: boolean;
  returnFocusRef?: RefObject<HTMLElement | null>;
}

export function CreateListDialog({
  open,
  onOpenChange,
  onCreated,
  returnFocusRef,
}: CreateListDialogProps) {
  const queryClient = useQueryClient();
  const mountedRef = useMountedRef();

  const createList = useMutation({
    mutationFn: ({ icon, name }: ListEditorValues) => api.createList(name, icon),
    onSuccess: (newList) => {
      notifyAction('List created', { detail: newList.name });
      // Refresh after any follow-up write (e.g. adding the item) settles, so lists don't refetch empty first.
      void Promise.resolve(onCreated?.(newList)).finally(
        () => void invalidateListQueries(queryClient),
      );
      if (mountedRef.current) onOpenChange(false);
    },
    onError: (error) => {
      notifyAction(getListErrorMessage(error) ?? 'Failed to create list', { tone: 'error' });
      void invalidateListQueries(queryClient);
    },
  });

  return (
    <ListEditorDialog
      initialName=''
      isPending={createList.isPending}
      onOpenChange={onOpenChange}
      onSubmit={(values) => createList.mutate(values)}
      open={open}
      returnFocusRef={returnFocusRef}
      submitLabel='Create List'
      submitReady={({ trimmedName }) => Boolean(trimmedName)}
      title='Create New List'
    />
  );
}

interface RenameListDialogProps {
  list: UserList;
  onOpenChange: (open: boolean) => void;
  open: boolean;
}

export function RenameListDialog({ list, open, onOpenChange }: RenameListDialogProps) {
  const queryClient = useQueryClient();
  const mountedRef = useMountedRef();

  const renameList = useMutation({
    mutationFn: ({ icon, name }: ListEditorValues) => api.renameList(list.id, name, icon),
    onSuccess: (_result, variables) => {
      notifyAction('List updated', { detail: variables.name });
      if (mountedRef.current) onOpenChange(false);
    },
    onError: (error) =>
      notifyAction(getListErrorMessage(error) ?? 'Failed to rename list', { tone: 'error' }),
    onSettled: () => invalidateListMetadataQueries(queryClient),
  });

  return (
    <ListEditorDialog
      initialIcon={list.icon || undefined}
      initialName={list.name}
      isPending={renameList.isPending}
      onOpenChange={onOpenChange}
      onSubmit={(values) => renameList.mutate(values)}
      open={open}
      submitLabel='Save Changes'
      submitReady={({ icon, trimmedName }) =>
        Boolean(trimmedName) && (trimmedName !== list.name || icon !== list.icon)
      }
      title='Edit List'
    />
  );
}
