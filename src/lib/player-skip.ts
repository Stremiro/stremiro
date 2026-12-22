import type { SkipSegment } from '@/lib/api';

export const SKIP_SEGMENT_LABELS: Record<SkipSegment['type'], string> = {
  intro: 'Intro',
  recap: 'Recap',
  outro: 'Outro',
  preview: 'Preview',
};

export function findSkipSegment(segments: readonly SkipSegment[], time: number, lead = 0) {
  return (
    segments.find((segment) => time >= segment.start_time - lead && time < segment.end_time) ?? null
  );
}

export function isNearMediaEnd(position: number, duration: number): boolean {
  return duration > 0 && position >= Math.max(0, duration - 1);
}
