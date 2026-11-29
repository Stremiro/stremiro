import {
  BookOpen,
  Camera,
  Compass,
  Crosshair,
  Drama,
  Fingerprint,
  Flame,
  Gamepad2,
  Heart,
  KeyRound,
  Landmark,
  Laugh,
  Mic,
  Moon,
  Mountain,
  Music2,
  Orbit,
  Skull,
  Sparkles,
  Swords,
  Tag,
  Trophy,
  Tv,
  Users,
  WandSparkles,
  type LucideIcon,
} from 'lucide-react';
import { cn } from '@/lib/utils';

const GENRE_ICONS: Record<string, readonly [LucideIcon, string]> = {
  action: [Flame, 'text-[#f59e42]'],
  adventure: [Compass, 'text-[#3dd69e]'],
  animation: [Sparkles, 'text-[#5ec4ff]'],
  anime: [Sparkles, 'text-[#5ec4ff]'],
  biography: [BookOpen, 'text-[#dfc08d]'],
  comedy: [Laugh, 'text-[#f5cf54]'],
  crime: [Fingerprint, 'text-[#e07b82]'],
  documentary: [Camera, 'text-[#68bee8]'],
  drama: [Drama, 'text-[#f27490]'],
  family: [Users, 'text-[#52d1ba]'],
  fantasy: [WandSparkles, 'text-[#b48eff]'],
  'film-noir': [Moon, 'text-[#a8b6c8]'],
  'game-show': [Gamepad2, 'text-[#55cfe3]'],
  history: [Landmark, 'text-[#e0b272]'],
  horror: [Skull, 'text-[#f06072]'],
  music: [Music2, 'text-[#df85ed]'],
  musical: [Music2, 'text-[#df85ed]'],
  mystery: [KeyRound, 'text-[#8c9eff]'],
  'reality-tv': [Tv, 'text-[#7bb5f0]'],
  romance: [Heart, 'text-[#f57aa0]'],
  'sci-fi': [Orbit, 'text-[#60a8ff]'],
  'science fiction': [Orbit, 'text-[#60a8ff]'],
  sport: [Trophy, 'text-[#96d96a]'],
  'talk-show': [Mic, 'text-[#5fd1c7]'],
  thriller: [Crosshair, 'text-[#f28057]'],
  war: [Swords, 'text-[#c4bcb4]'],
  western: [Mountain, 'text-[#e6a45c]'],
};

export function GenreIcon({ genre, className }: { genre?: string; className?: string }) {
  const key = genre?.trim().toLowerCase() ?? '';
  const entry = Object.hasOwn(GENRE_ICONS, key) ? GENRE_ICONS[key] : undefined;
  const [Icon, tint] = entry ?? [Tag, 'text-zinc-300'];
  return (
    <Icon aria-hidden='true' strokeWidth={1.9} className={cn('size-4 shrink-0', tint, className)} />
  );
}
