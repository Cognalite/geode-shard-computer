import { startProgram, type ShardProgram } from '@geode/shard-sdk/server';
import type {
  MonitorInfo,
  OverlayState,
  Point,
  Rect,
  StopHotkey,
  UiaElement,
  WindowInfo,
} from '../../shared/types';
import type { HelperBinaryResolver, ResolvedBinary } from './binary';

export type HelperStoppedEvent = {
  source: 'pill' | 'hotkey';
  hotkey: StopHotkey;
  timestampMs: number;
};

export type HelperCaptureParams = {
  monitorId?: string;
  rect?: Rect;
  maxEdge?: number;
  quality?: number;
  cursor?: boolean;
  lastClick?: Point;
  annotations?: { label: string; rect: Rect }[];
  skipEncodeIfHash?: string;
};

export type HelperCaptureResult = {
  width: number;
  height: number;
  sourceRect: Rect;
  dpi: number;
  monitorId: string;
  frameHash: string;
  unchanged: boolean;
  jpegBase64?: string;
  bytes?: number;
  cursor: Point;
  backend: string;
};

export type HelperUiaResult = {
  hwnd: number;
  pid: number;
  title: string;
  windowRect: Rect;
  elements: UiaElement[];
  visitedNodes: number;
  truncated: boolean;
  elapsedMs: number;
};

export type HelperPointCheckResult = {
  ok: boolean;
  reason?: string;
  errorCode?: string;
  targetHwnd: number;
  targetTitle: string;
  targetProcess: string;
  targetPid: number;
  isGeode: boolean;
  elevated: boolean;
  occluded: boolean;
};

export type HelperSettleResult = {
  settled: boolean;
  changed: boolean;
  elapsedMs: number;
  finalHash: string;
};

export type HelperInputAction =
  | { op: 'click' | 'dblclick' | 'right_click' | 'middle_click'; x: number; y: number; modifiers?: string[] }
  | { op: 'move'; x: number; y: number }
  | { op: 'drag'; x: number; y: number; x2: number; y2: number; button?: 'left' | 'right' | 'middle'; steps?: number }
  | { op: 'scroll'; x: number; y: number; dx?: number; dy?: number }
  | { op: 'type'; text: string; clearFirst?: boolean; pressEnter?: boolean }
  | { op: 'key'; combo: string }
  | { op: 'release_all' };

export class HelperRpcError extends Error {
  readonly code: string;
  readonly data?: unknown;

  constructor(code: string, message: string, data?: unknown) {
    super(message);
    this.name = 'HelperRpcError';
    this.code = code;
    this.data = data;
  }
}

export interface ComputerHelperClient {
  isRunning(): boolean;
  onStoppedByUser(listener: (event: HelperStoppedEvent) => void): () => void;
  ping(signal?: AbortSignal): Promise<{ version: string; platform: string; pid: number; dpiAware: boolean; monitorsCount: number; stopped: boolean }>;
  listMonitors(signal?: AbortSignal): Promise<{ monitors: MonitorInfo[]; virtualDesktop: Rect; dpiAware: boolean }>;
  listWindows(params?: { geodePids?: number[]; geodeHwnds?: number[] }, signal?: AbortSignal): Promise<{ windows: WindowInfo[]; foregroundHwnd: number; geodeHwnds: number[] }>;
  capture(params: HelperCaptureParams, signal?: AbortSignal): Promise<HelperCaptureResult>;
  frameHash(params: { monitorId?: string; rect?: Rect }, signal?: AbortSignal): Promise<{ frameHash: string }>;
  waitSettle(
    params: { monitorId?: string; rect?: Rect; baselineHash: string; onsetMs?: number; stableMs?: number; maxWaitMs?: number; pollMs?: number },
    signal?: AbortSignal,
  ): Promise<HelperSettleResult>;
  uiaSnapshot(
    params: { hwnd?: number; frameRect: Rect; maxElements?: number; maxDepth?: number },
    signal?: AbortSignal,
  ): Promise<HelperUiaResult>;
  checkPoint(
    params: { x: number; y: number; expectedHwnd?: number; allowedRect?: Rect; geodePids?: number[]; geodeHwnds?: number[] },
    signal?: AbortSignal,
  ): Promise<HelperPointCheckResult>;
  inputAction(action: HelperInputAction, signal?: AbortSignal): Promise<{ ok: boolean; method?: string }>;
  focusWindow(params: { hwnd: number; geodePids?: number[]; geodeHwnds?: number[] }, signal?: AbortSignal): Promise<WindowInfo>;
  windowOp(
    params: { hwnd: number; op: 'minimize' | 'maximize' | 'restore' | 'move_resize' | 'close'; rect?: Rect; geodePids?: number[]; geodeHwnds?: number[] },
    signal?: AbortSignal,
  ): Promise<{ ok: boolean }>;
  openApp(params: { target: string; args?: string }, signal?: AbortSignal): Promise<{ ok: boolean }>;
  minimizeGeode(params?: { geodePids?: number[]; geodeHwnds?: number[] }, signal?: AbortSignal): Promise<{ minimizedHwnds: number[] }>;
  restoreGeode(signal?: AbortSignal): Promise<{ restoredHwnds: number[] }>;
  overlayShow(
    params: { state: OverlayState; monitorRects?: Rect[]; primaryRect?: Rect; hotkey: StopHotkey },
    signal?: AbortSignal,
  ): Promise<{ shown: boolean }>;
  overlayHide(signal?: AbortSignal): Promise<{ hidden: boolean }>;
  abort(signal?: AbortSignal): Promise<{ aborted: boolean; restoredGeodeHwnds: number[] }>;
  clearStop(signal?: AbortSignal): Promise<{ cleared: boolean }>;
  shutdown(): Promise<void>;
}

const DEFAULT_IDLE_SHUTDOWN_MS = 15 * 60_000;

interface PendingCall {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

export class ProcessHelperClient implements ComputerHelperClient {
  private readonly resolver: HelperBinaryResolver;
  private readonly idleMs: number;
  private readonly isControlActive: () => boolean;
  private readonly onRunningChange?: (running: boolean, resolved?: ResolvedBinary) => void;

  private proc: ShardProgram | null = null;
  private resolved: ResolvedBinary | null = null;
  private starting: Promise<void> | null = null;
  private nextId = 1;
  private readonly pending = new Map<number, PendingCall>();
  private readonly stopListeners = new Set<(event: HelperStoppedEvent) => void>();
  private idleTimer: ReturnType<typeof setTimeout> | null = null;
  private stderrTail = '';
  private closed = false;

  constructor(options: {
    resolver: HelperBinaryResolver;
    idleTimeoutMs?: number;
    isControlActive?: () => boolean;
    onRunningChange?: (running: boolean, resolved?: ResolvedBinary) => void;
  }) {
    this.resolver = options.resolver;
    this.idleMs = options.idleTimeoutMs ?? DEFAULT_IDLE_SHUTDOWN_MS;
    this.isControlActive = options.isControlActive ?? (() => false);
    this.onRunningChange = options.onRunningChange;
  }

  isRunning(): boolean {
    return this.proc !== null;
  }

  onStoppedByUser(listener: (event: HelperStoppedEvent) => void): () => void {
    this.stopListeners.add(listener);
    return () => {
      this.stopListeners.delete(listener);
    };
  }

  private touchIdleTimer(): void {
    if (this.idleTimer) {
      clearTimeout(this.idleTimer);
      this.idleTimer = null;
    }
    if (!this.proc || this.idleMs <= 0) return;
    this.idleTimer = setTimeout(() => {
      if (this.isControlActive() || this.pending.size > 0) {
        this.touchIdleTimer();
        return;
      }
      void this.stopProcess();
    }, this.idleMs);
    this.idleTimer.unref?.();
  }

  private async ensureStarted(signal?: AbortSignal): Promise<void> {
    if (this.closed) {
      throw new HelperRpcError('helper_closed', 'Computer Use helper client is shut down.');
    }
    if (this.proc) {
      this.touchIdleTimer();
      return;
    }
    if (this.starting) {
      await this.starting;
      return;
    }
    const work = (async () => {
      const bin = await this.resolver.ensure({ signal });
      const program = startProgram(bin.path, [], {
        stdin: 'pipe',
        stdout: 'pipe',
        stderr: 'pipe',
      });
      this.proc = program;
      this.resolved = bin;
      this.stderrTail = '';
      this.onRunningChange?.(true, bin);

      if (program.stdout) {
        void this.readStdoutLoop(program.stdout, program);
      }
      if (program.stderr) {
        void this.readStderrLoop(program.stderr);
      }
      void program.exited.then(exit => {
        if (this.proc === program) {
          this.proc = null;
          if (this.idleTimer) {
            clearTimeout(this.idleTimer);
            this.idleTimer = null;
          }
          const reason = this.stderrTail.trim()
            ? `Windows helper exited (code ${exit.code}): ${this.stderrTail.trim()}`
            : `Windows helper exited unexpectedly (code ${exit.code}).`;
          for (const [, call] of this.pending) {
            clearTimeout(call.timer);
            call.reject(new HelperRpcError('helper_exited', reason));
          }
          this.pending.clear();
          this.onRunningChange?.(false, this.resolved ?? undefined);
        }
      });

      this.touchIdleTimer();
    })().finally(() => {
      if (this.starting === work) this.starting = null;
    });
    this.starting = work;
    await work;
  }

  private async readStderrLoop(stream: ReadableStream<Uint8Array>): Promise<void> {
    const decoder = new TextDecoder();
    try {
      for await (const chunk of stream) {
        this.stderrTail = (this.stderrTail + decoder.decode(chunk, { stream: true })).slice(-2048);
      }
    } catch {}
  }

  private async readStdoutLoop(stream: ReadableStream<Uint8Array>, owner: ShardProgram): Promise<void> {
    const decoder = new TextDecoder();
    let buffer = '';
    try {
      for await (const chunk of stream) {
        if (this.proc !== owner) break;
        buffer += decoder.decode(chunk, { stream: true });
        let nl: number;
        while ((nl = buffer.indexOf('\n')) >= 0) {
          const line = buffer.slice(0, nl).trim();
          buffer = buffer.slice(nl + 1);
          if (!line) continue;
          this.handleLine(line);
        }
      }
    } catch {}
  }

  private handleLine(line: string): void {
    let msg: Record<string, unknown>;
    try {
      msg = JSON.parse(line) as Record<string, unknown>;
    } catch {
      return;
    }
    if (typeof msg.event === 'string') {
      if (msg.event === 'stopped_by_user' && msg.data && typeof msg.data === 'object') {
        const data = msg.data as HelperStoppedEvent;
        for (const listener of this.stopListeners) {
          try {
            listener(data);
          } catch {}
        }
      }
      return;
    }
    const id = typeof msg.id === 'number' ? msg.id : -1;
    const call = this.pending.get(id);
    if (!call) return;
    this.pending.delete(id);
    clearTimeout(call.timer);
    if (msg.error && typeof msg.error === 'object') {
      const err = msg.error as { code?: string; message?: string; data?: unknown };
      call.reject(
        new HelperRpcError(
          err.code ?? 'helper_error',
          err.message ?? 'Windows helper returned an error.',
          err.data,
        ),
      );
    } else {
      call.resolve(msg.result);
    }
  }

  private async call<T>(
    method: string,
    params: Record<string, unknown> = {},
    options: { signal?: AbortSignal; timeoutMs?: number; startIfStopped?: boolean } = {},
  ): Promise<T> {
    if (options.startIfStopped === false && !this.proc) {
      throw new HelperRpcError('helper_not_running', 'Windows helper is not running.');
    }
    await this.ensureStarted(options.signal);
    const proc = this.proc;
    if (!proc?.stdin) {
      throw new HelperRpcError('helper_unavailable', 'Windows helper stdin is unavailable.');
    }
    this.touchIdleTimer();

    const id = this.nextId++;
    const timeoutMs = options.timeoutMs ?? 15_000;

    return new Promise<T>((resolve, reject) => {
      const onAbort = () => {
        const entry = this.pending.get(id);
        if (!entry) return;
        this.pending.delete(id);
        clearTimeout(entry.timer);
        reject(new HelperRpcError('aborted', `Helper RPC "${method}" aborted.`));
      };
      if (options.signal?.aborted) {
        onAbort();
        return;
      }
      options.signal?.addEventListener('abort', onAbort, { once: true });

      const timer = setTimeout(() => {
        this.pending.delete(id);
        options.signal?.removeEventListener('abort', onAbort);
        reject(new HelperRpcError('timeout', `Helper RPC "${method}" timed out after ${timeoutMs}ms.`));
      }, timeoutMs);
      timer.unref?.();

      this.pending.set(id, {
        resolve: val => {
          options.signal?.removeEventListener('abort', onAbort);
          resolve(val as T);
        },
        reject: err => {
          options.signal?.removeEventListener('abort', onAbort);
          reject(err);
        },
        timer,
      });

      const payload = `${JSON.stringify({ id, method, params })}\n`;
      Promise.resolve(proc.stdin!.write(payload))
        .then(() => proc.stdin?.flush?.())
        .catch(err => {
          const entry = this.pending.get(id);
          if (!entry) return;
          this.pending.delete(id);
          clearTimeout(entry.timer);
          options.signal?.removeEventListener('abort', onAbort);
          reject(new HelperRpcError('write_failed', err instanceof Error ? err.message : String(err)));
        });
    });
  }

  async stopProcess(): Promise<void> {
    if (this.idleTimer) {
      clearTimeout(this.idleTimer);
      this.idleTimer = null;
    }
    const proc = this.proc;
    if (!proc) return;
    try {
      await this.call('shutdown', {}, { timeoutMs: 1_500, startIfStopped: false });
    } catch {}
    try {
      await proc.stop(1_000);
    } catch {}
    if (this.proc === proc) {
      this.proc = null;
      this.onRunningChange?.(false, this.resolved ?? undefined);
    }
  }

  async shutdown(): Promise<void> {
    this.closed = true;
    await this.stopProcess();
  }

  ping(signal?: AbortSignal) {
    return this.call<{ version: string; platform: string; pid: number; dpiAware: boolean; monitorsCount: number; stopped: boolean }>('ping', {}, { signal });
  }
  listMonitors(signal?: AbortSignal) {
    return this.call<{ monitors: MonitorInfo[]; virtualDesktop: Rect; dpiAware: boolean }>('list_monitors', {}, { signal });
  }
  listWindows(params: { geodePids?: number[]; geodeHwnds?: number[] } = {}, signal?: AbortSignal) {
    return this.call<{ windows: WindowInfo[]; foregroundHwnd: number; geodeHwnds: number[] }>('list_windows', params, { signal });
  }
  capture(params: HelperCaptureParams, signal?: AbortSignal) {
    return this.call<HelperCaptureResult>('capture', params, { signal, timeoutMs: 10_000 });
  }
  frameHash(params: { monitorId?: string; rect?: Rect }, signal?: AbortSignal) {
    return this.call<{ frameHash: string }>('frame_hash', params, { signal, timeoutMs: 5_000 });
  }
  waitSettle(
    params: { monitorId?: string; rect?: Rect; baselineHash: string; onsetMs?: number; stableMs?: number; maxWaitMs?: number; pollMs?: number },
    signal?: AbortSignal,
  ) {
    return this.call<HelperSettleResult>('wait_settle', params, { signal, timeoutMs: (params.maxWaitMs ?? 2000) + 3000 });
  }
  uiaSnapshot(params: { hwnd?: number; frameRect: Rect; maxElements?: number; maxDepth?: number }, signal?: AbortSignal) {
    return this.call<HelperUiaResult>('uia_snapshot', params, { signal, timeoutMs: 5_000 });
  }
  checkPoint(
    params: { x: number; y: number; expectedHwnd?: number; allowedRect?: Rect; geodePids?: number[]; geodeHwnds?: number[] },
    signal?: AbortSignal,
  ) {
    return this.call<HelperPointCheckResult>('check_point', params, { signal, timeoutMs: 4_000 });
  }
  inputAction(action: HelperInputAction, signal?: AbortSignal) {
    return this.call<{ ok: boolean; method?: string }>('input_action', action as unknown as Record<string, unknown>, { signal, timeoutMs: 15_000 });
  }
  focusWindow(params: { hwnd: number; geodePids?: number[]; geodeHwnds?: number[] }, signal?: AbortSignal) {
    return this.call<WindowInfo>('focus_window', params, { signal });
  }
  windowOp(
    params: { hwnd: number; op: 'minimize' | 'maximize' | 'restore' | 'move_resize' | 'close'; rect?: Rect; geodePids?: number[]; geodeHwnds?: number[] },
    signal?: AbortSignal,
  ) {
    return this.call<{ ok: boolean }>('window_op', params, { signal });
  }
  openApp(params: { target: string; args?: string }, signal?: AbortSignal) {
    return this.call<{ ok: boolean }>('open_app', params, { signal });
  }
  minimizeGeode(params: { geodePids?: number[]; geodeHwnds?: number[] } = {}, signal?: AbortSignal) {
    return this.call<{ minimizedHwnds: number[] }>('minimize_geode', params, { signal });
  }
  restoreGeode(signal?: AbortSignal) {
    if (!this.proc) return Promise.resolve({ restoredHwnds: [] });
    return this.call<{ restoredHwnds: number[] }>('restore_geode', {}, { signal, startIfStopped: false });
  }
  overlayShow(
    params: { state: OverlayState; monitorRects?: Rect[]; primaryRect?: Rect; hotkey: StopHotkey },
    signal?: AbortSignal,
  ) {
    return this.call<{ shown: boolean }>('overlay_show', params, { signal, timeoutMs: 5_000 });
  }
  overlayHide(signal?: AbortSignal) {
    if (!this.proc) return Promise.resolve({ hidden: true });
    return this.call<{ hidden: boolean }>('overlay_hide', {}, { signal, startIfStopped: false, timeoutMs: 3_000 });
  }
  abort(signal?: AbortSignal) {
    if (!this.proc) return Promise.resolve({ aborted: true, restoredGeodeHwnds: [] });
    return this.call<{ aborted: boolean; restoredGeodeHwnds: number[] }>('abort', {}, { signal, startIfStopped: false, timeoutMs: 3_000 });
  }
  clearStop(signal?: AbortSignal) {
    if (!this.proc) return Promise.resolve({ cleared: true });
    return this.call<{ cleared: boolean }>('clear_stop', {}, { signal, startIfStopped: false, timeoutMs: 3_000 });
  }
}
