import { closestCenter, DndContext, type DragEndEvent } from '@dnd-kit/core';
import {
  arrayMove,
  SortableContext,
  useSortable,
  verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Blocks,
  GripVertical,
  Link2,
  Loader2,
  Pencil,
  Plus,
  SlidersHorizontal,
  Trash2,
  X,
} from 'lucide-react';
import { type ReactNode, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useLocation, useNavigate } from 'react-router';
import { toast } from 'sonner';
import { RemoteImage } from '@/components/remote-image';
import { RetryBanner } from '@/components/retry-banner';
import { Button, CopyButton } from '@/components/ui/button';
import { ConfirmDialog } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Skeleton } from '@/components/ui/skeleton';
import { type AddonConfig, type AddonResourceKind, api, getErrorMessage } from '@/lib/api';
import { copyText } from '@/lib/notify';
import {
  ADDON_CONFIGS_QUERY_KEY,
  addonUrlInspectionQueryKey,
  invalidateDiscoveryQueries,
} from '@/lib/query-invalidation';
import { useDebounce } from '@/hooks/use-debounce';
import { useFailedSrc } from '@/hooks/use-failed-src';
import { useSortableSensors } from '@/hooks/use-sortable-sensors';
import { cn, orderByIds, queryNeedsRetry } from '@/lib/utils';
import {
  SETTINGS_HEADER_STATUS_CLASS,
  SettingsBody,
  SettingsCard,
  SettingsGroup,
  SettingsGroupHeader,
  SettingsQueryError,
  SettingsSwitch,
} from './chrome';

// Long enough to skip per-keystroke IPC, short enough to read as live.
const ADDON_URL_INSPECT_DEBOUNCE_MS = 150;
const ADDON_URL_INVALID_MESSAGE = 'Enter a valid http(s) or stremiro:// addon URL.';

interface AddonRowProps {
  addon: AddonConfig;
  isWorking: boolean;
  /** Left-edge grip: sortable rows get a drag handle, pinned rows a muted grip. */
  handle: ReactNode;
  onToggle: (id: string) => void;
  /** Only unpinned rows render a remove affordance. */
  onRequestRemove?: (addon: AddonConfig) => void;
  onReplaceUrl?: (id: string) => void;
}

const ADDON_ICON_BUTTON_CLASS =
  'flex h-9 w-9 items-center justify-center rounded-md transition-colors focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-(--accent-nav)/35';

const ADDON_RESOURCE_LABELS: Record<AddonResourceKind, string> = {
  catalog: 'Catalog',
  meta: 'Metadata',
  stream: 'Streams',
  subtitles: 'Subtitles',
};

function addonMonogram(name: string) {
  return name.match(/[\p{L}\p{N}]/u)?.[0]?.toUpperCase() ?? '?';
}

async function copyAddonShareLink(addonId: string): Promise<boolean> {
  try {
    const { link, includesConfig } = await api.getAddonShareLink(addonId);
    return await copyText(link, {
      success: 'Addon link copied',
      successDetail: includesConfig ? 'Includes your addon setup. Share with care.' : undefined,
      failure: 'Could not copy addon link',
    });
  } catch {
    toast.error('Could not copy addon link');
    return false;
  }
}

function AddonRow({
  addon,
  handle,
  isWorking,
  onToggle,
  onRequestRemove,
  onReplaceUrl,
}: AddonRowProps) {
  const [addonLogoSrc, onAddonLogoError] = useFailedSrc(addon.logo);

  const configureMutation = useMutation({
    mutationFn: () => api.openAddonConfigurePage(addon.id),
    onError: (error: unknown) => {
      toast.error('Could not open addon configuration', { description: getErrorMessage(error) });
    },
  });

  return (
    <>
      {handle}
      <div
        className={cn(
          'flex min-w-0 flex-1 items-center gap-3 transition-opacity',
          !addon.enabled && 'opacity-45',
        )}
      >
        {addonLogoSrc ? (
          // A real logo speaks for itself; the tile treatment stays a letter fallback.
          <RemoteImage
            src={addonLogoSrc}
            fadeIn
            alt=''
            loading='lazy'
            onError={onAddonLogoError}
            className='size-8 shrink-0 object-contain'
          />
        ) : (
          <span
            aria-hidden='true'
            className='flex size-8 shrink-0 items-center justify-center rounded-md border border-white/[0.08] bg-[#141418] text-[13px] font-semibold text-zinc-300'
          >
            {addonMonogram(addon.name)}
          </span>
        )}
        <div className='min-w-0 flex-1'>
          <div className='flex min-w-0 items-baseline gap-2'>
            <span className='truncate text-[15px] font-medium text-zinc-100'>{addon.name}</span>
            {addon.version ? (
              <span className='shrink-0 font-mono text-[12px] tabular-nums text-zinc-500'>
                v{addon.version}
              </span>
            ) : null}
            {addon.pinned ? (
              <span className='shrink-0 text-[12px] font-medium text-zinc-500'>· Default</span>
            ) : null}
          </div>
          {addon.description || (addon.resources && addon.resources.length > 0) ? (
            <p className='mt-0.5 truncate text-[13px] leading-snug text-zinc-400'>
              {addon.resources && addon.resources.length > 0 ? (
                <span aria-label='Provides' className='text-zinc-300/85'>
                  {addon.resources.map((resource) => ADDON_RESOURCE_LABELS[resource]).join(' · ')}
                </span>
              ) : null}
              {addon.resources && addon.resources.length > 0 && addon.description ? (
                <span aria-hidden='true' className='mx-1.5 text-zinc-600'>
                  —
                </span>
              ) : null}
              {addon.description ? <span>{addon.description}</span> : null}
            </p>
          ) : null}
        </div>
      </div>

      <div className='col-start-2 flex shrink-0 items-center justify-self-end gap-1'>
        <div className='flex items-center gap-0.5 opacity-80 transition-opacity duration-150 group-hover/row:opacity-100 group-focus-within/row:opacity-100 motion-reduce:transition-none'>
          {addon.configurable ? (
            <button
              type='button'
              data-addon-control='configure'
              aria-label={`Configure ${addon.name}`}
              aria-busy={configureMutation.isPending || undefined}
              aria-disabled={configureMutation.isPending || undefined}
              onClick={() => {
                if (!configureMutation.isPending) configureMutation.mutate();
              }}
              className={cn(
                ADDON_ICON_BUTTON_CLASS,
                'text-zinc-400 not-aria-disabled:hover:bg-white/[0.07] not-aria-disabled:hover:text-white aria-disabled:opacity-40',
              )}
            >
              <SlidersHorizontal aria-hidden='true' className='size-4' />
            </button>
          ) : null}
          {onReplaceUrl ? (
            <button
              type='button'
              data-addon-control='replace'
              aria-label={`Update ${addon.name} addon link`}
              disabled={isWorking}
              onClick={() => onReplaceUrl(addon.id)}
              className={cn(
                ADDON_ICON_BUTTON_CLASS,
                'text-zinc-400 hover:bg-white/[0.07] hover:text-white disabled:opacity-40',
              )}
            >
              <Pencil aria-hidden='true' className='size-3.5' />
            </button>
          ) : null}
          <CopyButton
            data-addon-control='copy'
            aria-label={`Copy ${addon.name} addon link`}
            onCopy={() => copyAddonShareLink(addon.id)}
            className={cn(
              ADDON_ICON_BUTTON_CLASS,
              'text-zinc-400 hover:bg-white/[0.07] hover:text-white',
            )}
          />
          {!addon.pinned && onRequestRemove ? (
            <button
              type='button'
              data-addon-control='remove'
              aria-label={`Remove ${addon.name}`}
              onClick={() => {
                if (!isWorking) onRequestRemove(addon);
              }}
              aria-disabled={isWorking || undefined}
              className={cn(
                ADDON_ICON_BUTTON_CLASS,
                'text-zinc-400 not-aria-disabled:hover:bg-red-500/15 not-aria-disabled:hover:text-red-400 aria-disabled:opacity-40',
              )}
            >
              <Trash2 aria-hidden='true' className='size-4' />
            </button>
          ) : null}
        </div>
        <span aria-hidden='true' className='mx-1.5 h-4 w-px bg-white/[0.08]' />
        <SettingsSwitch
          ariaLabel={addon.enabled ? `Disable ${addon.name}` : `Enable ${addon.name}`}
          checked={addon.enabled}
          pending={isWorking}
          onChange={() => onToggle(addon.id)}
        />
      </div>
    </>
  );
}

const ADDON_ROW_CLASS =
  'group/row grid grid-cols-[20px_minmax(0,1fr)] items-center gap-x-2.5 gap-y-1.5 px-4 py-3 transition-colors hover:bg-white/[0.025] sm:flex sm:gap-3 sm:px-5';

function SortableAddonRow({
  isReplacing,
  ...props
}: Omit<AddonRowProps, 'handle'> & { isReplacing?: boolean }) {
  const {
    attributes,
    listeners,
    setNodeRef,
    setActivatorNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({
    id: props.addon.id,
    disabled: props.isWorking,
  });

  return (
    <div
      ref={setNodeRef}
      data-addon-row={props.addon.id}
      style={{ transform: CSS.Translate.toString(transform), transition }}
      className={cn(
        ADDON_ROW_CLASS,
        'motion-reduce:transition-none!',
        isReplacing &&
          'bg-[rgb(var(--accent-nav-rgb)/0.06)] shadow-[inset_2px_0_0_rgb(var(--accent-nav-rgb)/0.75)]',
        isDragging && 'relative z-10 bg-zinc-950 ring-1 ring-white/15 shadow-xl',
      )}
    >
      <AddonRow
        {...props}
        handle={
          <button
            ref={setActivatorNodeRef}
            type='button'
            data-addon-control='reorder'
            {...attributes}
            {...listeners}
            className='-ml-2 flex h-8 w-8 shrink-0 items-center justify-center cursor-grab touch-none rounded-md text-zinc-500 transition-colors hover:bg-white/[0.05] hover:text-zinc-200 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/30 active:cursor-grabbing aria-disabled:cursor-not-allowed aria-disabled:opacity-30'
            aria-label={`Reorder ${props.addon.name}`}
          >
            <GripVertical className='h-4 w-4 shrink-0' />
          </button>
        }
      />
    </div>
  );
}

// Pinned rows live outside DndContext — a plain row, no sortable wiring.
function PinnedAddonRow(props: Omit<AddonRowProps, 'handle'>) {
  return (
    <div data-addon-row={props.addon.id} className={ADDON_ROW_CLASS}>
      <AddonRow
        {...props}
        handle={
          <span className='-ml-2 flex h-8 w-8 shrink-0 items-center justify-center cursor-default text-zinc-600'>
            <GripVertical className='h-4 w-4 shrink-0 opacity-30' />
          </span>
        }
      />
    </div>
  );
}

function applyAddonOrder(addons: AddonConfig[], ids: string[]) {
  return [
    ...addons.filter((addon) => addon.pinned),
    ...orderByIds(
      addons.filter((addon) => !addon.pinned),
      ids,
    ),
  ];
}

export function AddonSettings() {
  const queryClient = useQueryClient();
  const [newUrl, setNewUrl] = useState('');
  const [replacementId, setReplacementId] = useState<string>();
  const [installFeedback, setInstallFeedback] = useState('');
  const [isDragging, setIsDragging] = useState(false);
  const [pendingAddonOrder, setPendingAddonOrder] = useState<string[] | null>(null);
  const [removeTarget, setRemoveTarget] = useState<AddonConfig | null>(null);
  const removeConfirmedIdRef = useRef<string | null>(null);
  const newUrlInputRef = useRef<HTMLInputElement | null>(null);
  const addonFormRef = useRef<HTMLFormElement>(null);
  const manifestSubmitRef = useRef(false);
  const addonRowsRef = useRef<HTMLDivElement>(null);
  const removalFocusRef = useRef<{
    button: HTMLButtonElement;
    control: string;
    candidates: string[];
  } | null>(null);

  const location = useLocation();
  const navigate = useNavigate();
  const linkedInstallUrl: unknown = location.state?.addonInstallUrl;
  useEffect(() => {
    if (typeof linkedInstallUrl !== 'string') return;
    setReplacementId(undefined);
    setInstallFeedback('');
    setNewUrl(linkedInstallUrl);
    newUrlInputRef.current?.focus({ preventScroll: true });
    void navigate(`${location.pathname}${location.search}`, { replace: true, state: null });
  }, [linkedInstallUrl, location.pathname, location.search, navigate]);

  const addonsQuery = useQuery(api.addonConfigsQueryOptions());
  const {
    data: addons = [],
    isLoading,
    isLoadingError,
    isFetched,
    isFetching,
    refetch,
  } = addonsQuery;

  const saveMutation = useMutation({
    mutationFn: api.updateAddonConfigs,
    onMutate: async (action) => {
      await queryClient.cancelQueries({ queryKey: ADDON_CONFIGS_QUERY_KEY, exact: true });
      const previous = queryClient.getQueryData<AddonConfig[]>(ADDON_CONFIGS_QUERY_KEY);
      if (action.kind === 'setEnabled') {
        queryClient.setQueryData(
          ADDON_CONFIGS_QUERY_KEY,
          previous?.map((addon) =>
            addon.id === action.id ? { ...addon, enabled: action.enabled } : addon,
          ),
        );
      } else if (action.kind === 'reorder' && previous) {
        queryClient.setQueryData(ADDON_CONFIGS_QUERY_KEY, applyAddonOrder(previous, action.ids));
      }
      return previous;
    },
    onSuccess: (savedConfigs, action, previous) => {
      if (action.kind === 'add' || action.kind === 'replaceUrl') {
        const replacedId = action.kind === 'replaceUrl' ? action.id : undefined;
        const knownIds = new Set(previous?.map((addon) => addon.id));
        const updated = savedConfigs.find((addon) =>
          replacedId === undefined ? !knownIds.has(addon.id) : addon.id === replacedId,
        );
        setNewUrl((current) => (current.trim() === action.url ? '' : current));
        setReplacementId((current) => (current === replacedId ? undefined : current));
        setInstallFeedback(
          `${action.kind === 'replaceUrl' ? 'Updated' : 'Added'} ${updated?.name || 'addon'}`,
        );
        if (addonFormRef.current?.contains(document.activeElement)) {
          newUrlInputRef.current?.focus({ preventScroll: true });
        }
      }
      if (action.kind === 'remove' && document.activeElement instanceof HTMLButtonElement) {
        const button = document.activeElement;
        const rows = Array.from(
          addonRowsRef.current?.querySelectorAll<HTMLElement>('[data-addon-row]') ?? [],
        );
        const index = rows.findIndex(
          (row) => row.dataset.addonRow === action.id && row.contains(button),
        );
        const control = button.dataset.addonControl
          ? `[data-addon-control="${button.dataset.addonControl}"]`
          : button.getAttribute('role') === 'switch'
            ? '[role="switch"]'
            : null;
        if (index >= 0 && control) {
          removalFocusRef.current = {
            button,
            control,
            candidates: [...rows.slice(index + 1), ...rows.slice(0, index).toReversed()].map(
              (row) => row.dataset.addonRow!,
            ),
          };
        }
      }
      void queryClient.cancelQueries({ queryKey: ADDON_CONFIGS_QUERY_KEY, exact: true });
      queryClient.setQueryData(ADDON_CONFIGS_QUERY_KEY, savedConfigs);
      if (action.kind === 'replaceUrl') {
        void queryClient.invalidateQueries({
          queryKey: ['addonUrlInspection'],
          refetchType: 'none',
        });
      }
      void invalidateDiscoveryQueries(queryClient);
    },
    onError: (err: unknown, action, previous) => {
      if (action.kind !== 'add' && action.kind !== 'replaceUrl') {
        toast.error(getErrorMessage(err));
      }
      if (previous) queryClient.setQueryData(ADDON_CONFIGS_QUERY_KEY, previous);
      // A failed disk save can still leave the registry applied in memory.
      return queryClient
        .fetchQuery({
          queryKey: ADDON_CONFIGS_QUERY_KEY,
          queryFn: api.getAddonConfigs,
          staleTime: 0,
        })
        .then((current) => {
          if (JSON.stringify(current) !== JSON.stringify(previous)) {
            void invalidateDiscoveryQueries(queryClient);
          }
        })
        .catch(() => {});
    },
    onSettled: () => {
      manifestSubmitRef.current = false;
      setPendingAddonOrder(null);
    },
  });

  useLayoutEffect(() => {
    const pending = removalFocusRef.current;
    if (!pending) return;
    if (pending.button.isConnected) {
      if (document.activeElement !== pending.button) removalFocusRef.current = null;
      return;
    }
    if (saveMutation.isPending) return;
    removalFocusRef.current = null;
    if (document.activeElement !== document.body) return;
    const controls = new Map(
      Array.from(
        addonRowsRef.current?.querySelectorAll<HTMLElement>('[data-addon-row]') ?? [],
        (row) =>
          [
            row.dataset.addonRow,
            row.querySelector<HTMLButtonElement>(`${pending.control}:not(:disabled)`),
          ] as const,
      ),
    );
    const nextId = pending.candidates.find((id) => controls.get(id));
    (controls.get(nextId) ?? newUrlInputRef.current)?.focus({ preventScroll: true });
  });

  const sensors = useSortableSensors();

  // Rust judges the add box with the save path's normalizer, so verdicts can't drift.
  const trimmedNewUrl = newUrl.trim();
  const debouncedUrl = useDebounce(trimmedNewUrl, ADDON_URL_INSPECT_DEBOUNCE_MS);
  const debouncedDraft = useMemo(() => ({ url: debouncedUrl }), [debouncedUrl]);
  const inspectionCurrent = trimmedNewUrl !== '' && debouncedUrl === trimmedNewUrl;
  const replacement = addons.find((addon) => addon.id === replacementId);
  const installedAddonIds = addons.map((addon) => addon.id);
  const inspectionQuery = useQuery({
    queryKey: addonUrlInspectionQueryKey(debouncedDraft, installedAddonIds, replacement?.id),
    queryFn: () => api.inspectAddonUrl(debouncedDraft.url, replacement?.id),
    enabled: inspectionCurrent && !saveMutation.isPending,
    staleTime: Infinity,
    gcTime: 0,
    retry: false,
  });
  // A verdict only describes the text on screen; mid-debounce there is none.
  const inspection = inspectionCurrent ? inspectionQuery.data : undefined;
  const isValidNewUrl = !!inspection?.displayUrl;
  const isConfigureCandidate = !!inspection?.configurePage;
  const duplicateAddonName = inspection?.duplicateOf;
  const isWorking = isLoading || isLoadingError || saveMutation.isPending;
  const manifestAction = saveMutation.variables;
  const isManifestAction = manifestAction?.kind === 'add' || manifestAction?.kind === 'replaceUrl';
  const matchesDraft =
    isManifestAction &&
    manifestAction.url === trimmedNewUrl &&
    (manifestAction.kind === 'replaceUrl' ? manifestAction.id : undefined) === replacement?.id;
  // Release submitted URLs and the rollback snapshot once the form no longer needs them.
  const { reset, isSuccess, isError } = saveMutation;
  useEffect(() => {
    if (isSuccess || (isError && !matchesDraft)) reset();
  }, [isSuccess, isError, matchesDraft, reset]);
  const isCheckingManifest = saveMutation.isPending && isManifestAction;
  const manifestError = isError && matchesDraft ? getErrorMessage(saveMutation.error) : undefined;
  const canSubmitNewAddon =
    !!trimmedNewUrl && (!inspection || isValidNewUrl) && !duplicateAddonName && !isWorking;
  const addonHintTone = !inspection
    ? 'text-zinc-500'
    : isConfigureCandidate || duplicateAddonName
      ? 'text-amber-400'
      : !isValidNewUrl
        ? 'text-red-400'
        : 'text-emerald-400';
  const addonHintText = !inspection
    ? 'Checking…'
    : !isValidNewUrl
      ? (inspection.error ?? ADDON_URL_INVALID_MESSAGE)
      : duplicateAddonName
        ? `Already configured as ${duplicateAddonName}.`
        : inspection.displayUrl;

  const handleToggle = (id: string) => {
    if (isWorking) return;
    const addon = addons.find((config) => config.id === id);
    if (addon) saveMutation.mutate({ kind: 'setEnabled', id, enabled: !addon.enabled });
  };

  const handleDragEnd = (event: DragEndEvent) => {
    setIsDragging(false);
    const { active, over } = event;
    if (!over || active.id === over.id || isWorking) return;

    // Backend-pinned defaults stay on top; only user addons below them reorder.
    const oldIndex = userAddonIds.indexOf(String(active.id));
    const newIndex = userAddonIds.indexOf(String(over.id));
    if (oldIndex < 0 || newIndex < 0 || oldIndex === newIndex) return;

    const ids = arrayMove(userAddonIds, oldIndex, newIndex);
    setPendingAddonOrder(ids);
    saveMutation.mutate({
      kind: 'reorder',
      ids,
    });
  };

  const handleRemove = (id: string) => {
    if (isWorking) return;
    saveMutation.mutate(
      { kind: 'remove', id },
      { onSuccess: () => toast.success('Addon removed') },
    );
  };

  const handleReplaceUrl = (id: string) => {
    setReplacementId(id);
    setNewUrl('');
    setInstallFeedback('');
    newUrlInputRef.current?.focus();
  };

  const handleAddUrl = () => {
    if (!canSubmitNewAddon || manifestSubmitRef.current) return;
    manifestSubmitRef.current = true;

    saveMutation.mutate(
      replacement
        ? { kind: 'replaceUrl', id: replacement.id, url: trimmedNewUrl }
        : { kind: 'add', url: trimmedNewUrl },
    );
  };

  const activeCount = addons.filter((a) => a.enabled).length;
  const pinnedAddons = addons.filter((addon) => addon.pinned);
  const userAddons = orderByIds(
    addons.filter((addon) => !addon.pinned),
    pendingAddonOrder,
  );
  const userAddonIds = userAddons.map((addon) => addon.id);

  return (
    <SettingsGroup>
      <SettingsGroupHeader
        icon={Blocks}
        title='Addons'
        description='Defaults stay pinned on top. Drag the rest to set stream priority.'
        action={
          addons.length > 0 ? (
            <span className={SETTINGS_HEADER_STATUS_CLASS}>
              {activeCount} of {addons.length} active
            </span>
          ) : undefined
        }
      />

      <SettingsCard>
        <SettingsBody className='border-b border-white/[0.06]'>
          <form
            ref={addonFormRef}
            autoComplete='off'
            aria-label={replacement ? `Update ${replacement.name} addon link` : 'Add addon'}
            className='flex flex-col gap-2 sm:flex-row'
            onSubmit={(event) => {
              event.preventDefault();
              handleAddUrl();
            }}
          >
            <div className='relative flex-1'>
              <Link2
                aria-hidden='true'
                className={cn(
                  'pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 transition-colors',
                  replacement ? 'text-(--accent-nav)' : 'text-zinc-500',
                )}
              />
              <Input
                id='setting-addon-manifest-url'
                ref={newUrlInputRef}
                type='text'
                autoComplete='off'
                autoCorrect='off'
                autoCapitalize='none'
                spellCheck={false}
                aria-autocomplete='none'
                aria-label={
                  replacement ? `New manifest URL for ${replacement.name}` : 'Addon manifest URL'
                }
                aria-describedby={
                  manifestError ||
                  isCheckingManifest ||
                  installFeedback ||
                  trimmedNewUrl ||
                  replacement
                    ? 'addon-url-hint'
                    : undefined
                }
                aria-invalid={!!trimmedNewUrl && !!inspection && !isValidNewUrl}
                placeholder='Paste manifest.json or stremiro:// link…'
                value={newUrl}
                onChange={(e) => {
                  setNewUrl(e.target.value);
                  setInstallFeedback('');
                }}
                onKeyDown={(event) => {
                  if (
                    event.key !== 'Escape' ||
                    event.nativeEvent.isComposing ||
                    event.defaultPrevented
                  )
                    return;
                  if (!newUrl && !replacement && !event.repeat) return;
                  event.preventDefault();
                  event.stopPropagation();
                  if (isWorking || event.repeat) return;
                  if (newUrl) {
                    setNewUrl('');
                    setInstallFeedback('');
                  } else setReplacementId(undefined);
                }}
                readOnly={isWorking}
                className={cn(
                  'h-10 rounded-md border-white/[0.09] bg-[#09090b] pl-9.5 font-mono text-[13.5px] text-zinc-100 shadow-none transition-colors placeholder:font-sans placeholder:text-zinc-500 hover:border-white/[0.15] focus-visible:border-white/[0.24] focus-visible:ring-0',
                  newUrl && !isWorking ? 'pr-9' : 'pr-3',
                  replacement && 'border-(--accent-nav)/40',
                )}
              />
              {newUrl && !isWorking ? (
                <button
                  type='button'
                  aria-label='Clear addon URL'
                  onClick={() => {
                    setNewUrl('');
                    setInstallFeedback('');
                    newUrlInputRef.current?.focus({ preventScroll: true });
                  }}
                  className='absolute right-2 top-1/2 flex size-6 -translate-y-1/2 items-center justify-center rounded-sm text-zinc-500 transition-colors hover:bg-white/[0.07] hover:text-zinc-200 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-white/30'
                >
                  <X aria-hidden='true' className='size-3.5' />
                </button>
              ) : null}
            </div>
            <Button
              size='sm'
              type='submit'
              aria-disabled={!canSubmitNewAddon || undefined}
              aria-busy={isCheckingManifest || undefined}
              className='h-10 shrink-0 gap-1.5 rounded-md bg-white px-4 text-[13.5px] font-semibold text-black transition-[background-color,opacity] hover:bg-zinc-200 aria-disabled:opacity-40'
            >
              {isCheckingManifest ? (
                <Loader2
                  aria-hidden='true'
                  className='size-4 animate-spin motion-reduce:animate-none'
                />
              ) : replacement ? (
                <Pencil aria-hidden='true' className='size-3.5' />
              ) : (
                <Plus aria-hidden='true' className='size-4' />
              )}
              {replacement ? 'Update' : 'Add addon'}
            </Button>
            {replacement && (
              <Button
                size='sm'
                type='button'
                variant='ghost'
                disabled={isWorking}
                className='h-10 rounded-md px-3 text-[13.5px] text-zinc-400 hover:bg-white/[0.06] hover:text-white'
                onClick={() => {
                  setReplacementId(undefined);
                  setNewUrl('');
                  newUrlInputRef.current?.focus({ preventScroll: true });
                }}
              >
                Cancel
              </Button>
            )}
          </form>

          {manifestError ? (
            <p
              id='addon-url-hint'
              role='alert'
              className='mt-2 flex items-center gap-2 text-[12px] leading-relaxed text-red-400 [overflow-wrap:anywhere]'
            >
              <span aria-hidden='true' className='size-1.5 shrink-0 rounded-full bg-red-400' />
              <span>{manifestError}</span>
            </p>
          ) : isCheckingManifest || (!trimmedNewUrl && installFeedback) ? (
            <p
              id='addon-url-hint'
              role='status'
              className='mt-2 flex items-center gap-2 text-[12px] leading-relaxed text-zinc-300'
            >
              <span
                aria-hidden='true'
                className={cn(
                  'size-1.5 shrink-0 rounded-full',
                  isCheckingManifest ? 'bg-zinc-400' : 'bg-emerald-400',
                )}
              />
              <span>{isCheckingManifest ? 'Checking addon manifest…' : installFeedback}</span>
            </p>
          ) : inspectionCurrent && !inspection && queryNeedsRetry(inspectionQuery) ? (
            <div id='addon-url-hint' className='mt-2'>
              <SettingsQueryError
                query={inspectionQuery}
                message="Couldn't check this addon URL."
              />
            </div>
          ) : trimmedNewUrl ? (
            <p
              id='addon-url-hint'
              className={cn(
                'mt-2 flex items-center gap-2 text-[12px] leading-relaxed [overflow-wrap:anywhere]',
                addonHintTone,
              )}
            >
              <span aria-hidden='true' className='size-1.5 shrink-0 rounded-full bg-current' />
              <span>{addonHintText}</span>
            </p>
          ) : replacement ? (
            <p id='addon-url-hint' className='mt-2 text-[12px] leading-relaxed text-zinc-400'>
              Replacing link for{' '}
              <span className='font-medium text-zinc-200'>{replacement.name}</span>.
            </p>
          ) : null}
        </SettingsBody>

        <div id='setting-addon-list'>
          {isLoading && !isFetched ? (
            <SettingsBody className='space-y-5'>
              <span role='status' className='sr-only'>
                Loading addons…
              </span>
              {[0, 1, 2].map((i) => (
                <div key={i} aria-hidden='true' className='flex items-center gap-3'>
                  <Skeleton className='h-9 w-9 shrink-0 rounded-[10px]' />
                  <div className='min-w-0 flex-1 space-y-2'>
                    <Skeleton className='h-3 w-28' />
                    <Skeleton className='h-2.5 w-44 max-w-full' />
                  </div>
                  <Skeleton className='h-6 w-6 rounded-[7px]' />
                </div>
              ))}
            </SettingsBody>
          ) : isLoadingError ? (
            <SettingsBody>
              <RetryBanner
                message="Couldn't load your addons."
                onRetry={() => void refetch()}
                isRetrying={isFetching}
              />
            </SettingsBody>
          ) : (
            // No empty state: the backend always pins default addons.
            <div
              ref={addonRowsRef}
              className='divide-y divide-white/[0.06]'
              data-escape-capture={isDragging ? '' : undefined}
            >
              <SettingsQueryError
                query={addonsQuery}
                className='mx-5 my-3'
                message="Couldn't refresh your addons."
              />
              {pinnedAddons.map((addon) => (
                <PinnedAddonRow
                  key={addon.id}
                  addon={addon}
                  isWorking={isWorking}
                  onToggle={handleToggle}
                />
              ))}
              {userAddons.length > 0 && (
                <DndContext
                  sensors={sensors}
                  collisionDetection={closestCenter}
                  onDragStart={() => setIsDragging(true)}
                  onDragEnd={handleDragEnd}
                  onDragCancel={() => setIsDragging(false)}
                >
                  <SortableContext items={userAddonIds} strategy={verticalListSortingStrategy}>
                    <div className='divide-y divide-white/[0.06]'>
                      {userAddons.map((addon) => (
                        <SortableAddonRow
                          key={addon.id}
                          addon={addon}
                          isReplacing={replacementId === addon.id}
                          isWorking={isWorking}
                          onToggle={handleToggle}
                          onRequestRemove={setRemoveTarget}
                          onReplaceUrl={handleReplaceUrl}
                        />
                      ))}
                    </div>
                  </SortableContext>
                </DndContext>
              )}
            </div>
          )}
        </div>
      </SettingsCard>
      <ConfirmDialog
        open={removeTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRemoveTarget(null);
        }}
        contentProps={{
          className: 'border-white/10 bg-zinc-950 sm:max-w-md',
          onCloseAutoFocus: () => {
            // Close first so the existing row-removal focus handoff still applies.
            const confirmedId = removeConfirmedIdRef.current;
            if (!confirmedId) return;
            removeConfirmedIdRef.current = null;
            handleRemove(confirmedId);
          },
        }}
        title='Remove addon?'
        description={
          removeTarget
            ? `Remove ${removeTarget.name} and its configuration? You can add it again using its addon URL.`
            : ''
        }
        confirmProps={{ variant: 'destructive' }}
        confirmDisabled={isWorking}
        confirmLabel='Remove'
        onConfirm={() => {
          if (!removeTarget) return;
          removeConfirmedIdRef.current = removeTarget.id;
          setRemoveTarget(null);
        }}
      />
    </SettingsGroup>
  );
}
