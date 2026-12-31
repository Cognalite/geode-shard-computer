import { useMemo } from 'react';
import {
  Badge,
  Button,
  Notice,
  Select,
  SettingGroup,
  SettingList,
  SettingRow,
  Spinner,
  Switch,
  useSettingsSection,
  useSettingsSectionMeta,
  type BadgeTone,
  type SelectOption,
} from '@geode/ui';
import type { StopHotkey } from '../shared/types';
import { settingsSignature, useComputerSettingsStore } from './store';

const HOTKEY_OPTIONS: SelectOption[] = [
  { value: 'double_esc', label: 'Double-tap Esc' },
  { value: 'ctrl_alt_backspace', label: 'Ctrl+Alt+Backspace' },
  { value: 'ctrl_alt_s', label: 'Ctrl+Alt+S' },
  { value: 'pause', label: 'Pause' },
];

function displayBinaryPath(raw: string): string {
  return raw.replace(/^[A-Za-z]:\\Users\\[^\\]+\\/i, '~\\');
}

function helperBadgeProps(
  state: string,
): { tone: BadgeTone; label: string } {
  switch (state) {
    case 'running':
      return { tone: 'success', label: 'Running' };
    case 'ready':
      return { tone: 'success', label: 'Ready' };
    case 'downloading':
      return { tone: 'accent', label: 'Downloading…' };
    case 'building':
      return { tone: 'accent', label: 'Building…' };
    case 'error':
      return { tone: 'danger', label: 'Error' };
    default:
      return { tone: 'warning', label: 'Setup needed' };
  }
}

export default function ComputerSettings({ active = true }: { active?: boolean }) {
  const { snapshot, route, store } = useComputerSettingsStore();
  const {
    status,
    settingsSaved: saved,
    settingsDraft: draft,
    installing,
    stopping,
    error,
    actionMessage,
  } = snapshot;

  const dirty =
    !!saved && !!draft && settingsSignature(saved) !== settingsSignature(draft);

  const { saving } = useSettingsSection({
    dirty,
    valid: true,
    save: () => store.saveSettings(route),
    discard: () => store.discardDraft(),
  });

  const monitorOptions = useMemo<SelectOption[]>(() => {
    const opts: SelectOption[] = [{ value: 'all', label: 'All monitors' }];
    const seen = new Set<string>(['all']);
    for (const m of status?.monitors ?? []) {
      seen.add(m.id);
      opts.push({ value: m.id, label: m.name });
    }
    const selected = draft?.allowedMonitor;
    if (selected && !seen.has(selected)) {
      opts.push({ value: selected, label: `Disconnected (${selected})` });
    }
    return opts;
  }, [status?.monitors, draft?.allowedMonitor]);

  const railMeta = useMemo(() => {
    if (!status) return {};
    if (status.control.active) {
      return { subtitle: 'Controlling screen', tone: 'accent' as BadgeTone };
    }
    if (status.helper.state === 'downloading') {
      return { subtitle: 'Downloading helper…', tone: 'neutral' as BadgeTone };
    }
    if (status.helper.state === 'building') {
      return { subtitle: 'Building helper…', tone: 'neutral' as BadgeTone };
    }
    if (!status.helper.ready) {
      return { subtitle: 'Setup needed', tone: 'warning' as BadgeTone };
    }
    const allowed = status.settings.allowedMonitor;
    const monLabel =
      allowed === 'all'
        ? 'All monitors'
        : status.monitors.find(m => m.id === allowed)?.name.split(' (')[0] ?? allowed;
    return { subtitle: `Ready · ${monLabel}`, tone: 'success' as BadgeTone };
  }, [status]);
  useSettingsSectionMeta(railMeta);

  if (!draft || !status) {
    return (
      <div className="cu-settings" data-computer-settings="">
        {error ? (
          <Notice
            tone="error"
            actions={
              <Button variant="ghost" onClick={() => void store.load(route)}>
                Try again
              </Button>
            }
          >
            {error}
          </Notice>
        ) : (
          <div className="cu-settings-loading">
            <Spinner label="Loading Computer Use settings" />
          </div>
        )}
      </div>
    );
  }

  const disabled = saving || !active;
  const badge = helperBadgeProps(status.helper.state);
  const helperBusy =
    installing !== null ||
    status.helper.state === 'downloading' ||
    status.helper.state === 'building';

  return (
    <div className="cu-settings" data-computer-settings="">
      {error && <Notice tone="error">{error}</Notice>}
      {actionMessage && <Notice tone="info">{actionMessage}</Notice>}

      {!status.supported && (
        <Notice tone="warn" title="Windows only">
          Computer Use v1 runs on Windows only (current host: {status.platform}).
        </Notice>
      )}

      {status.control.active && (
        <Notice
          tone="info"
          title="Geode is controlling your screen"
          actions={
            <Button
              variant="danger"
              busy={stopping}
              onClick={() => void store.stopControl(route)}
            >
              Stop control
            </Button>
          }
        >
          Press your stop hotkey or click Stop in the bottom-center pill at any time to halt desktop actions immediately.
        </Notice>
      )}

      <SettingGroup title="Desktop control">
        <SettingList>
          <SettingRow
            title="Stop hotkey"
            description="Global hotkey active only while Geode is controlling your desktop. Halts actions immediately without closing the chat."
            labelFor="cu-stop-hotkey"
          >
            <Select
              id="cu-stop-hotkey"
              aria-label="Stop hotkey"
              value={draft.stopHotkey}
              options={HOTKEY_OPTIONS}
              disabled={disabled}
              onChange={e =>
                store.updateDraft({ stopHotkey: e.target.value as StopHotkey })
              }
            />
          </SettingRow>

          <SettingRow
            title="Allowed monitor"
            description="Restrict observations and pointer actions to a single Windows display, or allow all connected displays."
            labelFor="cu-allowed-monitor"
          >
            <Select
              id="cu-allowed-monitor"
              aria-label="Allowed monitor"
              value={draft.allowedMonitor}
              options={monitorOptions}
              disabled={disabled}
              onChange={e => store.updateDraft({ allowedMonitor: e.target.value })}
            />
          </SettingRow>

          <SettingRow
            title="Auto-minimize Geode"
            description="Minimize Geode while controlling your desktop and restore when finished"
            control="compact"
          >
            <Switch
              label="Auto-minimize Geode"
              checked={draft.autoMinimizeGeode}
              disabled={disabled}
              onChange={autoMinimizeGeode =>
                store.updateDraft({ autoMinimizeGeode })
              }
            />
          </SettingRow>
        </SettingList>
      </SettingGroup>

      <SettingGroup title="Windows helper">
        <SettingList>
          <SettingRow
            title="Helper status"
            description={status.helper.detail}
            control="compact"
          >
            <div className="cu-helper-badges">
              <Badge dot tone={badge.tone}>
                {badge.label}
              </Badge>
              <Badge tone="neutral">v{status.helper.version}</Badge>
            </div>
          </SettingRow>

          <SettingRow
            title="Runtime binary"
            description={
              <span className="cu-helper-meta">
                <span>{status.helper.sourceLabel}</span>
                {status.helper.binaryPath && (
                  <code className="cu-helper-path">{displayBinaryPath(status.helper.binaryPath)}</code>
                )}
              </span>
            }
            control="compact"
          >
            <div className="cu-helper-actions">
              <Button
                variant={status.helper.ready ? 'secondary' : 'primary'}
                busy={installing === 'repair'}
                disabled={!active || helperBusy || !status.supported}
                onClick={() => void store.installHelper(route, 'repair')}
              >
                {installing === 'repair'
                  ? 'Downloading…'
                  : status.helper.ready
                    ? 'Download / Repair helper'
                    : 'Download helper'}
              </Button>
              {status.helper.canBuildLocally && (
                <Button
                  variant="secondary"
                  busy={installing === 'rebuild'}
                  disabled={!active || helperBusy || !status.supported}
                  onClick={() => void store.installHelper(route, 'rebuild')}
                >
                  {installing === 'rebuild' ? 'Building…' : 'Rebuild local helper'}
                </Button>
              )}
            </div>
          </SettingRow>
        </SettingList>
      </SettingGroup>
    </div>
  );
}
