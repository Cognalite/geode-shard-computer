import type { ComputerSettings, Point, Rect, RefEntry, WindowInfo } from '../../shared/types';
import type { ComputerHelperClient } from '../helper/client';
import { denormalizePoint, rectContainsPoint } from '../observe/coords';
import { resolveAllowedMonitor, type ObservationStore } from '../observe/snapshot';

export type GuardFailure = {
  ok: false;
  errorCode: string;
  reason: string;
};

export type ResolvedTargetPoint = {
  ok: true;
  point: Point;
  expectedHwnd?: number;
  refEntry?: RefEntry;
};

export function getAllowedMonitorRect(
  store: ObservationStore,
  settings: ComputerSettings,
): { ok: true; rect?: Rect } | GuardFailure {
  if (!settings.allowedMonitor || settings.allowedMonitor === 'all') {
    return { ok: true, rect: undefined };
  }
  const res = resolveAllowedMonitor(store.monitors, settings.allowedMonitor);
  if (!res.ok) {
    return { ok: false, errorCode: res.errorCode, reason: res.error };
  }
  return { ok: true, rect: res.allowedRect };
}

export function resolveNormalizedOrRefTarget(params: {
  store: ObservationStore;
  ref?: string;
  point?: [number, number];
  epoch?: number;
}): ResolvedTargetPoint | GuardFailure {
  const { store, ref, point, epoch } = params;

  if (epoch !== undefined && store.epoch !== epoch) {
    return {
      ok: false,
      errorCode: 'stale_epoch',
      reason: `Stale observation epoch ${epoch} (current epoch is ${store.epoch}). Re-observe or use refs/coordinates from the latest response.`,
    };
  }

  if (ref) {
    const entry = store.refs.get(ref);
    if (!entry) {
      return {
        ok: false,
        errorCode: 'stale_ref',
        reason: `Ref "${ref}" is not present in the current observation (epoch ${store.epoch}). Use a ref from the latest snapshot or call computer_observe.`,
      };
    }
    if (!entry.enabled) {
      return {
        ok: false,
        errorCode: 'disabled_ref',
        reason: `Ref "${ref}" (${entry.role} ${JSON.stringify(entry.name)}) is currently disabled.`,
      };
    }
    const cx = Math.floor(entry.rect.x + entry.rect.width / 2);
    const cy = Math.floor(entry.rect.y + entry.rect.height / 2);
    return {
      ok: true,
      point: { x: cx, y: cy },
      expectedHwnd: entry.windowHwnd || undefined,
      refEntry: entry,
    };
  }

  if (point && point.length === 2) {
    const [nx, ny] = point;
    if (!Number.isFinite(nx) || !Number.isFinite(ny) || nx < 0 || nx > 1000 || ny < 0 || ny > 1000) {
      return {
        ok: false,
        errorCode: 'invalid_coordinates',
        reason: `Coordinates [${nx}, ${ny}] must be within normalized 0..1000 bounds.`,
      };
    }
    if (!store.lastFrame) {
      return {
        ok: false,
        errorCode: 'no_previous_frame',
        reason: 'No desktop frame has been observed yet. Call computer_observe before acting on normalized [x, y] coordinates.',
      };
    }
    return {
      ok: true,
      point: denormalizePoint(nx, ny, store.lastFrame.sourceRect),
    };
  }

  return {
    ok: false,
    errorCode: 'missing_target',
    reason: 'Pointer step requires either "ref" (e.g. "e4") or "point": [x, y] in 0..1000 normalized coordinates.',
  };
}

export async function guardTargetPoint(params: {
  helper: ComputerHelperClient;
  store: ObservationStore;
  settings: ComputerSettings;
  point: Point;
  expectedHwnd?: number;
  geodePids?: number[];
  signal?: AbortSignal;
}): Promise<{ ok: true } | GuardFailure> {
  const { helper, store, settings, point, expectedHwnd, geodePids = [], signal } = params;

  const allowed = getAllowedMonitorRect(store, settings);
  if (!allowed.ok) return allowed;

  if (allowed.rect && !rectContainsPoint(allowed.rect, point.x, point.y)) {
    return {
      ok: false,
      errorCode: 'outside_allowed_monitor',
      reason: `Target coordinates (${point.x}, ${point.y}) fall outside your Allowed monitor (${settings.allowedMonitor}).`,
    };
  }

  const check = await helper.checkPoint(
    {
      x: point.x,
      y: point.y,
      expectedHwnd,
      allowedRect: allowed.rect,
      geodePids,
      geodeHwnds: store.geodeHwnds,
    },
    signal,
  );
  if (!check.ok) {
    return {
      ok: false,
      errorCode: check.errorCode ?? 'target_blocked',
      reason: check.reason ?? 'Target point is blocked.',
    };
  }

  return { ok: true };
}

export async function guardForegroundKeyboard(params: {
  helper: ComputerHelperClient;
  store: ObservationStore;
  geodePids?: number[];
  signal?: AbortSignal;
}): Promise<{ ok: true; foreground?: WindowInfo } | GuardFailure> {
  const { helper, store, geodePids = [], signal } = params;
  const winList = await helper.listWindows({ geodePids, geodeHwnds: store.geodeHwnds }, signal);
  store.windows = winList.windows;
  store.geodeHwnds = winList.geodeHwnds;

  const fg = winList.windows.find(w => w.hwnd === winList.foregroundHwnd);
  if (!fg) {
    if (winList.geodeHwnds.includes(winList.foregroundHwnd)) {
      return {
        ok: false,
        errorCode: 'geode_self_exclusion',
        reason: 'Refused: keyboard input cannot target Geode’s own window. Focus another application window first.',
      };
    }
    return { ok: true };
  }
  if (fg.isGeode) {
    return {
      ok: false,
      errorCode: 'geode_self_exclusion',
      reason: 'Refused: keyboard input cannot target Geode’s own window. Focus another application window first.',
    };
  }
  if (fg.elevated) {
    return {
      ok: false,
      errorCode: 'elevated_window',
      reason: `Elevated window requires user input: "${fg.title}" (${fg.processName}) is running as Administrator and cannot receive non-elevated keystrokes.`,
    };
  }
  return { ok: true, foreground: fg };
}

export async function checkStepPreconditions(params: {
  helper: ComputerHelperClient;
  store: ObservationStore;
  expectWindowContains?: string;
  expectRefVisible?: string;
  geodePids?: number[];
  signal?: AbortSignal;
}): Promise<{ ok: true } | GuardFailure> {
  const { helper, store, expectWindowContains, expectRefVisible, geodePids = [], signal } = params;

  if (expectRefVisible) {
    const entry = store.refs.get(expectRefVisible);
    if (!entry) {
      return {
        ok: false,
        errorCode: 'guard_failed',
        reason: `Precondition failed: expected ref "${expectRefVisible}" to be visible in epoch ${store.epoch}, but it was not found.`,
      };
    }
  }

  if (expectWindowContains) {
    const winList = await helper.listWindows({ geodePids, geodeHwnds: store.geodeHwnds }, signal);
    store.windows = winList.windows;
    store.geodeHwnds = winList.geodeHwnds;
    const fg = winList.windows.find(w => w.hwnd === winList.foregroundHwnd);
    const title = fg?.title ?? '';
    const proc = fg?.processName ?? '';
    const needle = expectWindowContains.toLowerCase();
    if (!title.toLowerCase().includes(needle) && !proc.toLowerCase().includes(needle)) {
      return {
        ok: false,
        errorCode: 'guard_failed',
        reason: `Precondition failed: expected foreground window containing "${expectWindowContains}", but foreground window is "${title || 'none'}" (${proc || 'unknown'}).`,
      };
    }
  }

  return { ok: true };
}
