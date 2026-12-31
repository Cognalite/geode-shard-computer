import type {
  ComputerSettings,
  MonitorInfo,
  Point,
  Rect,
  RefEntry,
  WindowInfo,
} from '../../shared/types';
import type { ComputerHelperClient } from '../helper/client';
import {
  denormalizeCropRect,
  normalizeRect,
  rectsIntersect,
  type ObservationFrame,
} from './coords';
import { computeAxDiff, formatFullAxList, UNTRUSTED_DESKTOP_NOTICE, type AxDiffResult } from './diff';

export type ObserveArgs = {
  scope?: 'monitor' | 'window' | 'windows' | 'crop';
  monitor?: string;
  windowId?: string;
  windowTitle?: string;
  crop?: [number, number, number, number];
  annotate?: boolean;
  highDetail?: boolean;
  screenshot?: boolean;
};

export type ObserveResult = {
  text: string;
  images?: { data: string; mime: string }[];
  transientImages?: boolean;
  frame?: ObservationFrame;
  diff?: AxDiffResult;
  visualUnchanged?: boolean;
  error?: boolean;
  errorCode?: string;
};

export class ObservationStore {
  epoch = 0;
  lastFrame: ObservationFrame | null = null;
  lastEmittedFrameHash: string | null = null;
  refs = new Map<string, RefEntry>();
  orderedRefs: RefEntry[] = [];
  windows: WindowInfo[] = [];
  monitors: MonitorInfo[] = [];
  geodeHwnds: number[] = [];
  lastClick: Point | null = null;

  resetRefs(entries: RefEntry[]): void {
    this.refs.clear();
    this.orderedRefs = entries;
    for (const entry of entries) {
      this.refs.set(entry.ref, entry);
    }
  }

  resolveWindowHandle(idOrTitle: { windowId?: string; windowTitle?: string }): WindowInfo | undefined {
    const visible = this.windows.filter(w => !w.isGeode);
    if (idOrTitle.windowId) {
      const direct = visible.find(
        w => w.id === idOrTitle.windowId || String(w.hwnd) === idOrTitle.windowId || `hwnd:${w.hwnd}` === idOrTitle.windowId,
      );
      if (direct) return direct;
    }
    if (idOrTitle.windowTitle) {
      const needle = idOrTitle.windowTitle.toLowerCase();
      return visible.find(
        w => w.title.toLowerCase().includes(needle) || w.processName.toLowerCase().includes(needle),
      );
    }
    return undefined;
  }
}

export function resolveAllowedMonitor(
  monitors: MonitorInfo[],
  allowedSetting: string,
  requestedMonitor?: string,
  preferredMonitorId?: string,
): { ok: true; monitor: MonitorInfo; allowedRect?: Rect } | { ok: false; error: string; errorCode: string } {
  if (monitors.length === 0) {
    return { ok: false, error: 'No Windows displays detected.', errorCode: 'no_monitors' };
  }

  const primary = monitors.find(m => m.primary) ?? monitors[0]!;

  if (allowedSetting && allowedSetting !== 'all') {
    const allowed = monitors.find(m => m.id === allowedSetting || m.deviceName === allowedSetting);
    if (!allowed) {
      return {
        ok: false,
        error: `Configured allowed monitor "${allowedSetting}" is not currently connected. Update Shards → Computer Use → Settings.`,
        errorCode: 'allowed_monitor_missing',
      };
    }
    if (requestedMonitor && requestedMonitor !== allowed.id && requestedMonitor !== allowed.deviceName) {
      return {
        ok: false,
        error: `Monitor "${requestedMonitor}" is blocked by your Allowed monitor setting (restricted to ${allowed.name}).`,
        errorCode: 'outside_allowed_monitor',
      };
    }
    return { ok: true, monitor: allowed, allowedRect: allowed.rect };
  }

  if (requestedMonitor) {
    const found = monitors.find(m => m.id === requestedMonitor || m.deviceName === requestedMonitor);
    if (!found) {
      return {
        ok: false,
        error: `Monitor "${requestedMonitor}" was not found. Available: ${monitors.map(m => m.id).join(', ')}.`,
        errorCode: 'monitor_not_found',
      };
    }
    return { ok: true, monitor: found };
  }

  if (preferredMonitorId) {
    const pref = monitors.find(m => m.id === preferredMonitorId);
    if (pref) return { ok: true, monitor: pref };
  }

  return { ok: true, monitor: primary };
}

function formatWindowsList(
  windows: WindowInfo[],
  frameRect: Rect | null,
  activeHwnd: number,
  monitorFilterId?: string,
): string {
  const nonGeode = windows.filter(
    w => !w.isGeode && (!monitorFilterId || w.monitorId === monitorFilterId),
  );
  if (nonGeode.length === 0) return 'Other visible windows: none';
  const lines = ['Visible windows:'];
  for (const w of nonGeode.slice(0, 20)) {
    const tags: string[] = [];
    if (w.hwnd === activeHwnd || w.active) tags.push('active');
    if (w.minimized) tags.push('minimized');
    if (w.maximized) tags.push('maximized');
    if (w.elevated) tags.push('ADMIN/elevated');
    const tagStr = tags.length ? ` [${tags.join(', ')}]` : '';
    const boundsStr =
      frameRect && !w.minimized
        ? (() => {
            const [x1, y1, x2, y2] = normalizeRect(w.rect, frameRect);
            return ` @(${x1},${y1}..${x2},${y2})`;
          })()
        : ` (${w.monitorId})`;
    lines.push(`  ${w.id} ${JSON.stringify(w.title || w.processName)} (${w.processName})${tagStr}${boundsStr}`);
  }
  return lines.join('\n');
}

export async function runObserve(params: {
  helper: ComputerHelperClient;
  store: ObservationStore;
  settings: ComputerSettings;
  args: ObserveArgs;
  geodePids?: number[];
  isPostAction?: boolean;
  dedupUnchangedImage?: boolean;
  signal?: AbortSignal;
}): Promise<ObserveResult> {
  const { helper, store, settings, args, geodePids = [], signal } = params;
  const scope = args.scope ?? 'monitor';

  const [{ monitors }, winList] = await Promise.all([
    helper.listMonitors(signal),
    helper.listWindows({ geodePids }, signal),
  ]);
  store.monitors = monitors;
  store.windows = winList.windows;
  store.geodeHwnds = winList.geodeHwnds;

  // Scope: 'windows' — fast text-only monitor + window overview (no screenshot).
  if (scope === 'windows') {
    const monLines = monitors.map(
      m =>
        `  ${m.id}: ${m.name} rect=(${m.rect.x},${m.rect.y} ${m.rect.width}x${m.rect.height}) scale=${m.scalePercent}%${
          settings.allowedMonitor !== 'all' && settings.allowedMonitor !== m.id ? ' [blocked by Allowed monitor]' : ''
        }`,
    );
    const text = [
      UNTRUSTED_DESKTOP_NOTICE,
      `Monitors (${monitors.length}):`,
      ...monLines,
      formatWindowsList(winList.windows, null, winList.foregroundHwnd),
    ].join('\n');
    return { text };
  }

  const activeNonGeode =
    winList.windows.find(w => w.hwnd === winList.foregroundHwnd && !w.isGeode) ??
    winList.windows.find(w => !w.isGeode && !w.minimized);

  // Determine capture target rect + monitor + UIA window target.
  let targetMonitorId: string | undefined;
  let captureRect: Rect | undefined;
  let uiaHwnd: number | undefined = activeNonGeode?.hwnd;
  let targetWindow: WindowInfo | undefined = activeNonGeode;

  if (scope === 'crop') {
    if (!store.lastFrame) {
      return {
        error: true,
        errorCode: 'no_previous_frame',
        text: 'Cannot use scope="crop" before observing a monitor or window first. Call computer_observe({ scope: "monitor" }) first.',
      };
    }
    if (!args.crop || args.crop.length !== 4) {
      return {
        error: true,
        errorCode: 'invalid_crop',
        text: 'scope="crop" requires crop: [x1, y1, x2, y2] in 0..1000 coordinates relative to the last frame.',
      };
    }
    const resolved = denormalizeCropRect(args.crop, store.lastFrame.sourceRect);
    if (!resolved.ok) {
      return { error: true, errorCode: 'invalid_crop', text: resolved.error };
    }
    const monCheck = resolveAllowedMonitor(monitors, settings.allowedMonitor, store.lastFrame.monitorId);
    if (!monCheck.ok) {
      return { error: true, errorCode: monCheck.errorCode, text: monCheck.error };
    }
    targetMonitorId = monCheck.monitor.id;
    captureRect = resolved.rect;
    uiaHwnd = store.lastFrame.activeWindowHwnd || activeNonGeode?.hwnd;
  } else if (scope === 'window') {
    const requestedWin =
      args.windowId || args.windowTitle
        ? store.resolveWindowHandle({ windowId: args.windowId, windowTitle: args.windowTitle })
        : activeNonGeode;
    if (!requestedWin) {
      return {
        error: true,
        errorCode: 'window_not_found',
        text: 'No matching visible non-Geode window found. Call computer_observe({ scope: "windows" }) to list open windows.',
      };
    }
    if (requestedWin.minimized) {
      return {
        error: true,
        errorCode: 'window_minimized',
        text: `Window "${requestedWin.title}" (${requestedWin.id}) is minimized. Focus or restore it with computer_act first.`,
      };
    }
    const monCheck = resolveAllowedMonitor(monitors, settings.allowedMonitor, args.monitor, requestedWin.monitorId);
    if (!monCheck.ok) {
      return { error: true, errorCode: monCheck.errorCode, text: monCheck.error };
    }
    targetMonitorId = monCheck.monitor.id;
    captureRect = requestedWin.rect;
    uiaHwnd = requestedWin.hwnd;
    targetWindow = requestedWin;
  } else {
    // scope === 'monitor' (default): full active or allowed monitor.
    const monCheck = resolveAllowedMonitor(monitors, settings.allowedMonitor, args.monitor, activeNonGeode?.monitorId);
    if (!monCheck.ok) {
      return { error: true, errorCode: monCheck.errorCode, text: monCheck.error };
    }
    targetMonitorId = monCheck.monitor.id;
    captureRect = undefined; // full monitor
    // Scope UIA strictly to the active window on this monitor (never walk Geode's own window!).
    const onThisMonitor = winList.windows.find(
      w => w.hwnd === winList.foregroundHwnd && !w.isGeode && w.monitorId === monCheck.monitor.id,
    );
    targetWindow = onThisMonitor ?? winList.windows.find(w => !w.isGeode && !w.minimized && w.monitorId === monCheck.monitor.id);
    uiaHwnd = targetWindow?.hwnd;
  }

  const monitorObj = monitors.find(m => m.id === targetMonitorId) ?? monitors[0]!;
  const frameRect = captureRect ?? monitorObj.rect;
  const maxEdge = scope === 'crop' || args.highDetail ? 1536 : 1280;
  const quality = scope === 'crop' || args.highDetail ? 80 : 76;
  const wantScreenshot = args.screenshot !== false;
  const annotate = args.annotate === true;

  // Snapshot active-window UIA first if `annotate: true` so we can pass boxes into the JPEG render;
  // otherwise run UIA and capture in parallel!
  const prevRefs = store.orderedRefs;
  const prevWindowHwnd = store.lastFrame?.activeWindowHwnd ?? 0;
  const prevWindowTitle = store.lastFrame?.activeWindowTitle ?? '';

  let uiaResult = uiaHwnd
    ? await helper
        .uiaSnapshot({ hwnd: uiaHwnd, frameRect, maxElements: 160, maxDepth: 12 }, signal)
        .catch(() => null)
    : null;

  const nextRefs: RefEntry[] = (uiaResult?.elements ?? [])
    .filter(el => rectsIntersect(el.rect, frameRect))
    .map((el, idx) => ({
      ...el,
      ref: `e${idx + 1}`,
      windowHwnd: uiaResult?.hwnd ?? targetWindow?.hwnd ?? 0,
      windowTitle: uiaResult?.title ?? targetWindow?.title ?? '',
    }));

  const annotations = annotate
    ? nextRefs
        .filter(r => r.interactive)
        .slice(0, 60)
        .map(r => ({ label: r.ref, rect: r.rect }))
    : [];

  let cap: Awaited<ReturnType<ComputerHelperClient['capture']>> | null = null;
  if (wantScreenshot) {
    const skipHash =
      params.dedupUnchangedImage && !annotate && store.lastEmittedFrameHash
        ? store.lastEmittedFrameHash
        : undefined;
    cap = await helper.capture(
      {
        monitorId: targetMonitorId,
        rect: captureRect,
        maxEdge,
        quality,
        cursor: true,
        lastClick: params.isPostAction ? store.lastClick ?? undefined : undefined,
        annotations,
        skipEncodeIfHash: skipHash,
      },
      signal,
    );
  }

  store.epoch += 1;
  const epoch = store.epoch;
  const frameHash = cap?.frameHash ?? store.lastFrame?.frameHash ?? '';
  const frame: ObservationFrame = {
    frameId: `f${epoch}`,
    epoch,
    scope,
    monitorId: monitorObj.id,
    sourceRect: cap?.sourceRect ?? frameRect,
    dpi: cap?.dpi ?? monitorObj.dpi,
    imageWidth: cap?.width ?? frameRect.width,
    imageHeight: cap?.height ?? frameRect.height,
    frameHash,
    activeWindowHwnd: uiaResult?.hwnd ?? targetWindow?.hwnd ?? 0,
    activeWindowTitle: uiaResult?.title || targetWindow?.title || '',
    activeWindowProcess: targetWindow?.processName ?? '',
    capturedAt: Date.now(),
  };

  store.lastFrame = frame;
  store.resetRefs(nextRefs);

  const visualUnchanged = Boolean(cap?.unchanged);
  let images: { data: string; mime: string }[] | undefined;
  if (cap?.jpegBase64 && !cap.unchanged) {
    images = [{ data: cap.jpegBase64, mime: 'image/jpeg' }];
    store.lastEmittedFrameHash = cap.frameHash;
  }

  const fgIsGeode =
    winList.foregroundHwnd !== 0 &&
    (winList.geodeHwnds.includes(winList.foregroundHwnd) ||
      winList.windows.some(w => w.hwnd === winList.foregroundHwnd && w.isGeode));

  const visibleGeodeOnMonitor = winList.windows.filter(
    w => w.isGeode && !w.minimized && w.monitorId === monitorObj.id,
  );

  const geodeNotices: string[] = [];
  if (fgIsGeode) {
    geodeNotices.push(
      'Foreground window: Geode (self-excluded — focus a target window before keyboard input; AX below is for the top background window).',
    );
  }
  for (const gw of visibleGeodeOnMonitor) {
    const [gx1, gy1, gx2, gy2] = normalizeRect(gw.rect, frame.sourceRect);
    geodeNotices.push(
      `Geode window visible at @(${gx1},${gy1}..${gx2},${gy2}) (self-excluded — clicks inside this region are refused).`,
    );
  }

  let diff: AxDiffResult | undefined;
  let axSection: string;
  if (params.isPostAction) {
    diff = computeAxDiff({
      prevWindowHwnd,
      prevWindowTitle,
      prevRefs,
      nextWindowHwnd: frame.activeWindowHwnd,
      nextWindowTitle: frame.activeWindowTitle,
      nextWindowProcess: frame.activeWindowProcess,
      nextRefs,
    });
    axSection = fgIsGeode
      ? diff.text.replace(/^Active window AX/, 'Top background window AX (Geode is foreground)')
      : diff.text;
  } else {
    const fullAx = formatFullAxList(frame.activeWindowTitle, frame.activeWindowProcess, nextRefs);
    axSection = fgIsGeode
      ? fullAx.replace(/^Active window AX/, 'Top background window AX (Geode is foreground)')
      : fullAx;
  }

  const elevatedWarning = targetWindow?.elevated
    ? 'WARNING: The foreground window is elevated (Administrator / UIPI-protected) and will refuse non-elevated input.'
    : '';

  const headerParts = [
    `frame=${frame.frameId}`,
    `epoch=${frame.epoch}`,
    `scope=${scope}`,
    `monitor=${monitorObj.id} (${monitorObj.rect.width}x${monitorObj.rect.height} @ ${monitorObj.scalePercent}%)`,
    `coords=0..1000`,
  ];
  if (visualUnchanged) {
    headerParts.push('visual=unchanged');
  } else if (cap) {
    headerParts.push(`image=${cap.width}x${cap.height} (${Math.round((cap.bytes ?? 0) / 1024)}KB, ${cap.backend})`);
  }
  if (annotate) {
    headerParts.push(`annotated=${annotations.length}`);
  }

  const textParts = [UNTRUSTED_DESKTOP_NOTICE, headerParts.join(' | ')];
  if (elevatedWarning) textParts.push(elevatedWarning);
  for (const note of geodeNotices) textParts.push(note);
  textParts.push(axSection);
  if (scope === 'monitor') {
    textParts.push(formatWindowsList(winList.windows, frame.sourceRect, winList.foregroundHwnd, monitorObj.id));
  }

  return {
    text: textParts.join('\n'),
    ...(images ? { images, transientImages: true } : {}),
    frame,
    ...(diff ? { diff } : {}),
    visualUnchanged,
  };
}
