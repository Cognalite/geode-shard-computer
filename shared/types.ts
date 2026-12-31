export type StopHotkey = 'double_esc' | 'ctrl_alt_backspace' | 'ctrl_alt_s' | 'pause';

export type OverlayState = 'acting' | 'thinking';

export type Rect = {
  x: number;
  y: number;
  width: number;
  height: number;
};

export type Point = {
  x: number;
  y: number;
};

export type MonitorInfo = {
  id: string;
  index: number;
  name: string;
  deviceName: string;
  primary: boolean;
  rect: Rect;
  workArea: Rect;
  dpi: number;
  scalePercent: number;
};

export type WindowInfo = {
  id: string;
  hwnd: number;
  title: string;
  processName: string;
  pid: number;
  className: string;
  rect: Rect;
  monitorId: string;
  active: boolean;
  minimized: boolean;
  maximized: boolean;
  elevated: boolean;
  isGeode: boolean;
};

export type UiaElement = {
  role: string;
  name: string;
  automationId?: string;
  rect: Rect;
  normCenter: [number, number];
  normBounds: [number, number, number, number];
  enabled: boolean;
  focused: boolean;
  interactive: boolean;
  value?: string;
  toggleState?: string;
  selected?: boolean;
  expandState?: string;
};

export type RefEntry = UiaElement & {
  ref: string;
  windowHwnd: number;
  windowTitle: string;
};

export type ComputerSettings = {
  stopHotkey: StopHotkey;
  /** 'all' or a specific monitor id (e.g. 'display-1'). */
  allowedMonitor: string;
  autoMinimizeGeode: boolean;
};

export const DEFAULT_COMPUTER_SETTINGS: ComputerSettings = {
  stopHotkey: 'double_esc',
  allowedMonitor: 'all',
  autoMinimizeGeode: true,
};

export type HelperBinarySource =
  | 'env'
  | 'local_cargo'
  | 'bundled_verified'
  | 'prebuilt_verified'
  | 'missing';

export type HelperStatus = {
  ready: boolean;
  state: 'ready' | 'running' | 'downloading' | 'building' | 'setup_needed' | 'error';
  version: string;
  source: HelperBinarySource;
  sourceLabel: string;
  binaryPath: string | null;
  sha256Verified: boolean;
  canBuildLocally: boolean;
  detail: string;
  error?: string;
};

export type ControlSessionState = {
  active: boolean;
  phase: 'idle' | 'acting' | 'thinking';
  stoppedByUser: boolean;
  stoppedAt?: number;
  stopSource?: 'pill' | 'hotkey' | 'api';
};

export type ComputerStatus = {
  platform: string;
  supported: boolean;
  settings: ComputerSettings;
  helper: HelperStatus;
  monitors: MonitorInfo[];
  control: ControlSessionState;
};
