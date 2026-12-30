import type { Point, Rect } from '../../shared/types';

export type ObservationScope = 'monitor' | 'window' | 'crop';

export type ObservationFrame = {
  frameId: string;
  epoch: number;
  scope: ObservationScope;
  monitorId: string;
  sourceRect: Rect;
  dpi: number;
  imageWidth: number;
  imageHeight: number;
  frameHash: string;
  activeWindowHwnd: number;
  activeWindowTitle: string;
  activeWindowProcess: string;
  capturedAt: number;
};

export function normalizePoint(px: number, py: number, frame: Rect): [number, number] {
  if (frame.width <= 0 || frame.height <= 0) return [0, 0];
  const nx = Math.round(((px - frame.x) * 1000) / frame.width);
  const ny = Math.round(((py - frame.y) * 1000) / frame.height);
  return [Math.max(0, Math.min(1000, nx)), Math.max(0, Math.min(1000, ny))];
}

export function normalizeRect(rect: Rect, frame: Rect): [number, number, number, number] {
  const [x1, y1] = normalizePoint(rect.x, rect.y, frame);
  const [x2, y2] = normalizePoint(rect.x + rect.width, rect.y + rect.height, frame);
  return [Math.min(x1, x2), Math.min(y1, y2), Math.max(x1, x2), Math.max(y1, y2)];
}

export function denormalizePoint(nx: number, ny: number, frame: Rect): Point {
  if (frame.width <= 0 || frame.height <= 0) {
    return { x: frame.x, y: frame.y };
  }
  const cx = Math.max(0, Math.min(1000, nx));
  const cy = Math.max(0, Math.min(1000, ny));
  const maxDx = Math.max(0, frame.width - 1);
  const maxDy = Math.max(0, frame.height - 1);
  return {
    x: frame.x + Math.min(maxDx, Math.max(0, Math.floor((cx / 1000) * frame.width))),
    y: frame.y + Math.min(maxDy, Math.max(0, Math.floor((cy / 1000) * frame.height))),
  };
}

export function denormalizeCropRect(
  crop: readonly [number, number, number, number],
  frame: Rect,
): { ok: true; rect: Rect } | { ok: false; error: string } {
  const [x1, y1, x2, y2] = crop;
  if (
    !Number.isFinite(x1) ||
    !Number.isFinite(y1) ||
    !Number.isFinite(x2) ||
    !Number.isFinite(y2)
  ) {
    return { ok: false, error: 'crop must contain four finite numbers [x1, y1, x2, y2] in 0..1000.' };
  }
  if (x1 < 0 || y1 < 0 || x2 > 1000 || y2 > 1000 || x2 <= x1 || y2 <= y1) {
    return { ok: false, error: 'crop must satisfy 0 <= x1 < x2 <= 1000 and 0 <= y1 < y2 <= 1000.' };
  }
  const px1 = frame.x + Math.floor((x1 / 1000) * frame.width);
  const py1 = frame.y + Math.floor((y1 / 1000) * frame.height);
  const px2 = frame.x + Math.ceil((x2 / 1000) * frame.width);
  const py2 = frame.y + Math.ceil((y2 / 1000) * frame.height);
  const width = Math.max(0, Math.min(frame.x + frame.width, px2) - px1);
  const height = Math.max(0, Math.min(frame.y + frame.height, py2) - py1);
  if (width < 8 || height < 8) {
    return { ok: false, error: 'crop region is too small (< 8x8 pixels).' };
  }
  return { ok: true, rect: { x: px1, y: py1, width, height } };
}

export function rectContainsPoint(rect: Rect, x: number, y: number): boolean {
  return (
    rect.width > 0 &&
    rect.height > 0 &&
    x >= rect.x &&
    x < rect.x + rect.width &&
    y >= rect.y &&
    y < rect.y + rect.height
  );
}

export function rectsIntersect(a: Rect, b: Rect): boolean {
  return (
    a.x < b.x + b.width &&
    a.x + a.width > b.x &&
    a.y < b.y + b.height &&
    a.y + a.height > b.y
  );
}
