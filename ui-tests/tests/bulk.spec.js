// Bulk edit: one status for many titles, and which of them AniList didn't take.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const THEMES = ['midnight', 'twilight', 'sakura', 'lantern', 'daylight', 'manga'];

const bar = (ui) => ui.page.locator('#bulk-bar');
const dialog = (ui) => ui.page.locator('#modal-bulk');
const line = (ui) => ui.page.locator('#bulk-line');
const tick = (ui, title) => ui.page.getByRole('checkbox', { name: title, exact: true });

/** Starts selecting on the tab that's open, with these titles ticked. */
async function select(ui, tab, titles) {
  await ui.act('toggleBulk', tab).first().click();
  for (const title of titles) {
    await tick(ui, title).click();
    await expect(tick(ui, title)).toBeChecked();
  }
}

async function apply(ui, status) {
  await ui.act('bulkAsk', status).click();
  await ui.isOpen('#modal-bulk');
  await ui.act('bulkApply').click();
  await ui.isClosed('#modal-bulk');
}

test('says what will change, then changes just that, here and on AniList', async ({ ui, anilist }) => {
  await ui.open();
  await ui.unfold('anime:planning');
  await select(ui, 'anime', ['Paper Comets', 'Winter Cartographers', 'Dust Mote Opera']);
  await expect(bar(ui)).toContainText('3 selected');
  // Unticked again.
  await tick(ui, 'Dust Mote Opera').click();
  await expect(bar(ui)).toContainText('2 selected');

  await ui.act('bulkAsk', 'paused').click();
  await ui.isOpen('#modal-bulk');
  await expect(dialog(ui)).toContainText('Set 2 titles to Paused?');
  await expect(dialog(ui)).toContainText(/Paper Comets\s*Watching\s*Winter Cartographers\s*Planning/);
  await expect(dialog(ui)).toContainText('Progress stays as it is.');
  await expect(dialog(ui)).not.toContainText('Dust Mote Opera');

  // Backing out changes nothing, and keeps the selection.
  await ui.act('bulkCancel').last().click();
  await ui.isClosed('#modal-bulk');
  await expect(tick(ui, 'Paper Comets')).toBeChecked();
  await expect(ui.act('toggleSec', 'anime:paused')).toHaveCount(0);
  expect(anilist.saved).toEqual([]);

  await apply(ui, 'paused');
  await expect(bar(ui)).toHaveCount(0);
  await ui.unfold('anime:paused');
  await expect(ui.act('toggleSec', 'anime:paused')).toHaveText(/Paused\s*8h 24m left\s*2/);
  await expect(ui.row('Paper Comets')).toContainText('3 / 12 eps');
  await expect(line(ui)).toContainText('All 2 done.');
  expect(anilist.saved.map((s) => [s.mediaId, s.status]).sort()).toEqual([[1010, 'PAUSED'], [1012, 'PAUSED']]);
  expect(anilist.entry(1010).progress).toBe(3);
  expect(anilist.entry(1015).status).toBe('PLANNING');

  // The library kept it.
  await ui.reload();
  await expect(ui.act('toggleSec', 'anime:paused')).toHaveText(/Paused\s*8h 24m left\s*2/);
});

test('selects a whole status, or what a search leaves of it', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.nav('manga');
  await ui.act('toggleBulk', 'manga').click();
  await expect(ui.act('bulkAsk')).toHaveCount(0); // nothing to change yet
  await ui.act('bulkPickAll', 'completed').click();
  await expect(bar(ui)).toContainText('3 selected');
  await expect(ui.act('toggleSec', 'manga:completed')).toHaveText(/Completed\s*3 of 3/);
  await expect(ui.act('bulkAsk', 'completed')).toHaveCount(0); // they all are
  await ui.act('bulkPickAll', 'completed').click();
  await expect(bar(ui)).toContainText('Pick titles to change');

  await page.locator('#in-libSearch').fill('kan');
  await ui.act('bulkPickAll', 'completed').click();
  await expect(bar(ui)).toContainText('1 selected');
  await page.locator('#in-libSearch').fill('corridor');
  await expect(bar(ui)).toContainText('1 selected (1 not listed now)');
  await tick(ui, 'The Long Corridor').click();
  await page.locator('#in-libSearch').fill('');
  await expect(bar(ui)).not.toContainText('not listed');

  await ui.act('bulkAsk', 'reading').click();
  await expect(dialog(ui)).toContainText('Set 1 title to Reading?');
  await expect(dialog(ui)).toContainText('1 selected title is Reading already');
  await ui.act('bulkApply').click();
  await expect(line(ui)).toContainText('All done.');
  expect(anilist.saved.map((s) => [s.mediaId, s.status])).toEqual([[2003, 'CURRENT']]);
});

test('a rewatch says whose progress goes back to 0', async ({ ui, anilist }) => {
  await ui.open();
  await ui.unfold('anime:completed');
  await ui.unfold('anime:planning');
  await select(ui, 'anime', ['Clockwork Orchard', 'Moth Parade', 'Dust Mote Opera']);
  await ui.act('bulkAsk', 'rewatching').click();
  await expect(dialog(ui)).toContainText('Progress goes back to episode 0 for 2 titles.');
  await ui.act('bulkApply').click();
  await expect(ui.row('Clockwork Orchard')).toContainText('0 / 12 eps');
  await expect(line(ui)).toContainText('All 3 done.');
  for (const id of [1003, 1005, 1015]) expect(anilist.entry(id)).toMatchObject({ status: 'REPEATING', progress: 0 });
});

test('finishing titles stamps the missing dates, and asks for no scores', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.unfold('anime:planning');
  await select(ui, 'anime', ['Paper Comets', 'The Umbrella Court']);
  await ui.act('bulkAsk', 'completed').click();
  await expect(dialog(ui)).toContainText("2 titles without a finish date get today's.");
  await ui.act('bulkApply').click();
  await expect(line(ui)).toContainText('All 2 done.');
  await ui.isClosed('#modal-rerate');
  await expect(page.getByRole('heading', { name: 'Your Anime' })).toBeVisible();
  const today = new Date().getDate();
  for (const id of [1010, 1013]) expect(anilist.entry(id)).toMatchObject({ status: 'COMPLETED', completedAt: { day: today } });
  expect(anilist.entry(1010).progress).toBe(3);
});

test('names the titles AniList did not take, and why', async ({ ui, page, anilist }) => {
  await ui.open();
  const save = anilist.save;
  anilist.save = function (args) {
    this.refuseSaves = args.mediaId === 1011 ? 'Not this one' : null;
    return save.call(this, args);
  };
  anilist.edit(1010, { progress: 8 });
  await ui.unfold('anime:planning');
  await select(ui, 'anime', ['Paper Comets', 'Nine Lives of Mio', 'Rooftop Astronomers']);
  await apply(ui, 'dropped');
  await expect(line(ui)).toContainText("1 of 3 done. 2 titles didn't change there.");
  await expect(line(ui)).toContainText(/Nine Lives of Mio\s*AniList refused it: Not this one/);
  await expect(line(ui)).toContainText(/Paper Comets\s*Also changed on AniList/);
  await expect(line(ui)).not.toContainText('Rooftop Astronomers');
  expect(anilist.entry(1010)).toMatchObject({ status: 'CURRENT', progress: 8 });
  expect(anilist.entry(1014).status).toBe('DROPPED');
  await isSound(ui);

  // Settling both takes the line away.
  await ui.act('openConflicts', undefined, line(ui)).click();
  await ui.isOpen('#modal-conflict');
  await ui.act('resolveConflict', 'local').click();
  await ui.isClosed('#modal-conflict');
  await expect(line(ui)).toContainText("2 of 3 done. 1 title didn't change there.");
  expect(anilist.entry(1010)).toMatchObject({ status: 'DROPPED', progress: 3 });
  anilist.save = save;
  anilist.refuseSaves = null;
  await ui.act('openDetail', undefined, line(ui)).click();
  await ui.act('retryRefusedPush').click();
  await expect(page.locator('#push-refused-banner')).toHaveCount(0);
  await ui.nav('anime');
  await expect(line(ui)).toBeHidden();
  expect(anilist.entry(1011).status).toBe('DROPPED');
});

test('keeps what AniList was too busy for, and says so', async ({ ui, anilist }) => {
  await ui.open();
  await ui.unfold('anime:planning');
  anilist.down = true;
  await select(ui, 'anime', ['Winter Cartographers', 'Dust Mote Opera']);
  await apply(ui, 'watching');
  await expect(ui.row('Dust Mote Opera')).toBeVisible();
  await expect(line(ui)).toContainText('0 of 2 done. The rest go out on their own');
  await ui.act('toggleBulkLine').click();
  await expect(line(ui)).toContainText(/Winter Cartographers\s*Not sent yet\s*Dust Mote Opera\s*Not sent yet/);
  expect(anilist.saved).toEqual([]);

  // A second change on top of it: each title goes out once, as it is now.
  await select(ui, 'anime', ['Dust Mote Opera', 'Paper Comets']);
  await apply(ui, 'paused');
  await expect(line(ui)).toContainText('0 of 3 done.');
  anilist.down = false;
  await ui.act('hideBulkLine').click();
  await expect(line(ui)).toBeHidden();
});

test('what was not saved says so and changes nothing', async ({ ui, page, anilist }) => {
  await ui.open();
  await page.route('**/library/status', (route) => route.fulfill({ status: 500, body: '{}' }));
  ui.expectError(/status of 500|bulk status change failed/);
  await select(ui, 'anime', ['Paper Comets']);
  await ui.act('bulkAsk', 'dropped').click();
  await ui.act('bulkApply').click();
  await expect(dialog(ui)).toContainText('nothing was changed');
  await page.unroute('**/library/status');
  await ui.act('bulkApply').click();
  await ui.isClosed('#modal-bulk');
  await expect.poll(() => anilist.entry(1010).status).toBe('DROPPED');
});

test('leaving the tab ends the selection', async ({ ui }) => {
  await ui.open();
  await select(ui, 'anime', ['Paper Comets']);
  await ui.nav('manga');
  await expect(bar(ui)).toHaveCount(0);
  await ui.nav('anime');
  await expect(bar(ui)).toHaveCount(0);
  await ui.row('Paper Comets').click();
  await expect(ui.page.getByRole('heading', { name: 'Paper Comets' })).toBeVisible();
});

test('works from the keyboard alone', async ({ ui, page, anilist }) => {
  await ui.open();
  await page.keyboard.press('Control+k');
  await page.locator('#in-palette').fill('select anime');
  await page.keyboard.press('Enter');
  await expect(bar(ui)).toBeVisible();
  await tick(ui, 'Paper Comets').focus();
  await page.keyboard.press('Space');
  await expect(tick(ui, 'Paper Comets')).toBeChecked();
  await expect(tick(ui, 'Paper Comets')).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(tick(ui, 'Nine Lives of Mio')).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(bar(ui)).toContainText('2 selected');

  // From the palette, without going back up to the bar.
  await page.keyboard.press('Control+k');
  await page.locator('#in-palette').fill('to paused');
  await expect(page.locator('#pal-list')).toContainText('Set 2 selected to Paused');
  await page.keyboard.press('Enter');
  await ui.isOpen('#modal-bulk');
  await page.keyboard.press('Escape');
  await ui.isClosed('#modal-bulk');
  await expect(bar(ui)).toContainText('2 selected');

  await ui.act('bulkAsk', 'dropped').focus();
  await page.keyboard.press('Enter');
  await ui.isOpen('#modal-bulk');
  for (let i = 0; i < 6 && !(await ui.act('bulkApply').evaluate((el) => el === document.activeElement)); i++) await page.keyboard.press('Tab');
  await page.keyboard.press('Enter');
  await ui.isClosed('#modal-bulk');
  // On from the line that follows it, not from the top of the page.
  await expect(line(ui).locator('[data-act]:focus')).toHaveCount(1);
  await expect.poll(() => [1010, 1011].map((id) => anilist.entry(id).status)).toEqual(['DROPPED', 'DROPPED']);
});

test('what happened to a change stays in view, however far down the list it was made', async ({ ui, page, anilist }) => {
  await page.setViewportSize({ width: 900, height: 600 });
  anilist.refuseSaves = 'Not this one';
  await ui.open();
  for (const status of ['planning', 'completed', 'paused', 'dropped']) {
    if (await ui.act('toggleSec', `anime:${status}`).count()) await ui.unfold(`anime:${status}`);
  }
  await ui.act('toggleBulk', 'anime').click();
  const last = page.getByRole('checkbox').last();
  await last.scrollIntoViewIfNeeded();
  await last.click();
  await ui.act('bulkAsk', 'watching').click();
  await ui.isOpen('#modal-bulk');
  await ui.act('bulkApply').click();
  await expect(line(ui)).toContainText("1 title didn't change there.");
  expect(await page.locator('#main-scroll').evaluate((el) => el.scrollTop)).toBeGreaterThan(100);
  await expect(line(ui)).toBeInViewport({ ratio: 1 });
  await isSound(ui);

  // The keyboard still sees every row it reaches, with the line and the bar both there.
  await ui.act('toggleBulk', 'anime').evaluate((el) => el.click());
  await page.keyboard.press('Tab');
  await page.getByRole('checkbox').last().focus();
  for (let n = await page.getByRole('checkbox').count(); n > 1; n--) {
    await page.keyboard.press('ArrowUp');
    const covered = await page.evaluate(() => document.getElementById('bulk-top').getBoundingClientRect().bottom - document.activeElement.getBoundingClientRect().top);
    expect(covered).toBeLessThanOrEqual(0);
  }
});

test('says so when AniList no longer accepts the sign-in', async ({ ui, page, anilist }) => {
  await ui.open();
  const root = anilist.root;
  anilist.root = () => root.call(anilist, false);
  await select(ui, 'anime', ['Paper Comets', 'Nine Lives of Mio']);
  await apply(ui, 'paused');
  await expect(line(ui)).toContainText("0 of 2 done. AniList didn't accept your sign-in. The rest go out once you log in again.");
  await expect(line(ui)).not.toContainText('on their own');
  await expect(ui.act('connect', undefined, line(ui))).toHaveText('Log in again');
  expect(anilist.saved).toEqual([]);
  await isSound(ui);
  await isReadable(ui, 'signed out');
  await page.setViewportSize({ width: 900, height: 600 });
  await isSound(ui);
});

test('a double click on a status leaves its dialog open', async ({ ui, page, anilist }) => {
  await ui.open();
  await select(ui, 'anime', ['Paper Comets']);
  await ui.act('bulkAsk', 'dropped').dblclick();
  await page.waitForTimeout(300);
  await ui.isOpen('#modal-bulk');
  await page.waitForTimeout(300);
  await page.mouse.click(5, 300);
  await ui.isClosed('#modal-bulk');
  expect(anilist.saved).toEqual([]);
});

test('a change still being saved leaves the next selection alone', async ({ ui, page, anilist }) => {
  await ui.open();
  let release;
  const held = new Promise((done) => { release = done; });
  await page.route('**/library/status', async (route) => { await held; await route.continue(); });
  await select(ui, 'anime', ['Paper Comets']);
  await ui.act('bulkAsk', 'dropped').click();
  await ui.act('bulkApply').click();
  // Its dialog is still up, so only something beside the page can leave the tab.
  await page.evaluate(() => { H.nav({ dataset: { arg: 'manga' } }); H.toggleBulk({ dataset: { arg: 'manga' } }); });
  await page.getByRole('checkbox').first().click();
  release();
  await expect.poll(() => anilist.entry(1010).status).toBe('DROPPED');
  await expect(line(ui)).toContainText('done');
  await expect(bar(ui)).toContainText('1 selected');
});

for (const theme of THEMES) {
  test(`looks right in ${theme}`, async ({ ui, page, anilist }) => {
    await page.addInitScript((t) => localStorage.setItem('mar_theme', t), theme);
    await ui.open();
    anilist.edit(1010, { progress: 8 });
    await select(ui, 'anime', ['Paper Comets']);
    await ui.act('bulkPickAll', 'planning').click();
    await isSound(ui);
    await isReadable(ui, 'while selecting');
    await ui.act('bulkAsk', 'watching').click();
    await ui.isOpen('#modal-bulk');
    await isSound(ui);
    await isReadable(ui, 'in the dialog');
    await ui.act('bulkCancel').last().click();
    await page.setViewportSize({ width: 900, height: 600 });
    await isSound(ui);
    await apply(ui, 'paused');
    await expect(line(ui)).toContainText("4 of 5 done. 1 title didn't change there.");
    await isSound(ui);
    await isReadable(ui, 'with a title AniList did not take');
  });
}
