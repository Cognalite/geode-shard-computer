import type { ShardTool, ToolResult } from '@geode/shard-sdk/server';
import type { ComputerSettings } from '../shared/types';
import { runActBatch, type ActArgs } from './act/batch';
import type { ControlSessionManager } from './control-session';
import { HelperRpcError, type ComputerHelperClient } from './helper/client';
import { runObserve, type ObservationStore, type ObserveArgs } from './observe/snapshot';

export interface ComputerToolRuntime {
  helper: ComputerHelperClient;
  store: ObservationStore;
  control: ControlSessionManager;
  getSettings: () => ComputerSettings;
  geodePids: number[];
  isWindows: () => boolean;
}

const STEP_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['op'],
  properties: {
    op: {
      type: 'string',
      enum: [
        'click',
        'dblclick',
        'right_click',
        'middle_click',
        'move',
        'drag',
        'scroll',
        'type',
        'key',
        'focus_window',
        'window_op',
        'open_app',
        'wait',
        'assert',
      ],
    },
    ref: { type: 'string', description: 'Semantic UIA ref from the latest observation (e.g. "e4"). Preferred over raw coordinates.' },
    point: {
      type: 'array',
      items: { type: 'number', minimum: 0, maximum: 1000 },
      minItems: 2,
      maxItems: 2,
      description: 'Normalized [x, y] coordinate in 0..1000 relative to the last observed frame.',
    },
    toRef: { type: 'string', description: 'Destination ref for drag.' },
    toPoint: {
      type: 'array',
      items: { type: 'number', minimum: 0, maximum: 1000 },
      minItems: 2,
      maxItems: 2,
      description: 'Normalized [x, y] destination for drag.',
    },
    modifiers: {
      type: 'array',
      items: { type: 'string' },
      description: 'Optional modifier keys held during click (e.g. ["Ctrl"], ["Shift"]).',
    },
    button: { type: 'string', enum: ['left', 'right', 'middle'] },
    dx: { type: 'integer', minimum: -20, maximum: 20, description: 'Horizontal scroll notches.' },
    dy: { type: 'integer', minimum: -20, maximum: 20, description: 'Vertical scroll notches (positive scrolls down, negative scrolls up).' },
    text: { type: 'string', description: 'Text to enter for op="type". Long/multi-line text uses clipboard-preserving fast-paste automatically.' },
    clearFirst: { type: 'boolean', description: 'Select-all and backspace before typing.' },
    pressEnter: { type: 'boolean', description: 'Press Enter immediately after typing.' },
    key: { type: 'string', description: 'Key or chord for op="key" (e.g. "Enter", "Ctrl+S", "Alt+F4", "Win+R", "Ctrl+Shift+P").' },
    windowId: { type: 'string', description: 'Window handle id from observation (e.g. "w2").' },
    windowTitle: { type: 'string', description: 'Case-insensitive substring match against window title or process name.' },
    windowAction: { type: 'string', enum: ['minimize', 'maximize', 'restore', 'move_resize', 'close'] },
    rect: {
      type: 'array',
      items: { type: 'number', minimum: 0, maximum: 1000 },
      minItems: 4,
      maxItems: 4,
      description: 'Normalized [x1, y1, x2, y2] target bounds for window_op move_resize.',
    },
    app: { type: 'string', description: 'Executable name, path, or URI (e.g. "notepad", "calc", "ms-settings:display") for op="open_app".' },
    args: { type: 'string', description: 'Optional launch arguments for op="open_app".' },
    ms: { type: 'integer', minimum: 0, maximum: 5000, description: 'Wait duration in milliseconds for op="wait" (max 5000).' },
    expectWindowContains: { type: 'string', description: 'Optional guard: halt batch if foreground window title/process does not contain this text.' },
    expectRefVisible: { type: 'string', description: 'Optional guard: halt batch if this ref is absent from the active snapshot.' },
  },
};

function errorResult(error: unknown): ToolResult {
  if (error instanceof HelperRpcError) {
    return { error: true, errorCode: error.code, text: error.message };
  }
  return {
    error: true,
    errorCode: 'computer_error',
    text: error instanceof Error ? error.message : String(error),
  };
}

export function createComputerTools(getRuntime: () => ComputerToolRuntime): Record<string, ShardTool> {
  return {
    computer_observe: {
      description:
        'Observe the Windows desktop: captures a full-monitor screenshot (<=1280px JPEG, transientImages) paired with compact active-window UI Automation refs projected into the exact same 0..1000 normalized coordinate space, plus visible windows. Supports scope="monitor" (default), "window", "windows" (text-only), or "crop" (high-res zoom of [x1,y1,x2,y2]).',
      keywords: ['computer', 'desktop', 'windows', 'screen', 'screenshot', 'gui', 'app', 'application', 'window', 'monitor', 'uia', 'observe'],
      promptSnippet: 'Observe the Windows desktop (screenshot + active-window UIA refs in unified 0..1000 coordinates).',
      promptGuidelines: [
        'Use computer_observe({ scope: "monitor" }) first to get the unified 0..1000 coordinate frame and active-window UIA refs (e1, e2, …).',
        'Use scope="crop" with crop=[x1,y1,x2,y2] for tiny toolbars or small text, and annotate=true only when unlabeled icon bars are ambiguous.',
        'When the Browser Shard (browser_*) is installed, prefer browser_* for web browsing and web apps; use computer_* for native desktop apps, OS settings, and cross-app workflows.',
      ],
      metadata: {
        readOnly: true,
      },
      parameters: {
        type: 'object',
        additionalProperties: false,
        properties: {
          scope: {
            type: 'string',
            enum: ['monitor', 'window', 'windows', 'crop'],
            description: '"monitor" (default): full active/allowed monitor screenshot + active-window AX refs + window list. "window": cropped to active or matched window. "windows": fast text-only list of monitors & open windows. "crop": high-resolution zoom of [x1,y1,x2,y2] on the last frame.',
          },
          monitor: { type: 'string', description: 'Optional display id (e.g. "display-1").' },
          windowId: { type: 'string', description: 'Optional window id (e.g. "w2") when scope="window".' },
          windowTitle: { type: 'string', description: 'Optional title/process substring when scope="window".' },
          crop: {
            type: 'array',
            items: { type: 'number', minimum: 0, maximum: 1000 },
            minItems: 4,
            maxItems: 4,
            description: 'Required when scope="crop": [x1, y1, x2, y2] in 0..1000 relative to the last observed frame.',
          },
          annotate: {
            type: 'boolean',
            description: 'Draw crisp numbered ref badges onto interactive UIA bounding boxes in the returned image (default false).',
          },
          highDetail: {
            type: 'boolean',
            description: 'Encode up to 1536px max edge instead of default 1280px (default false).',
          },
          screenshot: {
            type: 'boolean',
            description: 'Whether to attach a screenshot (default true for monitor/window/crop; ignored for windows).',
          },
        },
      },
      async handler(input, signal) {
        const rt = getRuntime();
        if (!rt.isWindows()) {
          return {
            error: true,
            errorCode: 'unsupported_platform',
            text: 'Computer Use v1 is supported on Windows only.',
          };
        }
        rt.control.touchActivity();
        try {
          const res = await runObserve({
            helper: rt.helper,
            store: rt.store,
            settings: rt.getSettings(),
            args: input.args as ObserveArgs,
            geodePids: rt.geodePids,
            signal,
          });
          return {
            text: res.text,
            ...(res.images ? { images: res.images, transientImages: true } : {}),
            ...(res.error ? { error: true, errorCode: res.errorCode } : {}),
          };
        } catch (error) {
          return errorResult(error);
        }
      },
    },

    computer_act: {
      description:
        'Execute a single Windows desktop action or a guarded batch of up to 16 steps (click, dblclick, right_click, middle_click, move, drag, scroll, type, key, focus_window, window_op, open_app, wait, assert). Targets either semantic UIA ref ("e4") or normalized [x, y] (0..1000). Enforces Geode self-exclusion, occlusion/elevation checks, allowed monitor bounds, and user Stop; settles adaptively and returns the post-action AX diff + updated transient screenshot (omitted when visually unchanged).',
      keywords: ['computer', 'desktop', 'windows', 'screen', 'gui', 'app', 'application', 'window', 'mouse', 'keyboard', 'click', 'type', 'hotkey', 'shortcut', 'drag', 'scroll', 'automate'],
      promptSnippet: 'Execute single or guarded multi-step Windows desktop actions with adaptive settle, AX diff, and transient screenshot.',
      promptGuidelines: [
        'Prefer semantic UIA refs (e.g. ref: "e4") over raw [x, y] when available, and batch predictable sequences (e.g. click + type + key) using steps[] instead of one tool turn per keystroke.',
        'If computer_act returns errorCode="stopped_by_user", immediately stop calling desktop tools, summarize where you stopped, and ask the user how to proceed.',
        'If a window is reported as elevated (Administrator / UIPI-protected), ask the user to perform that step directly.',
      ],
      metadata: {
        readOnly: false,
      },
      parameters: {
        type: 'object',
        additionalProperties: false,
        properties: {
          ...STEP_SCHEMA.properties,
          steps: {
            type: 'array',
            items: STEP_SCHEMA,
            minItems: 1,
            maxItems: 16,
            description: 'Ordered guarded batch of up to 16 steps. Halts immediately on failed guard, occlusion, elevation, stale ref, or user Stop.',
          },
          epoch: {
            type: 'integer',
            minimum: 1,
            description: 'Optional observation epoch fence for ref targeting.',
          },
          annotate: { type: 'boolean', description: 'Draw numbered ref badges on the post-action screenshot (default false).' },
          highDetail: { type: 'boolean', description: 'Use up to 1536px max edge on the post-action screenshot (default false).' },
          screenshot: { type: 'boolean', description: 'Whether to attach the post-action screenshot (default true; still omitted when visually unchanged).' },
          settle: { type: 'boolean', description: 'Run adaptive settle after actions (default true).' },
        },
      },
      async handler(input, signal) {
        const rt = getRuntime();
        if (!rt.isWindows()) {
          return {
            error: true,
            errorCode: 'unsupported_platform',
            text: 'Computer Use v1 is supported on Windows only.',
          };
        }
        try {
          const res = await runActBatch({
            helper: rt.helper,
            store: rt.store,
            control: rt.control,
            settings: rt.getSettings(),
            chatId: input.chat.id,
            args: input.args as ActArgs,
            geodePids: rt.geodePids,
            signal,
          });
          return {
            text: res.text,
            ...(res.images ? { images: res.images, transientImages: true } : {}),
            ...(res.error ? { error: true, errorCode: res.errorCode } : {}),
          };
        } catch (error) {
          return errorResult(error);
        }
      },
    },
  };
}
