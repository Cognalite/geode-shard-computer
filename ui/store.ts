import { useEffect, useSyncExternalStore } from 'react';
import { useConnection, useModuleEvent, useModuleRoute } from '@geode/ui';
import {
  DEFAULT_COMPUTER_SETTINGS,
  type ComputerSettings,
  type ComputerStatus,
} from '../shared/types';

export type RouteFn = (init?: RequestInit, requestPath?: string) => Promise<Response>;

export type ComputerStoreSnapshot = {
  status: ComputerStatus | null;
  settingsSaved: ComputerSettings | null;
  settingsDraft: ComputerSettings | null;
  loading: boolean;
  installing: 'repair' | 'rebuild' | null;
  stopping: boolean;
  error: string;
  actionMessage: string;
};

export function settingsSignature(s: ComputerSettings | null): string {
  if (!s) return '';
  return JSON.stringify([s.stopHotkey, s.allowedMonitor, s.autoMinimizeGeode]);
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

async function readJson<T>(response: Response): Promise<T> {
  const payload = (await response.json().catch(() => null)) as (T & { error?: string }) | null;
  if (!response.ok) {
    throw new Error(payload?.error || `Request failed (${response.status}).`);
  }
  return payload as T;
}

const jsonInit = (body: unknown, method = 'POST'): RequestInit => ({
  method,
  headers: { 'content-type': 'application/json' },
  body: JSON.stringify(body),
});

class ComputerUiStore {
  private snapshot: ComputerStoreSnapshot = {
    status: null,
    settingsSaved: null,
    settingsDraft: null,
    loading: false,
    installing: null,
    stopping: false,
    error: '',
    actionMessage: '',
  };

  private readonly listeners = new Set<() => void>();

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  getSnapshot = (): ComputerStoreSnapshot => this.snapshot;

  private set(patch: Partial<ComputerStoreSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...patch };
    for (const listener of this.listeners) listener();
  }

  private applyStatus(status: ComputerStatus): void {
    const prevSaved = this.snapshot.settingsSaved;
    const prevDraft = this.snapshot.settingsDraft;
    const wasDirty =
      !!prevSaved && !!prevDraft && settingsSignature(prevSaved) !== settingsSignature(prevDraft);
    const nextSettings = status.settings ?? DEFAULT_COMPUTER_SETTINGS;
    this.set({
      status,
      settingsSaved: nextSettings,
      settingsDraft: wasDirty ? prevDraft : { ...nextSettings },
    });
  }

  async load(route: RouteFn, options: { silent?: boolean } = {}): Promise<void> {
    if (!options.silent && !this.snapshot.status) {
      this.set({ loading: true, error: '' });
    }
    try {
      const status = await readJson<ComputerStatus>(await route(undefined, '/status'));
      this.applyStatus(status);
      this.set({ loading: false, error: '' });
    } catch (error) {
      this.set({ loading: false, error: errorMessage(error) });
    }
  }

  updateDraft(patch: Partial<ComputerSettings>): void {
    const base =
      this.snapshot.settingsDraft ?? this.snapshot.settingsSaved ?? DEFAULT_COMPUTER_SETTINGS;
    this.set({ settingsDraft: { ...base, ...patch }, actionMessage: '' });
  }

  discardDraft(): void {
    if (!this.snapshot.settingsSaved) return;
    this.set({
      settingsDraft: { ...this.snapshot.settingsSaved },
      error: '',
      actionMessage: '',
    });
  }

  async saveSettings(route: RouteFn): Promise<void> {
    const draft = this.snapshot.settingsDraft;
    if (!draft) return;
    const res = await readJson<{ settings: ComputerSettings; status: ComputerStatus }>(
      await route(jsonInit(draft, 'PUT'), '/settings/settings'),
    );
    this.set({
      settingsSaved: res.settings,
      settingsDraft: { ...res.settings },
      status: res.status,
      error: '',
    });
  }

  async installHelper(route: RouteFn, action: 'repair' | 'rebuild'): Promise<void> {
    this.set({ installing: action, error: '', actionMessage: '' });
    try {
      const status = await readJson<ComputerStatus>(
        await route(jsonInit({ action }, 'POST'), '/helper/install'),
      );
      this.applyStatus(status);
      this.set({
        installing: null,
        actionMessage:
          action === 'rebuild'
            ? 'Local Windows helper rebuilt and ready.'
            : 'Windows helper verified and ready.',
      });
    } catch (error) {
      this.set({ installing: null, error: errorMessage(error) });
    }
  }

  async stopControl(route: RouteFn): Promise<void> {
    this.set({ stopping: true, error: '' });
    try {
      const status = await readJson<ComputerStatus>(await route(jsonInit({}, 'POST'), '/stop'));
      this.applyStatus(status);
      this.set({ stopping: false });
    } catch (error) {
      this.set({ stopping: false, error: errorMessage(error) });
    }
  }
}

export const computerStore = new ComputerUiStore();

export function useComputerSettingsStore() {
  const route = useModuleRoute('/');
  const connection = useConnection();
  const snapshot = useSyncExternalStore(
    computerStore.subscribe,
    computerStore.getSnapshot,
    computerStore.getSnapshot,
  );

  useEffect(() => {
    void computerStore.load(route);
  }, [route, connection]);

  useModuleEvent('status', () => {
    void computerStore.load(route, { silent: true });
  });

  return { snapshot, route, store: computerStore };
}
