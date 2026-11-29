import { type CSSProperties, useState } from 'react';
import { cn } from '@/lib/utils';

export function ProfileAvatar({
  avatar,
  className,
  fallbackClassName,
  fallbackStyle,
  name,
}: {
  avatar?: string;
  className?: string;
  fallbackClassName?: string;
  fallbackStyle?: CSSProperties;
  name: string;
}) {
  const [image, setImage] = useState<{ src: string; loaded: boolean } | null>(null);
  const status = avatar && image?.src === avatar ? (image.loaded ? 'loaded' : 'failed') : 'loading';
  return (
    <span
      className={cn('relative flex h-10 w-10 shrink-0 overflow-hidden rounded-full', className)}
    >
      {status !== 'loaded' && (
        <span
          className={cn(
            'flex h-full w-full items-center justify-center rounded-full bg-muted',
            fallbackClassName,
          )}
          style={fallbackStyle}
        >
          {Array.from(name)[0]?.toUpperCase()}
        </span>
      )}
      {avatar && status !== 'failed' && (
        <img
          src={avatar}
          alt=''
          draggable={false}
          className='absolute inset-0 h-full w-full object-cover'
          onLoad={() => setImage({ src: avatar, loaded: true })}
          onError={() => setImage({ src: avatar, loaded: false })}
        />
      )}
    </span>
  );
}
