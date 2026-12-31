import { expect, test } from 'bun:test';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import type { GeodeFixture } from '@geode/shard-sdk/testing';

async function assertCleanLayout(page: any, containerSelector: string, label: string) {
  const issues = await page.evaluate((sel: string) => {
    const problems: string[] = [];
    const root = document.querySelector<HTMLElement>(sel);
    const isVisible = (el: HTMLElement | null): el is HTMLElement => {
      if (!el || el.hidden || el.closest('[hidden]')) return false;
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return false;
      const st = getComputedStyle(el);
      return st.display !== 'none' && st.visibility !== 'hidden';
    };
    if (!isVisible(root)) return [`Container ${sel} is not visible.`];
    if (root.scrollWidth > root.clientWidth + 2) {
      problems.push(
        `Horizontal overflow in ${sel}: ${Math.round(root.scrollWidth)}px in ${Math.round(root.clientWidth)}px.`,
      );
    }
    for (const row of root.querySelectorAll<HTMLElement>('.setting-row')) {
      if (!isVisible(row)) continue;
      const copy = row.querySelector<HTMLElement>(':scope > .setting-row-copy');
      const control = row.querySelector<HTMLElement>(':scope > .setting-row-control');
      if (!isVisible(copy) || !isVisible(control)) continue;
      const cr = copy.getBoundingClientRect();
      const ctrl = control.getBoundingClientRect();
      if (
        ctrl.left >= cr.right - 2 &&
        Math.abs(ctrl.top - cr.top) < Math.max(cr.height, ctrl.height) &&
        cr.width < 130
      ) {
        const title = copy.querySelector('.setting-row-title')?.textContent?.trim() || 'SettingRow';
        problems.push(`Crushed SettingRow "${title}" (${Math.round(cr.width)}px).`);
      }
    }
    if (document.querySelector('form form')) {
      problems.push('Nested <form> element detected.');
    }
    return problems;
  }, containerSelector);
  expect(issues, `Layout issues for ${label}`).toEqual([]);
}

test('Computer Use Shard UI: zero extra Geode chrome, Settings auto-save across reload, helper status & responsive themes', async () => {
  const checkout = process.env.GEODE_CHECKOUT;
  if (!checkout) throw new Error('Set GEODE_CHECKOUT to the built Geode checkout.');
  const repoDir = join(import.meta.dir, '..');
  const helperExe = join(repoDir, 'helper', 'target', 'release', 'geode-computer-host.exe');
  const { startGeode } = await import(pathToFileURL(join(checkout, 'sdk/testing.ts')).href);
  const prevHostPath = process.env.GEODE_COMPUTER_HOST_PATH;
  process.env.GEODE_COMPUTER_HOST_PATH = helperExe;
  let fixture: GeodeFixture;
  try {
    fixture = await startGeode({
      checkout,
      shards: [{ path: repoDir, trust: 'native' }],
    });
  } finally {
    if (prevHostPath === undefined) delete process.env.GEODE_COMPUTER_HOST_PATH;
    else process.env.GEODE_COMPUTER_HOST_PATH = prevHostPath;
  }

  try {
    const page = await fixture.render({ viewport: { width: 1440, height: 900 } });

    // 1. Verify ZERO new Geode workspace tabs or pages were added!
    await page.getByTestId('process-toggle').click();
    await page.waitForTimeout(150);
    expect(await page.locator('#chat-processes [data-surface^="computer."]').count()).toBe(0);
    expect(await page.locator('button[data-nav^="computer"]').count()).toBe(0);

    // 2. Open Shards → Computer Use → Settings.
    await page.locator('button[data-nav="shards"]').click();
    await page.getByRole('button', { name: /Computer Use/i }).first().click();
    await page.locator('[data-computer-settings]').waitFor({ state: 'visible', timeout: 15_000 });

    // Live rail status subtitle reflects Ready + All monitors.
    const railSub = await page.locator('.km-rail .km-rail-sub-text').first().textContent();
    expect(railSub).toContain('Ready');
    expect(railSub).toContain('All monitors');

    // Verify Windows helper status & Download/Repair button are displayed.
    await page.locator('[data-computer-settings]').getByText('v1.0.0').waitFor({ state: 'visible' });
    await page
      .locator('[data-computer-settings]')
      .getByRole('button', { name: /Download \/ Repair helper/i })
      .waitFor({ state: 'visible' });

    // 3. Change Stop hotkey, Allowed monitor (to display-1), and Auto-minimize Geode -> auto-saves!
    await page.locator('#cu-stop-hotkey').selectOption('ctrl_alt_s');
    await page.locator('#cu-allowed-monitor').selectOption('display-1');
    await page.getByRole('switch', { name: 'Auto-minimize Geode' }).click();

    await page.locator('[data-part="settings.actions"]').getByText('Saved').waitFor({ timeout: 5_000 });

    // Rail subtitle updates live to reflect selected monitor!
    const updatedRail = await page.locator('.km-rail .km-rail-sub-text').first().textContent();
    expect(updatedRail).toContain('Display 1');

    // 4. Reload page -> verify all three settings persisted across reload!
    await page.reload();
    await page.locator('button[data-nav="shards"]').click();
    await page.getByRole('button', { name: /Computer Use/i }).first().click();
    await page.locator('[data-computer-settings]').waitFor({ state: 'visible', timeout: 15_000 });

    expect(await page.locator('#cu-stop-hotkey').inputValue()).toBe('ctrl_alt_s');
    expect(await page.locator('#cu-allowed-monitor').inputValue()).toBe('display-1');
    // Default is now true, so clicking the switch toggles it to false and persists across reload.
    expect(await page.getByRole('switch', { name: 'Auto-minimize Geode' }).getAttribute('aria-checked')).toBe('false');

    // 5. Verify responsive layout across desktop (1440x900), tablet (768x900), mobile (390x844), Light & Dark themes, and 12px/24px font sizes!
    const currentSettings = (
      await fixture.owner.json<{ settings: Record<string, unknown> }>('/api/bootstrap')
    ).settings;
    for (const [theme, fontSize, width, height] of [
      ['dark', 15, 1440, 900],
      ['light', 15, 1440, 900],
      ['dark', 12, 768, 900],
      ['light', 24, 390, 844],
    ] as const) {
      await fixture.owner.action({
        type: 'settings',
        settings: { ...currentSettings, theme, fontSize },
      });
      await page.setViewportSize({ width, height });
      await page.waitForTimeout(150);
      await assertCleanLayout(
        page,
        '[data-computer-settings]',
        `Settings ${theme} ${fontSize}px ${width}x${height}`,
      );
    }
    await fixture.owner.action({ type: 'settings', settings: currentSettings });
  } finally {
    await fixture.stop();
  }
}, 180_000);
