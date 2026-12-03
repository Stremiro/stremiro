import { useEffect, useEffectEvent } from 'react';

/** Clear interaction state on blur/hide; pointer exit can use a partial release. */
export function useWindowRelease(release: () => void, onPointerOut?: () => void) {
  const handleRelease = useEffectEvent(release);
  const handlePointerExit = useEffectEvent(() => onPointerOut?.());
  const listenPointerOut = onPointerOut !== undefined;

  useEffect(() => {
    const handleVisibilityChange = () => {
      if (document.visibilityState === 'hidden') handleRelease();
    };
    const handlePointerOut = (event: PointerEvent) => {
      if (event.relatedTarget === null) handlePointerExit();
    };
    window.addEventListener('blur', handleRelease);
    document.addEventListener('visibilitychange', handleVisibilityChange);
    if (listenPointerOut) document.addEventListener('pointerout', handlePointerOut);
    return () => {
      window.removeEventListener('blur', handleRelease);
      document.removeEventListener('visibilitychange', handleVisibilityChange);
      if (listenPointerOut) document.removeEventListener('pointerout', handlePointerOut);
    };
  }, [listenPointerOut]);
}
