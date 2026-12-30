import { describe, expect, test } from 'bun:test';
import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import { temporaryFolder } from '@geode/shard-sdk/server';
import { HelperBinaryResolver } from '../server/helper/binary';
import { HelperRpcError, ProcessHelperClient } from '../server/helper/client';

describe('Live Windows Rust helper JSON-RPC integration', () => {
  test('spawns persistent geode-computer-host.exe via SDK startProgram, verifies DPI/monitors/windows/UIA/overlay/abort', async () => {
    if (process.platform !== 'win32') return;

    const storage = await temporaryFolder('cu-live-helper-');
    const shardRoot = join(import.meta.dir, '..');
    const resolver = new HelperBinaryResolver({
      storagePath: storage,
      shardRoot,
    });
    const client = new ProcessHelperClient({ resolver });

    try {
      const pong = await client.ping();
      expect(pong.platform).toBe('windows');
      expect(pong.version).toBe('1.0.0');
      expect(pong.dpiAware).toBe(true);
      expect(pong.monitorsCount).toBeGreaterThanOrEqual(1);
      expect(client.isRunning()).toBe(true);

      const { monitors, virtualDesktop } = await client.listMonitors();
      expect(monitors.length).toBeGreaterThanOrEqual(1);
      const primary = monitors.find(m => m.primary) ?? monitors[0]!;
      expect(primary.rect.width).toBeGreaterThan(200);
      expect(primary.rect.height).toBeGreaterThan(200);
      expect(virtualDesktop.width).toBeGreaterThanOrEqual(primary.rect.width);

      const winList = await client.listWindows();
      expect(Array.isArray(winList.windows)).toBe(true);

      // Show & transition WDA_EXCLUDEFROMCAPTURE border + pill overlay (acting -> thinking -> hide).
      const shownActing = await client.overlayShow({
        state: 'acting',
        monitorRects: [primary.rect],
        primaryRect: primary.rect,
        hotkey: 'double_esc',
      });
      expect(shownActing.shown).toBe(true);
      await Bun.sleep(60);

      const shownThinking = await client.overlayShow({
        state: 'thinking',
        monitorRects: [primary.rect],
        primaryRect: primary.rect,
        hotkey: 'double_esc',
      });
      expect(shownThinking.shown).toBe(true);

      const hidden = await client.overlayHide();
      expect(hidden.hidden).toBe(true);

      // Point check enforces allowed monitor bounds cleanly.
      const outOfBounds = await client.checkPoint({
        x: primary.rect.x + primary.rect.width + 500,
        y: primary.rect.y + primary.rect.height + 500,
        allowedRect: primary.rect,
      });
      expect(outOfBounds.ok).toBe(false);
      expect(outOfBounds.errorCode).toBe('outside_allowed_monitor');

      // UIA walk completes bounded & projects every element into 0..1000.
      const uia = await client.uiaSnapshot({
        frameRect: primary.rect,
        maxElements: 80,
        maxDepth: 10,
      });
      expect(uia.elapsedMs).toBeLessThan(2000);
      for (const el of uia.elements) {
        expect(el.normCenter[0]).toBeGreaterThanOrEqual(0);
        expect(el.normCenter[0]).toBeLessThanOrEqual(1000);
        expect(el.normCenter[1]).toBeGreaterThanOrEqual(0);
        expect(el.normCenter[1]).toBeLessThanOrEqual(1000);
      }

      // Live screen capture: succeeds when unlocked (testing JPEG + frameHash dedup),
      // or reports clean `desktop_locked` error when screen is locked (e.g. overnight Win+L).
      try {
        const cap1 = await client.capture({
          monitorId: primary.id,
          maxEdge: 1280,
          quality: 78,
          cursor: true,
        });
        expect(cap1.width).toBeLessThanOrEqual(1280);
        expect(cap1.height).toBeLessThanOrEqual(1280);
        expect(cap1.unchanged).toBe(false);
        expect((cap1.bytes ?? 0) > 1000 && (cap1.bytes ?? 0) <= 512 * 1024).toBe(true);
        expect(cap1.frameHash.length).toBe(16);

        // Dedup check using the frame hash just captured.
        const cap2 = await client.capture({
          monitorId: primary.id,
          maxEdge: 1280,
          skipEncodeIfHash: cap1.frameHash,
        });
        if (cap2.frameHash === cap1.frameHash) {
          expect(cap2.unchanged).toBe(true);
          expect(cap2.jpegBase64).toBeUndefined();
        }
      } catch (err) {
        if (err instanceof HelperRpcError && err.code === 'desktop_locked') {
          expect(err.message).toContain('locked');
        } else {
          throw err;
        }
      }

      // Abort + clearStop round-trip.
      const aborted = await client.abort();
      expect(aborted.aborted).toBe(true);
      const cleared = await client.clearStop();
      expect(cleared.cleared).toBe(true);
    } finally {
      await client.shutdown();
      expect(client.isRunning()).toBe(false);
      await rm(storage, { recursive: true, force: true });
    }
  }, 60_000);
});
