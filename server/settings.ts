import { existsSync } from 'node:fs';
import { mkdir, rename } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import {
  DEFAULT_COMPUTER_SETTINGS,
  type ComputerSettings,
  type StopHotkey,
} from '../shared/types';

const VALID_HOTKEYS = new Set<StopHotkey>([
  'double_esc',
  'ctrl_alt_backspace',
  'ctrl_alt_s',
  'pause',
]);

export function settingsFilePath(storagePath: string): string {
  return join(storagePath, 'settings.json');
}

export async function loadComputerSettings(storagePath: string): Promise<ComputerSettings> {
  const path = settingsFilePath(storagePath);
  if (!existsSync(path)) {
    return { ...DEFAULT_COMPUTER_SETTINGS };
  }
  try {
    const raw = await Bun.file(path).json();
    const validated = validateComputerSettingsPatch(raw);
    if (!validated.ok) return { ...DEFAULT_COMPUTER_SETTINGS };
    return { ...DEFAULT_COMPUTER_SETTINGS, ...validated.patch };
  } catch {
    return { ...DEFAULT_COMPUTER_SETTINGS };
  }
}

export async function saveComputerSettings(
  storagePath: string,
  settings: ComputerSettings,
): Promise<void> {
  const path = settingsFilePath(storagePath);
  await mkdir(dirname(path), { recursive: true });
  const tmp = `${path}.${crypto.randomUUID()}.tmp`;
  await Bun.write(tmp, `${JSON.stringify(settings, null, 2)}\n`);
  await rename(tmp, path);
}

export function validateComputerSettingsPatch(
  raw: unknown,
): { ok: true; patch: Partial<ComputerSettings> } | { ok: false; error: string } {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { ok: false, error: 'Settings payload must be a JSON object.' };
  }
  const obj = raw as Record<string, unknown>;
  const patch: Partial<ComputerSettings> = {};

  if (obj.stopHotkey !== undefined) {
    if (typeof obj.stopHotkey !== 'string' || !VALID_HOTKEYS.has(obj.stopHotkey as StopHotkey)) {
      return {
        ok: false,
        error: 'stopHotkey must be one of: double_esc, ctrl_alt_backspace, ctrl_alt_s, pause.',
      };
    }
    patch.stopHotkey = obj.stopHotkey as StopHotkey;
  }

  if (obj.allowedMonitor !== undefined) {
    if (typeof obj.allowedMonitor !== 'string') {
      return { ok: false, error: 'allowedMonitor must be a string ("all" or a display id).' };
    }
    const trimmed = obj.allowedMonitor.trim();
    if (!trimmed || trimmed.length > 64 || /[\x00-\x1f\x7f]/.test(trimmed)) {
      return { ok: false, error: 'allowedMonitor must be "all" or a valid display identifier.' };
    }
    patch.allowedMonitor = trimmed;
  }

  if (obj.autoMinimizeGeode !== undefined) {
    if (typeof obj.autoMinimizeGeode !== 'boolean') {
      return { ok: false, error: 'autoMinimizeGeode must be a boolean.' };
    }
    patch.autoMinimizeGeode = obj.autoMinimizeGeode;
  }

  return { ok: true, patch };
}
