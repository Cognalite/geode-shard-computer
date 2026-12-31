import type { ComputerSettings, Rect, WindowInfo } from '../../shared/types';
import {
  HelperRpcError,
  type ComputerHelperClient,
} from '../helper/client';
import {
  STOPPED_BY_USER_MESSAGE,
  type ControlSessionManager,
} from '../control-session';
import { denormalizePoint } from '../observe/coords';
import { runObserve, type ObservationStore, type ObserveResult } from '../observe/snapshot';
import {
  checkStepPreconditions,
  getAllowedMonitorRect,
  guardForegroundKeyboard,
  guardTargetPoint,
  resolveNormalizedOrRefTarget,
} from './guards';

export type ActStepOp =
  | 'click'
  | 'dblclick'
  | 'right_click'
  | 'middle_click'
  | 'move'
  | 'drag'
  | 'scroll'
  | 'type'
  | 'key'
  | 'focus_window'
  | 'window_op'
  | 'open_app'
  | 'wait'
  | 'assert';

export type ActStep = {
  op: ActStepOp;
  ref?: string;
  point?: [number, number];
  toPoint?: [number, number];
  toRef?: string;
  modifiers?: string[];
  button?: 'left' | 'right' | 'middle';
  dx?: number;
  dy?: number;
  text?: string;
  clearFirst?: boolean;
  pressEnter?: boolean;
  key?: string;
  windowId?: string;
  windowTitle?: string;
  windowAction?: 'minimize' | 'maximize' | 'restore' | 'move_resize' | 'close';
  rect?: [number, number, number, number];
  app?: string;
  args?: string;
  ms?: number;
  expectWindowContains?: string;
  expectRefVisible?: string;
};

export type ActArgs = Partial<ActStep> & {
  steps?: ActStep[];
  epoch?: number;
  annotate?: boolean;
  highDetail?: boolean;
  screenshot?: boolean;
  settle?: boolean;
};

export type ActBatchResult = {
  text: string;
  images?: { data: string; mime: string }[];
  transientImages?: boolean;
  error?: boolean;
  errorCode?: string;
  completedSteps: number;
  stoppedAt?: number;
  reason?: string;
};

const MAX_BATCH_STEPS = 16;

function normalizeSteps(args: ActArgs): { ok: true; steps: ActStep[] } | { ok: false; error: string } {
  if (Array.isArray(args.steps) && args.steps.length > 0) {
    if (args.steps.length > MAX_BATCH_STEPS) {
      return { ok: false, error: `computer_act supports at most ${MAX_BATCH_STEPS} steps per batch (received ${args.steps.length}).` };
    }
    for (let i = 0; i < args.steps.length; i++) {
      const s = args.steps[i];
      if (!s || typeof s !== 'object' || typeof s.op !== 'string') {
        return { ok: false, error: `Step ${i + 1} is missing a valid "op".` };
      }
    }
    return { ok: true, steps: args.steps };
  }
  if (typeof args.op === 'string') {
    return { ok: true, steps: [args as ActStep] };
  }
  return { ok: false, error: 'computer_act requires either "op" (single step) or a non-empty "steps" array.' };
}

function isStoppedError(error: unknown): boolean {
  return error instanceof HelperRpcError && error.code === 'stopped_by_user';
}

function resolveWindowForStep(store: ObservationStore, step: ActStep): WindowInfo | undefined {
  return store.resolveWindowHandle({
    windowId: step.windowId,
    windowTitle: step.windowTitle,
  });
}

export async function runActBatch(params: {
  helper: ComputerHelperClient;
  store: ObservationStore;
  control: ControlSessionManager;
  settings: ComputerSettings;
  chatId: string;
  args: ActArgs;
  geodePids?: number[];
  signal?: AbortSignal;
}): Promise<ActBatchResult> {
  const { helper, store, control, settings, chatId, args, geodePids = [], signal } = params;

  const normalized = normalizeSteps(args);
  if (!normalized.ok) {
    return {
      error: true,
      errorCode: 'invalid_arguments',
      text: normalized.error,
      completedSteps: 0,
    };
  }
  const steps = normalized.steps;

  // Refresh monitor metadata if we haven't seen monitors yet.
  if (store.monitors.length === 0) {
    const mon = await helper.listMonitors(signal);
    store.monitors = mon.monitors;
  }

  // Acquire control session / show native WDA_EXCLUDEFROMCAPTURE border + floating Stop pill.
  // Refuses immediately if user already latched soft-stop!
  const sessionStart = await control.beginActing({
    chatId,
    settings,
    monitors: store.monitors,
    signal,
  });
  if (!sessionStart.ok) {
    return {
      error: true,
      errorCode: sessionStart.errorCode,
      text: sessionStart.text,
      completedSteps: 0,
      stoppedAt: 0,
      reason: sessionStart.text,
    };
  }

  // Capture baseline frame hash for adaptive settle.
  let baselineHash = store.lastFrame?.frameHash ?? '';
  if (!baselineHash) {
    try {
      const targetMon =
        settings.allowedMonitor !== 'all'
          ? settings.allowedMonitor
          : store.monitors.find(m => m.primary)?.id ?? store.monitors[0]?.id;
      const fh = await helper.frameHash({ monitorId: targetMon }, signal);
      baselineHash = fh.frameHash;
    } catch {}
  }

  let completedSteps = 0;
  let stoppedAt: number | undefined;
  let failureCode: string | undefined;
  let failureReason: string | undefined;
  let userStopped = false;
  let actionSummaries: string[] = [];

  try {
    for (let i = 0; i < steps.length; i++) {
      if (control.isStopped() || signal?.aborted) {
        userStopped = control.isStopped();
        stoppedAt = i;
        failureCode = userStopped ? 'stopped_by_user' : 'aborted';
        failureReason = userStopped ? STOPPED_BY_USER_MESSAGE : 'Action aborted.';
        break;
      }

      const step = steps[i]!;

      // Lightweight per-step preconditions.
      const pre = await checkStepPreconditions({
        helper,
        store,
        expectWindowContains: step.expectWindowContains,
        expectRefVisible: step.expectRefVisible,
        geodePids,
        signal,
      });
      if (!pre.ok) {
        stoppedAt = i;
        failureCode = pre.errorCode;
        failureReason = pre.reason;
        break;
      }

      try {
        const res = await executeSingleStep({
          helper,
          store,
          settings,
          step,
          epoch: i === 0 ? args.epoch : undefined,
          geodePids,
          control,
          signal,
        });
        if (!res.ok) {
          stoppedAt = i;
          failureCode = res.errorCode;
          failureReason = res.reason;
          if (res.errorCode === 'stopped_by_user') userStopped = true;
          break;
        }
        completedSteps += 1;
        actionSummaries.push(res.summary);
      } catch (err) {
        if (isStoppedError(err) || control.isStopped()) {
          userStopped = true;
          stoppedAt = i;
          failureCode = 'stopped_by_user';
          failureReason = STOPPED_BY_USER_MESSAGE;
          break;
        }
        stoppedAt = i;
        failureCode = err instanceof HelperRpcError ? err.code : 'step_failed';
        failureReason = err instanceof Error ? err.message : String(err);
        break;
      }

      if (control.isStopped()) {
        userStopped = true;
        stoppedAt = i;
        failureCode = 'stopped_by_user';
        failureReason = STOPPED_BY_USER_MESSAGE;
        break;
      }
    }

    if (userStopped || control.isStopped()) {
      await control.finishActing(settings);
      return {
        error: true,
        errorCode: 'stopped_by_user',
        text: STOPPED_BY_USER_MESSAGE,
        completedSteps,
        stoppedAt,
        reason: STOPPED_BY_USER_MESSAGE,
      };
    }

    // Adaptive settle after mutations (no dumb fixed sleep!).
    let settleNote = '';
    const didMutate = completedSteps > 0;
    if (didMutate && args.settle !== false && baselineHash) {
      try {
        const targetMon =
          store.lastFrame?.monitorId ??
          (settings.allowedMonitor !== 'all' ? settings.allowedMonitor : undefined);
        const settle = await helper.waitSettle(
          {
            monitorId: targetMon,
            rect: store.lastFrame?.scope === 'monitor' ? undefined : store.lastFrame?.sourceRect,
            baselineHash,
            onsetMs: 250,
            stableMs: 170,
            maxWaitMs: 2000,
            pollMs: 25,
          },
          signal,
        );
        settleNote = `settled=${settle.settled ? 'yes' : 'cap'} (${settle.elapsedMs}ms${settle.changed ? ', visual changed' : ', no visual change'})`;
      } catch (err) {
        if (isStoppedError(err) || control.isStopped()) {
          await control.finishActing(settings);
          return {
            error: true,
            errorCode: 'stopped_by_user',
            text: STOPPED_BY_USER_MESSAGE,
            completedSteps,
            stoppedAt,
            reason: STOPPED_BY_USER_MESSAGE,
          };
        }
      }
    }

    // Collect post-action observation: AX diff + frame-hash deduped transient screenshot.
    let postObs: ObserveResult | null = null;
    try {
      postObs = await runObserve({
        helper,
        store,
        settings,
        args: {
          scope: store.lastFrame?.scope === 'window' ? 'window' : 'monitor',
          monitor: store.lastFrame?.monitorId,
          annotate: args.annotate,
          highDetail: args.highDetail,
          screenshot: args.screenshot,
        },
        geodePids,
        isPostAction: true,
        dedupUnchangedImage: true,
        signal,
      });
    } catch {}

    await control.finishActing(settings);

    const headerLines: string[] = [];
    if (failureReason) {
      headerLines.push(
        `Batch halted at step ${(stoppedAt ?? 0) + 1}/${steps.length} (completedSteps=${completedSteps}, errorCode=${failureCode}): ${failureReason}`,
      );
    } else {
      headerLines.push(
        `Completed ${completedSteps}/${steps.length} step${steps.length === 1 ? '' : 's'}${settleNote ? ` · ${settleNote}` : ''}`,
      );
    }
    if (actionSummaries.length > 0) {
      headerLines.push(`Executed: ${actionSummaries.join(' -> ')}`);
    }
    if (postObs?.text) {
      headerLines.push('', postObs.text);
    }

    return {
      text: headerLines.join('\n'),
      ...(postObs?.images ? { images: postObs.images, transientImages: true } : {}),
      ...(failureReason ? { error: true, errorCode: failureCode } : {}),
      completedSteps,
      ...(stoppedAt !== undefined ? { stoppedAt } : {}),
      ...(failureReason ? { reason: failureReason } : {}),
    };
  } finally {
    // Ensure we never stay stuck in 'acting' if an unexpected exception escaped.
    if (control.getState().phase === 'acting') {
      await control.finishActing(settings).catch(() => {});
    }
  }
}

async function executeSingleStep(params: {
  helper: ComputerHelperClient;
  store: ObservationStore;
  settings: ComputerSettings;
  step: ActStep;
  epoch?: number;
  geodePids: number[];
  control: ControlSessionManager;
  signal?: AbortSignal;
}): Promise<{ ok: true; summary: string } | { ok: false; errorCode: string; reason: string }> {
  const { helper, store, settings, step, epoch, geodePids, control, signal } = params;

  switch (step.op) {
    case 'click':
    case 'dblclick':
    case 'right_click':
    case 'middle_click':
    case 'move': {
      const target = resolveNormalizedOrRefTarget({
        store,
        ref: step.ref,
        point: step.point,
        epoch,
      });
      if (!target.ok) return target;
      const checked = await guardTargetPoint({
        helper,
        store,
        settings,
        point: target.point,
        expectedHwnd: target.expectedHwnd,
        geodePids,
        signal,
      });
      if (!checked.ok) return checked;

      if (step.op === 'move') {
        await helper.inputAction({ op: 'move', x: target.point.x, y: target.point.y }, signal);
      } else {
        await helper.inputAction(
          {
            op: step.op,
            x: target.point.x,
            y: target.point.y,
            modifiers: step.modifiers,
          },
          signal,
        );
        store.lastClick = target.point;
      }
      const label = step.ref ?? `[${step.point?.[0]},${step.point?.[1]}]`;
      return { ok: true, summary: `${step.op}(${label})` };
    }

    case 'drag': {
      const from = resolveNormalizedOrRefTarget({
        store,
        ref: step.ref,
        point: step.point,
        epoch,
      });
      if (!from.ok) return from;
      const to = resolveNormalizedOrRefTarget({
        store,
        ref: step.toRef,
        point: step.toPoint,
      });
      if (!to.ok) {
        return {
          ok: false,
          errorCode: to.errorCode,
          reason: `drag destination invalid: ${to.reason}`,
        };
      }
      const checkFrom = await guardTargetPoint({
        helper,
        store,
        settings,
        point: from.point,
        expectedHwnd: from.expectedHwnd,
        geodePids,
        signal,
      });
      if (!checkFrom.ok) return checkFrom;
      const checkTo = await guardTargetPoint({
        helper,
        store,
        settings,
        point: to.point,
        geodePids,
        signal,
      });
      if (!checkTo.ok) return checkTo;

      await helper.inputAction(
        {
          op: 'drag',
          x: from.point.x,
          y: from.point.y,
          x2: to.point.x,
          y2: to.point.y,
          button: step.button ?? 'left',
        },
        signal,
      );
      store.lastClick = to.point;
      return { ok: true, summary: `drag` };
    }

    case 'scroll': {
      let pt = store.lastClick;
      let expectedHwnd: number | undefined;
      if (step.ref || step.point) {
        const target = resolveNormalizedOrRefTarget({
          store,
          ref: step.ref,
          point: step.point,
          epoch,
        });
        if (!target.ok) return target;
        pt = target.point;
        expectedHwnd = target.expectedHwnd;
      } else if (store.lastFrame) {
        pt = denormalizePoint(500, 500, store.lastFrame.sourceRect);
      }
      if (!pt) {
        return {
          ok: false,
          errorCode: 'missing_target',
          reason: 'scroll requires a target ref/point or a prior observed frame.',
        };
      }
      const checked = await guardTargetPoint({
        helper,
        store,
        settings,
        point: pt,
        expectedHwnd,
        geodePids,
        signal,
      });
      if (!checked.ok) return checked;

      const dy = step.dy ?? 3;
      const dx = step.dx ?? 0;
      await helper.inputAction({ op: 'scroll', x: pt.x, y: pt.y, dx, dy }, signal);
      return { ok: true, summary: `scroll(dx=${dx},dy=${dy})` };
    }

    case 'type': {
      const text = step.text ?? '';
      // If a ref or point is supplied alongside type, focus/click it first cleanly!
      if (step.ref || step.point) {
        const target = resolveNormalizedOrRefTarget({
          store,
          ref: step.ref,
          point: step.point,
          epoch,
        });
        if (!target.ok) return target;
        const checked = await guardTargetPoint({
          helper,
          store,
          settings,
          point: target.point,
          expectedHwnd: target.expectedHwnd,
          geodePids,
          signal,
        });
        if (!checked.ok) return checked;
        await helper.inputAction({ op: 'click', x: target.point.x, y: target.point.y }, signal);
        store.lastClick = target.point;
      } else {
        const kbGuard = await guardForegroundKeyboard({ helper, store, geodePids, signal });
        if (!kbGuard.ok) return kbGuard;
      }

      await helper.inputAction(
        {
          op: 'type',
          text,
          clearFirst: step.clearFirst === true,
          pressEnter: step.pressEnter === true,
        },
        signal,
      );
      return { ok: true, summary: `type(${text.length} chars${step.pressEnter ? '+Enter' : ''})` };
    }

    case 'key': {
      const combo = step.key?.trim();
      if (!combo) {
        return { ok: false, errorCode: 'invalid_key', reason: 'key step requires "key" (e.g. "Ctrl+S", "Enter").' };
      }
      const kbGuard = await guardForegroundKeyboard({ helper, store, geodePids, signal });
      if (!kbGuard.ok) return kbGuard;

      await helper.inputAction({ op: 'key', combo }, signal);
      return { ok: true, summary: `key(${combo})` };
    }

    case 'focus_window': {
      const winList = await helper.listWindows({ geodePids, geodeHwnds: store.geodeHwnds }, signal);
      store.windows = winList.windows;
      store.geodeHwnds = winList.geodeHwnds;
      const target = resolveWindowForStep(store, step);
      if (!target) {
        return {
          ok: false,
          errorCode: 'window_not_found',
          reason: `Could not find window matching windowId=${step.windowId ?? ''} windowTitle=${step.windowTitle ?? ''}.`,
        };
      }
      if (target.isGeode) {
        return {
          ok: false,
          errorCode: 'geode_self_exclusion',
          reason: 'Refused: cannot focus or control Geode’s own window.',
        };
      }
      if (target.elevated) {
        return {
          ok: false,
          errorCode: 'elevated_window',
          reason: `Elevated window requires user input: "${target.title}" is running as Administrator.`,
        };
      }
      const allowed = getAllowedMonitorRect(store, settings);
      if (!allowed.ok) return allowed;
      if (
        settings.allowedMonitor !== 'all' &&
        target.monitorId !== settings.allowedMonitor
      ) {
        return {
          ok: false,
          errorCode: 'outside_allowed_monitor',
          reason: `Window "${target.title}" is on ${target.monitorId}, outside Allowed monitor ${settings.allowedMonitor}.`,
        };
      }
      const focused = await helper.focusWindow(
        { hwnd: target.hwnd, geodePids, geodeHwnds: store.geodeHwnds },
        signal,
      );
      if (!focused.active) {
        return {
          ok: false,
          errorCode: 'focus_failed',
          reason: `Could not transfer foreground focus to "${target.title}" (${target.processName}). Another window still holds foreground focus.`,
        };
      }
      return { ok: true, summary: `focus_window("${target.title}")` };
    }

    case 'window_op': {
      const winList = await helper.listWindows({ geodePids, geodeHwnds: store.geodeHwnds }, signal);
      store.windows = winList.windows;
      store.geodeHwnds = winList.geodeHwnds;
      const action = step.windowAction;
      if (!action) {
        return {
          ok: false,
          errorCode: 'invalid_arguments',
          reason: 'window_op requires windowAction ("minimize" | "maximize" | "restore" | "move_resize" | "close").',
        };
      }
      const target =
        step.windowId || step.windowTitle
          ? resolveWindowForStep(store, step)
          : winList.windows.find(w => w.hwnd === winList.foregroundHwnd && !w.isGeode);
      if (!target) {
        return { ok: false, errorCode: 'window_not_found', reason: 'No matching target window for window_op.' };
      }
      if (target.isGeode) {
        return { ok: false, errorCode: 'geode_self_exclusion', reason: 'Refused: cannot run window_op on Geode’s own window.' };
      }
      if (target.elevated) {
        return { ok: false, errorCode: 'elevated_window', reason: `Elevated window requires user input: "${target.title}" is running as Administrator.` };
      }
      let physRect: Rect | undefined;
      if (action === 'move_resize') {
        if (!step.rect || step.rect.length !== 4 || !store.lastFrame) {
          return {
            ok: false,
            errorCode: 'invalid_arguments',
            reason: 'window_op move_resize requires rect: [x1, y1, x2, y2] in 0..1000 coordinates relative to the last observed frame.',
          };
        }
        const tl = denormalizePoint(step.rect[0], step.rect[1], store.lastFrame.sourceRect);
        const br = denormalizePoint(step.rect[2], step.rect[3], store.lastFrame.sourceRect);
        physRect = {
          x: tl.x,
          y: tl.y,
          width: Math.max(80, br.x - tl.x),
          height: Math.max(60, br.y - tl.y),
        };
      }
      await helper.windowOp(
        {
          hwnd: target.hwnd,
          op: action,
          rect: physRect,
          geodePids,
          geodeHwnds: store.geodeHwnds,
        },
        signal,
      );
      return { ok: true, summary: `window_op(${action}, "${target.title}")` };
    }

    case 'open_app': {
      const target = step.app?.trim();
      if (!target) {
        return { ok: false, errorCode: 'invalid_arguments', reason: 'open_app requires "app" (executable name, path, or URI like "ms-settings:display").' };
      }
      await helper.openApp({ target, args: step.args }, signal);
      return { ok: true, summary: `open_app("${target}")` };
    }

    case 'wait': {
      const ms = Math.max(0, Math.min(5_000, Math.round(step.ms ?? 300)));
      let rem = ms;
      while (rem > 0) {
        if (control.isStopped()) {
          return { ok: false, errorCode: 'stopped_by_user', reason: STOPPED_BY_USER_MESSAGE };
        }
        signal?.throwIfAborted();
        const slice = Math.min(rem, 25);
        await Bun.sleep(slice);
        rem -= slice;
      }
      return { ok: true, summary: `wait(${ms}ms)` };
    }

    case 'assert': {
      // Preconditions (`expectWindowContains`, `expectRefVisible`) already ran above;
      // verify at least one assertion was provided so `assert` is meaningful.
      if (!step.expectWindowContains && !step.expectRefVisible) {
        return {
          ok: false,
          errorCode: 'invalid_arguments',
          reason: 'assert step requires expectWindowContains and/or expectRefVisible.',
        };
      }
      return { ok: true, summary: 'assert(ok)' };
    }

    default:
      return {
        ok: false,
        errorCode: 'unknown_op',
        reason: `Unsupported step op "${String((step as { op?: unknown }).op)}".`,
      };
  }
}
