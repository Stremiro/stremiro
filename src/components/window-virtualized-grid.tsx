import {
  Fragment,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';

import {
  getMediaCardGridColumnCount,
  MEDIA_CARD_GRID_GAP_PX,
  MEDIA_CARD_GRID_ROW_GAP_PX,
} from '@/components/media-card';
import { WindowVirtualizedStack } from '@/components/window-virtualized-stack';

const DEFAULT_FALLBACK_ITEM_WIDTH_PX = 176;
const DEFAULT_OVERSCAN_ROWS = 2;
const DEFAULT_VIRTUALIZATION_THRESHOLD = 24;
const getRowKey = (index: number) => `row-${index}`;

interface WindowVirtualizedGridProps<T> {
  items: readonly T[];
  getItemKey: (item: T, index: number) => string;
  renderItem: (item: T, index: number) => ReactNode;
  estimateItemHeight: (itemWidth: number) => number;
  getColumnCount?: (viewportWidth: number, containerWidth: number) => number;
  gap?: number;
  rowGap?: number;
}

export function WindowVirtualizedGrid<T>({
  items,
  getItemKey,
  renderItem,
  estimateItemHeight,
  getColumnCount = getMediaCardGridColumnCount,
  gap = MEDIA_CARD_GRID_GAP_PX,
  rowGap = MEDIA_CARD_GRID_ROW_GAP_PX,
}: WindowVirtualizedGridProps<T>) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [metrics, setMetrics] = useState(() => ({
    columnCount: getColumnCount(typeof window === 'undefined' ? 1280 : window.innerWidth, 0),
    containerWidth: 0,
  }));

  const updateMetrics = useCallback(() => {
    const nextContainerWidth = containerRef.current?.clientWidth ?? 0;
    const nextColumnCount = Math.max(1, getColumnCount(window.innerWidth, nextContainerWidth));

    setMetrics((currentMetrics) =>
      currentMetrics.columnCount === nextColumnCount &&
      currentMetrics.containerWidth === nextContainerWidth
        ? currentMetrics
        : {
            columnCount: nextColumnCount,
            containerWidth: nextContainerWidth,
          },
    );
  }, [getColumnCount]);

  useLayoutEffect(() => {
    updateMetrics();
  }, [updateMetrics]);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const resizeObserver = new ResizeObserver(updateMetrics);
    resizeObserver.observe(container);
    window.addEventListener('resize', updateMetrics, { passive: true });

    return () => {
      resizeObserver.disconnect();
      window.removeEventListener('resize', updateMetrics);
    };
  }, [updateMetrics]);

  const columnCount = metrics.columnCount;
  const rowCount = Math.ceil(items.length / columnCount);
  const rows = useMemo(() => Array.from({ length: rowCount }, (_, index) => index), [rowCount]);
  const estimatedItemWidth =
    metrics.containerWidth > 0
      ? (metrics.containerWidth - gap * (columnCount - 1)) / columnCount
      : DEFAULT_FALLBACK_ITEM_WIDTH_PX;
  const gridTemplateColumns = `repeat(${columnCount}, minmax(0, 1fr))`;

  return (
    <WindowVirtualizedStack
      containerRef={containerRef}
      items={rows}
      getItemKey={getRowKey}
      estimatedRowHeight={estimateItemHeight(estimatedItemWidth)}
      virtualize={items.length >= DEFAULT_VIRTUALIZATION_THRESHOLD}
      overscan={DEFAULT_OVERSCAN_ROWS}
      gap={rowGap}
      rowStyle={{ display: 'grid', columnGap: gap, gridTemplateColumns }}
      renderItem={(rowIndex) => {
        const rowStartIndex = rowIndex * columnCount;
        return items.slice(rowStartIndex, rowStartIndex + columnCount).map((item, itemOffset) => {
          const itemIndex = rowStartIndex + itemOffset;
          return (
            <Fragment key={getItemKey(item, itemIndex)}>{renderItem(item, itemIndex)}</Fragment>
          );
        });
      }}
    />
  );
}
