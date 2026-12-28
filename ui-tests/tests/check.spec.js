// Changes made on AniList while the app is open, as a browser extension that
// logs episodes makes them: they show up without a Pull (FR-335, FR-336).

const { test, expect } = require('../lib/test');

/* global _checkedAt:writable, checkLists */
// Coming back to the app, long enough after the last look for another one.
const comeBack = async (ui, page) => {
  await page.evaluate(() => { _checkedAt = 1; window.dispatchEvent(new Event('focus')); });
  await ui.settle();
};
const checks = (anilist) => anilist.requests.filter((r) => r.includes('"perPage":25,')).length;
const FINISHED = { status: 'COMPLETED', progress: 12 };

test('an episode logged elsewhere shows up when you come back to the app', async ({ ui, page, anilist }) => {
  await ui.open();
  anilist.edit(1010, { progress: 5 });
  anilist.edit(1012, { status: 'CURRENT', progress: 2 });
  await comeBack(ui, page);
  await expect(ui.row('Paper Comets')).toContainText('5 / 12 eps');
  await expect(ui.row('Winter Cartographers')).toContainText('2 / 12 eps');
  await expect(page.locator('#finished-bar')).toBeEmpty();
  expect(anilist.saved).toEqual([]);
});

test('it also shows up on its own within five minutes, for one request a look', async ({ ui, page, anilist }) => {
  await page.clock.install();
  await ui.open();
  await page.clock.runFor(4 * 60_000);
  expect(checks(anilist)).toBe(0);
  anilist.edit(1010, { progress: 5 });
  await page.clock.runFor(70_000);
  await expect(ui.row('Paper Comets')).toContainText('5 / 12 eps');
  expect(checks(anilist)).toBe(1);
  await page.clock.runFor(5 * 60_000);
  await expect.poll(() => checks(anilist)).toBe(2);
});

test('going back and forth asks once, a little later', async ({ ui, page, anilist }) => {
  await page.clock.install();
  await ui.open();
  await page.evaluate(() => { for (let i = 0; i < 5; i++) window.dispatchEvent(new Event('focus')); });
  await page.clock.runFor(1000);
  expect(checks(anilist)).toBe(0);
  await page.clock.runFor(30_000);
  await expect.poll(() => checks(anilist)).toBe(1);
});

test('opening the mini-player checks while this window is in the tray', async ({ ui, page, anilist }) => {
  await ui.open();
  await page.evaluate(() => {
    /* global cameBack */
    Object.defineProperty(document, 'hidden', { value: true });
    _checkedAt = 1;
    document.dispatchEvent(new Event('visibilitychange')); // going there is no reason
  });
  await ui.settle();
  expect(checks(anilist)).toBe(0);
  await page.evaluate(() => { cameBack(); });
  await expect.poll(() => checks(anilist)).toBe(1);
});

test('a show finished elsewhere asks to be rated, also after a restart', async ({ ui, page, anilist }) => {
  const bar = page.locator('#finished-bar');
  await ui.open();
  anilist.edit(1010, FINISHED);
  await comeBack(ui, page);
  await expect(bar).toContainText('Finished');
  await expect(bar).toContainText('Paper Comets');
  await ui.reload();
  await expect(bar).toContainText('Paper Comets');
  await ui.act('rateFinished').click();
  await expect(bar).toBeEmpty();
  for (const value of [8, 8, 8, 8, 8]) await ui.score(value);
  await expect(ui.act('editCurrent')).toHaveText('Your score 8.0');
  await expect(bar).toBeEmpty();
  await expect.poll(() => anilist.entry(1010)).toMatchObject({ status: 'COMPLETED', score: 8 });
});

test('several finished shows are rated one after another, or the bar is hidden for good', async ({ ui, page, anilist }) => {
  const bar = page.locator('#finished-bar');
  await ui.open();
  for (const id of [1010, 1011]) anilist.edit(id, FINISHED);
  await comeBack(ui, page);
  await expect(bar).toContainText('2 titles');
  await ui.act('rateFinished').click();
  await expect(page.locator('#main-scroll')).toContainText('1 of 2');
  await ui.reload();
  await ui.act('hideFinished').click();
  await expect(bar).toBeEmpty();
  await ui.reload();
  await expect(bar).toBeEmpty();
});

test('a rewatch finished elsewhere asks for a re-rate', async ({ ui, page, anilist }) => {
  await ui.open();
  anilist.edit(1003, { status: 'REPEATING', progress: 3 });
  await comeBack(ui, page);
  await expect(ui.row('Clockwork Orchard')).toContainText('3 / 12 eps');
  anilist.edit(1003, { ...FINISHED, repeat: 1 });
  await comeBack(ui, page);
  const bar = page.locator('#finished-bar');
  await expect(bar).toContainText('Clockwork Orchard');
  await expect(ui.act('rateFinished')).toHaveText('Re-rate');
  await ui.act('rateFinished').click();
  await expect(page.locator('#rs-score-track')).toHaveText('7.5');
});

test('what you are typing and what is open stay through a check', async ({ ui, page, anilist }) => {
  await ui.open();
  await page.locator('#in-libSearch').fill('paper');
  await page.locator('#in-libSearch').press('ArrowLeft');
  anilist.edit(1010, { progress: 5 });
  await comeBack(ui, page);
  await expect(ui.row('Paper Comets')).toContainText('5 / 12 eps');
  await page.keyboard.type('X');
  await expect(page.locator('#in-libSearch')).toHaveValue('papeXr');
  await page.locator('#in-libSearch').fill('');

  // A rating half done keeps your scores, and takes AniList's for the rest.
  await ui.openTitle('Clockwork Orchard');
  await ui.act('editCurrent').click();
  await ui.score(3);
  anilist.edit(1003, { advanced: [9, 9, 9, 9, 9], score: 9 });
  await comeBack(ui, page);
  await expect(page.locator('#rs-score-track')).toHaveText('9.0');
  for (let i = 0; i < 4; i++) await ui.act('nextStep').click();
  await expect.poll(() => anilist.entry(1003).advanced).toEqual([3, 9, 9, 9, 9]);
});

test('a +1 made while a check is out is kept, and is no conflict', async ({ ui, page, anilist }) => {
  await ui.open();
  let answer;
  const held = new Promise((ok) => { answer = ok; });
  // The check has read AniList and the title; the page gets it only later.
  let reads = 0;
  await page.route(/\/media\/\d+$/, async (route) => {
    if (reads++) return route.continue();
    const old = await route.fetch();
    await held;
    await route.fulfill({ response: old });
  });
  anilist.edit(1010, { progress: 5 });
  await page.evaluate(() => { checkLists(); });
  await expect.poll(() => reads).toBe(1);
  const id = await page.evaluate(() => {
    /* global library, H, state, api, byId, applyProgress, backgroundSync */
    const it = library.find((x) => x.anilist_id === 1010);
    applyProgress(it, 6);
    backgroundSync(it.id, () => api.putProgress(it.id, 6));
    return it.id;
  });
  await expect.poll(() => anilist.entry(1010).progress).toBe(6);
  answer();
  await ui.settle();
  await expect.poll(() => page.evaluate((x) => byId(x).progress, id)).toBe(6);
  await expect(page.locator('#sync-warning')).toBeEmpty();
});

test('a title changed on both sides is a conflict, not taken over', async ({ ui, page, anilist }) => {
  await ui.open();
  anilist.edit(1010, { progress: 8, status: 'PAUSED' });
  await ui.act('incProgress', undefined, ui.row('Paper Comets')).click();
  const warning = page.locator('#sync-warning');
  await expect(warning).toContainText('Paper Comets also changed there');
  anilist.edit(1011, FINISHED);
  await comeBack(ui, page);
  // Both bars show, one above the other.
  await expect(warning).toContainText('Paper Comets also changed there');
  await expect(page.locator('#finished-bar')).toContainText('Nine Lives of Mio');
  const [low, high] = [await ui.place(warning), await ui.place(page.locator('#finished-bar'))];
  expect(high.y + high.height).toBeLessThanOrEqual(low.y);
  await expect(ui.row('Paper Comets')).toContainText('4 / 12 eps');
});

test('AniList being down says nothing, and the next look catches up', async ({ ui, page, anilist }) => {
  await ui.open();
  ui.expectError(/status of 502/);
  anilist.down = true;
  anilist.edit(1010, { progress: 5 });
  await comeBack(ui, page);
  await expect(ui.row('Paper Comets')).toContainText('3 / 12 eps');
  anilist.down = false;
  await comeBack(ui, page);
  await expect(ui.row('Paper Comets')).toContainText('5 / 12 eps');
});

// The library was read before the rewatch was saved, and shown after.
test('a Pull that lands while a rewatch starts keeps it on the page', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Clockwork Orchard');
  let answer, reads = 0;
  const held = new Promise((ok) => { answer = ok; });
  await page.route(/\/library$/, async (route) => {
    if (reads++) return route.continue();
    const old = await route.fetch();
    await held;
    await route.fulfill({ response: old });
  });
  await ui.act('toggleStatusEditor').click();
  await ui.act('setStatus', 'rewatching').click();
  await ui.isOpen('#modal-rewatch');
  await page.evaluate(() => { H.pull(); });
  await expect.poll(() => reads).toBe(1);
  await ui.act('rewatchConfirm').click();
  await expect.poll(() => anilist.entry(1003)).toMatchObject({ status: 'REPEATING', progress: 0 });
  answer();
  await expect.poll(() => page.evaluate(() => state.pulling)).toBe(false);
  await expect(ui.act('toggleStatusEditor')).toHaveText('Rewatching');
  await expect(ui.act('toggleProgressEditor')).toHaveText('0 / 12 eps');
});
