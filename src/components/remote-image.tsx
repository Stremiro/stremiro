import {
  type CSSProperties,
  type ImgHTMLAttributes,
  useCallback,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { clearTimer, cn, hideBrokenImage } from '@/lib/utils';

const BACKDROP_FADE_SETTLE_MS = 340;

/** Drops superseded lower backdrop layers once the top layer finishes fading in, freeing decoded VRAM. */
export function useSettledImageLayers(layers: string[]) {
  const topSrc = layers.at(-1);
  const activeTopSrc = useRef(topSrc);
  const [settledTopSrc, setSettledTopSrc] = useState<string | null>(null);
  const settleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useLayoutEffect(() => {
    activeTopSrc.current = topSrc;
    return () => clearTimer(settleTimerRef);
  }, [topSrc]);

  const onTopLayerReady = useCallback(
    (cached: boolean) => {
      if (!topSrc || topSrc !== activeTopSrc.current || layers.length <= 1) return;
      clearTimer(settleTimerRef);
      if (cached) {
        setSettledTopSrc(topSrc);
        return;
      }
      settleTimerRef.current = setTimeout(() => {
        settleTimerRef.current = null;
        setSettledTopSrc(topSrc);
      }, BACKDROP_FADE_SETTLE_MS);
    },
    [layers.length, topSrc],
  );

  const visibleLayers = layers.length > 1 && topSrc && settledTopSrc === topSrc ? [topSrc] : layers;

  return { visibleLayers, onTopLayerReady };
}

interface RemoteImageProps {
  src: string;
  fallbackSrc?: string;
  fadeIn?: boolean;
  alt: string;
  className?: string;
  style?: CSSProperties;
  /** Omitted where the artwork must paint immediately (drag overlays). */
  loading?: ImgHTMLAttributes<HTMLImageElement>['loading'];
  fetchPriority?: ImgHTMLAttributes<HTMLImageElement>['fetchPriority'];
  onLoad?: ImgHTMLAttributes<HTMLImageElement>['onLoad'];
  onFadeReady?: (cached: boolean) => void;
  onError?: ImgHTMLAttributes<HTMLImageElement>['onError'];
}

function showCachedImage(image: HTMLImageElement | null) {
  if (image?.complete && image.naturalWidth > 0) image.dataset.loaded = 'cached';
}

export function RemoteImage({
  src,
  fallbackSrc,
  fadeIn = false,
  alt,
  className,
  style,
  loading,
  fetchPriority,
  onLoad,
  onFadeReady,
  onError = hideBrokenImage,
}: RemoteImageProps) {
  return (
    // A changed URL must not inherit the previous image's hidden fallback.
    <img
      key={`${src}\n${fallbackSrc ?? ''}`}
      ref={fadeIn ? showCachedImage : undefined}
      src={src}
      alt={alt}
      className={
        fadeIn
          ? cn(
              className,
              'opacity-0 transition-opacity duration-300 data-[loaded=true]:opacity-100 data-[loaded=cached]:opacity-100 data-[loaded=cached]:transition-none motion-reduce:transition-none',
            )
          : className
      }
      style={style}
      loading={loading}
      fetchPriority={fetchPriority}
      decoding='async'
      referrerPolicy='no-referrer'
      draggable={false}
      onLoad={
        fadeIn
          ? (event) => {
              onLoad?.(event);
              const image = event.currentTarget;
              if (image.dataset.loaded === 'cached') onFadeReady?.(true);
              if (image.dataset.loaded !== undefined) return;
              const loadedSrc = image.currentSrc;
              void image
                .decode()
                .catch(() => {})
                .then(() => {
                  if (
                    image.isConnected &&
                    image.currentSrc === loadedSrc &&
                    image.naturalWidth > 0 &&
                    image.dataset.loaded === undefined
                  ) {
                    image.dataset.loaded = 'true';
                    onFadeReady?.(false);
                  }
                });
            }
          : onLoad
      }
      onError={(event) => {
        const image = event.currentTarget;
        if (fallbackSrc && fallbackSrc !== src && !image.dataset.fallback) {
          image.dataset.fallback = 'true';
          delete image.dataset.loaded;
          image.src = fallbackSrc;
          return;
        }
        onError?.(event);
      }}
    />
  );
}
