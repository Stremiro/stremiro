import { useEffect, useRef, useState } from 'react';

const SWEEP_DURATION_MS = 540;
const TRAIL_BAND_WIDTH = 0.135;
const CREST_WIDTH = 0.024;
const SHEEN_HEAD_OVERHANG = 0.032;
const SAFETY_TIMEOUT_MS = 1_800;
const REVEAL_READY_FALLBACK_MS = 1_500;
const MAX_FRAME_STEP_MS = 48;
const CELL_WIDTH_PX = 24;
const CELL_HEIGHT_PX = 26;
const GLYPH_STEP_MS = 56;
const MAX_DPR = 1.5;
const ATLAS_CELL_CSS_PX = 16;

// Minimal hairline and micro-dot glyphs for a sleek, restrained sweep.
const CREST_GLYPHS = ['·', '∘', '∙', '+', '×'] as const;
const WAKE_GLYPHS = ['·', '.', ':', '˙', '┄'] as const;
const GLYPH_VARIANTS = CREST_GLYPHS.length;
const BAND_COUNT = 4;

interface AccentRgb {
  r: number;
  g: number;
  b: number;
}

interface GlyphGrid {
  width: number;
  height: number;
  dpr: number;
  diagLen: number;
  angle: number;
  crossHalf: number;
  sheenBandPx: number;
  count: number;
  cellX: Float32Array;
  cellY: Float32Array;
  cellDiag: Float32Array;
  cellSeed: Uint8Array;
}

interface GlyphAtlas {
  canvas: HTMLCanvasElement;
  spritePx: number;
}

const DEFAULT_ACCENT: AccentRgb = { r: 226, g: 232, b: 240 };

function clamp01(value: number): number {
  if (value <= 0) return 0;
  if (value >= 1) return 1;
  return value;
}

function cellHash(col: number, row: number): number {
  let n = Math.imul(col + 17, 374_761_393) ^ Math.imul(row + 31, 668_265_263);
  n = Math.imul(n ^ (n >>> 13), 2_246_822_519);
  return ((n ^ (n >>> 16)) >>> 0) & 0xff;
}

function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined') return true;
  if (typeof window.matchMedia !== 'function') return false;
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

function readAccentState(): { rgb: AccentRgb; glowFactor: number } {
  if (typeof document === 'undefined') {
    return { rgb: DEFAULT_ACCENT, glowFactor: 1 };
  }
  const root = document.documentElement;
  // Prefer inline custom properties written by bootstrap to avoid a forced style recalc on launch.
  let rawRgb = root.style.getPropertyValue('--app-accent-rgb').trim();
  let rawGlowText = root.style.getPropertyValue('--app-glow').trim();
  if ((!rawRgb || !rawGlowText) && typeof getComputedStyle === 'function') {
    const computed = getComputedStyle(root);
    if (!rawRgb) rawRgb = computed.getPropertyValue('--app-accent-rgb').trim();
    if (!rawGlowText) rawGlowText = computed.getPropertyValue('--app-glow').trim();
  }

  const parts = rawRgb.split(/[\s,]+/).filter(Boolean);
  let rgb = DEFAULT_ACCENT;
  if (parts.length >= 3) {
    const r = Number(parts[0]);
    const g = Number(parts[1]);
    const b = Number(parts[2]);
    if (Number.isFinite(r) && Number.isFinite(g) && Number.isFinite(b)) {
      rgb = {
        r: Math.max(0, Math.min(255, Math.round(r))),
        g: Math.max(0, Math.min(255, Math.round(g))),
        b: Math.max(0, Math.min(255, Math.round(b))),
      };
    }
  }

  // Keep a refined baseline even when ambient glow is turned down to 0,
  // and lift very dark custom accents so the sweep stays subtly visible on black.
  const maxChannel = Math.max(rgb.r, rgb.g, rgb.b);
  if (maxChannel < 110) {
    rgb = mixHighlight(rgb, (110 - maxChannel) / (255 - maxChannel));
  }
  const rawGlow = rawGlowText ? Number(rawGlowText) : 1;
  const glow = Number.isFinite(rawGlow) ? clamp01(rawGlow) : 1;
  return { rgb, glowFactor: 0.58 + 0.42 * glow };
}

function mixHighlight(rgb: AccentRgb, weight: number): AccentRgb {
  return {
    r: Math.round(rgb.r + (255 - rgb.r) * weight),
    g: Math.round(rgb.g + (255 - rgb.g) * weight),
    b: Math.round(rgb.b + (255 - rgb.b) * weight),
  };
}

// Rasterize all 20 glyph+band sprites once into a tiny offscreen sheet so the
// RAF loop does GPU texture blits instead of hundreds of per-frame fillText calls.
function buildGlyphAtlas(
  dpr: number,
  bandStyles: readonly [string, string, string, string],
): GlyphAtlas | null {
  if (typeof document === 'undefined') return null;
  const spritePx = Math.max(1, Math.round(ATLAS_CELL_CSS_PX * dpr));
  const canvas = document.createElement('canvas');
  canvas.width = spritePx * GLYPH_VARIANTS;
  canvas.height = spritePx * BAND_COUNT;
  const ctx = canvas.getContext('2d', { alpha: true });
  if (!ctx) return null;

  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.font = '400 11px ui-monospace, "Cascadia Mono", "JetBrains Mono", Consolas, monospace';
  ctx.textAlign = 'center';
  ctx.textBaseline = 'middle';

  for (let band = 0; band < BAND_COUNT; band += 1) {
    ctx.fillStyle = bandStyles[band]!;
    const glyphs = band === 0 ? CREST_GLYPHS : WAKE_GLYPHS;
    const cy = band * ATLAS_CELL_CSS_PX + ATLAS_CELL_CSS_PX * 0.5;
    for (let col = 0; col < GLYPH_VARIANTS; col += 1) {
      const cx = col * ATLAS_CELL_CSS_PX + ATLAS_CELL_CSS_PX * 0.5;
      ctx.fillText(glyphs[col]!, cx, cy);
    }
  }
  return { canvas, spritePx };
}

function buildGrid(width: number, height: number, dpr: number): GlyphGrid {
  const cols = Math.max(1, Math.ceil(width / CELL_WIDTH_PX));
  const rows = Math.max(1, Math.ceil(height / CELL_HEIGHT_PX));
  const maxCells = cols * rows;
  const cellX = new Float32Array(maxCells);
  const cellY = new Float32Array(maxCells);
  const cellDiag = new Float32Array(maxCells);
  const cellSeed = new Uint8Array(maxCells);

  let count = 0;
  for (let row = 0; row < rows; row += 1) {
    const v = rows > 1 ? row / (rows - 1) : 0;
    const py = row * CELL_HEIGHT_PX + CELL_HEIGHT_PX * 0.5;
    for (let col = 0; col < cols; col += 1) {
      const hash = cellHash(col, row);
      // Sparse occupancy (~50%) keeps the sweep airy and unobtrusive.
      if (hash > 128) continue;
      const u = cols > 1 ? col / (cols - 1) : 0;
      const jitter = (hash / 255 - 0.5) * 0.022;
      cellX[count] = col * CELL_WIDTH_PX + CELL_WIDTH_PX * 0.5;
      cellY[count] = py;
      cellDiag[count] = clamp01(u * 0.56 + v * 0.44 + jitter);
      cellSeed[count] = hash;
      count += 1;
    }
  }

  const order = new Int32Array(count);
  for (let i = 0; i < count; i += 1) order[i] = i;
  // Ascending diagonal order lets renderFrame advance a single sliding active window.
  order.sort((a, b) => cellDiag[a]! - cellDiag[b]!);
  const sortedX = new Float32Array(count);
  const sortedY = new Float32Array(count);
  const sortedDiag = new Float32Array(count);
  const sortedSeed = new Uint8Array(count);
  for (let i = 0; i < count; i += 1) {
    const source = order[i]!;
    sortedX[i] = cellX[source]!;
    sortedY[i] = cellY[source]!;
    sortedDiag[i] = cellDiag[source]!;
    sortedSeed[i] = cellSeed[source]!;
  }

  const diagLen = Math.hypot(width, height);
  return {
    width,
    height,
    dpr,
    diagLen,
    angle: Math.atan2(height, width),
    crossHalf: diagLen > 0 ? (width * height) / diagLen + 2 : 2,
    sheenBandPx: Math.max(1, (TRAIL_BAND_WIDTH + SHEEN_HEAD_OVERHANG) * diagLen),
    count,
    cellX: sortedX,
    cellY: sortedY,
    cellDiag: sortedDiag,
    cellSeed: sortedSeed,
  };
}

/**
 * Subtle, non-blocking diagonal ASCII light-pass that sweeps top-left to
 * bottom-right once the window is actually revealed and visible.
 */
export function StartupAsciiReveal({ revealReady }: { revealReady?: Promise<void> }) {
  const [active, setActive] = useState(() => !prefersReducedMotion());
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    if (!active) return;
    if (prefersReducedMotion()) {
      setActive(false);
      return;
    }

    const canvas = canvasRef.current;
    if (!canvas) {
      setActive(false);
      return;
    }

    let ctx: CanvasRenderingContext2D | null = null;
    try {
      ctx = canvas.getContext('2d', { alpha: true });
    } catch {
      ctx = null;
    }
    if (!ctx) {
      setActive(false);
      return;
    }

    let disposed = false;
    let rafId = 0;
    let safetyTimer: ReturnType<typeof setTimeout> | null = null;
    let readyFallbackTimer: ReturnType<typeof setTimeout> | null = null;
    let lastFrameAt: number | null = null;
    let elapsedMs = 0;
    let grid: GlyphGrid | null = null;
    let atlas: GlyphAtlas | null = null;
    let sheenGradient: CanvasGradient | null = null;
    let activeStart = 0;

    // Precomputed per-band fill styles and sheen gradient so the RAF loop allocates zero objects/strings.
    let accent = DEFAULT_ACCENT;
    let crestRgb = mixHighlight(DEFAULT_ACCENT, 0.2);
    let bandStyles: readonly [string, string, string, string] = [
      'rgba(226, 232, 240, 0.34)',
      'rgba(226, 232, 240, 0.19)',
      'rgba(226, 232, 240, 0.10)',
      'rgba(226, 232, 240, 0.045)',
    ];
    let sheenPeakAlpha = 0.075;

    const rebuildSheenGradient = () => {
      if (!grid) return;
      const bandWidth = TRAIL_BAND_WIDTH + SHEEN_HEAD_OVERHANG;
      const crestStop = clamp01((TRAIL_BAND_WIDTH - CREST_WIDTH * 0.5) / bandWidth);
      const grad = ctx.createLinearGradient(0, 0, grid.sheenBandPx, 0);
      grad.addColorStop(0, `rgba(${accent.r}, ${accent.g}, ${accent.b}, 0)`);
      grad.addColorStop(
        crestStop,
        `rgba(${accent.r}, ${accent.g}, ${accent.b}, ${sheenPeakAlpha.toFixed(4)})`,
      );
      grad.addColorStop(1, `rgba(${accent.r}, ${accent.g}, ${accent.b}, 0)`);
      sheenGradient = grad;
    };

    const refreshPalette = () => {
      const next = readAccentState();
      accent = next.rgb;
      crestRgb = mixHighlight(accent, 0.2);
      const g = next.glowFactor;
      sheenPeakAlpha = 0.075 * g;
      bandStyles = [
        `rgba(${crestRgb.r}, ${crestRgb.g}, ${crestRgb.b}, ${(0.34 * g).toFixed(3)})`,
        `rgba(${accent.r}, ${accent.g}, ${accent.b}, ${(0.19 * g).toFixed(3)})`,
        `rgba(${accent.r}, ${accent.g}, ${accent.b}, ${(0.1 * g).toFixed(3)})`,
        `rgba(${accent.r}, ${accent.g}, ${accent.b}, ${(0.045 * g).toFixed(3)})`,
      ];
      if (grid) {
        atlas = buildGlyphAtlas(grid.dpr, bandStyles);
        rebuildSheenGradient();
      }
    };

    const syncGeometry = () => {
      const width = Math.max(1, window.innerWidth);
      const height = Math.max(1, window.innerHeight);
      const dpr = Math.min(window.devicePixelRatio || 1, MAX_DPR);

      if (grid && grid.width === width && grid.height === height && grid.dpr === dpr) return;

      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
      canvas.style.width = `${width}px`;
      canvas.style.height = `${height}px`;
      activeStart = 0;
      const dprChanged = !atlas || grid?.dpr !== dpr;
      grid = buildGrid(width, height, dpr);
      if (dprChanged) {
        atlas = buildGlyphAtlas(dpr, bandStyles);
      }
      if (!atlas) {
        ctx.font = '400 11px ui-monospace, "Cascadia Mono", "JetBrains Mono", Consolas, monospace';
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
      }
      rebuildSheenGradient();
    };

    const cleanup = () => {
      if (rafId) {
        cancelAnimationFrame(rafId);
        rafId = 0;
      }
      if (safetyTimer !== null) {
        clearTimeout(safetyTimer);
        safetyTimer = null;
      }
      if (readyFallbackTimer !== null) {
        clearTimeout(readyFallbackTimer);
        readyFallbackTimer = null;
      }
      window.removeEventListener('resize', syncGeometry);
      document.removeEventListener('visibilitychange', onVisibilityChange);
      if (atlas) {
        atlas.canvas.width = 0;
        atlas.canvas.height = 0;
        atlas = null;
      }
      sheenGradient = null;
      canvas.width = 0;
      canvas.height = 0;
    };

    const finish = () => {
      if (disposed) return;
      disposed = true;
      cleanup();
      setActive(false);
    };

    const renderFrame = (now: number) => {
      if (disposed || !grid) return;

      if (lastFrameAt === null) {
        lastFrameAt = now;
      } else {
        // Clamp any startup decode hiccup so the sweep glides smoothly instead of teleporting.
        elapsedMs += Math.min(Math.max(0, now - lastFrameAt), MAX_FRAME_STEP_MS);
        lastFrameAt = now;
      }
      const t = clamp01(elapsedMs / SWEEP_DURATION_MS);
      const eased = 1 - (1 - t) ** 2.55;
      const front = -0.02 + eased * (1.04 + TRAIL_BAND_WIDTH);
      const stepBucket = Math.floor(elapsedMs / GLYPH_STEP_MS);

      const {
        width,
        height,
        dpr,
        diagLen,
        angle,
        crossHalf,
        sheenBandPx,
        count,
        cellX,
        cellY,
        cellDiag,
        cellSeed,
      } = grid;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, width, height);

      // Gossamer diagonal accent sheen constrained to the active ribbon (~17% viewport area).
      const fadeEnvelope = clamp01(t < 0.12 ? t / 0.12 : t > 0.78 ? (1 - t) / 0.22 : 1);
      if (fadeEnvelope > 0.01 && sheenGradient && sheenPeakAlpha > 0.002) {
        ctx.save();
        ctx.globalAlpha = fadeEnvelope;
        ctx.rotate(angle);
        ctx.translate((front - TRAIL_BAND_WIDTH) * diagLen, 0);
        ctx.fillStyle = sheenGradient;
        ctx.fillRect(0, -crossHalf, sheenBandPx, crossHalf * 2);
        ctx.restore();
      }

      // Advance the sliding diagonal window and blit pre-rasterized micro-glyphs.
      const tailEdge = front - TRAIL_BAND_WIDTH;
      while (activeStart < count && cellDiag[activeStart]! <= tailEdge) {
        activeStart += 1;
      }

      const halfSprite = ATLAS_CELL_CSS_PX * 0.5;
      const wakeSpan = TRAIL_BAND_WIDTH - CREST_WIDTH;
      if (atlas) {
        const { canvas: sheet, spritePx } = atlas;
        for (let i = activeStart; i < count; i += 1) {
          const diag = cellDiag[i]!;
          if (diag > front) break;
          const delta = front - diag;
          const variant = (cellSeed[i]! + stepBucket) % GLYPH_VARIANTS;
          let band: number;
          if (delta < CREST_WIDTH) {
            band = 0;
          } else {
            const trailRatio = (delta - CREST_WIDTH) / wakeSpan;
            band = trailRatio < 0.34 ? 1 : trailRatio < 0.68 ? 2 : 3;
          }
          ctx.drawImage(
            sheet,
            variant * spritePx,
            band * spritePx,
            spritePx,
            spritePx,
            cellX[i]! - halfSprite,
            cellY[i]! - halfSprite,
            ATLAS_CELL_CSS_PX,
            ATLAS_CELL_CSS_PX,
          );
        }
      } else {
        let currentBand = -1;
        for (let i = activeStart; i < count; i += 1) {
          const diag = cellDiag[i]!;
          if (diag > front) break;
          const delta = front - diag;
          const variant = (cellSeed[i]! + stepBucket) % GLYPH_VARIANTS;
          let band: number;
          let glyph: string;
          if (delta < CREST_WIDTH) {
            band = 0;
            glyph = CREST_GLYPHS[variant]!;
          } else {
            const trailRatio = (delta - CREST_WIDTH) / wakeSpan;
            band = trailRatio < 0.34 ? 1 : trailRatio < 0.68 ? 2 : 3;
            glyph = WAKE_GLYPHS[variant]!;
          }
          if (band !== currentBand) {
            ctx.fillStyle = bandStyles[band]!;
            currentBand = band;
          }
          ctx.fillText(glyph, cellX[i]!, cellY[i]!);
        }
      }

      if (t >= 1) {
        finish();
        return;
      }

      rafId = requestAnimationFrame(renderFrame);
    };

    const beginSweep = () => {
      if (disposed || rafId || document.visibilityState === 'hidden') return;
      if (readyFallbackTimer !== null) {
        clearTimeout(readyFallbackTimer);
        readyFallbackTimer = null;
      }
      document.removeEventListener('visibilitychange', onVisibilityChange);
      // Warm geometry + glyph atlas on the first settled frame after native window show,
      // then start the sweep on the following frame so DWM show/initial layout never clips frame 1.
      safetyTimer = setTimeout(finish, SAFETY_TIMEOUT_MS);
      rafId = requestAnimationFrame(() => {
        if (disposed) return;
        refreshPalette();
        syncGeometry();
        window.addEventListener('resize', syncGeometry);
        rafId = requestAnimationFrame(renderFrame);
      });
    };

    let revealed = false;
    const armVisibleFallback = () => {
      if (disposed || revealed || rafId || readyFallbackTimer !== null) return;
      if (document.visibilityState === 'hidden') return;
      // If native fallback reveals the window before IPC replies, bound the wait cleanly.
      readyFallbackTimer = setTimeout(() => {
        readyFallbackTimer = null;
        if (disposed || document.visibilityState === 'hidden') return;
        revealed = true;
        beginSweep();
      }, REVEAL_READY_FALLBACK_MS);
    };

    const tryStart = () => {
      if (disposed || document.visibilityState === 'hidden') return;
      if (!revealed) {
        armVisibleFallback();
        return;
      }
      beginSweep();
    };

    const onVisibilityChange = () => {
      if (document.visibilityState === 'hidden') {
        if (readyFallbackTimer !== null) {
          clearTimeout(readyFallbackTimer);
          readyFallbackTimer = null;
        }
        return;
      }
      tryStart();
    };

    document.addEventListener('visibilitychange', onVisibilityChange);
    armVisibleFallback();
    void (revealReady ?? Promise.resolve()).finally(() => {
      revealed = true;
      tryStart();
    });

    return () => {
      disposed = true;
      cleanup();
    };
  }, [active, revealReady]);

  if (!active) return null;

  return (
    <canvas
      ref={canvasRef}
      aria-hidden='true'
      data-startup-ascii-reveal='true'
      className='pointer-events-none fixed inset-0 z-[120] select-none contain-strict motion-reduce:hidden'
    />
  );
}
