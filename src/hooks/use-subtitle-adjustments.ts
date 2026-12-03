import { type RefObject, useCallback, useEffect, useRef, useState } from 'react';

import { useDebouncedPrefsPersist } from '@/hooks/use-debounced-prefs-persist';
import type { MpvSetScheduler } from '@/hooks/use-mpv-set-scheduler';
import type { AppUiPreferences, AppUiPreferencesPatch } from '@/lib/api';
import { clamp } from '@/lib/utils';

type SubtitlePreferenceValues = Pick<
  AppUiPreferences,
  'subtitleDelay' | 'subtitlePos' | 'subtitleScale'
>;

/** The triple mpv receives at stream load — read at apply time so mid-init hydration can't bind stale values. */
export interface SubtitleAdjustmentSettings {
  delay: number;
  pos: number;
  scale: number;
}

interface UseSubtitleAdjustmentsArgs {
  preferences: SubtitlePreferenceValues;
  updatePreferences: (patch: AppUiPreferencesPatch) => void;
  scheduleMpvSet: MpvSetScheduler;
}

const SUBTITLE_DELAY_MAX_ABS = 5;

const SUBTITLE_FIELDS = {
  delay: { property: 'sub-delay', preference: 'subtitleDelay', defaultValue: 0 },
  pos: { property: 'sub-pos', preference: 'subtitlePos', defaultValue: 100 },
  scale: { property: 'sub-scale', preference: 'subtitleScale', defaultValue: 1.0 },
} as const;

type SubtitleSetting = keyof SubtitleAdjustmentSettings;

function stepSubtitleDelayValue(current: number, direction: 1 | -1): number {
  const stepped = clamp(current + direction * 0.1, -SUBTITLE_DELAY_MAX_ABS, SUBTITLE_DELAY_MAX_ABS);
  return Math.round(stepped * 10) / 10;
}

export function useSubtitleAdjustments({
  preferences,
  updatePreferences,
  scheduleMpvSet,
}: UseSubtitleAdjustmentsArgs) {
  const [settings, setSettings] = useState<SubtitleAdjustmentSettings>({
    delay: preferences.subtitleDelay,
    pos: preferences.subtitlePos,
    scale: preferences.subtitleScale,
  });
  const settingsRef: RefObject<SubtitleAdjustmentSettings> = useRef(settings);
  const sequenceRef = useRef({ delay: 0, pos: 0, scale: 0 });
  const pendingRef = useRef(new Set<SubtitleSetting>());
  const preferencesRef = useRef(preferences);
  const schedulePrefsPersist = useDebouncedPrefsPersist(updatePreferences);

  const applySubtitleSetting = useCallback(
    (key: SubtitleSetting, value: number, persist = true): Promise<number | undefined> => {
      const sequence = ++sequenceRef.current[key];
      const { property, preference } = SUBTITLE_FIELDS[key];
      pendingRef.current.add(key);
      settingsRef.current = { ...settingsRef.current, [key]: value };
      setSettings((current) => (current[key] === value ? current : { ...current, [key]: value }));
      // Preserve write-barrier/unmount flushes while native replies are pending; preference saves normalize in Rust too.
      if (persist) schedulePrefsPersist({ [preference]: value });
      let applied = true;
      return scheduleMpvSet(property, value, () => {
        applied = false;
      }).then((normalized) => {
        if (sequenceRef.current[key] !== sequence) return undefined;
        pendingRef.current.delete(key);
        if (normalized === undefined) return undefined;
        settingsRef.current = { ...settingsRef.current, [key]: normalized };
        setSettings((current) =>
          current[key] === normalized ? current : { ...current, [key]: normalized },
        );
        if (persist) schedulePrefsPersist({ [preference]: normalized });
        return applied ? normalized : undefined;
      });
    },
    [scheduleMpvSet, schedulePrefsPersist],
  );

  useEffect(() => {
    const previous = preferencesRef.current;
    preferencesRef.current = preferences;
    for (const key of Object.keys(SUBTITLE_FIELDS) as SubtitleSetting[]) {
      const { preference } = SUBTITLE_FIELDS[key];
      const value = preferences[preference];
      if (
        value !== previous[preference] &&
        value !== settingsRef.current[key] &&
        !pendingRef.current.has(key)
      ) {
        void applySubtitleSetting(key, value, false);
      }
    }
  }, [preferences, applySubtitleSetting]);

  useEffect(
    () => () => {
      for (const key of Object.keys(SUBTITLE_FIELDS) as SubtitleSetting[]) {
        sequenceRef.current[key] += 1;
      }
      pendingRef.current.clear();
    },
    [],
  );

  const applySubtitleDelay = (value: number, persist = true) =>
    applySubtitleSetting('delay', value, persist);

  const applySubtitlePos = (value: number) => applySubtitleSetting('pos', value);

  const applySubtitleScale = (value: number) => applySubtitleSetting('scale', value);

  const stepSubtitleDelay = (direction: 1 | -1) =>
    applySubtitleSetting('delay', stepSubtitleDelayValue(settingsRef.current.delay, direction));

  const resetSubtitleSettings = () => {
    for (const key of Object.keys(SUBTITLE_FIELDS) as SubtitleSetting[]) {
      const { defaultValue } = SUBTITLE_FIELDS[key];
      if (settingsRef.current[key] !== defaultValue || pendingRef.current.has(key)) {
        void applySubtitleSetting(key, defaultValue);
      }
    }
  };

  return {
    subtitleDelay: settings.delay,
    subtitlePos: settings.pos,
    subtitleScale: settings.scale,
    subtitleSettingsRef: settingsRef,
    applySubtitleDelay,
    applySubtitlePos,
    applySubtitleScale,
    stepSubtitleDelay,
    resetSubtitleSettings,
  };
}
