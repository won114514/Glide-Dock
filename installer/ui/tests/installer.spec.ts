import { expect, test } from '@playwright/test';
import type { Page } from '@playwright/test';
import path from 'node:path';
import { setupMock } from './mock';
import type { MockOptions } from './mock';

async function open(page: Page, options: MockOptions = {}) {
  await page.addInitScript(setupMock, options);
  await page.goto('/');
  await expect(page.locator('#version')).toHaveText('v0.4.6');
}
async function preferences(page: Page) {
  await expect(page.locator('#primary-button')).toBeEnabled();
  await page.locator('#primary-button').click();
  await expect(page.locator('#setup-page')).toBeVisible();
}
async function confirm(page: Page) {
  await preferences(page);
  await page.locator('#primary-button').click();
  await expect(page.locator('#apps-page')).toBeVisible();
  await page.locator('#primary-button').click();
  await expect(page.locator('#fonts-page')).toBeVisible();
  await page.locator('#primary-button').click();
  await expect(page.locator('#confirm-page')).toBeVisible();
}
async function layout(page: Page, options: { immersive?: boolean } = {}) {
  const geometry = await page.evaluate(() => {
    const primary = document.querySelector('#primary-button');
    const visiblePrimary = primary && !primary.closest('[aria-hidden="true"]') ? primary : null;
    const rect = visiblePrimary ? visiblePrimary.getBoundingClientRect() : null;
    return {
      width: innerWidth,
      height: innerHeight,
      scrollWidth: document.documentElement.scrollWidth,
      scrollHeight: document.documentElement.scrollHeight,
      action: rect ? { x: rect.x, y: rect.y, right: rect.right, bottom: rect.bottom } : null,
    };
  });
  if (!options.immersive) {
    const divider = await page.locator('.footer-divider').boundingBox();
    expect(divider!.height).toBeLessThanOrEqual(1);
  }
  expect(geometry.scrollWidth).toBeLessThanOrEqual(geometry.width + 1);
  expect(geometry.scrollHeight).toBeLessThanOrEqual(geometry.height + 1);
  if (geometry.action) {
    expect(geometry.action.x).toBeGreaterThanOrEqual(0);
    expect(geometry.action.y).toBeGreaterThanOrEqual(0);
    expect(geometry.action.right).toBeLessThanOrEqual(geometry.width + 1);
    expect(geometry.action.bottom).toBeLessThanOrEqual(geometry.height + 1);
  }
}

for (const colorScheme of ['light', 'dark'] as const) {
  for (const [width, height, scale] of [[840, 620, 1], [960, 720, 1.25], [640, 480, 1.5], [560, 400, 2]]) {
    test(colorScheme + ' layout ' + width + 'x' + height + ' @' + scale, async ({ browser }) => {
      const context = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: scale, colorScheme });
      const page = await context.newPage();
      const errors: string[] = [];
      page.on('pageerror', error => errors.push(error.message));
      await open(page);
      await layout(page);
      if (width === 840 && colorScheme === 'light') {
        await page.screenshot({ path: path.resolve('../../target/installer-ui-tests/location-light.png'), animations: 'disabled' });
      }
      await preferences(page);
      await layout(page);
      await expect(page.locator('[data-completed-step]')).toHaveCount(1);
      await expect(page.locator('#install-steps').getByRole('tab', { selected: true })).toHaveCount(1);
      await expect(page.locator('#setup-subnav').getByRole('tab', { selected: true })).toHaveCount(1);
      await expect(page.locator('#step-setup')).toHaveAttribute('aria-selected', 'true');
      await expect(page.locator('#subtab-preferences')).toHaveAttribute('aria-selected', 'true');
      expect(await page.locator('body').innerText()).not.toMatch(/[✓✔]/);
      if (width === 840) {
        const overflow = await page.locator('#main-content').evaluate(element => element.scrollHeight - element.clientHeight);
        expect(overflow).toBeLessThanOrEqual(1);
        await page.screenshot({ path: path.resolve('../../preview/' + (colorScheme === 'light' ? '25-installer-fluent-light.png' : '26-installer-fluent-dark.png')), animations: 'disabled' });
      }
      await page.locator('#primary-button').click();
      await expect(page.locator('#apps-page')).toBeVisible();
      await layout(page);
      if (width === 840) {
        const overflow = await page.locator('#main-content').evaluate(element => element.scrollHeight - element.clientHeight);
        expect(overflow).toBeLessThanOrEqual(1);
      }
      await page.locator('#primary-button').click();
      await expect(page.locator('#fonts-page')).toBeVisible();
      await layout(page);
      if (width === 840) {
        const overflow = await page.locator('#main-content').evaluate(element => element.scrollHeight - element.clientHeight);
        expect(overflow).toBeLessThanOrEqual(1);
      }
      await page.locator('#main-content').evaluate(element => { element.scrollTop = element.scrollHeight; });
      await page.locator('#primary-button').click();
      await expect(page.locator('#confirm-page')).toBeVisible();
      await expect(page.locator('#install-steps').getByRole('tab', { selected: true })).toHaveCount(1);
      await expect(page.locator('#step-confirm')).toHaveAttribute('aria-selected', 'true');
      await expect(page.locator('#main-content')).toHaveJSProperty('scrollTop', 0);
      await layout(page);
      if (width === 840 && colorScheme === 'light') {
        const overflow = await page.locator('#main-content').evaluate(element => element.scrollHeight - element.clientHeight);
        expect(overflow).toBeLessThanOrEqual(1);
        await page.screenshot({ path: path.resolve('../../target/installer-ui-tests/confirm-light.png'), animations: 'disabled' });
      }
      await page.locator('#back-button').click();
      await expect(page.locator('#fonts-page')).toBeVisible();
      await expect(page.locator('#main-content')).toHaveJSProperty('scrollTop', 0);
      expect(errors).toEqual([]);
      await context.close();
    });
  }
}

test('rounded window frame surrounds a single centered close button', async ({ page }) => {
  await open(page);
  await expect(page.locator('.setup-window')).toHaveCSS('border-radius', '8px');
  await expect(page.locator('.setup-window')).toHaveCSS('border-width', '1px');
  await expect(page.locator('.titlebar button')).toHaveCount(1);
  const close = page.getByRole('button', { name: '关闭', exact: true });
  const geometry = await close.evaluate(button => {
    const b = button.getBoundingClientRect();
    const i = button.querySelector('svg')!.getBoundingClientRect();
    return {
      size: [b.width, b.height], iconSize: [i.width, i.height],
      centerOffset: [i.x + i.width / 2 - (b.x + b.width / 2), i.y + i.height / 2 - (b.y + b.height / 2)],
    };
  });
  expect(geometry.size).toEqual([40, 32]);
  expect(geometry.iconSize).toEqual([16, 16]);
  expect(geometry.centerOffset).toEqual([0, 0]);
  await expect(close).toHaveCSS('border-radius', '8px');
  await close.click();
  expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'window.close'))).toBe(true);
});

test('app search and selection preserve choices across wizard navigation', async ({ page }) => {
  await open(page); await preferences(page);
  await page.locator('#subtab-apps').click();
  await expect(page.locator('#apps-page')).toBeVisible();
  await expect(page.locator('#app-list .app-icon-img').first()).toBeVisible();
  expect(await page.locator('#app-list .app-icon-img').first().evaluate(img => (img as HTMLImageElement).complete && (img as HTMLImageElement).naturalWidth > 0)).toBe(true);
  await page.locator('#app-search').fill('不存在');
  await expect(page.locator('#app-list').getByRole('checkbox')).toHaveCount(0);
  await page.locator('#app-search').fill('示例');
  await page.locator('#select-apps').click();
  await expect(page.locator('#app-list').getByRole('checkbox', { checked: true })).toHaveCount(17);
  await page.locator('#primary-button').click();
  await expect(page.locator('#fonts-page')).toBeVisible();
  await page.locator('#primary-button').click();
  await expect(page.locator('#confirm-page')).toBeVisible();
  await page.locator('#back-button').click();
  await page.locator('#subtab-apps').click();
  await expect(page.locator('#app-list').getByRole('checkbox', { checked: true })).toHaveCount(17);
  await page.locator('#clear-apps').click();
  await expect(page.locator('#app-list').getByRole('checkbox', { checked: true })).toHaveCount(0);
});

test('search retries an icon in the first pending batch without clearing the search', async ({ page }) => {
  await open(page, { appIconsDelay: 600 });
  await preferences(page);
  await page.locator('#subtab-apps').click();
  await page.waitForFunction(() => (window as any).__calls.some(
    (c: any) => c.command === 'app_icons' && c.args.paths.some((p: string) => p.endsWith('app11.exe')),
  ));
  await page.locator('#app-search').fill('示例应用 11');
  await expect(page.locator('#app-list').getByRole('checkbox')).toHaveCount(1);
  await expect(page.locator('#app-list .app-icon-img')).toHaveCount(1);
  await page.locator('#app-search').fill('');
  await expect(page.locator('#app-list .app-icon-img')).toHaveCount(18);
});

test('app icon loading recovers after search cancels an in-flight batch', async ({ page }) => {
  await open(page, { appIconsDelay: 250 });
  await preferences(page);
  await page.locator('#subtab-apps').click();
  await expect(page.locator('#apps-page')).toBeVisible();
  // Cancel the initial in-flight batch by changing the search filter before it resolves.
  await page.locator('#app-search').fill('示例应用 17');
  await expect(page.locator('#app-list').getByRole('checkbox')).toHaveCount(1);
  await expect(page.locator('#app-list .app-icon-img')).toHaveCount(1);
  // Clear search and verify every previously cancelled icon retries and finishes loading.
  await page.locator('#app-search').fill('');
  await expect(page.locator('#app-list .app-icon-img')).toHaveCount(18, { timeout: 5000 });
});

test('optional font selection preserves choices across wizard navigation and submits IDs', async ({ page }) => {
  await open(page); await preferences(page);
  await page.locator('#subtab-fonts').click();
  await expect(page.locator('#fonts-page')).toBeVisible();
  await expect(page.locator('#font-list').getByRole('checkbox')).toHaveCount(4);
  await page.locator('#select-recommended-fonts').click();
  await expect(page.locator('#font-list').getByRole('checkbox', { checked: true })).toHaveCount(3);
  await expect(page.locator('#font-select-count')).toContainText('MB');
  await page.locator('#primary-button').click();
  await expect(page.locator('#confirm-page')).toBeVisible();
  await page.locator('#back-button').click();
  await expect(page.locator('#font-list').getByRole('checkbox', { checked: true })).toHaveCount(3);
  await page.locator('#primary-button').click();
  await page.locator('#primary-button').click();
  await expect(page.locator('#completion-view')).toBeVisible();
  const call = await page.evaluate(() => (window as any).__calls.find((entry: any) => entry.command === 'start_install'));
  expect(call.args.options.selected_fonts).toEqual(['noto-sans-sc', 'smiley-sans', 'open-runde']);
  expect(call.args.options.font_route_mode).toBe('smart');
});

test('cloud font catalog error displays retry button and recovers on retry', async ({ page }) => {
  await open(page, { fontCatalogResponses: [{ error: '网络超时' }, {}] });
  await preferences(page);
  await page.locator('#subtab-fonts').click();
  await expect(page.locator('#font-catalog-error')).toBeVisible();
  await expect(page.locator('#font-catalog-error')).toContainText('网络超时');
  await page.locator('#retry-fonts').click();
  await expect(page.locator('#font-list').getByRole('checkbox')).toHaveCount(4);
  await page.locator('#select-recommended-fonts').click();
  await expect(page.locator('#font-list').getByRole('checkbox', { checked: true })).toHaveCount(3);
});

test('changing font route fetches catalog with selected route and submits font_route_mode', async ({ page }) => {
  await open(page);
  await preferences(page);
  await page.locator('#subtab-fonts').click();
  await expect(page.locator('#font-source-status')).toContainText('CNB');
  await page.locator('#font-route-github').click();
  await expect(page.locator('#font-source-status')).toContainText('GitHub');
  await page.locator('#primary-button').click();
  await expect(page.locator('#confirm-page')).toBeVisible();
  await page.locator('#primary-button').click();
  await expect(page.locator('#completion-view')).toBeVisible();
  const calls = await page.evaluate(() => (window as any).__calls);
  expect(calls.some((entry: any) => entry.command === 'fetch_font_catalog' && entry.args.routeMode === 'github')).toBe(true);
  const installCall = calls.find((entry: any) => entry.command === 'start_install');
  expect(installCall.args.options.font_route_mode).toBe('github');
});

test('fluent dropdowns select theme and startup mode cleanly', async ({ page }) => {
  await open(page); await preferences(page);
  await page.locator('#theme-select').click();
  const themeListbox = page.getByRole('listbox');
  await expect(themeListbox).toBeVisible();
  const triggerBox = await page.locator('#theme-select').boundingBox();
  const listBox = await themeListbox.boundingBox();
  expect(Math.abs(listBox!.x - triggerBox!.x)).toBeLessThan(24);
  expect(listBox!.y).toBeGreaterThanOrEqual(triggerBox!.y);
  await page.getByRole('option', { name: '深色' }).click();
  await page.locator('#startup-mode').click();
  await expect(page.getByRole('listbox')).toBeVisible();
  await page.getByRole('option', { name: '兼容方式（注册表）' }).click();
  await page.locator('#subtab-fonts').click();
  await page.locator('#primary-button').click();
  await expect(page.locator('#confirm-page')).toBeVisible();
  await expect(page.getByText('兼容方式（注册表）')).toBeVisible();
  await page.locator('#primary-button').click();
  await expect(page.locator('#completion-view')).toBeVisible();
  const call = await page.evaluate(() => (window as any).__calls.find((entry: any) => entry.command === 'start_install'));
  expect(call.args.options.theme).toBe('dark');
  expect(call.args.options.startup_mode).toBe('run');
});

test('latest path validation wins and browsing supports Chinese paths', async ({ page }) => {
  await open(page);
  await page.locator('#install-path').fill('C:\\slow-invalid');
  await page.waitForTimeout(220);
  await page.locator('#install-path').fill('D:\\valid');
  await expect(page.locator('#primary-button')).toBeEnabled();
  await page.waitForTimeout(400);
  await expect(page.locator('#primary-button')).toBeEnabled();
  await page.locator('#browse-button').click();
  await expect(page.locator('#install-path')).toHaveValue('D:\\我的应用\\Glide-Dock');
});

test('folder picker cancellation preserves the path and allows browsing again', async ({ page }) => {
  await open(page, { browseResponses: [{ path: null, delay: 700 }, { path: 'D:\我的应用\Glide-Dock' }] });
  await expect(page.locator('#primary-button')).toBeEnabled();
  const originalPath = await page.locator('#install-path').inputValue();
  await page.locator('#browse-button').click();
  await expect(page.locator('#browse-button')).toBeDisabled();
  await expect(page.locator('#browse-button')).toHaveAttribute('aria-busy', 'true');
  await expect(page.locator('#primary-button')).toBeDisabled();
  await page.locator('#browse-button').dispatchEvent('click');
  expect(await page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'browse_destination').length)).toBe(1);
  await expect(page.locator('#close-button')).toBeEnabled();
  await expect(page.locator('#browse-button')).toBeEnabled();
  await expect(page.locator('#install-path')).toHaveValue(originalPath);
  await expect(page.locator('#primary-button')).toBeEnabled();
  await page.locator('#browse-button').click();
  await expect(page.locator('#install-path')).toHaveValue('D:\我的应用\Glide-Dock');
});

test('folder picker errors preserve the path and permit a successful retry', async ({ page }) => {
  await open(page, { browseResponses: [{ error: '无法打开文件夹选择器：测试错误' }, { path: 'D:\重试\Glide-Dock' }] });
  const originalPath = await page.locator('#install-path').inputValue();
  await page.locator('#browse-button').click();
  await expect(page.getByText('无法打开文件夹选择器：测试错误', { exact: true })).toBeVisible();
  await expect(page.locator('#install-path')).toHaveValue(originalPath);
  await expect(page.locator('#browse-button')).toBeEnabled();
  await page.locator('#browse-button').click();
  await expect(page.locator('#install-path')).toHaveValue('D:\重试\Glide-Dock');
  await expect(page.locator('#primary-button')).toBeEnabled();
});

test('a late folder selection preserves newer manual path edits', async ({ page }) => {
  await open(page, { browseResponses: [{ path: 'D:\Old', delay: 500 }] });
  await page.locator('#browse-button').click();
  await page.locator('#install-path').fill('D:\Manual');
  await expect(page.locator('#browse-button')).toBeEnabled();
  await expect(page.locator('#install-path')).toHaveValue('D:\Manual');
});

test('scope default lookup does not overwrite a newer manually entered path', async ({ page }) => {
  await open(page, { scopeDelay: 350 });
  await page.getByRole('radio', { name: /为所有用户安装/ }).check();
  await page.locator('#install-path').fill('D:\\Manual');
  await page.waitForTimeout(500);
  await expect(page.locator('#install-path')).toHaveValue('D:\\Manual');
});

for (const options of [{ missingPayload: true }, { failedCheck: true }]) {
  test('invalid install payload disables final action ' + JSON.stringify(options), async ({ page }) => {
    await open(page, options); await confirm(page);
    await expect(page.locator('#primary-button')).toBeDisabled();
    expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'start_install'))).toBe(false);
  });
}

test('long initialization error remains reachable without a visible scrollbar', async ({ page }) => {
  await page.setViewportSize({ width: 560, height: 400 });
  await page.addInitScript(setupMock, { setupError: true }); await page.goto('/');
  await expect(page.getByRole('heading', { name: '暂时无法继续' })).toBeVisible();
  await expect(page.getByText(/无法读取安装信息：/)).toBeVisible();
  const content = page.locator('#main-content');
  await expect(content).toHaveCSS('scrollbar-width', 'none');
  expect(await content.evaluate(el => el.offsetWidth - el.clientWidth)).toBe(0);
  await content.hover({ position: { x: 16, y: 16 } });
  await page.mouse.wheel(0, 120);
  await expect.poll(() => content.evaluate(el => el.scrollTop)).toBeGreaterThan(0);
  await content.focus();
  await page.keyboard.press('Home');
  await expect(content).toHaveJSProperty('scrollTop', 0);
  await page.keyboard.press('PageDown');
  await expect.poll(() => content.evaluate(el => el.scrollTop)).toBeGreaterThan(0);
  await page.keyboard.press('End');
  await expect(page.getByRole('button', { name: '重新检查' })).toBeInViewport();
  await layout(page);
});

test('uninstall confirmation traps focus, cancels on Escape, and keeps data by default', async ({ page }) => {
  await open(page, { mode: 'uninstall' });
  await expect(page.getByRole('dialog')).toBeVisible();
  await expect(page.getByRole('checkbox', { name: /同时删除/ })).not.toBeChecked();
  for (let index = 0; index < 6; index++) {
    await page.keyboard.press('Tab');
    expect(await page.evaluate(() => !!document.activeElement?.closest('[role="dialog"]'))).toBe(true);
  }
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'start_uninstall'))).toBe(false);
});

test('update preserves settings and sends only the update operation', async ({ page }) => {
  await open(page, { mode: 'update' });
  await expect(page.getByRole('heading', { name: '准备更新' })).toBeVisible();
  await expect(page.locator('#install-steps')).toHaveCount(0);
  await expect(page.locator('#primary-button')).toBeEnabled(); await page.locator('#primary-button').click();
  await expect(page.getByRole('heading', { name: '更新已完成' })).toBeVisible();
  const call = await page.evaluate(() => (window as any).__calls.find((call: any) => call.command === 'start_install'));
  expect(call.args.update).toBe(true); expect(call.args.options.update).toBe(true);
  expect(call.args.options.selected_apps).toEqual([]); expect(call.args.options.enable_startup).toBe(false);
});

test('auto-update argument skips checklist, runs preflight, and enters update progress', async ({ page }) => {
  await open(page, { mode: 'update', autoUpdate: true, holdOperation: true });
  await expect(page.locator('#auto-update-page')).toBeVisible();
  await expect(page.locator('#confirm-page')).toHaveCount(0);
  await expect(page.locator('#setup-page')).toHaveCount(0);
  await expect.poll(() => page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'check_destination' && call.args.update === true))).toBe(true);
  await expect(page.getByRole('progressbar', { name: '操作进度' })).toBeVisible();
  await expect(page.locator('.progress-status')).toHaveCount(0);
  await expect.poll(() => page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'start_install'))).toBe(true);
  const call = await page.evaluate(() => (window as any).__calls.find((call: any) => call.command === 'start_install'));
  expect(call.args.update).toBe(true);
  expect(call.args.options.update).toBe(true);
  expect(call.args.options.launch_after_install).toBe(true);
});

test('auto-update stops before starting when preflight checks fail', async ({ page }) => {
  await open(page, { mode: 'update', autoUpdate: true, failedCheck: true });
  await expect(page.locator('#auto-update-page')).toBeVisible();
  await expect(page.getByText('安装包数据不完整，请重新下载。')).toBeVisible();
  await page.waitForTimeout(250);
  expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'start_install'))).toBe(false);
});

test('auto-update reports blocked installed-version eligibility instead of silently waiting', async ({ page }) => {
  await open(page, { mode: 'update', autoUpdate: true, updateBlocked: 'same' });
  await expect(page.locator('#auto-update-page')).toBeVisible();
  await expect(page.getByText(/请使用更高版本的安装包/).first()).toBeVisible();
  await page.waitForTimeout(250);
  expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'start_install'))).toBe(false);
});

test('starting and running operations prevent duplicate requests and window closure', async ({ page }) => {
  await open(page, { holdOperation: true }); await confirm(page);
  await page.locator('#primary-button').dblclick();
  await expect(page.locator('#close-button')).toBeDisabled();
  expect(await page.evaluate(() => (window as any).__tryClose())).toBe(true);
  await expect(page.locator('#primary-button')).toBeDisabled();
  await expect(page.locator('#back-button')).toBeDisabled();
  await expect.poll(() => page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'start_install').length)).toBe(1);
  await page.evaluate(() => { (window as any).__holdOperation = false; });
  await expect(page.getByRole('heading', { name: '安装已完成' })).toBeVisible();
  await expect(page.locator('#close-button')).toBeEnabled();
  expect(await page.evaluate(() => (window as any).__tryClose())).toBe(false);
  expect(await page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'finish_operation').length)).toBe(1);
});

test('operation progress never moves backwards', async ({ page }) => {
  await open(page); await confirm(page); await page.locator('#primary-button').click();
  const bar = page.getByRole('progressbar', { name: '操作进度' });
  await expect(bar).toBeVisible();
  const values: number[] = [];
  for (let index = 0; index < 15; index++) {
    if ((await bar.count()) === 0) break;
    const value = await bar.getAttribute('aria-valuenow').catch(() => null);
    if (value !== null) values.push(Number(value));
    await page.waitForTimeout(100);
  }
  expect(values.length).toBeGreaterThan(0);
  for (let index = 1; index < values.length; index++) expect(values[index]).toBeGreaterThanOrEqual(values[index - 1]);
  await expect(page.getByRole('heading', { name: '安装已完成' })).toBeVisible();
});

test('worker launch error restores controls and keeps long error details accessible', async ({ page }) => {
  await page.setViewportSize({ width: 560, height: 400 });
  await open(page, { startError: true }); await confirm(page); await page.locator('#primary-button').click();
  await expect(page.locator('#primary-button')).toHaveText('重试安装');
  await expect(page.locator('.sidebar')).toHaveAttribute('aria-hidden', 'false');
  await expect(page.locator('.footer-shell')).toHaveAttribute('aria-hidden', 'false');
  await expect(page.locator('#close-button')).toBeEnabled();
  await expect(page.getByText(/无法启动工作进程：/)).toBeVisible();
  await expect.poll(() => page.locator('#primary-button').evaluate(el => el.getBoundingClientRect().bottom)).toBeLessThanOrEqual(401);
  await layout(page);
});

test('failed operation can be retried without losing wizard selections', async ({ page }) => {
  await open(page, { failedOperation: true }); await confirm(page); await page.locator('#primary-button').click();
  await expect(page.locator('#primary-button')).toHaveText('重试安装');
  await expect(page.locator('.sidebar')).toHaveAttribute('aria-hidden', 'false');
  await expect(page.locator('.footer-shell')).toHaveAttribute('aria-hidden', 'false');
  await expect(page.locator('#close-button')).toBeEnabled();
  expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'finish_operation'))).toBe(true);
});

test('confirmed uninstall preserves personal data unless explicitly selected', async ({ page }) => {
  await open(page, { mode: 'uninstall' });
  await expect(page.getByRole('dialog')).toBeVisible();
  await page.locator('#confirm-uninstall').click();
  await expect(page.getByRole('heading', { name: '卸载已完成' })).toBeVisible();
  const call = await page.evaluate(() => (window as any).__calls.find((call: any) => call.command === 'start_uninstall'));
  expect(call.args.deletePersonalData).toBe(false);
});

for (const colorScheme of ['light', 'dark'] as const) {
  test(colorScheme + ' close hover changes only the titlebar', async ({ page }) => {
    await page.emulateMedia({ colorScheme });
    await open(page, { mode: 'update' });
    const close = page.getByRole('button', { name: '关闭', exact: true });
    const icon = close.locator('svg');
    const normal = colorScheme === 'dark' ? 'rgb(133, 133, 133)' : 'rgb(115, 115, 115)';
    const hovered = colorScheme === 'dark' ? 'rgb(245, 245, 245)' : 'rgb(20, 20, 20)';
    const summary = page.locator('.install-summary');
    await expect(summary).toBeVisible();
    await expect(icon).toHaveCSS('color', normal);
    const before = await summary.screenshot({ animations: 'disabled' });
    await close.hover();
    await expect(icon).toHaveCSS('color', hovered);
    await expect(page.getByRole('tooltip')).toHaveCount(0);
    const during = await summary.screenshot({ animations: 'disabled' });
    expect(during.equals(before), 'close hover must not cover or repaint the page').toBe(true);
    await page.mouse.move(20, 100);
    await expect(icon).toHaveCSS('color', normal);
  });
}

test('design invariants: max 4 font sizes, zero gradients, and overlay-only shadows', async ({ page }) => {
  const collectAudit = async () => page.evaluate(() => {
    const fontSizes = new Set<number>();
    const gradients: string[] = [];
    const shadows: string[] = [];
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    let node: Node | null;
    while ((node = walker.nextNode())) {
      if (!node.nodeValue || !node.nodeValue.trim()) continue;
      const el = node.parentElement;
      if (!el) continue;
      const style = getComputedStyle(el);
      const rect = el.getBoundingClientRect();
      if (style.display === 'none' || style.visibility === 'hidden' || rect.width === 0 || rect.height === 0) continue;
      if (el.closest('[aria-hidden="true"]')) continue;
      fontSizes.add(Math.round(parseFloat(style.fontSize)));
    }
    for (const el of document.querySelectorAll('*')) {
      const style = getComputedStyle(el);
      if (style.backgroundImage && style.backgroundImage !== 'none' && /gradient\(/i.test(style.backgroundImage)) {
        gradients.push(el.tagName + '.' + el.className + ':' + style.backgroundImage);
      }
      const inOverlay = !!el.closest('[role="listbox"], [role="dialog"]');
      if (!inOverlay && style.boxShadow && style.boxShadow !== 'none') {
        shadows.push(el.tagName + '.' + el.className + ':' + style.boxShadow);
      }
    }
    const svgGradients = document.querySelectorAll('svg linearGradient, svg radialGradient').length;
    return {
      fontSizes: Array.from(fontSizes).sort((a, b) => a - b),
      gradients,
      shadows,
      svgGradients,
    };
  });

  await open(page, { holdOperation: true });
  const allFontSizes = new Set<number>();
  const checkStep = async () => {
    const audit = await collectAudit();
    audit.fontSizes.forEach(s => allFontSizes.add(s));
    expect(audit.gradients).toEqual([]);
    expect(audit.shadows).toEqual([]);
    expect(audit.svgGradients).toBe(0);
  };

  await checkStep(); // location
  await page.getByRole('button', { name: '《隐私政策》' }).click();
  await expect(page.locator('#legal-dialog')).toBeVisible();
  await checkStep(); // legal privacy
  await page.locator('#legal-tab-terms').click();
  await checkStep(); // legal terms
  await page.locator('#legal-tab-licenses').click();
  await checkStep(); // legal licenses
  await page.locator('#legal-dialog-close').click();
  await expect(page.locator('#legal-dialog')).toHaveCount(0);
  await preferences(page);
  await checkStep(); // preferences
  await page.locator('#subtab-apps').click();
  await checkStep(); // apps
  await page.locator('#subtab-fonts').click();
  await checkStep(); // fonts
  await page.locator('#primary-button').click();
  await expect(page.locator('#confirm-page')).toBeVisible();
  await checkStep(); // confirm
  await page.locator('#primary-button').click();
  await expect(page.locator('#progress-page')).toBeVisible();
  await checkStep(); // progress
  await page.evaluate(() => { (window as any).__holdOperation = false; });
  await expect(page.locator('#completion-view')).toBeVisible();
  await checkStep(); // completion

  expect(allFontSizes.size).toBeLessThanOrEqual(4);
  for (const size of allFontSizes) {
    expect([12, 14, 16, 24]).toContain(size);
  }
});

test('right click suppresses browser menus and keeps path editing available', async ({ page }) => {
  await open(page);
  await page.evaluate(() => {
    (window as any).__contextMenus = [];
    document.addEventListener('contextmenu', event => (window as any).__contextMenus.push(event.defaultPrevented));
  });
  await page.locator('#main-content').click({ button: 'right', position: { x: 12, y: 12 } });
  await page.locator('#install-path').click({ button: 'right' });
  await page.locator('#close-button').click({ button: 'right' });
  expect(await page.evaluate(() => (window as any).__contextMenus)).toEqual([true, true, true]);
  await page.locator('#install-path').focus();
  await page.keyboard.press('Control+A');
  await page.keyboard.insertText('D:\\Apps\\Glide-Dock');
  await expect(page.locator('#install-path')).toHaveValue('D:\\Apps\\Glide-Dock');
});

test('refresh shortcuts preserve installation inputs and the current step', async ({ page }) => {
  await open(page);
  await page.evaluate(() => {
    const prevented: boolean[] = [];
    (window as any).__refreshPrevented = prevented;
    document.addEventListener('keydown', event => {
      if (event.key === 'F5' || event.key.toLowerCase() === 'r') prevented.push(event.defaultPrevented);
    });
  });
  const path = page.locator('#install-path');
  await path.fill('D:\\Apps\\Glide-Dock');
  for (const shortcut of ['F5', 'Control+F5', 'Control+r', 'Control+Shift+R']) {
    await page.keyboard.press(shortcut);
    await expect(path).toHaveValue('D:\\Apps\\Glide-Dock');
  }
  await preferences(page);
  await page.keyboard.press('F5');
  await expect(page.locator('#setup-page')).toBeVisible();
  expect(await page.evaluate(() => (window as any).__refreshPrevented)).toEqual([true, true, true, true, true]);
});

for (const [blocked, title] of [['same', '已安装此版本'], ['older', '安装包版本较旧'], ['unknown', '无法判断已安装版本']] as const) {
  test('blocks update for ' + blocked + ' installed version', async ({ page }) => {
    await open(page, { mode: 'update', updateBlocked: blocked });
    await expect(page.getByRole('heading', { name: title })).toBeVisible();
    await expect(page.locator('#primary-button')).toBeDisabled();
    await expect(page.getByText('安装包版本', { exact: true })).toBeVisible();
    await page.waitForTimeout(300);
    expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'start_install'))).toBe(false);
    await expect(page.getByText(/卸载请使用/).first()).toBeVisible();
  });
}

test('standalone uninstaller exposes no update or installation controls', async ({ page }) => {
  await open(page, { mode: 'uninstall', missingPayload: true });
  await page.keyboard.press('Escape');
  await expect(page).toHaveTitle('Glide-Dock 卸载程序');
  await expect(page.locator('#uninstall-view')).toBeVisible();
  await expect(page.locator('#manage-update')).toHaveCount(0);
  await expect(page.getByText('安装环境', { exact: true })).toHaveCount(0);
  await expect(page.getByText(/此构建未包含安装文件/)).toHaveCount(0);
  await expect(page.locator('#install-steps')).toHaveCount(0);
  expect(await page.evaluate(() => (window as any).__calls.some((call: any) => ['start_install', 'check_destination', 'browse_destination'].includes(call.command)))).toBe(false);
});


test('uninstall cleanup warnings finish successfully and do not offer a misleading retry', async ({ page }) => {
  await open(page, { mode: 'uninstall', cleanupWarning: true });
  await page.locator('#confirm-uninstall').click();
  await expect(page.getByRole('heading', { name: '卸载已完成' })).toBeVisible();
  await expect(page.locator('#primary-button')).toHaveText('关闭');
  await expect(page.locator('.feedback-details')).toContainText('空目录暂时无法删除');
  await expect(page.getByRole('button', { name: '重试卸载' })).toHaveCount(0);
  expect(await page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'start_uninstall').length)).toBe(1);
});

test('a partial uninstall can be retried in the same window', async ({ page }) => {
  await open(page, { mode: 'uninstall', failedOperation: true });
  await page.locator('#confirm-uninstall').click();
  await expect(page.locator('#primary-button')).toHaveText('重试卸载');
  await page.evaluate(() => { (window as any).__failedOperation = false; });
  await page.locator('#primary-button').click();
  await page.locator('#confirm-uninstall').click();
  await expect(page.getByRole('heading', { name: '卸载已完成' })).toBeVisible();
  expect(await page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'start_uninstall').length)).toBe(2);
});

test('wizard transitions remain clean under reduced-motion and complete cleanly', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await open(page);
  await confirm(page);
  await expect(page.locator('#step-location .step-marker-wrap.is-completed')).toHaveCount(1);
  await expect(page.locator('#step-setup .step-marker-wrap.is-completed')).toHaveCount(1);
  await page.locator('#primary-button').click();
  await expect(page.locator('#completion-view')).toBeVisible();
  await expect(page.locator('.completion-emblem')).toBeVisible();
  await expect(page.locator('.completion-summary')).toHaveCount(0);
  await expect(page.locator('.footer #launch-on-finish')).toBeChecked();
  await expect(page.locator('.footer #primary-button')).toBeVisible();
  await layout(page);
});

for (const colorScheme of ['light', 'dark'] as const) {
  test(colorScheme + ' progress page enters smoothly, delays launch, and centers without overflow', async ({ page }) => {
    await page.emulateMedia({ colorScheme });
    await open(page, { holdOperation: true });
    await preferences(page);
    await page.locator('#subtab-fonts').click();
    await page.locator('#select-recommended-fonts').click();
    await page.locator('#primary-button').click();
    await expect(page.locator('#confirm-page')).toBeVisible();
    await page.locator('#primary-button').click();

    // Immediately after click, chrome is fading out without collapsing sidebar layout, and backend install has not launched yet.
    await expect(page.locator('.setup-window')).toHaveClass(/is-exiting-chrome/);
    expect(await page.locator('.sidebar').evaluate(el => getComputedStyle(el).marginLeft)).toBe('0px');
    expect(await page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'start_install').length)).toBe(0);

    await expect(page.locator('#progress-page')).toBeVisible();
    await expect(page.locator('.stage-heading.is-running-title')).toHaveText('正在安装 Glide-Dock');
    await expect(page.locator('.stage-subtitle')).toHaveText(/正在|即将/);
    await expect.poll(() => page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'start_install').length)).toBe(1);
    expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'set_window_compact' && call.args.compact === true))).toBe(true);
    await expect(page.locator('.sidebar')).toHaveAttribute('aria-hidden', 'true');
    await expect(page.locator('.footer-shell')).toHaveAttribute('aria-hidden', 'true');
    await expect(page.locator('.progress-stage-item')).toHaveCount(0);
    await expect(page.getByRole('progressbar', { name: '操作进度' })).toHaveCount(1);
    await expect(page.locator('#progress-track')).toBeVisible();
    await expect(page.locator('.progress-percent')).toHaveText(/\d+%/);
    await expect(page.locator('.progress-status')).toHaveCount(0);
    await expect(page.locator('.progress-spinner')).toHaveCount(0);
    await expect(page.locator('#operation-message')).toHaveCount(0);
    const centerDelta = await page.evaluate(() => {
      const emblem = document.querySelector('.stage-emblem')!.getBoundingClientRect();
      const track = document.querySelector('#progress-track')!.getBoundingClientRect();
      const pct = document.querySelector('.progress-percent')!.getBoundingClientRect();
      const emblemMid = emblem.left + emblem.width / 2;
      const trackMid = track.left + track.width / 2;
      const pctMid = pct.left + pct.width / 2;
      return {
        trackOffset: Math.abs(trackMid - emblemMid),
        pctOffset: Math.abs(pctMid - emblemMid),
        pctBelowTrack: pct.top >= track.bottom,
      };
    });
    expect(centerDelta.trackOffset).toBeLessThanOrEqual(1);
    expect(centerDelta.pctOffset).toBeLessThanOrEqual(1);
    expect(centerDelta.pctBelowTrack).toBe(true);
    expect(await page.locator('body').innerText()).not.toMatch(/[✓✔]/);

    // Wait for exit/entrance CSS transitions to finish before measuring collapsed chrome & capturing screenshot.
    await page.waitForTimeout(400);
    const chromeBox = await page.evaluate(() => {
      const sidebar = document.querySelector('.sidebar')!.getBoundingClientRect();
      const footer = document.querySelector('.footer-shell')!.getBoundingClientRect();
      return { sidebarRight: sidebar.right, footerHeight: footer.height };
    });
    expect(chromeBox.sidebarRight).toBeLessThanOrEqual(1);
    expect(chromeBox.footerHeight).toBeLessThanOrEqual(1);
    const emblemBox = await page.locator('.stage-emblem').evaluate(el => {
      const s = getComputedStyle(el);
      return { bg: s.backgroundColor, border: s.borderTopColor };
    });
    expect(emblemBox.bg).toBe('rgba(0, 0, 0, 0)');
    expect(emblemBox.border).toBe('rgba(0, 0, 0, 0)');

    const overflow = await page.locator('#main-content').evaluate(element => element.scrollHeight - element.clientHeight);
    expect(overflow).toBeLessThanOrEqual(1);
    await layout(page, { immersive: true });

    await page.screenshot({
      path: path.resolve('../../target/installer-ui-tests/progress-' + colorScheme + '.png'),
      animations: 'disabled',
    });

    await page.locator('.operation-stage-page').evaluate(el => {
      (el as unknown as Record<string, string>).__morphCheck = 'same-stage';
    });
    await page.evaluate(() => { (window as any).__holdOperation = false; });
    await expect(page.locator('#completion-view')).toBeVisible();
    await expect(page.locator('#completion-view')).toHaveJSProperty('__morphCheck', 'same-stage');
    await expect(page.locator('.stage-progress-collapse')).toHaveAttribute('aria-hidden', 'true');
    await expect.poll(() => page.locator('.stage-progress-collapse').evaluate(el => el.getBoundingClientRect().height)).toBeLessThanOrEqual(1);
    await expect.poll(() => page.locator('.completion-check-badge').evaluate(el => getComputedStyle(el).opacity)).toBe('1');
    await expect.poll(() => page.locator('.stage-heading.is-complete-title').evaluate(el => getComputedStyle(el).opacity)).toBe('1');
    await expect(page.locator('.completion-emblem')).toBeVisible();
    await expect(page.locator('.completion-summary')).toHaveCount(0);
    await expect(page.locator('.footer #launch-on-finish')).toBeChecked();
    await expect.poll(() => page.locator('#primary-button').evaluate(el => el.getBoundingClientRect().bottom)).toBeLessThanOrEqual(621);
    await layout(page);
    await page.screenshot({
      path: path.resolve('../../target/installer-ui-tests/completion-' + colorScheme + '.png'),
      animations: 'disabled',
    });
  });
}

test('completion page launches Glide-Dock when checkbox is checked and skips launch when unchecked', async ({ page }) => {
  await open(page);
  await preferences(page);
  await expect(page.locator('#launch-after-install')).toHaveCount(0);
  await page.locator('#subtab-fonts').click();
  await page.locator('#primary-button').click();
  await expect(page.locator('#confirm-page')).toBeVisible();
  await page.locator('#primary-button').click();
  await expect(page.locator('#completion-view')).toBeVisible();

  const installCall = await page.evaluate(() => (window as any).__calls.find((entry: any) => entry.command === 'start_install'));
  expect(installCall.args.options.launch_after_install).toBe(false);

  await expect(page.locator('.completion-summary')).toHaveCount(0);
  await expect(page.locator('#close-complete-button')).toHaveCount(0);
  await expect(page.locator('#launch-on-finish')).toBeChecked();
  await expect(page.locator('#primary-button')).toHaveText('完成');
  await page.locator('#primary-button').click();
  await expect.poll(() => page.evaluate(() => (window as any).__calls.filter((c: any) => c.command === 'launch_installed_app').length)).toBe(1);
  await expect.poll(() => page.evaluate(() => (window as any).__calls.filter((c: any) => c.command === 'window.close').length)).toBe(1);

  // Also verify unchecked skips launching and closes directly.
  await open(page);
  await confirm(page);
  await page.locator('#primary-button').click();
  await expect(page.locator('#completion-view')).toBeVisible();
  await page.locator('#launch-on-finish').uncheck();
  await expect(page.locator('#launch-on-finish')).not.toBeChecked();
  await page.locator('#primary-button').click();
  await expect.poll(() => page.evaluate(() => (window as any).__calls.filter((c: any) => c.command === 'window.close').length)).toBe(1);
  expect(await page.evaluate(() => (window as any).__calls.some((c: any) => c.command === 'launch_installed_app'))).toBe(false);
});

test('completion page reports launch errors without closing the window', async ({ page }) => {
  await open(page, { launchError: true });
  await confirm(page);
  await page.locator('#primary-button').click();
  await expect(page.locator('#completion-view')).toBeVisible();
  await page.locator('#primary-button').click();
  await expect(page.locator('.feedback-details')).toContainText('无法启动 Glide-Dock：测试错误');
  expect(await page.evaluate(() => (window as any).__calls.some((c: any) => c.command === 'window.close'))).toBe(false);
  await layout(page, { immersive: true });
});

test('smooth progress interpolation steps monotonically through intermediate values', async ({ page }) => {
  await open(page, { holdOperation: true });
  await confirm(page);
  await page.locator('#primary-button').click();
  const bar = page.getByRole('progressbar', { name: '操作进度' });
  await expect(bar).toBeVisible();

  const samples: number[] = [];
  for (let i = 0; i < 8; i++) {
    const val = await bar.getAttribute('aria-valuenow');
    if (val !== null) samples.push(Number(val));
    await page.waitForTimeout(80);
  }
  expect(new Set(samples).size).toBeGreaterThan(1);
  for (let i = 1; i < samples.length; i++) {
    expect(samples[i]).toBeGreaterThanOrEqual(samples[i - 1]);
  }
  expect(Math.max(...samples)).toBeLessThan(99);

  await page.evaluate(() => { (window as any).__holdOperation = false; });
  await expect(page.locator('#completion-view')).toBeVisible();
});

test('auto-update completes and closes automatically without double-launching', async ({ page }) => {
  await open(page, { mode: 'update', autoUpdate: true });
  await expect.poll(() => page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'window.close').length)).toBe(1);
  await expect(page.locator('#launch-on-finish')).toHaveCount(0);
  const calls = await page.evaluate(() => (window as any).__calls);
  expect(calls.some((call: any) => call.command === 'launch_installed_app')).toBe(false);
  const installCall = calls.find((call: any) => call.command === 'start_install');
  expect(installCall.args.options.launch_after_install).toBe(true);
});

test('auto-update with warnings stays open with close button and no launch checkbox', async ({ page }) => {
  await open(page, { mode: 'update', autoUpdate: true, cleanupWarning: true });
  await expect(page.locator('#completion-view')).toBeVisible();
  await expect(page.locator('#launch-on-finish')).toHaveCount(0);
  await expect(page.locator('#primary-button')).toHaveText('关闭');
  await expect(page.locator('.feedback-details')).toContainText('空目录暂时无法删除');
  await page.waitForTimeout(900);
  expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'window.close'))).toBe(false);
  await page.locator('#primary-button').click();
  await expect.poll(() => page.evaluate(() => (window as any).__calls.filter((call: any) => call.command === 'window.close').length)).toBe(1);
  expect(await page.evaluate(() => (window as any).__calls.some((call: any) => call.command === 'launch_installed_app'))).toBe(false);
});

test('embedded legal agreements open offline from location and confirm pages without external navigation', async ({ page }) => {
  await open(page);
  await expect(page.locator('.legal-notice-bar')).toBeVisible();
  await page.getByRole('button', { name: '《隐私政策》' }).click();
  const dialog = page.locator('#legal-dialog');
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('Glide-Dock 隐私政策');
  await expect(dialog).toContainText('零后台遥测');
  await expect(dialog.locator('a')).toHaveCount(0);

  await page.locator('#legal-tab-terms').click();
  await expect(dialog).toContainText('最终用户许可及使用协议');
  await expect(dialog).toContainText('MIT OR Apache-2.0');

  await page.locator('#legal-tab-licenses').click();
  await expect(dialog).toContainText('MIT License');
  await expect(dialog).toContainText('Apache License 2.0');

  await page.locator('#legal-dialog-close').click();
  await expect(dialog).toHaveCount(0);

  await confirm(page);
  await page.getByRole('button', { name: '《用户协议》' }).click();
  await expect(dialog).toBeVisible();
  await expect(dialog).toContainText('第一条 协议确认与接受');
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
});

test('error banner can be dismissed manually, clears on input edits, and auto-dismisses', async ({ page }) => {
  await open(page, {
    browseResponses: [
      { error: '无法打开文件夹选择器：测试错误' },
      { error: '再次测试错误' },
    ],
  });

  // 1. Manual dismiss via close button plays exit transition before unmounting
  await page.locator('#browse-button').click();
  await expect(page.locator('.feedback-details')).toBeVisible();
  await page.getByRole('button', { name: '关闭提示' }).click();
  await expect(page.locator('.feedback-details')).toHaveClass(/is-exiting/);
  await expect(page.locator('.feedback-details')).toHaveCount(0);
  await expect(page.locator('#operation-message')).toHaveCount(0);

  // 2. Clears automatically when editing path
  await page.locator('#browse-button').click();
  await expect(page.locator('.feedback-details')).toBeVisible();
  await page.locator('#install-path').fill('D:\\NewPath\\Glide-Dock');
  await expect(page.locator('.feedback-details')).toHaveCount(0);

  // 3. Auto-dismisses after timeout when idle
  await open(page, { launchError: true });
  await confirm(page);
  await page.locator('#primary-button').click();
  await expect(page.locator('#completion-view')).toBeVisible();
  await page.locator('#primary-button').click();
  await expect(page.locator('.feedback-details')).toBeVisible();
  await expect(page.locator('.feedback-details')).toHaveCount(0, { timeout: 6500 });
});

test('main content suppresses click focus outline and accidental UI selection, and progress fits compact 640x480 card', async ({ page }) => {
  await open(page, { holdOperation: true });
  await page.locator('#main-content').click({ position: { x: 16, y: 16 } });
  const styles = await page.evaluate(() => {
    const main = document.querySelector('#main-content')!;
    const win = document.querySelector('.setup-window')!;
    const input = document.querySelector('#install-path')!;
    return {
      outlineStyle: getComputedStyle(main).outlineStyle,
      windowSelect: getComputedStyle(win).userSelect,
      inputSelect: getComputedStyle(input).userSelect,
    };
  });
  expect(styles.outlineStyle).toBe('none');
  expect(styles.windowSelect).toBe('none');
  expect(styles.inputSelect).toBe('text');

  await confirm(page);
  await page.setViewportSize({ width: 640, height: 480 });
  await page.locator('#primary-button').click();
  await expect(page.locator('#progress-page')).toBeVisible();
  await page.waitForTimeout(400);
  const overflow = await page.locator('#main-content').evaluate(el => el.scrollHeight - el.clientHeight);
  expect(overflow).toBeLessThanOrEqual(1);
  await layout(page, { immersive: true });

  await page.evaluate(() => { (window as any).__holdOperation = false; });
  await expect(page.locator('#completion-view')).toBeVisible();
  await expect.poll(() => page.locator('#primary-button').evaluate(el => el.getBoundingClientRect().bottom)).toBeLessThanOrEqual(481);
  await layout(page);
});
