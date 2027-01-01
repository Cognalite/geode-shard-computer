import { describe, expect, test } from 'bun:test';
import { createHash } from 'node:crypto';
import { mkdir, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { temporaryFolder } from '@geode/shard-sdk/server';
import {
  DEFAULT_COMPUTER_SETTINGS,
  type ComputerSettings,
  type MonitorInfo,
  type Rect,
  type UiaElement,
  type WindowInfo,
} from '../shared/types';
import { runActBatch } from '../server/act/batch';
import { ControlSessionManager, STOPPED_BY_USER_MESSAGE } from '../server/control-session';
import { HelperBinaryResolver, verifyFileSha256 } from '../server/helper/binary';
import {
  HelperRpcError,
  type ComputerHelperClient,
  type HelperCaptureParams,
  type HelperCaptureResult,
  type HelperInputAction,
  type HelperPointCheckResult,
  type HelperSettleResult,
  type HelperStoppedEvent,
  type HelperUiaResult,
} from '../server/helper/client';
import {
  denormalizeCropRect,
  denormalizePoint,
  normalizePoint,
  normalizeRect,
} from '../server/observe/coords';
import { computeAxDiff } from '../server/observe/diff';
import { ObservationStore, runObserve } from '../server/observe/snapshot';
import { validateComputerSettingsPatch } from '../server/settings';

const PRIMARY_MONITOR: MonitorInfo = {
  id: 'display-1',
  index: 0,
  name: 'Display 1 (1920x1080, Primary)',
  deviceName: '\\\\.\\DISPLAY1',
  primary: true,
  rect: { x: 0, y: 0, width: 1920, height: 1080 },
  workArea: { x: 0, y: 0, width: 1920, height: 1040 },
  dpi: 96,
  scalePercent: 100,
};

const SECOND_MONITOR: MonitorInfo = {
  id: 'display-2',
  index: 1,
  name: 'Display 2 (3840x2160, DISPLAY2)',
  deviceName: '\\\\.\\DISPLAY2',
  primary: false,
  rect: { x: -3840, y: 0, width: 3840, height: 2160 },
  workArea: { x: -3840, y: 0, width: 3840, height: 2100 },
  dpi: 144,
  scalePercent: 150,
};

const FAKE_JPEG_B64 = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0xff, 0xd9]).toString('base64');

class MockHelperClient implements ComputerHelperClient {
  monitors: MonitorInfo[] = [PRIMARY_MONITOR, SECOND_MONITOR];
  windows: WindowInfo[] = [
    {
      id: 'w1',
      hwnd: 1001,
      title: 'Notepad - notes.txt',
      processName: 'notepad.exe',
      pid: 4100,
      className: 'Notepad',
      rect: { x: 100, y: 80, width: 900, height: 650 },
      monitorId: 'display-1',
      active: true,
      minimized: false,
      maximized: false,
      elevated: false,
      isGeode: false,
    },
    {
      id: 'w2',
      hwnd: 2002,
      title: 'Geode',
      processName: 'geode-app.exe',
      pid: 9999,
      className: 'GeodeWindow',
      rect: { x: 1100, y: 80, width: 780, height: 800 },
      monitorId: 'display-1',
      active: false,
      minimized: false,
      maximized: false,
      elevated: false,
      isGeode: true,
    },
  ];
  foregroundHwnd = 1001;
  geodeHwnds = [2002];
  frameHashValue = 'aaaa1111bbbb2222';
  uiaElements: UiaElement[] = [
    {
      role: 'textbox',
      name: 'Text Editor',
      rect: { x: 120, y: 150, width: 840, height: 500 },
      normCenter: [281, 370],
      normBounds: [63, 139, 500, 602],
      enabled: true,
      focused: true,
      interactive: true,
      value: 'hello',
    },
    {
      role: 'button',
      name: 'Save',
      automationId: 'btnSave',
      rect: { x: 820, y: 660, width: 120, height: 40 },
      normCenter: [458, 630],
      normBounds: [427, 611, 490, 648],
      enabled: true,
      focused: false,
      interactive: true,
    },
    {
      role: 'button',
      name: 'DisabledBtn',
      rect: { x: 680, y: 660, width: 120, height: 40 },
      normCenter: [385, 630],
      normBounds: [354, 611, 417, 648],
      enabled: false,
      focused: false,
      interactive: true,
    },
  ];

  pointCheckOverride?: (params: { x: number; y: number; expectedHwnd?: number; allowedRect?: Rect }) => HelperPointCheckResult;
  onInputAction?: (action: HelperInputAction) => void;
  settleOverride?: () => HelperSettleResult;

  actionsLog: HelperInputAction[] = [];
  overlayLog: Array<{ op: 'show' | 'hide'; state?: string; hotkey?: string }> = [];
  geodeMinimizeCalls = 0;
  geodeRestoreCalls = 0;
  captureCalls: HelperCaptureParams[] = [];
  settleCalls = 0;

  private readonly stopListeners = new Set<(ev: HelperStoppedEvent) => void>();

  triggerUserStop(source: 'pill' | 'hotkey' = 'hotkey'): void {
    const ev: HelperStoppedEvent = { source, hotkey: 'double_esc', timestampMs: Date.now() };
    for (const l of this.stopListeners) l(ev);
  }

  isRunning() { return true; }
  onStoppedByUser(listener: (event: HelperStoppedEvent) => void) {
    this.stopListeners.add(listener);
    return () => { this.stopListeners.delete(listener); };
  }
  async ping() {
    return { version: '1.0.0', platform: 'windows', pid: 1234, dpiAware: true, monitorsCount: this.monitors.length, stopped: false };
  }
  async listMonitors() {
    return {
      monitors: this.monitors,
      virtualDesktop: { x: -3840, y: 0, width: 5760, height: 2160 },
      dpiAware: true,
    };
  }
  async listWindows() {
    return { windows: this.windows, foregroundHwnd: this.foregroundHwnd, geodeHwnds: this.geodeHwnds };
  }
  async capture(params: HelperCaptureParams): Promise<HelperCaptureResult> {
    this.captureCalls.push(params);
    const mon = this.monitors.find(m => m.id === params.monitorId) ?? this.monitors[0]!;
    const sourceRect = params.rect ?? mon.rect;
    const unchanged = params.skipEncodeIfHash === this.frameHashValue;
    return {
      width: Math.min(sourceRect.width, params.maxEdge ?? 1280),
      height: Math.min(sourceRect.height, 720),
      sourceRect,
      dpi: mon.dpi,
      monitorId: mon.id,
      frameHash: this.frameHashValue,
      unchanged,
      ...(unchanged ? {} : { jpegBase64: FAKE_JPEG_B64, bytes: 12 }),
      cursor: { x: 200, y: 200 },
      backend: 'dxgi',
    };
  }
  async frameHash() {
    return { frameHash: this.frameHashValue };
  }
  async waitSettle(params: { baselineHash: string }): Promise<HelperSettleResult> {
    this.settleCalls++;
    if (this.settleOverride) return this.settleOverride();
    return {
      settled: true,
      changed: params.baselineHash !== this.frameHashValue,
      elapsedMs: 185,
      finalHash: this.frameHashValue,
    };
  }
  async uiaSnapshot(params: { hwnd?: number; frameRect: Rect }): Promise<HelperUiaResult> {
    const win = this.windows.find(w => w.hwnd === (params.hwnd ?? this.foregroundHwnd));
    return {
      hwnd: win?.hwnd ?? this.foregroundHwnd,
      pid: win?.pid ?? 4100,
      title: win?.title ?? 'Notepad - notes.txt',
      windowRect: win?.rect ?? { x: 100, y: 80, width: 900, height: 650 },
      elements: this.uiaElements,
      visitedNodes: 24,
      truncated: false,
      elapsedMs: 18,
    };
  }
  async checkPoint(params: { x: number; y: number; expectedHwnd?: number; allowedRect?: Rect }): Promise<HelperPointCheckResult> {
    if (this.pointCheckOverride) return this.pointCheckOverride(params);
    // Check Geode window self-exclusion
    const geode = this.windows.find(w => w.isGeode);
    if (
      geode &&
      params.x >= geode.rect.x &&
      params.x < geode.rect.x + geode.rect.width &&
      params.y >= geode.rect.y &&
      params.y < geode.rect.y + geode.rect.height
    ) {
      return {
        ok: false,
        errorCode: 'geode_self_exclusion',
        reason: "Refused: target point falls inside Geode's own window (self-exclusion guard).",
        targetHwnd: geode.hwnd,
        targetTitle: geode.title,
        targetProcess: geode.processName,
        targetPid: geode.pid,
        isGeode: true,
        elevated: false,
        occluded: false,
      };
    }
    return {
      ok: true,
      targetHwnd: this.foregroundHwnd,
      targetTitle: 'Notepad - notes.txt',
      targetProcess: 'notepad.exe',
      targetPid: 4100,
      isGeode: false,
      elevated: false,
      occluded: false,
    };
  }
  async inputAction(action: HelperInputAction) {
    this.actionsLog.push(action);
    this.onInputAction?.(action);
    return { ok: true, method: 'unicode' };
  }
  async focusWindow(params: { hwnd: number }) {
    this.foregroundHwnd = params.hwnd;
    for (const w of this.windows) w.active = w.hwnd === params.hwnd;
    return this.windows.find(w => w.hwnd === params.hwnd)!;
  }
  async windowOp() { return { ok: true }; }
  async openApp() { return { ok: true }; }
  async minimizeGeode() {
    this.geodeMinimizeCalls++;
    return { minimizedHwnds: [2002] };
  }
  async restoreGeode() {
    this.geodeRestoreCalls++;
    return { restoredHwnds: [2002] };
  }
  async overlayShow(params: { state: 'acting' | 'thinking'; hotkey: string }) {
    this.overlayLog.push({ op: 'show', state: params.state, hotkey: params.hotkey });
    return { shown: true };
  }
  async overlayHide() {
    this.overlayLog.push({ op: 'hide' });
    return { hidden: true };
  }
  async abort() { return { aborted: true, restoredGeodeHwnds: [] }; }
  async clearStop() { return { cleared: true }; }
  async shutdown() {}
}

describe('Coordinates, settings & AX diffing', () => {
  test('0..1000 coordinate conversions & crop validation work across mixed-DPI negative-origin monitors', () => {
    const left4k = SECOND_MONITOR.rect;
    expect(normalizePoint(-1920, 1080, left4k)).toEqual([500, 500]);
    expect(denormalizePoint(500, 500, left4k)).toEqual({ x: -1920, y: 1080 });
    expect(normalizeRect({ x: -3840, y: 0, width: 1920, height: 1080 }, left4k)).toEqual([0, 0, 500, 500]);

    const cropOk = denormalizeCropRect([250, 250, 750, 750], left4k);
    expect(cropOk.ok).toBe(true);
    if (cropOk.ok) {
      expect(cropOk.rect).toEqual({ x: -2880, y: 540, width: 1920, height: 1080 });
    }
    expect(denormalizeCropRect([500, 500, 400, 700], left4k).ok).toBe(false);
    expect(denormalizeCropRect([-10, 0, 100, 100], left4k).ok).toBe(false);
  });

  test('structural AX diff reports [+], [~], [-], window-change full refresh, and >40% churn fallback', () => {
    const base = [
      { ref: 'e1', role: 'textbox', name: 'Search', rect: { x: 0, y: 0, width: 100, height: 30 }, normCenter: [100, 100] as [number, number], normBounds: [0, 0, 100, 100] as [number, number, number, number], enabled: true, focused: true, interactive: true, value: 'a', windowHwnd: 10, windowTitle: 'App' },
      { ref: 'e2', role: 'button', name: 'Go', rect: { x: 120, y: 0, width: 60, height: 30 }, normCenter: [200, 100] as [number, number], normBounds: [120, 0, 240, 100] as [number, number, number, number], enabled: true, focused: false, interactive: true, windowHwnd: 10, windowTitle: 'App' },
      { ref: 'e3', role: 'button', name: 'Help', rect: { x: 200, y: 0, width: 60, height: 30 }, normCenter: [300, 100] as [number, number], normBounds: [200, 0, 320, 100] as [number, number, number, number], enabled: true, focused: false, interactive: true, windowHwnd: 10, windowTitle: 'App' },
      { ref: 'e4', role: 'button', name: 'Settings', rect: { x: 300, y: 0, width: 60, height: 30 }, normCenter: [400, 100] as [number, number], normBounds: [300, 0, 420, 100] as [number, number, number, number], enabled: true, focused: false, interactive: true, windowHwnd: 10, windowTitle: 'App' },
      { ref: 'e5', role: 'button', name: 'Close', rect: { x: 400, y: 0, width: 60, height: 30 }, normCenter: [500, 100] as [number, number], normBounds: [400, 0, 520, 100] as [number, number, number, number], enabled: true, focused: false, interactive: true, windowHwnd: 10, windowTitle: 'App' },
    ];

    // Small structural + state change (<=40% churn): compact diff mode!
    const nextSmall = [
      { ...base[0]!, value: 'ab' },
      base[1]!,
      base[2]!,
      base[3]!,
      { ...base[4]!, ref: 'e5', role: 'button', name: 'Confirm', normCenter: [600, 100] as [number, number] },
    ];
    const diffSmall = computeAxDiff({
      prevWindowHwnd: 10,
      prevWindowTitle: 'App',
      prevRefs: base,
      nextWindowHwnd: 10,
      nextWindowTitle: 'App',
      nextWindowProcess: 'app.exe',
      nextRefs: nextSmall,
    });
    expect(diffSmall.mode).toBe('diff');
    expect(diffSmall.addedCount).toBe(1);
    expect(diffSmall.changedCount).toBe(1);
    expect(diffSmall.removedCount).toBe(1);
    expect(diffSmall.text).toContain('[+]');
    expect(diffSmall.text).toContain('[~]');
    expect(diffSmall.text).toContain('[-]');

    // High churn (>40%): falls back to full compact active-window snapshot!
    const nextHighChurn = [
      { ...base[0]!, ref: 'e1', name: 'Totally New 1', normCenter: [800, 800] as [number, number] },
      { ...base[1]!, ref: 'e2', name: 'Totally New 2', normCenter: [850, 800] as [number, number] },
    ];
    const diffChurn = computeAxDiff({
      prevWindowHwnd: 10,
      prevWindowTitle: 'App',
      prevRefs: base,
      nextWindowHwnd: 10,
      nextWindowTitle: 'App',
      nextWindowProcess: 'app.exe',
      nextRefs: nextHighChurn,
    });
    expect(diffChurn.mode).toBe('full');
    expect(diffChurn.reason).toBe('high_churn');

    // Foreground window switch: full snapshot with window-changed header!
    const diffWin = computeAxDiff({
      prevWindowHwnd: 10,
      prevWindowTitle: 'App',
      prevRefs: base,
      nextWindowHwnd: 20,
      nextWindowTitle: 'Calculator',
      nextWindowProcess: 'calc.exe',
      nextRefs: [base[0]!],
    });
    expect(diffWin.mode).toBe('full');
    expect(diffWin.reason).toBe('window_changed');
    expect(diffWin.text).toContain('Foreground window changed');
  });

  test('settings validator accepts valid options and rejects invalid hotkeys/monitors/booleans', () => {
    expect(validateComputerSettingsPatch({ stopHotkey: 'ctrl_alt_s', allowedMonitor: 'display-1', autoMinimizeGeode: true })).toEqual({
      ok: true,
      patch: { stopHotkey: 'ctrl_alt_s', allowedMonitor: 'display-1', autoMinimizeGeode: true },
    });
    expect(validateComputerSettingsPatch({ stopHotkey: 'f1' }).ok).toBe(false);
    expect(validateComputerSettingsPatch({ autoMinimizeGeode: 'yes' }).ok).toBe(false);
    expect(validateComputerSettingsPatch({ allowedMonitor: '' }).ok).toBe(false);
  });
});

describe('Observation, guarded batching, adaptive settle & soft-stop latch', () => {
  test('observe returns transient JPEG + unified 0..1000 refs + untrusted notice; post-action dedups unchanged frames', async () => {
    const helper = new MockHelperClient();
    const store = new ObservationStore();
    const control = new ControlSessionManager({ helper });

    const obs = await runObserve({
      helper,
      store,
      settings: DEFAULT_COMPUTER_SETTINGS,
      args: { scope: 'monitor' },
    });
    expect(obs.error).toBeUndefined();
    expect(obs.transientImages).toBe(true);
    expect(obs.images?.length).toBe(1);
    expect(obs.text).toContain('Untrusted on-screen content');
    expect(obs.text).toContain('e1 [textbox] "Text Editor"');
    expect(obs.text).toContain('e2 [button] "Save"');
    expect(obs.text).toContain('coords=0..1000');
    expect(obs.text).toContain('Geode window visible at @(');

    // When Geode is foreground, snapshot must explicitly report Geode as foreground instead of
    // falsely labeling the background window as Active window AX.
    helper.foregroundHwnd = 2002;
    const fgGeodeObs = await runObserve({
      helper,
      store,
      settings: DEFAULT_COMPUTER_SETTINGS,
      args: { scope: 'monitor' },
    });
    expect(fgGeodeObs.text).toContain('Foreground window: Geode');
    expect(fgGeodeObs.text).toContain('Top background window AX (Geode is foreground)');
    helper.foregroundHwnd = 1001;
    await runObserve({ helper, store, settings: DEFAULT_COMPUTER_SETTINGS, args: { scope: 'monitor' } });

    // Execute an action where visual frameHash stays identical -> image omitted with visual=unchanged!
    const act1 = await runActBatch({
      helper,
      store,
      control,
      settings: DEFAULT_COMPUTER_SETTINGS,
      chatId: 'chat-1',
      args: { op: 'click', ref: 'e2' },
    });
    expect(act1.error).toBeUndefined();
    expect(act1.completedSteps).toBe(1);
    expect(helper.settleCalls).toBe(1);
    expect(act1.images).toBeUndefined();
    expect(act1.text).toContain('visual=unchanged');

    // Now change frameHash on action -> fresh transient JPEG IS emitted!
    helper.onInputAction = () => {
      helper.frameHashValue = 'cccc3333dddd4444';
    };
    const act2 = await runActBatch({
      helper,
      store,
      control,
      settings: DEFAULT_COMPUTER_SETTINGS,
      chatId: 'chat-1',
      args: { op: 'click', ref: 'e2' },
    });
    expect(act2.error).toBeUndefined();
    expect(act2.images?.length).toBe(1);
    expect(act2.transientImages).toBe(true);

    await control.shutdown();
  });

  test('guarded batch fails fast on stale ref, disabled ref, occlusion, Geode self-exclusion, elevated window, and out-of-monitor bounds', async () => {
    const helper = new MockHelperClient();
    const store = new ObservationStore();
    const control = new ControlSessionManager({ helper });
    await runObserve({ helper, store, settings: DEFAULT_COMPUTER_SETTINGS, args: { scope: 'monitor' } });

    // 1. Stale epoch
    const staleEpoch = await runActBatch({
      helper, store, control, settings: DEFAULT_COMPUTER_SETTINGS, chatId: 'c1',
      args: { epoch: 99, op: 'click', ref: 'e2' },
    });
    expect(staleEpoch.error).toBe(true);
    expect(staleEpoch.errorCode).toBe('stale_epoch');

    // 2. Disabled ref
    const disabled = await runActBatch({
      helper, store, control, settings: DEFAULT_COMPUTER_SETTINGS, chatId: 'c1',
      args: { op: 'click', ref: 'e3' },
    });
    expect(disabled.error).toBe(true);
    expect(disabled.errorCode).toBe('disabled_ref');

    // 3. Geode HWND self-exclusion (point inside Geode window rect [1100..1880, 80..880] -> norm [750, 400])
    const geodeClick = await runActBatch({
      helper, store, control, settings: DEFAULT_COMPUTER_SETTINGS, chatId: 'c1',
      args: { op: 'click', point: [750, 400] },
    });
    expect(geodeClick.error).toBe(true);
    expect(geodeClick.errorCode).toBe('geode_self_exclusion');
    expect(helper.actionsLog.length).toBe(0);

    // 4. Occlusion check naming the covering window explicitly
    helper.pointCheckOverride = () => ({
      ok: false,
      errorCode: 'occluded',
      reason: 'Target element is occluded at (880, 680) by "Slack" (slack.exe). Focus the target window or dismiss the covering window first.',
      targetHwnd: 5555,
      targetTitle: 'Slack',
      targetProcess: 'slack.exe',
      targetPid: 5555,
      isGeode: false,
      elevated: false,
      occluded: true,
    });
    const occluded = await runActBatch({
      helper, store, control, settings: DEFAULT_COMPUTER_SETTINGS, chatId: 'c1',
      args: { steps: [{ op: 'click', ref: 'e2' }, { op: 'type', text: 'never runs' }] },
    });
    expect(occluded.error).toBe(true);
    expect(occluded.errorCode).toBe('occluded');
    expect(occluded.completedSteps).toBe(0);
    expect(occluded.stoppedAt).toBe(0);
    expect(occluded.text).toContain('Slack');

    // 5. Elevated Administrator window refusal
    helper.pointCheckOverride = () => ({
      ok: false,
      errorCode: 'elevated_window',
      reason: 'Elevated window requires user input: "Task Manager" (Taskmgr.exe) is running as Administrator.',
      targetHwnd: 6666,
      targetTitle: 'Task Manager',
      targetProcess: 'Taskmgr.exe',
      targetPid: 6666,
      isGeode: false,
      elevated: true,
      occluded: false,
    });
    const elevated = await runActBatch({
      helper, store, control, settings: DEFAULT_COMPUTER_SETTINGS, chatId: 'c1',
      args: { op: 'click', ref: 'e2' },
    });
    expect(elevated.error).toBe(true);
    expect(elevated.errorCode).toBe('elevated_window');
    expect(elevated.text).toContain('Elevated window requires user input');

    // 6. Allowed monitor restriction blocks observing or clicking disallowed display
    helper.pointCheckOverride = undefined;
    const restricted: ComputerSettings = { ...DEFAULT_COMPUTER_SETTINGS, allowedMonitor: 'display-2' };
    const blockedObs = await runObserve({
      helper, store, settings: restricted, args: { scope: 'monitor', monitor: 'display-1' },
    });
    expect(blockedObs.error).toBe(true);
    expect(blockedObs.errorCode).toBe('outside_allowed_monitor');

    // Attempting to click a ref on display-1 while allowedMonitor is display-2 fails fast!
    const blockedAct = await runActBatch({
      helper, store, control, settings: restricted, chatId: 'c1',
      args: { op: 'click', ref: 'e2' },
    });
    expect(blockedAct.error).toBe(true);
    expect(blockedAct.errorCode).toBe('outside_allowed_monitor');

    // 7. Per-step guard halts step 2 after step 1 succeeds
    const guarded = await runActBatch({
      helper, store, control, settings: DEFAULT_COMPUTER_SETTINGS, chatId: 'c1',
      args: {
        steps: [
          { op: 'click', ref: 'e2' },
          { op: 'type', text: 'hello', expectWindowContains: 'NonExistentApp' },
        ],
      },
    });
    expect(guarded.error).toBe(true);
    expect(guarded.errorCode).toBe('guard_failed');
    expect(guarded.completedSteps).toBe(1);
    expect(guarded.stoppedAt).toBe(1);

    // 8. focus_window returns focus_failed when helper reports active=false
    const origFocus = helper.focusWindow.bind(helper);
    helper.focusWindow = async params => ({ ...(await origFocus(params)), active: false });
    const focusFail = await runActBatch({
      helper, store, control, settings: DEFAULT_COMPUTER_SETTINGS, chatId: 'c1',
      args: { op: 'focus_window', windowId: 'w1' },
    });
    helper.focusWindow = origFocus;
    expect(focusFail.error).toBe(true);
    expect(focusFail.errorCode).toBe('focus_failed');

    await control.shutdown();
  });

  test('soft-stop latch aborts mid-action, refuses mid-thinking follow-up, restores auto-minimized Geode, and clears on next turn', async () => {
    const helper = new MockHelperClient();
    const store = new ObservationStore();
    const control = new ControlSessionManager({ helper, idleFallbackMs: 500, gatewayLatchResetMs: 80 });
    const settings: ComputerSettings = { ...DEFAULT_COMPUTER_SETTINGS, autoMinimizeGeode: true };

    await runObserve({ helper, store, settings, args: { scope: 'monitor' } });

    // Trigger Stop mid-batch right after step 1!
    helper.onInputAction = () => {
      helper.triggerUserStop('pill');
      throw new HelperRpcError('stopped_by_user', 'Desktop control was stopped by the user.');
    };

    const aborted = await runActBatch({
      helper, store, control, settings, chatId: 'chat-stop',
      args: { steps: [{ op: 'click', ref: 'e2' }, { op: 'type', text: 'must not run' }] },
    });
    expect(aborted.error).toBe(true);
    expect(aborted.errorCode).toBe('stopped_by_user');
    expect(aborted.text).toBe(STOPPED_BY_USER_MESSAGE);
    expect(helper.geodeMinimizeCalls).toBe(1);
    expect(helper.geodeRestoreCalls).toBeGreaterThanOrEqual(1);
    expect(control.isStopped()).toBe(true);
    expect(control.isControlActive()).toBe(false);

    // Subsequent call during the same run is immediately refused without touching the desktop!
    helper.onInputAction = undefined;
    helper.actionsLog.length = 0;
    const refused = await runActBatch({
      helper, store, control, settings, chatId: 'chat-stop',
      args: { op: 'click', ref: 'e2' },
    });
    expect(refused.error).toBe(true);
    expect(refused.errorCode).toBe('stopped_by_user');
    expect(helper.actionsLog.length).toBe(0);

    // Next user turn clears the latch via message.received / run.started hook!
    control.onTurnReset('chat-stop');
    expect(control.isStopped()).toBe(false);
    const resumed = await runActBatch({
      helper, store, control, settings, chatId: 'chat-stop',
      args: { op: 'click', ref: 'e2' },
    });
    expect(resumed.error).toBeUndefined();
    expect(resumed.completedSteps).toBe(1);
    expect(control.getState().phase).toBe('thinking');

    // Stopping during thinking phase also latches cleanly!
    helper.triggerUserStop('hotkey');
    expect(control.isStopped()).toBe(true);
    const blockedAfterThinkingStop = await runActBatch({
      helper, store, control, settings, chatId: 'chat-stop',
      args: { op: 'click', ref: 'e2' },
    });
    expect(blockedAfterThinkingStop.errorCode).toBe('stopped_by_user');

    // Synthetic Code Mode gateway caller (`shard:code`) auto-clears latch after cooldown!
    await Bun.sleep(100);
    const codeModeResumed = await runActBatch({
      helper, store, control, settings: DEFAULT_COMPUTER_SETTINGS, chatId: 'shard:code',
      args: { op: 'click', ref: 'e2' },
    });
    expect(codeModeResumed.error).toBeUndefined();

    // Run completed dismisses overlay cleanly.
    await control.onRunFinished('shard:code');
    expect(control.isControlActive()).toBe(false);
    expect(helper.overlayLog.at(-1)?.op).toBe('hide');

    await control.shutdown();
  });
});

describe('SHA-256 helper binary verification', () => {
  test('downloads and caches binary when SHA-256 matches, and refuses tampered binaries without installing', async () => {
    const tmp = await temporaryFolder('cu-bin-test-');
    try {
      const storage = join(tmp, 'storage');
      const fakeShardRoot = join(tmp, 'empty-shard');
      await mkdir(storage, { recursive: true });
      await mkdir(fakeShardRoot, { recursive: true });

      const goodBytes = new TextEncoder().encode('MZ-FAKE-WINDOWS-HELPER-BINARY-1.0.0');
      const goodSha = createHash('sha256').update(goodBytes).digest('hex');

      // 1. Mismatched SHA-256 must fail loudly and NOT write the cached binary!
      const badResolver = new HelperBinaryResolver({
        storagePath: storage,
        shardRoot: fakeShardRoot,
        env: {},
        manifest: {
          version: '1.0.0',
          releaseTag: 'v1.0.0',
          assetName: 'geode-computer-host-win32-x64.exe',
          downloadUrl: 'https://example.test/geode-computer-host-win32-x64.exe',
          sha256: '0'.repeat(64),
        },
        fetchFn: (async () => new Response(goodBytes, { status: 200 })) as unknown as typeof fetch,
      });
      await expect(badResolver.ensure()).rejects.toThrow('SHA-256 verification failed');
      expect(await Bun.file(badResolver.cachedReleaseBinary).exists()).toBe(false);

      // 2. Matching SHA-256 succeeds, caches atomically, and passes inspect()!
      const goodResolver = new HelperBinaryResolver({
        storagePath: storage,
        shardRoot: fakeShardRoot,
        env: {},
        manifest: {
          version: '1.0.0',
          releaseTag: 'v1.0.0',
          assetName: 'geode-computer-host-win32-x64.exe',
          downloadUrl: 'https://example.test/geode-computer-host-win32-x64.exe',
          sha256: goodSha,
        },
        fetchFn: (async () => new Response(goodBytes, { status: 200 })) as unknown as typeof fetch,
      });
      const resolved = await goodResolver.ensure();
      expect(resolved.source).toBe('prebuilt_verified');
      expect(resolved.sha256Verified).toBe(true);
      expect(await verifyFileSha256(resolved.path, goodSha)).toBe(true);

      const inspected = await goodResolver.inspect();
      expect(inspected.ready).toBe(true);
      expect(inspected.sha256Verified).toBe(true);

      // 3. Tampering with the cached file causes inspect() to report integrity mismatch!
      await Bun.write(resolved.path, 'TAMPERED-CONTENT');
      const tampered = await goodResolver.inspect();
      expect(tampered.ready).toBe(false);
      expect(tampered.detail).toContain('SHA-256 verification');

      // 4. Bundled verified binary in shardRoot/bin/ is immediately ready with zero network fetch
      // and stages into storage/bin/ on ensure() so the shard folder isn't locked on Windows!
      const bundledStorage = join(tmp, 'bundled-storage');
      const bundledShard = join(tmp, 'bundled-shard');
      await mkdir(join(bundledShard, 'bin'), { recursive: true });
      await Bun.write(join(bundledShard, 'bin', 'geode-computer-host-win32-x64.exe'), goodBytes);
      let fetchCalled = false;
      const bundledResolver = new HelperBinaryResolver({
        storagePath: bundledStorage,
        shardRoot: bundledShard,
        env: {},
        manifest: {
          version: '1.0.0',
          releaseTag: 'v1.0.0',
          assetName: 'geode-computer-host-win32-x64.exe',
          downloadUrl: 'https://example.test/should-not-be-called.exe',
          sha256: goodSha,
        },
        fetchFn: (async () => {
          fetchCalled = true;
          return new Response('nope', { status: 500 });
        }) as unknown as typeof fetch,
      });
      const bundledInspect = await bundledResolver.inspect();
      expect(bundledInspect.ready).toBe(true);
      expect(bundledInspect.source).toBe('bundled_verified');
      expect(bundledInspect.sha256Verified).toBe(true);

      const bundledEnsured = await bundledResolver.ensure();
      expect(fetchCalled).toBe(false);
      expect(bundledEnsured.source).toBe('bundled_verified');
      expect(bundledEnsured.path).toBe(bundledResolver.cachedReleaseBinary);
      expect(await verifyFileSha256(bundledEnsured.path, goodSha)).toBe(true);
    } finally {
      await rm(tmp, { recursive: true, force: true });
    }
  });

  test('ControlSessionManager scopes external session hooks by shard:<id>:<sessionId> so sibling threads cannot clear stop latches or dismiss active overlays', async () => {
    const helper = new MockHelperClient();
    const control = new ControlSessionManager({ helper, idleFallbackMs: 60_000, gatewayLatchResetMs: 60_000 });
    try {
      const begun = await control.beginActing({
        chatId: 'shard:code:thread-a',
        settings: DEFAULT_COMPUTER_SETTINGS,
        monitors: helper.monitors,
      });
      expect(begun.ok).toBe(true);
      await control.finishActing(DEFAULT_COMPUTER_SETTINGS);
      expect(control.getState().active).toBe(true);

      // Unrelated thread finishing does NOT dismiss thread-a's active overlay.
      await control.onRunFinished('shard:code:thread-b');
      expect(control.getState().active).toBe(true);

      // User stops thread-a; unrelated thread-b starting a turn does NOT clear thread-a's stop latch.
      helper.triggerUserStop('hotkey');
      expect(control.getState().stoppedByUser).toBe(true);
      control.onTurnReset('shard:code:thread-b');
      expect(control.getState().stoppedByUser).toBe(true);

      // thread-a's own turn completion immediately clears the latch & resets owner.
      await control.onRunFinished('shard:code:thread-a');
      expect(control.getState().stoppedByUser).toBe(false);
      expect(control.getState().active).toBe(false);
    } finally {
      await control.shutdown();
    }
  });
});
