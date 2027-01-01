// Recent changes: what you changed, and taking it back, here and on AniList.

const { DatabaseSync } = require('node:sqlite');
const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const THEMES = ['midnight', 'twilight', 'sakura', 'lantern', 'daylight', 'manga'];

const rows = (ui) => ui.page.locator('[data-change-row]');
const line = (ui) => ui.page.locator('#bulk-line');

async function openChanges(ui) {
  await ui.nav('profile');
  await ui.act('openChanges').click();
  await expect(ui.page.getByRole('heading', { name: 'Recent changes' })).toBeVisible();
  await ui.settle();
}

async function bulkPause(ui, titles) {
  await ui.act('toggleBulk', 'anime').first().click();
  for (const title of titles) await ui.page.getByRole('checkbox', { name: title, exact: true }).click();
  await ui.act('bulkAsk', 'paused').click();
  await ui.isOpen('#modal-bulk');
  await ui.act('bulkApply').click();
  await ui.isClosed('#modal-bulk');
}

/** Changes a title from its own page. */
async function setStatus(ui, title, status) {
  await ui.openTitle(title);
  await ui.act('toggleStatusEditor').click();
  await ui.act('setStatus', status).click();
  await ui.settle();
}

test('a bulk edit is undone from its line, here and on AniList', async ({ ui, anilist }) => {
  await ui.open();
  await ui.unfold('anime:planning');
  await bulkPause(ui, ['Paper Comets', 'Winter Cartographers']);
  await expect(line(ui)).toContainText('All 2 done.');
  expect(anilist.entry(1010).status).toBe('PAUSED');

  await ui.act('undoBulk').click();
  await expect(line(ui)).toContainText('Undone. All 2 done.');
  await expect(ui.act('undoBulk')).toHaveCount(0);
  await expect(ui.act('toggleSec', 'anime:paused')).toHaveCount(0);
  await expect.poll(() => [1010, 1012].map((id) => anilist.entry(id).status)).toEqual(['CURRENT', 'PLANNING']);
  expect(anilist.entry(1010).progress).toBe(3);

  // It stays undone when everything is read from AniList again.
  await ui.reload();
  await expect(ui.act('toggleSec', 'anime:paused')).toHaveCount(0);
  await expect(ui.row('Paper Comets')).toContainText('3 / 12 eps');
});

test('undoes one title of a bulk edit, then the rest, and puts it back', async ({ ui, anilist }) => {
  await ui.open();
  await ui.unfold('anime:planning');
  await bulkPause(ui, ['Paper Comets', 'Winter Cartographers', 'Dust Mote Opera']);
  await openChanges(ui);
  const row = rows(ui).first();
  await expect(row).toContainText('3 titles set to Paused');
  await ui.act('toggleChange').click();
  await expect(row).toContainText(/Paper Comets\s*Watching → Paused/);
  await row.getByRole('button', { name: 'Undo: Paper Comets' }).click();
  await expect(row).toContainText('1 undone');
  await expect.poll(() => anilist.entry(1010).status).toBe('CURRENT');
  expect(anilist.entry(1012).status).toBe('PAUSED');

  await row.getByRole('button', { name: 'Undo: 3 titles set to Paused' }).click();
  await expect(row.getByRole('button', { name: 'Redo: 3 titles set to Paused' })).toBeVisible();
  await expect.poll(() => [1012, 1015].map((id) => anilist.entry(id).status)).toEqual(['PLANNING', 'PLANNING']);

  await row.getByRole('button', { name: 'Redo: 3 titles set to Paused' }).click();
  await expect(row.getByRole('button', { name: 'Undo: 3 titles set to Paused' })).toBeVisible();
  await isSound(ui);
  await ui.nav('anime');
  await expect(ui.act('toggleSec', 'anime:paused')).toHaveText(/Paused\s*13h 12m left\s*3/);
});

test('undoes a change to one title, and leads back to where it was opened', async ({ ui, page, anilist }) => {
  await ui.open();
  await setStatus(ui, 'Paper Comets', 'dropped');
  await expect.poll(() => anilist.entry(1010).status).toBe('DROPPED');
  await openChanges(ui);
  await expect(rows(ui)).toHaveCount(1);
  await expect(rows(ui).first()).toContainText(/Paper Comets\s*Watching → Dropped/);
  await page.getByRole('button', { name: 'Undo: Paper Comets' }).click();
  await expect(rows(ui).first()).toContainText('Undone');
  await expect.poll(() => anilist.entry(1010).status).toBe('CURRENT');

  // A title opened from here leads back here, and here to Profile.
  await rows(ui).first().getByText('Paper Comets').click();
  await expect(page.getByRole('heading', { name: 'Paper Comets', exact: true })).toBeVisible();
  await ui.act('backView').click();
  await expect(rows(ui)).toHaveCount(1);
  await ui.act('backChanges').click();
  await expect(ui.act('openChanges')).toBeVisible();
  await ui.nav('anime');
  await expect(ui.row('Paper Comets')).toBeVisible();
});

test("says why a change can't be undone yet", async ({ ui, page, anilist }) => {
  await ui.open();
  await setStatus(ui, 'Paper Comets', 'dropped');
  await ui.act('toggleStatusEditor').click();
  await ui.act('setStatus', 'paused').click();
  await expect.poll(() => anilist.entry(1010).status).toBe('PAUSED');
  await openChanges(ui);
  await expect(rows(ui)).toHaveCount(2);
  await expect(rows(ui).nth(1)).toContainText('Changed again later. Undo that first.');
  await expect(rows(ui).nth(1).getByRole('button', { name: /Undo|Redo/ })).toHaveCount(0);
  await page.getByRole('button', { name: 'Undo: Paper Comets' }).click();
  await expect(rows(ui).nth(1).getByRole('button', { name: 'Undo: Paper Comets' })).toBeVisible();
  await rows(ui).nth(1).getByRole('button', { name: 'Undo: Paper Comets' }).click();
  await expect.poll(() => anilist.entry(1010).status).toBe('CURRENT');
});

test('is found from the command palette, and says when there is nothing', async ({ ui, page }) => {
  await ui.open();
  await page.keyboard.press('Control+k');
  await page.keyboard.type('undo');
  await page.keyboard.press('Enter');
  await expect(page.locator('#main-scroll')).toContainText('Nothing yet.');
});

test('says so when an undo fails', async ({ ui, page }) => {
  await ui.open();
  await setStatus(ui, 'Paper Comets', 'dropped');
  await openChanges(ui);
  ui.expectError(/Failed to load resource|undo failed/);
  await page.route('**/edits/*/undo', (route) => route.fulfill({ status: 500, contentType: 'application/json', body: '{"detail":"no"}' }));
  await page.getByRole('button', { name: 'Undo: Paper Comets' }).click();
  await expect(page.locator('#changes-note')).toContainText("Couldn't undo this. Try again.");
  await expect(page.getByRole('button', { name: 'Undo: Paper Comets' })).toBeVisible();
});

test('shows older changes on request', async ({ ui, app }) => {
  await ui.open();
  // Straight into the log: 55 edits would use up what AniList takes in a minute.
  const db = new DatabaseSync(app.db, { timeout: 5000 });
  const { id } = db.prepare('SELECT id FROM media WHERE anilist_id = 1010').get();
  for (let n = 1; n <= 55; n++) {
    const edit = db.prepare("INSERT INTO edit (action, created_at) VALUES ('repeat', ?)").run(new Date().toISOString()).lastInsertRowid;
    db.prepare('INSERT INTO edit_title (edit_id, media_id, before, after) VALUES (?, ?, ?, ?)').run(edit, id, `{"repeat_count":${n - 1}}`, `{"repeat_count":${n}}`);
  }
  db.close();
  await openChanges(ui);
  await expect(rows(ui)).toHaveCount(50);
  await ui.act('moreChanges').click();
  await expect(rows(ui)).toHaveCount(55);
  await expect(ui.act('moreChanges')).toHaveCount(0);
});

for (const theme of THEMES) {
  test(`reads well in ${theme}`, async ({ ui, page }) => {
    await page.addInitScript((t) => localStorage.setItem('mar_theme', t), theme);
    await ui.open();
    await ui.unfold('anime:planning');
    await bulkPause(ui, ['Paper Comets', 'Winter Cartographers', 'Dust Mote Opera']);
    await expect(line(ui)).toContainText('done.');
    await setStatus(ui, 'Paper Comets', 'dropped');
    await openChanges(ui);
    await ui.act('toggleChange').click();
    await expect(page.locator('[id^="change-"]')).toContainText('Changed again later.');
    await page.getByRole('button', { name: 'Undo: Dust Mote Opera' }).click();
    await expect(rows(ui).nth(1)).toContainText('1 undone');
    await isReadable(ui, 'on Recent changes', '#main-scroll');
    await isSound(ui);
    await page.setViewportSize({ width: 900, height: 600 });
    await isSound(ui);
    if (process.env.SHOTS) {
      await page.setViewportSize({ width: 1180, height: 760 });
      await page.screenshot({ path: `${process.env.SHOTS}/${theme}.png` });
    }
  });
}
