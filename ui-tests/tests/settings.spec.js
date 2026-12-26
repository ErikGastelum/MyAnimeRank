// Settings, and the dialogs it opens.

const fs = require('node:fs');
const { test, expect } = require('../lib/test');
const { isReadable } = require('../lib/looks');

const THEMES = ['midnight', 'twilight', 'sakura', 'lantern', 'daylight', 'manga'];

test('every theme recolors the app and is kept', async ({ ui, page }) => {
  await ui.open();
  await ui.openSettings();
  const colors = () => page.evaluate(() => {
    const of = (el, name) => getComputedStyle(el)[name];
    return `${of(document.body, 'backgroundColor')} ${of(document.getElementById('app'), 'color')}`;
  });
  const seen = new Set();
  for (const theme of [...THEMES.slice(1), THEMES[0]]) {
    await ui.act('setTheme', theme).click();
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    await expect(page.locator('[data-act="setTheme"][aria-checked="true"]')).toHaveAttribute('data-arg', theme);
    seen.add(await colors());
  }
  expect(seen.size).toBe(THEMES.length);

  await ui.act('setTheme', 'daylight').click();
  const daylight = await colors();
  await ui.reload();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'daylight');
  expect(await colors()).toBe(daylight);
});

for (const theme of THEMES) {
  test(`everything can be read in ${theme}`, async ({ ui, page }) => {
    await page.addInitScript((t) => localStorage.setItem('mar_theme', t), theme);
    await ui.open();
    await isReadable(ui, 'on the Anime tab');
    await ui.nav('home');
    await ui.settle();
    await isReadable(ui, 'on Home');
    await page.locator('#main-scroll').evaluate((el) => { el.scrollTop = el.scrollHeight; });
    await isReadable(ui, 'further down Home');
    await ui.act('homeCustomize').click();
    await ui.act('homeToggle', 'daily').click();
    await isReadable(ui, 'customizing Home');
    await ui.openTitle('Harbor of Glass');
    await isReadable(ui, 'on a title');
    await page.getByRole('tab', { name: 'Tags & details' }).click();
    await ui.settle();
    await isReadable(ui, "in a title's details");
    // What the browser draws itself, such as a date field's calendar, follows the theme.
    const scheme = await page.locator('html').evaluate((el) => getComputedStyle(el).colorScheme);
    await expect(page.locator('[data-change="setStartedAt"]')).toHaveCSS('color-scheme', scheme);
    await ui.openSettings();
    await isReadable(ui, 'in Settings');
    await page.goto(`${ui.url}/mini.html`);
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  });
}

test('a saved theme that no longer exists falls back to Midnight', async ({ ui, page }) => {
  await page.addInitScript(() => localStorage.setItem('mar_theme', 'gone'));
  await ui.open();
  await ui.openSettings();
  await expect(page.locator('[data-act="setTheme"][aria-checked="true"]')).toHaveAttribute('data-arg', 'midnight');
});

test('a backup brings the library back', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openSettings();
  await ui.act('openBackups').click();
  await ui.isOpen('#modal-backups');
  await ui.act('createBackup').click();
  await expect(page.getByRole('status')).toHaveText('Backup saved.');
  await ui.act('closeBackups').last().click();

  await ui.nav('anime');
  await ui.act('incProgress', undefined, ui.row('Paper Comets')).click();
  await expect.poll(() => anilist.entry(1010).progress).toBe(4);

  await ui.openSettings();
  await ui.act('openBackups').click();
  const manual = page.locator('#modal-backups [data-act="askRestore"][data-arg*="manual"]');
  await manual.click();
  await ui.act('cancelRestore').click();
  await manual.click();
  await ui.act('confirmRestore').click();
  await expect(page.getByRole('status')).toContainText('Library restored.');
  await ui.act('closeBackups').last().click();
  await ui.nav('anime');
  await expect(ui.row('Paper Comets')).toContainText('3 / 12 eps');
  // Nothing about a restore reaches AniList.
  expect(anilist.entry(1010).progress).toBe(4);
});

test('exports the rankings as CSV and JSON', async ({ ui, page }) => {
  await ui.open();
  await ui.openSettings();
  await ui.act('openExport').click();
  await ui.isOpen('#modal-export');
  const save = async () => {
    const download = page.waitForEvent('download');
    await ui.act('saveExport').click();
    const file = await download;
    await expect(page.getByRole('status')).toHaveText(`Downloaded ${file.suggestedFilename()}`);
    return fs.readFileSync(await file.path(), 'utf8');
  };
  const csv = (await save()).trim().split(/\r?\n/);
  expect(csv).toHaveLength(1 + 8 + 4);
  expect(csv[1]).toContain('Harbor of Glass');
  expect(csv[1]).toContain('9.1');

  await ui.act('setExportFormat', 'json').click();
  await ui.act('setExportMedia', 'manga').click();
  const json = await save();
  expect(() => JSON.parse(json)).not.toThrow();
  expect(json).toContain('Bone China');
  expect(json).not.toContain('Salt and Thunder');
});

test('the logs open, and never hold the login', async ({ ui, page }) => {
  await ui.open();
  await ui.openSettings();
  await ui.act('openLogs').click();
  await ui.isOpen('#modal-logs');
  await expect(page.locator('#modal-logs')).toContainText('backup (pull) written');
  await expect(page.locator('#modal-logs')).not.toContainText('fake-token');
  const download = page.waitForEvent('download');
  await ui.act('saveBugReport').click();
  const report = await download;
  expect(report.suggestedFilename()).toMatch(/\.zip$/);
  expect(fs.readFileSync(await report.path()).includes('fake-token')).toBe(false);
  await expect(page.locator('#modal-logs')).toContainText(`Downloaded ${report.suggestedFilename()}`);
  await ui.act('closeLogs').last().click();
  await ui.isClosed('#modal-logs');
});

test('disconnecting closes the library and leaves AniList alone', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openSettings();
  await ui.act('disconnect').click();
  await expect(ui.act('connect')).toBeVisible();
  await page.reload();
  await expect(ui.act('connect')).toBeVisible();
  await expect(ui.act('nav')).toHaveCount(0);
  expect(anilist.saved).toEqual([]);
});

test('logging out on a page about friends and in again starts on Home', async ({ ui, page, app }) => {
  await ui.open();
  for (const tab of ['friends', 'together', 'swap']) {
    await ui.nav('social');
    await ui.act('openSocial', tab).click();
    await ui.settle();
    await page.evaluate(() => H.disconnect()); // the command palette, over this page
    const popup = page.waitForEvent('popup');
    await ui.act('connect').click();
    await (await popup).close();
    app.signIn();
    await expect(page.locator('[data-home="now"]')).toContainText('Paper Comets');
    await ui.settle();
    await ui.nav('social');
    await ui.act('openSocial', 'friends').click();
    await expect(page.locator('#main-scroll')).toContainText('Aiko');
  }
});

test('a login about to run out is a warning you can hide', async ({ ui, page, app }) => {
  app.signIn({ daysLeft: 5.5 });
  await ui.open();
  await expect(page.locator('#login-warning')).toContainText('Your AniList login expires in 5 days');
  await ui.openSettings();
  await expect(page.locator('#modal-profileSettings')).toContainText('Your AniList login expires in 5 days');
  await ui.act('closeProfileSettings').last().click();
  await ui.act('hideLoginWarning').click();
  await expect(page.locator('#login-warning')).toBeEmpty();
  await ui.reload();
  await expect(page.locator('#login-warning')).toBeEmpty();
});

test('logging in again clears the warning', async ({ ui, page, app }) => {
  app.signIn({ daysLeft: 5.5 });
  await ui.open();
  const warning = page.locator('#login-warning');
  const popup = page.waitForEvent('popup');
  await ui.act('connect', undefined, warning).click();
  expect((await popup).url()).toBe(`${ui.url}/auth/anilist/login`);
  await expect(warning).toContainText('Finish logging in to AniList in your browser');
  // Changed your mind.
  await ui.act('hideLoginWarning').click();
  await expect(warning).toBeEmpty();
  await ui.openSettings();
  await expect(page.locator('#modal-profileSettings')).toContainText('Your AniList login expires in 5 days');

  app.signIn({ daysLeft: 365 });
  await expect(page.locator('#modal-profileSettings')).not.toContainText('Your AniList login expires');
  await expect(warning).toBeEmpty();
});
