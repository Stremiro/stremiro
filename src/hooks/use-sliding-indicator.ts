import { type RefObject, useLayoutEffect, useRef, useState } from 'react';

interface IndicatorBounds {
  top: number;
  left: number;
  width: number;
  height: number;
}

export function useSlidingIndicator<Key extends string, Item extends HTMLElement>(
  activeKey: Key | undefined,
  containerRef: RefObject<HTMLElement | null>,
  itemRefs: RefObject<Map<Key, Item>>,
) {
  const [indicator, setIndicator] = useState<IndicatorBounds | null>(null);
  const activeKeyRef = useRef(activeKey);
  const observerRef = useRef<ResizeObserver | null>(null);
  const observedContainerRef = useRef<HTMLElement | null>(null);
  const observedItemsRef = useRef(new WeakSet<Element>());

  useLayoutEffect(() => {
    activeKeyRef.current = activeKey;
    const container = containerRef.current;
    if (!container) return;

    const measure = () => {
      const key = activeKeyRef.current;
      const item = key ? itemRefs.current.get(key) : undefined;
      if (!item) return;
      const next = {
        top: item.offsetTop,
        left: item.offsetLeft,
        width: item.offsetWidth,
        height: item.offsetHeight,
      };
      if (!next.width || !next.height) return;
      setIndicator((current) =>
        current?.top === next.top &&
        current.left === next.left &&
        current.width === next.width &&
        current.height === next.height
          ? current
          : next,
      );
    };

    measure();

    // Keep one ResizeObserver per mounted container so tab/route switches never churn observers
    // or trigger duplicate initial resize deliveries; only newly mounted items get observed.
    if (observedContainerRef.current !== container) {
      observerRef.current?.disconnect();
      const observer = new ResizeObserver(measure);
      observer.observe(container);
      observerRef.current = observer;
      observedContainerRef.current = container;
      observedItemsRef.current = new WeakSet<Element>();
    }
    const observer = observerRef.current!;
    for (const item of itemRefs.current.values()) {
      if (!observedItemsRef.current.has(item)) {
        observedItemsRef.current.add(item);
        observer.observe(item);
      }
    }
  }, [activeKey, containerRef, itemRefs]);

  useLayoutEffect(
    () => () => {
      observerRef.current?.disconnect();
      observerRef.current = null;
      observedContainerRef.current = null;
    },
    [],
  );

  // Mount an indicator only after measuring so its first placement never slides from zero.
  return indicator;
}
