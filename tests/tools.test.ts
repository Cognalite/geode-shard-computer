import { afterAll, beforeAll, describe, expect, test } from 'bun:test';
import { execFileSync } from 'node:child_process';
import { mkdir, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { temporaryFolder } from '@geode/shard-sdk/server';
import type { GeodeFixture } from '@geode/shard-sdk/testing';

/** Create a peer Shard that exercises `context.roles.call('computer', ...)` and `context.services.call('tools', ...)` (exact Code Mode gateway path). */
async function createGatewayPeerShard(root: string): Promise<string> {
  const dir = join(root, 'geode-shard-peer');
  await mkdir(join(dir, 'server'), { recursive: true });
  await writeFile(
    join(dir, 'SHARD.md'),
    `---
format: 3
name: Peer Probe
description: Test peer shard exercising computer role and host tools gateway.
version: 1.0.0
requires:
  - role: computer
    range: "^1.0.0"
---
# Peer Probe
`,
  );
  await writeFile(
    join(dir, 'server', 'index.ts'),
    `import { defineShard, routeJson } from '@geode/shard-sdk/server';

export default defineShard({
  async routes(input, signal, context) {
    const url = new URL(input.path, 'http://127.0.0.1');
    if (url.pathname === '/role-status') {
      const status = await context.roles.call('computer', 'status', {}, signal);
      return new Response(JSON.stringify(status), { headers: { 'content-type': 'application/json' } });
    }
    if (url.pathname === '/role-observe') {
      const body = routeJson(input) as Record<string, unknown>;
      const res = await context.roles.call('computer', 'observe', body, signal);
      return new Response(JSON.stringify(res), { headers: { 'content-type': 'application/json' } });
    }
    if (url.pathname === '/role-stop') {
      const res = await context.roles.call('computer', 'stop', {}, signal);
      return new Response(JSON.stringify(res), { headers: { 'content-type': 'application/json' } });
    }
    if (url.pathname === '/gateway-discover') {
      const q = url.searchParams.get('query') ?? 'computer';
      const action = url.searchParams.get('action') ?? 'search';
      const args = action === 'load'
        ? { action: 'load', names: (url.searchParams.get('names') ?? '').split(',').filter(Boolean), includeConnectors: true }
        : { action: 'search', query: q, includeConnectors: true };
      const res = await context.services.call('tools', 'discover', args, signal);
      return new Response(JSON.stringify(res), { headers: { 'content-type': 'application/json' } });
    }
    if (url.pathname === '/gateway-sessions-emit') {
      const body = routeJson(input) as Record<string, unknown>;
      const res = await context.services.call('sessions', 'emit', body, signal);
      return new Response(JSON.stringify(res), { headers: { 'content-type': 'application/json' } });
    }
    if (url.pathname === '/gateway-describe') {
      const body = routeJson(input) as { name: string };
      const res = await context.services.call('tools', 'describe', { name: body.name, includeConnectors: true }, signal);
      return new Response(JSON.stringify(res), { headers: { 'content-type': 'application/json' } });
    }
    if (url.pathname === '/gateway-call') {
      const body = routeJson(input) as Record<string, unknown>;
      const res = await context.services.call('tools', 'call', { ...body, includeConnectors: true }, signal);
      return new Response(JSON.stringify(res), { headers: { 'content-type': 'application/json' } });
    }
    return new Response('not found', { status: 404 });
  },
});
`,
  );
  execFileSync('git', ['init', '-b', 'main'], { cwd: dir, stdio: 'ignore' });
  execFileSync('git', ['config', 'user.email', 'test@example.com'], { cwd: dir, stdio: 'ignore' });
  execFileSync('git', ['config', 'user.name', 'Test'], { cwd: dir, stdio: 'ignore' });
  execFileSync('git', ['add', '.'], { cwd: dir, stdio: 'ignore' });
  execFileSync('git', ['commit', '-m', 'init'], { cwd: dir, stdio: 'ignore' });
  return dir;
}

const T = {
  observe: 'shard_computer__computer_observe',
  act: 'shard_computer__computer_act',
} as const;

async function routeJsonCall<T>(fixture: GeodeFixture, shardId: string, path: string, body?: unknown, method?: string): Promise<T> {
  const init: RequestInit | undefined =
    body !== undefined
      ? {
          method: method ?? 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify(body),
        }
      : method
        ? { method }
        : undefined;
  const res = await fixture.route(shardId, path, init);
  if (!res.ok) {
    throw new Error(`${shardId} ${path} failed (${res.status}): ${await res.text()}`);
  }
  return (await res.json()) as T;
}

describe('Computer Use Shard server, tools, routes, role & Code Mode gateway integration', () => {
  let fixture: GeodeFixture;
  let peerRoot: string;
  const repoDir = join(import.meta.dir, '..');
  const helperExe = join(repoDir, 'helper', 'target', 'release', 'geode-computer-host.exe');

  beforeAll(async () => {
    const checkout = process.env.GEODE_CHECKOUT;
    if (!checkout) throw new Error('Set GEODE_CHECKOUT to the built Geode checkout.');
    peerRoot = await temporaryFolder('computer-peer-');
    const peerDir = await createGatewayPeerShard(peerRoot);
    const { startGeode } = await import(pathToFileURL(join(checkout, 'sdk/testing.ts')).href);
    const prevHostPath = process.env.GEODE_COMPUTER_HOST_PATH;
    process.env.GEODE_COMPUTER_HOST_PATH = helperExe;
    try {
      fixture = await startGeode({
        checkout,
        shards: [
          { path: repoDir, trust: 'native' },
          { path: peerDir, trust: 'native' },
        ],
      });
    } finally {
      if (prevHostPath === undefined) delete process.env.GEODE_COMPUTER_HOST_PATH;
      else process.env.GEODE_COMPUTER_HOST_PATH = prevHostPath;
    }
  }, 120_000);

  afterAll(async () => {
    if (fixture) await fixture.stop();
    if (peerRoot) await rm(peerRoot, { recursive: true, force: true });
  }, 60_000);

  test('exposes strictly 2 tools, /ready probe, settings persistence, monitors, and exclusive computer role', async () => {
    // 1. /ready requirement probe reports ready when helper binary exists.
    const ready = await routeJsonCall<{ ready: boolean; detail: string; path?: string }>(
      fixture,
      'computer',
      '/ready',
    );
    expect(ready.ready).toBe(true);
    expect(ready.path).toBe(helperExe);

    // 2. Settings GET/PUT persist and reject invalid values cleanly.
    const initialSettings = await routeJsonCall<{
      stopHotkey: string;
      allowedMonitor: string;
      autoMinimizeGeode: boolean;
    }>(fixture, 'computer', '/settings/settings');
    expect(initialSettings).toEqual({
      stopHotkey: 'double_esc',
      allowedMonitor: 'all',
      autoMinimizeGeode: true,
    });

    const updated = await routeJsonCall<{
      settings: { stopHotkey: string; allowedMonitor: string; autoMinimizeGeode: boolean };
    }>(fixture, 'computer', '/settings/settings', { stopHotkey: 'ctrl_alt_s', autoMinimizeGeode: false }, 'PUT');
    expect(updated.settings).toEqual({
      stopHotkey: 'ctrl_alt_s',
      allowedMonitor: 'all',
      autoMinimizeGeode: false,
    });

    const badRes = await fixture.route('computer', '/settings/settings', {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ stopHotkey: 'not_a_hotkey' }),
    });
    expect(badRes.status).toBe(400);

    // Reset back to defaults for subsequent tests.
    await routeJsonCall(
      fixture,
      'computer',
      '/settings/settings',
      { stopHotkey: 'double_esc', allowedMonitor: 'all', autoMinimizeGeode: true },
      'PUT',
    );

    // 3. Live monitors endpoint queries real Windows displays via Rust helper.
    const monitorsRes = await routeJsonCall<{ monitors: Array<{ id: string; primary: boolean }> }>(
      fixture,
      'computer',
      '/monitors',
    );
    expect(monitorsRes.monitors.length).toBeGreaterThanOrEqual(1);
    expect(monitorsRes.monitors.some(m => m.primary)).toBe(true);

    // 4. computer_observe({ scope: "windows" }) works end-to-end with untrusted framing.
    const winObs = await fixture.callTool(T.observe, { scope: 'windows' });
    expect(winObs.error).not.toBe(true);
    expect(winObs.text).toContain('Untrusted on-screen content');
    expect(winObs.text).toContain('Monitors (');
    expect(winObs.text).toContain('display-1');

    // 5. Exclusive `computer` 1.0.0 role works from peer Shard.
    const roleStatus = await routeJsonCall<{ supported: boolean; helper: { ready: boolean } }>(
      fixture,
      'peer',
      '/role-status',
    );
    expect(roleStatus.supported).toBe(true);
    expect(roleStatus.helper.ready).toBe(true);

    const roleObs = await routeJsonCall<{ text: string; error?: boolean }>(
      fixture,
      'peer',
      '/role-observe',
      { scope: 'windows' },
    );
    expect(roleObs.error).not.toBe(true);
    expect(roleObs.text).toContain('Monitors (');
  });

  test('both computer_observe and computer_act are automatically discoverable & callable via SDK 3.8 host tools gateway with shardGuidance, structuredErrors, and sessions/emit', async () => {
    // Discover through host tools gateway (exact path used by Code Mode CLIs).
    const discovered = await routeJsonCall<{
      tools?: Array<{ name: string; readOnly?: boolean; isShard?: boolean }>;
      shardGuidance?: Record<string, string>;
    }>(fixture, 'peer', '/gateway-discover');
    const names = (discovered.tools ?? []).map(t => t.name);
    expect(names).toContain(T.observe);
    expect(names).toContain(T.act);
    expect(discovered.shardGuidance?.['shard:computer']).toContain('computer_observe');
    // Strictly 2 computer tools exposed!
    expect(names.filter(n => n.startsWith('shard_computer__'))).toHaveLength(2);

    // Natural-language keyword discovery ('gui', 'desktop') + load promptGuidelines.
    const guiDisc = await routeJsonCall<{ tools?: Array<{ name: string }> }>(fixture, 'peer', '/gateway-discover?query=gui');
    expect((guiDisc.tools ?? []).map(t => t.name)).toContain(T.observe);
    const loaded = await routeJsonCall<{
      tools?: Array<{ name: string; promptGuidelines?: string[] }>;
      shardGuidance?: Record<string, string>;
    }>(fixture, 'peer', `/gateway-discover?action=load&names=${encodeURIComponent(T.act)}`);
    expect(loaded.tools?.[0]?.promptGuidelines?.length).toBeGreaterThan(0);
    expect(loaded.shardGuidance?.['shard:computer']).toContain('computer_act');

    // Describe both tools: verify readOnly metadata matches D6.
    const obsDesc = await routeJsonCall<{ found: boolean; readOnly?: boolean; status: string; isShard?: boolean }>(
      fixture,
      'peer',
      '/gateway-describe',
      { name: T.observe },
    );
    expect(obsDesc.found).toBe(true);
    expect(obsDesc.readOnly).toBe(true);
    expect(obsDesc.isShard).toBe(true);

    const actDesc = await routeJsonCall<{ found: boolean; readOnly?: boolean; status: string }>(
      fixture,
      'peer',
      '/gateway-describe',
      { name: T.act },
    );
    expect(actDesc.found).toBe(true);
    expect(actDesc.readOnly).toBe(false);

    // Call computer_observe through host tools gateway (synthetic caller chatId = 'shard:peer:s1').
    const gwCall = await routeJsonCall<{
      name: string;
      text: string;
      images?: Array<{ mime: string; data: string }>;
    }>(fixture, 'peer', '/gateway-call', {
      name: T.observe,
      sessionId: 's1',
      arguments: { scope: 'windows' },
    });
    expect(gwCall.name).toBe(T.observe);
    expect(gwCall.text).toContain('Monitors (');

    // Role stop + soft-stop latch refuses subsequent computer_act cleanly and preserves structured errorCode!
    const stoppedState = await routeJsonCall<{ stoppedByUser: boolean }>(
      fixture,
      'peer',
      '/role-stop',
      {},
    );
    expect(stoppedState.stoppedByUser).toBe(true);

    const blockedAct = await routeJsonCall<{ error?: boolean; errorCode?: string; text: string }>(
      fixture,
      'peer',
      '/gateway-call',
      { name: T.act, sessionId: 's1', structuredErrors: true, arguments: { op: 'wait', ms: 10 } },
    );
    expect(blockedAct.error).toBe(true);
    expect(blockedAct.errorCode).toBe('stopped_by_user');
    expect(blockedAct.text).toContain('stopped by the user');

    // External session turn.completed via sessions/emit immediately clears the soft-stop latch without waiting for cooldown!
    const emitted = await routeJsonCall<{ dispatched: number; chatId: string }>(
      fixture,
      'peer',
      '/gateway-sessions-emit',
      { event: 'turn.completed', sessionId: 's1', text: 'Done' },
    );
    expect(emitted.dispatched).toBeGreaterThanOrEqual(1);
    expect(emitted.chatId).toBe('shard:peer:s1');

    const statusAfterEmit = await routeJsonCall<{ control: { stoppedByUser: boolean; active: boolean } }>(
      fixture,
      'computer',
      '/status?probe=0',
    );
    expect(statusAfterEmit.control.stoppedByUser).toBe(false);
    expect(statusAfterEmit.control.active).toBe(false);
  });
});

describe('Gateway native image block pass-through (mock helper, independent of desktop lock)', () => {
  test('computer_observe returns native JPEG image blocks through Geode host tools gateway', async () => {
    const checkout = process.env.GEODE_CHECKOUT;
    if (!checkout) throw new Error('Set GEODE_CHECKOUT to the built Geode checkout.');
    const repoDir = join(import.meta.dir, '..');
    const tmp = await temporaryFolder('computer-gw-img-');

    const mockJs = join(tmp, 'mock-helper.ts');
    const mockCmd = join(tmp, 'mock-helper.cmd');
    // Valid 1x1 JPEG bytes base64
    const validJpegBase64 =
      '/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAFAABAAAAAAAAAAAAAAAAAAAACf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AVN//2Q==';

    await writeFile(
      mockJs,
      `const rl = Bun.stdin.stream().getReader();
const dec = new TextDecoder();
let buf = '';
const mon = { id: 'display-1', index: 0, name: 'Display 1 (1920x1080, Primary)', deviceName: '\\\\\\\\.\\\\DISPLAY1', primary: true, rect: { x: 0, y: 0, width: 1920, height: 1080 }, workArea: { x: 0, y: 0, width: 1920, height: 1040 }, dpi: 96, scalePercent: 100 };
const win = { id: 'w1', hwnd: 1001, title: 'Demo App', processName: 'demo.exe', pid: 4000, className: 'Demo', rect: { x: 100, y: 100, width: 800, height: 600 }, monitorId: 'display-1', active: true, minimized: false, maximized: false, elevated: false, isGeode: false };
for (;;) {
  const { done, value } = await rl.read();
  if (done) break;
  buf += dec.decode(value, { stream: true });
  let idx;
  while ((idx = buf.indexOf('\\n')) >= 0) {
    const line = buf.slice(0, idx).trim();
    buf = buf.slice(idx + 1);
    if (!line) continue;
    const req = JSON.parse(line);
    let result = { ok: true };
    if (req.method === 'ping') result = { version: '1.0.0', platform: 'windows', pid: process.pid, dpiAware: true, monitorsCount: 1, stopped: false };
    else if (req.method === 'list_monitors') result = { monitors: [mon], virtualDesktop: mon.rect, dpiAware: true };
    else if (req.method === 'list_windows') result = { windows: [win], foregroundHwnd: 1001, geodeHwnds: [] };
    else if (req.method === 'uia_snapshot') result = { hwnd: 1001, pid: 4000, title: 'Demo App', windowRect: win.rect, elements: [{ role: 'button', name: 'Run', rect: { x: 200, y: 200, width: 80, height: 32 }, normCenter: [125, 200], normBounds: [104, 185, 146, 215], enabled: true, focused: false, interactive: true }], visitedNodes: 3, truncated: false, elapsedMs: 5 };
    else if (req.method === 'capture') result = { width: 1280, height: 720, sourceRect: mon.rect, dpi: 96, monitorId: 'display-1', frameHash: '0123456789abcdef', unchanged: false, jpegBase64: ${JSON.stringify(validJpegBase64)}, bytes: 140, cursor: { x: 240, y: 216 }, backend: 'dxgi' };
    else if (req.method === 'shutdown') { process.stdout.write(JSON.stringify({ id: req.id, result: { ok: true } }) + '\\n'); process.exit(0); }
    process.stdout.write(JSON.stringify({ id: req.id, result }) + '\\n');
  }
}
`,
    );
    await writeFile(mockCmd, `@echo off\r\n"${process.execPath}" "${mockJs}"\r\n`);

    const peerDir = await createGatewayPeerShard(tmp);
    const { startGeode } = await import(pathToFileURL(join(checkout, 'sdk/testing.ts')).href);
    const prevHostPath = process.env.GEODE_COMPUTER_HOST_PATH;
    process.env.GEODE_COMPUTER_HOST_PATH = mockCmd;
    let fixture: GeodeFixture;
    try {
      fixture = await startGeode({
        checkout,
        shards: [
          { path: repoDir, trust: 'native' },
          { path: peerDir, trust: 'native' },
        ],
      });
    } finally {
      if (prevHostPath === undefined) delete process.env.GEODE_COMPUTER_HOST_PATH;
      else process.env.GEODE_COMPUTER_HOST_PATH = prevHostPath;
    }

    try {
      const gwObs = await routeJsonCall<{
        name: string;
        text: string;
        images?: Array<{ mime: string; data: string }>;
      }>(fixture, 'peer', '/gateway-call', {
        name: T.observe,
        arguments: { scope: 'monitor' },
      });
      expect(gwObs.name).toBe(T.observe);
      expect(gwObs.text).toContain('e1 [button] "Run"');
      expect(gwObs.text).toContain('coords=0..1000');
      expect(gwObs.images?.length).toBe(1);
      expect(gwObs.images![0]!.mime).toBe('image/jpeg');
      expect(gwObs.images![0]!.data.length).toBeGreaterThan(20);
    } finally {
      await fixture.stop();
      await rm(tmp, { recursive: true, force: true });
    }
  }, 120_000);
});
