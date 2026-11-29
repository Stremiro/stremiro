import {
  FastForward,
  Film,
  Gauge,
  Image,
  MousePointerClick,
  MoveHorizontal,
  Navigation,
  Paintbrush,
  Palette,
  Play,
  RotateCcw,
  type LucideIcon,
} from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { AccentControls, resolveAccentPreviewColor } from '@/components/accent-controls';
import { Button } from '@/components/ui/button';
import {
  type AccentTargets,
  DEFAULT_PROFILE_ACCENT,
  type LocalProfileUpdate,
  useLocalProfile,
} from '@/hooks/use-local-profile';
import { useMountedRef } from '@/hooks/use-mounted-ref';
import { getErrorMessage } from '@/lib/api';
import { applyAccentVars, cn } from '@/lib/utils';
import {
  SETTINGS_INSET_SURFACE_CLASS,
  SettingsBody,
  SettingsCard,
  SettingsGroup,
  SettingsGroupHeader,
  SettingsQueryError,
  SettingsRow,
  SettingsSwitch,
} from './chrome';

export const TINT_TARGETS: ReadonlyArray<{
  field: keyof AccentTargets;
  icon: LucideIcon;
  label: string;
  description: string;
}> = [
  {
    field: 'navigation',
    icon: Navigation,
    label: 'Navigation & selection',
    description: 'Sidebar, tabs, filters and selected states.',
  },
  {
    field: 'actions',
    icon: MousePointerClick,
    label: 'Buttons & badges',
    description: 'Accent buttons, chips, switches and text selection.',
  },
  {
    field: 'skip',
    icon: FastForward,
    label: 'Skip button',
    description: 'Skip intro and recap pill in the player.',
  },
  {
    field: 'progress',
    icon: Gauge,
    label: 'Progress bars',
    description: 'Continue-watching and episode progress.',
  },
  {
    field: 'seekbar',
    icon: MoveHorizontal,
    label: 'Player seekbar',
    description: 'Played bar and playhead in the player. Off stays white.',
  },
  {
    field: 'artwork',
    icon: Image,
    label: 'Artwork tints',
    description: 'Hero and backdrop gradients.',
  },
];

// Miniatures bound to the same scoped CSS vars the real surfaces consume.
function TintPreview() {
  return (
    <div
      aria-label='Live accent preview'
      className={cn('flex gap-3 px-3.5 py-3', SETTINGS_INSET_SURFACE_CLASS)}
    >
      <div className='min-w-0 flex-1'>
        <div className='flex items-center gap-2'>
          <span className='accent-active rounded-md px-2.5 py-1 text-xs font-medium motion-reduce:transition-none'>
            Library
          </span>
          <span className='text-xs text-zinc-400'>Lists</span>
          <span className='ml-auto text-[11px] text-zinc-400'>Preview</span>
        </div>
        <div className='mt-3 flex flex-wrap items-center justify-between gap-2'>
          <p className='text-[14px] font-medium text-zinc-100'>Continue watching</p>
          <span className='accent-lattice inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-xs font-medium motion-reduce:transition-none'>
            <Play aria-hidden='true' className='h-3 w-3 fill-current' />
            Resume
          </span>
        </div>
        <div className='mt-3 h-1 overflow-hidden rounded-full bg-white/10'>
          <div className='h-full w-2/3 bg-(--accent-prog) transition-colors duration-200 motion-reduce:transition-none' />
        </div>
      </div>
      <div
        aria-hidden='true'
        className='flex w-18 shrink-0 flex-col items-center justify-center gap-1.5 rounded-lg border border-white/[0.09] shadow-[inset_0_1px_0_rgb(255_255_255/0.08)]'
        style={{
          background:
            'linear-gradient(145deg, rgb(var(--accent-art-rgb) / 0.35), rgb(var(--accent-art-rgb) / 0.04) 85%)',
        }}
      >
        <Film className='h-6 w-6 text-white/60' strokeWidth={1.25} />
        <span className='text-[11px] text-zinc-300'>Artwork</span>
      </div>
    </div>
  );
}

export function AppearanceSettings() {
  const { profile, isHydrating, profilePreferencesQuery, updateProfile } = useLocalProfile();
  const [draftAccentColor, setDraftAccentColor] = useState<string>();
  const [draftIntensity, setDraftIntensity] = useState<number>();
  const accentDraftGenerationRef = useRef(0);
  const mountedRef = useMountedRef();
  const profileRef = useRef(profile);
  useLayoutEffect(() => {
    profileRef.current = profile;
  }, [profile]);

  useEffect(() => {
    if (draftAccentColor === undefined) return;
    applyAccentVars(
      resolveAccentPreviewColor(draftAccentColor, profile.accentColor),
      profile.accentTargets,
    );
    return () => applyAccentVars(profileRef.current.accentColor, profileRef.current.accentTargets);
  }, [draftAccentColor, profile.accentColor, profile.accentTargets]);

  const saveProfile = (updates: LocalProfileUpdate) => {
    if (isHydrating) return;
    void updateProfile(updates).catch((error: unknown) => toast.error(getErrorMessage(error)));
  };

  const changeAccentColor = (color: string) => {
    accentDraftGenerationRef.current += 1;
    setDraftAccentColor(color);
  };

  const commitAccentColor = async (color: string) => {
    if (isHydrating || color !== draftAccentColor) return;
    const generation = accentDraftGenerationRef.current;
    await updateProfile({ accentColor: color })
      .catch((error: unknown) => {
        toast.error(getErrorMessage(error));
        throw error;
      })
      .finally(() => {
        if (mountedRef.current && generation === accentDraftGenerationRef.current) {
          setDraftAccentColor((draft) => (draft === color ? undefined : draft));
        }
      });
  };

  const toggleTarget = (field: keyof AccentTargets) => {
    saveProfile({ accentTargets: { [field]: !profile.accentTargets[field] } });
  };

  const appearanceChanged =
    (draftAccentColor ?? profile.accentColor).toLowerCase() !==
      DEFAULT_PROFILE_ACCENT.accentColor ||
    (draftIntensity ?? profile.accentIntensity) !== DEFAULT_PROFILE_ACCENT.accentIntensity ||
    TINT_TARGETS.some(
      ({ field }) => profile.accentTargets[field] !== DEFAULT_PROFILE_ACCENT.accentTargets[field],
    );

  const resetAppearance = () => {
    if (isHydrating || !appearanceChanged) return;
    accentDraftGenerationRef.current += 1;
    setDraftAccentColor(undefined);
    setDraftIntensity(undefined);
    saveProfile(DEFAULT_PROFILE_ACCENT);
  };

  return (
    <div className='@container/appearance space-y-6'>
      <SettingsQueryError
        query={profilePreferencesQuery}
        message="Couldn't load your appearance preferences."
      />
      <div className='grid items-start gap-x-5 gap-y-6 @min-[46rem]/appearance:grid-cols-2'>
        <SettingsGroup>
          <SettingsGroupHeader
            icon={Palette}
            title='Color & glow'
            description='Preview your accent and background glow.'
            action={
              <Button
                variant='ghost'
                aria-label='Reset appearance'
                title='Reset color, glow and tint targets'
                aria-disabled={isHydrating || !appearanceChanged || undefined}
                onClick={resetAppearance}
                className='h-9 gap-1.5 px-3 text-[13px] text-zinc-400 hover:bg-white/[0.06] hover:text-white aria-disabled:opacity-35'
              >
                <RotateCcw aria-hidden='true' className='size-3.5' />
                Reset all
              </Button>
            }
          />
          <SettingsCard>
            <SettingsBody className='@container/appearance-controls space-y-4'>
              <TintPreview />
              <fieldset
                disabled={isHydrating}
                inert={isHydrating}
                className='grid min-w-0 items-start gap-4 disabled:opacity-50 @min-[36rem]/appearance-controls:grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)]'
              >
                <AccentControls
                  idPrefix='setting-appearance'
                  accentColor={draftAccentColor ?? profile.accentColor}
                  committedColor={profile.accentColor}
                  intensity={draftIntensity ?? profile.accentIntensity}
                  committedIntensity={profile.accentIntensity}
                  onAccentColorChange={changeAccentColor}
                  onAccentColorCommit={commitAccentColor}
                  onIntensityChange={setDraftIntensity}
                  onIntensityCommit={(value) => {
                    setDraftIntensity(undefined);
                    saveProfile({ accentIntensity: value });
                  }}
                />
              </fieldset>
            </SettingsBody>
          </SettingsCard>
        </SettingsGroup>
        <SettingsGroup>
          <SettingsGroupHeader
            icon={Paintbrush}
            title='Tint targets'
            description='Choose where your accent appears. Off areas stay neutral.'
          />
          <SettingsCard>
            <SettingsBody rows>
              {TINT_TARGETS.map((target) => (
                <SettingsRow
                  key={target.field}
                  icon={target.icon}
                  label={target.label}
                  description={target.description}
                >
                  <SettingsSwitch
                    ariaLabel={target.label}
                    checked={profile.accentTargets[target.field]}
                    disabled={isHydrating}
                    onChange={() => toggleTarget(target.field)}
                  />
                </SettingsRow>
              ))}
            </SettingsBody>
          </SettingsCard>
        </SettingsGroup>
      </div>
    </div>
  );
}
