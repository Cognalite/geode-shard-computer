import type {
  ComputerSettings,
  ControlSessionState,
  MonitorInfo,
  Rect,
} from '../shared/types';
import type { ComputerHelperClient, HelperStoppedEvent } from './helper/client';

export const STOPPED_BY_USER_MESSAGE =
  'Desktop control was stopped by the user. Do not perform further desktop actions; summarize where you stopped and ask the user how to proceed.';

export interface ControlSessionOptions {
  helper: ComputerHelperClient;
  geodePids?: number[];
  /** Idle timeout (ms) before hiding the overlay when no chat run hook fires (e.g. Code Mode gateway). */
  idleFallbackMs?: number;
  /** Cooldown (ms) before a synthetic gateway caller's soft-stop latch auto-clears. */
  gatewayLatchResetMs?: number;
  onStateChange?: (state: ControlSessionState) => void;
}

function isSyntheticChatId(chatId: string): boolean {
  return !chatId || chatId.startsWith('shard:');
}

export class ControlSessionManager {
  private readonly helper: ComputerHelperClient;
  private readonly geodePids: number[];
  private readonly idleFallbackMs: number;
  private readonly gatewayLatchResetMs: number;
  private readonly onStateChange?: (state: ControlSessionState) => void;

  private active = false;
  private phase: 'idle' | 'acting' | 'thinking' = 'idle';
  private stoppedByUser = false;
  private stoppedAt: number | undefined;
  private stopSource: 'pill' | 'hotkey' | 'api' | undefined;
  private ownerChatId: string | null = null;
  private geodeMinimized = false;
  private idleTimer: ReturnType<typeof setTimeout> | null = null;
  private lastOverlayArgs: { monitorRects: Rect[]; primaryRect: Rect } | null = null;
  private unsubscribeHelper: (() => void) | null = null;

  constructor(options: ControlSessionOptions) {
    this.helper = options.helper;
    this.geodePids = options.geodePids ?? [];
    this.idleFallbackMs = options.idleFallbackMs ?? 20_000;
    this.gatewayLatchResetMs = options.gatewayLatchResetMs ?? 12_000;
    this.onStateChange = options.onStateChange;

    this.unsubscribeHelper = this.helper.onStoppedByUser(event => {
      this.handleHelperStopped(event);
    });
  }

  getState(): ControlSessionState {
    return {
      active: this.active,
      phase: this.phase,
      stoppedByUser: this.stoppedByUser,
      ...(this.stoppedAt !== undefined ? { stoppedAt: this.stoppedAt } : {}),
      ...(this.stopSource !== undefined ? { stopSource: this.stopSource } : {}),
    };
  }

  isControlActive(): boolean {
    return this.active;
  }

  isStopped(): boolean {
    return this.stoppedByUser;
  }

  private emit(): void {
    this.onStateChange?.(this.getState());
  }

  private clearIdleTimer(): void {
    if (this.idleTimer) {
      clearTimeout(this.idleTimer);
      this.idleTimer = null;
    }
  }

  private armIdleTimer(): void {
    this.clearIdleTimer();
    if (!this.active || this.idleFallbackMs <= 0) return;
    this.idleTimer = setTimeout(() => {
      void this.endSession({ clearLatch: false });
    }, this.idleFallbackMs);
    this.idleTimer.unref?.();
  }

  private handleHelperStopped(event: HelperStoppedEvent): void {
    this.clearIdleTimer();
    this.active = false;
    this.phase = 'idle';
    this.stoppedByUser = true;
    this.stoppedAt = event.timestampMs || Date.now();
    this.stopSource = event.source;
    void this.helper.overlayHide().catch(() => {});
    if (this.geodeMinimized) {
      this.geodeMinimized = false;
      void this.helper.restoreGeode().catch(() => {});
    }
    this.emit();
  }

  private resolveOverlayRects(
    monitors: MonitorInfo[],
    settings: ComputerSettings,
  ): { monitorRects: Rect[]; primaryRect: Rect } {
    if (monitors.length === 0) {
      const fallback = { x: 0, y: 0, width: 1920, height: 1080 };
      return { monitorRects: [fallback], primaryRect: fallback };
    }
    if (settings.allowedMonitor && settings.allowedMonitor !== 'all') {
      const matched = monitors.find(
        m => m.id === settings.allowedMonitor || m.deviceName === settings.allowedMonitor,
      );
      if (matched) {
        return { monitorRects: [matched.rect], primaryRect: matched.rect };
      }
    }
    const primary = monitors.find(m => m.primary) ?? monitors[0]!;
    return {
      monitorRects: monitors.map(m => m.rect),
      primaryRect: primary.rect,
    };
  }

  /**
   * Enter acting phase for a `computer_act` invocation.
   * Refuses immediately with `stopped_by_user` if the user latched soft-stop during this run.
   */
  async beginActing(params: {
    chatId: string;
    settings: ComputerSettings;
    monitors: MonitorInfo[];
    signal?: AbortSignal;
  }): Promise<{ ok: true } | { ok: false; errorCode: 'stopped_by_user'; text: string }> {
    if (this.stoppedByUser) {
      // For synthetic gateway callers (Code Mode) where chat run hooks don't fire,
      // auto-clear the latch after the cooldown period so a fresh user prompt works.
      if (
        isSyntheticChatId(params.chatId) &&
        this.stoppedAt !== undefined &&
        Date.now() - this.stoppedAt >= this.gatewayLatchResetMs
      ) {
        this.stoppedByUser = false;
        this.stoppedAt = undefined;
        this.stopSource = undefined;
      } else {
        return {
          ok: false,
          errorCode: 'stopped_by_user',
          text: STOPPED_BY_USER_MESSAGE,
        };
      }
    }

    this.clearIdleTimer();
    const wasActive = this.active;
    this.ownerChatId = params.chatId;

    await this.helper.clearStop(params.signal);

    if (!wasActive && params.settings.autoMinimizeGeode) {
      const minRes = await this.helper.minimizeGeode({ geodePids: this.geodePids }, params.signal).catch(() => null);
      if (minRes && minRes.minimizedHwnds.length > 0) {
        this.geodeMinimized = true;
      }
    }

    const rects = this.resolveOverlayRects(params.monitors, params.settings);
    this.lastOverlayArgs = rects;

    await this.helper.overlayShow(
      {
        state: 'acting',
        monitorRects: rects.monitorRects,
        primaryRect: rects.primaryRect,
        hotkey: params.settings.stopHotkey,
      },
      params.signal,
    );

    // Check if Stop was pressed right as the overlay came up.
    if (this.stoppedByUser) {
      return {
        ok: false,
        errorCode: 'stopped_by_user',
        text: STOPPED_BY_USER_MESSAGE,
      };
    }

    this.active = true;
    this.phase = 'acting';
    this.emit();
    return { ok: true };
  }

  /**
   * Transition cleanly from acting -> thinking so the indicator stays softly visible
   * while the model thinks between turns without flickering, keeping Stop clickable at any moment.
   */
  async finishActing(settings: ComputerSettings): Promise<void> {
    if (this.stoppedByUser) {
      this.active = false;
      this.phase = 'idle';
      this.clearIdleTimer();
      await this.helper.overlayHide().catch(() => {});
      if (this.geodeMinimized) {
        this.geodeMinimized = false;
        await this.helper.restoreGeode().catch(() => {});
      }
      this.emit();
      return;
    }

    if (!this.active) return;
    this.phase = 'thinking';
    const rects = this.lastOverlayArgs;
    await this.helper
      .overlayShow({
        state: 'thinking',
        monitorRects: rects?.monitorRects,
        primaryRect: rects?.primaryRect,
        hotkey: settings.stopHotkey,
      })
      .catch(() => {});
    this.armIdleTimer();
    this.emit();
  }

  /** Keep the thinking indicator alive when the model calls `computer_observe` during an active session. */
  touchActivity(): void {
    if (this.active && this.phase === 'thinking') {
      this.armIdleTimer();
    }
  }

  /** Programmatic or UI/role soft-stop. */
  async stopNow(source: 'pill' | 'hotkey' | 'api' = 'api'): Promise<ControlSessionState> {
    this.clearIdleTimer();
    this.active = false;
    this.phase = 'idle';
    this.stoppedByUser = true;
    this.stoppedAt = Date.now();
    this.stopSource = source;
    await this.helper.abort().catch(() => {});
    await this.helper.overlayHide().catch(() => {});
    if (this.geodeMinimized) {
      this.geodeMinimized = false;
      await this.helper.restoreGeode().catch(() => {});
    }
    this.emit();
    return this.getState();
  }

  /** Called by `run.started` and `message.received` hooks to clear any prior soft-stop latch for the next user turn. */
  onTurnReset(chatId?: string): void {
    if (chatId && this.ownerChatId && this.ownerChatId !== chatId && this.active) {
      return;
    }
    if (this.stoppedByUser) {
      this.stoppedByUser = false;
      this.stoppedAt = undefined;
      this.stopSource = undefined;
      void this.helper.clearStop().catch(() => {});
      this.emit();
    }
  }

  /** Called by `run.completed` / `run.failed` hooks to dismiss the overlay cleanly and restore Geode. */
  async onRunFinished(chatId?: string): Promise<void> {
    if (chatId && this.ownerChatId && this.ownerChatId !== chatId) {
      return;
    }
    await this.endSession({ clearLatch: true });
  }

  async endSession(options: { clearLatch: boolean }): Promise<void> {
    this.clearIdleTimer();
    const changed = this.active || this.phase !== 'idle' || (options.clearLatch && this.stoppedByUser);
    this.active = false;
    this.phase = 'idle';
    this.ownerChatId = null;
    if (options.clearLatch) {
      this.stoppedByUser = false;
      this.stoppedAt = undefined;
      this.stopSource = undefined;
      await this.helper.clearStop().catch(() => {});
    }
    await this.helper.overlayHide().catch(() => {});
    if (this.geodeMinimized) {
      this.geodeMinimized = false;
      await this.helper.restoreGeode().catch(() => {});
    }
    if (changed) {
      this.emit();
    }
  }

  async shutdown(): Promise<void> {
    this.clearIdleTimer();
    this.unsubscribeHelper?.();
    this.unsubscribeHelper = null;
    await this.endSession({ clearLatch: true });
  }
}
