import { openUrl } from '@tauri-apps/plugin-opener';
import { ArrowUpRight, Clock, Download, Loader2, RefreshCw } from 'lucide-react';
import { useState } from 'react';
import { toast } from 'sonner';
import { SegmentedControl } from '@/components/ui/segmented-control';
import { ReleaseNotes } from '@/components/release-notes';
import { RetryBanner } from '@/components/retry-banner';
import { UpdateAccentHairline, UpdateProgressBar } from '@/components/update-chrome';
import { Button } from '@/components/ui/button';
import { useAppReleaseNotes, useAppUpdater, useMarkAppUpdateSeen } from '@/hooks/use-app-updater';
import { useAppUiPreferences } from '@/hooks/use-app-ui-preferences';
import { getErrorMessage } from '@/lib/api';
import {
  appReleaseTagUrl,
  appUpdateProgressPercent,
  type AppUpdateHandle,
  formatAppUpdateProgress,
  isTauriDesktopRuntime,
} from '@/lib/app-updater';
import { DATE_FORMATTER, formatRelativeTime, parseLocalScheduleDate } from '@/lib/schedule-dates';
import { cn } from '@/lib/utils';
import {
  SETTINGS_OUTLINE_BUTTON_CLASS,
  SettingsCard,
  SettingsGroup,
  SettingsGroupHeader,
  SettingsQueryError,
  SettingsRow,
  SettingsSwitch,
} from './chrome';

function formatReleaseDate(date: string | null | undefined): string | null {
  if (!date) return null;
  const parsed = parseLocalScheduleDate(date);
  return parsed ? DATE_FORMATTER.format(parsed) : date;
}

function AppChangelog({
  currentVersion,
  pendingUpdate,
}: {
  currentVersion: string | null;
  pendingUpdate: AppUpdateHandle | null;
}) {
  const [selectedRelease, setSelectedRelease] = useState<'new' | 'installed'>('new');
  const showNewRelease = pendingUpdate !== null && selectedRelease === 'new';
  const installedRelease = useAppReleaseNotes(showNewRelease ? null : currentVersion);
  const release = showNewRelease ? pendingUpdate : installedRelease.data;
  const version = showNewRelease ? pendingUpdate.version : currentVersion;
  const releaseDate = formatReleaseDate(release?.date);
  const isLoading = !showNewRelease && installedRelease.isLoading;
  const showReleaseError =
    !showNewRelease &&
    !release &&
    (installedRelease.isError ||
      installedRelease.fetchStatus === 'paused' ||
      (isLoading && installedRelease.errorUpdatedAt > 0));

  const handleOpenRelease = () => {
    if (!version) return;
    void openUrl(appReleaseTagUrl(version)).catch((error) => toast.error(getErrorMessage(error)));
  };

  return (
    <section id='setting-changelog' aria-label='Release notes' className='px-4 py-4 sm:px-5'>
      <div className='flex flex-wrap items-center gap-x-2.5 gap-y-2'>
        <h4 className='text-[14px] font-semibold text-zinc-100'>
          Release notes
          {version ? (
            <span className='ml-1.5 font-mono text-[12px] font-medium tabular-nums text-zinc-400'>
              v{version}
            </span>
          ) : null}
        </h4>
        {releaseDate ? (
          <span className='text-[12.5px] tabular-nums text-zinc-500'>· {releaseDate}</span>
        ) : null}
        <div className='ml-auto flex items-center gap-3'>
          {pendingUpdate && currentVersion ? (
            <SegmentedControl
              compact
              label='Release version'
              value={selectedRelease}
              options={[
                {
                  value: 'new',
                  label: `v${pendingUpdate.version}`,
                  unselectedClassName: 'text-zinc-200 hover:text-white',
                },
                {
                  value: 'installed',
                  label: `v${currentVersion}`,
                  unselectedClassName: 'text-zinc-400 hover:text-zinc-100',
                },
              ]}
              onChange={setSelectedRelease}
            />
          ) : null}
          {version ? (
            <button
              type='button'
              onClick={handleOpenRelease}
              className='inline-flex items-center gap-1 rounded-sm text-[12.5px] font-medium text-zinc-400 transition-colors hover:text-zinc-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-white/25'
            >
              GitHub
              <ArrowUpRight className='size-3.5' />
            </button>
          ) : null}
        </div>
      </div>
      <div
        data-selectable='true'
        aria-busy={isLoading}
        className='mt-3 max-h-56 overflow-y-auto overscroll-contain scrollbar-hide'
      >
        {!version ? (
          <p className='text-[13px] leading-relaxed text-zinc-500'>
            {isTauriDesktopRuntime()
              ? 'Release notes appear once the installed version is known.'
              : 'Release notes are available in the desktop app.'}
          </p>
        ) : showReleaseError ? (
          <RetryBanner
            message='Release notes are unavailable right now.'
            isRetrying={installedRelease.isFetching}
            onRetry={() => void installedRelease.refetch()}
          />
        ) : isLoading ? (
          <div role='status' className='space-y-2.5'>
            <span className='sr-only'>Loading release notes…</span>
            {['w-3/4', 'w-5/6', 'w-2/3'].map((width) => (
              <div key={width} aria-hidden='true' className='flex items-center gap-2.5'>
                <span className='size-1 shrink-0 rounded-full bg-zinc-700' />
                <span
                  className={cn(
                    'h-2.5 animate-pulse rounded bg-white/[0.06] motion-reduce:animate-none',
                    width,
                  )}
                />
              </div>
            ))}
          </div>
        ) : !showNewRelease && !release ? (
          <p className='text-[13px] leading-relaxed text-zinc-500'>
            No GitHub release was found for this version.
          </p>
        ) : (
          <ReleaseNotes notes={release?.notes} />
        )}
      </div>
    </section>
  );
}

export function UpdatesSection() {
  const {
    checkForUpdates,
    currentVersion,
    installUpdate,
    isChecking,
    isInstalling,
    isSupported,
    isUpdateAvailable,
    pendingUpdate,
    updateState,
  } = useAppUpdater({ includeCurrentVersion: true });
  const {
    preferences: automaticUpdateChecks,
    isHydrating,
    preferencesQuery,
    updatePreferences,
  } = useAppUiPreferences((preferences) => preferences.automaticUpdateChecks);

  useMarkAppUpdateSeen(isInstalling ? null : pendingUpdate);

  const installPercent = appUpdateProgressPercent(updateState.installProgress);

  const lastCheckedLabel = updateState.lastCheckedAt
    ? formatRelativeTime(updateState.lastCheckedAt)
    : 'not checked yet';

  const statusLine = !isSupported
    ? 'Updates are only available in the packaged desktop app.'
    : isInstalling
      ? 'Relaunches automatically when the install finishes.'
      : isChecking
        ? 'Checking for updates…'
        : isUpdateAvailable
          ? `Update ready · Checked ${lastCheckedLabel}`
          : updateState.status === 'up-to-date'
            ? `Up to date · Checked ${lastCheckedLabel}`
            : `Last checked ${lastCheckedLabel}`;

  const handleCheck = () => {
    if (!isSupported || isChecking || isInstalling) return;
    void checkForUpdates()
      .then((update) => {
        if (!update) {
          toast.success('Stremiro is up to date');
          return;
        }
        toast.info(`Update v${update.version} is available`);
      })
      .catch((error) => toast.error(`Update check failed: ${getErrorMessage(error)}`));
  };

  const handleInstall = () => {
    if (!pendingUpdate || isInstalling || isChecking) return;
    // Progress renders in the page; only the failure needs a toast.
    void installUpdate(pendingUpdate).catch((error) => {
      toast.error(`Update install failed: ${getErrorMessage(error)}`);
    });
  };

  return (
    <SettingsGroup>
      <SettingsGroupHeader icon={RefreshCw} title='Updates' />

      <SettingsCard className='divide-y divide-white/[0.06]'>
        {isUpdateAvailable || isInstalling ? <UpdateAccentHairline /> : null}

        <div className='space-y-3 px-4 py-4 sm:px-5'>
          <SettingsQueryError query={preferencesQuery} message="Couldn't load your preferences." />

          <div className='flex flex-wrap items-center justify-between gap-4'>
            <div className='min-w-0'>
              <div className='flex flex-wrap items-center gap-2'>
                <span className='font-mono text-[15px] font-semibold tabular-nums text-white'>
                  {currentVersion ? `v${currentVersion}` : 'Unknown version'}
                </span>
                {pendingUpdate ? (
                  <>
                    <span aria-hidden='true' className='text-zinc-600'>
                      →
                    </span>
                    <span className='font-mono text-[15px] font-semibold tabular-nums text-(--accent-nav)'>
                      v{pendingUpdate.version}
                    </span>
                  </>
                ) : null}
              </div>
              <p role='status' className='mt-0.5 text-[13.5px] text-zinc-400'>
                {statusLine}
              </p>
            </div>

            <div id='setting-update-actions' className='flex shrink-0 flex-wrap items-center gap-2'>
              {pendingUpdate ? (
                <Button
                  size='sm'
                  onClick={handleInstall}
                  aria-disabled={isInstalling || isChecking || undefined}
                  aria-busy={isInstalling || undefined}
                  className='h-10 gap-2 rounded-md bg-white px-4 text-[13.5px] font-semibold text-black hover:bg-zinc-200 aria-disabled:cursor-default aria-disabled:opacity-50'
                >
                  {isInstalling ? (
                    <Loader2
                      aria-hidden='true'
                      className='size-4 animate-spin motion-reduce:animate-none'
                    />
                  ) : (
                    <Download className='size-4' />
                  )}
                  Update & restart
                </Button>
              ) : null}
              <Button
                size='sm'
                variant='outline'
                onClick={handleCheck}
                disabled={!isSupported}
                aria-disabled={isChecking || isInstalling || undefined}
                aria-busy={isChecking || undefined}
                className={cn(
                  'h-10 gap-2 px-3.5 text-[13.5px] aria-disabled:cursor-default aria-disabled:opacity-50',
                  SETTINGS_OUTLINE_BUTTON_CLASS,
                )}
              >
                {isChecking ? (
                  <Loader2
                    aria-hidden='true'
                    className='size-4 animate-spin motion-reduce:animate-none'
                  />
                ) : (
                  <RefreshCw className='size-4' />
                )}
                {pendingUpdate ? 'Check again' : 'Check for updates'}
              </Button>
            </div>
          </div>

          {isInstalling ? (
            <div className='space-y-1.5 pt-1' role='status' aria-live='polite'>
              <UpdateProgressBar percent={installPercent} className='h-1' />
              <p className='text-[12.5px] tabular-nums text-zinc-400'>
                {formatAppUpdateProgress(updateState.installProgress)}
              </p>
            </div>
          ) : null}

          {updateState.errorMessage ? (
            <div className='rounded-md border border-red-500/20 bg-red-500/[0.08] px-3.5 py-2.5'>
              <p className='text-[13px] font-medium text-red-300'>
                {updateState.errorOperation === 'install'
                  ? 'Update install failed'
                  : 'Update check failed'}
              </p>
              <p className='mt-0.5 text-[12.5px] leading-relaxed text-red-200/80'>
                {updateState.errorMessage}
              </p>
            </div>
          ) : null}
        </div>

        <div className='px-4 py-3 sm:px-5'>
          <SettingsRow
            icon={Clock}
            label='Check for updates automatically'
            description='After launch and every 6 hours. You choose when to install.'
          >
            <SettingsSwitch
              ariaLabel='Check for updates automatically'
              checked={automaticUpdateChecks}
              disabled={isHydrating || !isSupported}
              onChange={() => updatePreferences({ automaticUpdateChecks: !automaticUpdateChecks })}
            />
          </SettingsRow>
        </div>

        <AppChangelog
          key={pendingUpdate?.version ?? 'installed'}
          currentVersion={currentVersion}
          pendingUpdate={pendingUpdate}
        />
      </SettingsCard>
    </SettingsGroup>
  );
}
