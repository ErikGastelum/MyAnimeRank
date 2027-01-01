// Watch order (PRD 4.67): a series in the order it came out, and what's next.
// Harbor of Glass: I (1001) and II (1002) completed, III (1020) not out yet.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');
const { YEAR } = require('../lib/catalog');

const change = (anilist, id, fields) => anilist.media.set(id, { ...anilist.media.get(id), ...fields });
const next = (page) => page.locator('#watch-next');
const rows = (page) => page.locator('.order-row');

async function openOrder(ui, title, tab) {
  await ui.openTitle(title, tab);
  await ui.act('openWatchOrder').click();
  await ui.settle();
}

// A film and a recap beside the first season, and a second season nobody has started.
function longer(anilist) {
  const bare = { status: 'FINISHED', startDate: { year: 2016, month: 3, day: 1 } };
  change(anilist, 1021, { ...bare, relations: [['SEQUEL', 1024], ['SIDE_STORY', 1022], ['SUMMARY', 1023]] });
  change(anilist, 1022, { startDate: { year: 2017, month: 5, day: null }, relations: [['PARENT', 1021]] });
  change(anilist, 1023, { ...bare, format: 'SPECIAL', startDate: { year: 2017, month: 1, day: 1 } });
  change(anilist, 1024, { ...bare, startDate: { year: 2018, month: 1, day: 9 }, relations: [['PREQUEL', 1021]] });
}

test('a title page leads to its series in order, and to what is still to come', async ({ ui, page }) => {
  await ui.open();
  await openOrder(ui, 'Harbor of Glass');
  await expect(next(page)).toContainText("You're caught up. Still to come");
  await expect(next(page)).toContainText('Harbor of Glass III');
  await expect(next(page)).toContainText(String(YEAR + 1));
  await expect(rows(page)).toHaveText([/^\s*1[\s\S]*Harbor of Glass\s[\s\S]*Apr 5, 2012[\s\S]*Completed/, /^\s*2[\s\S]*Harbor of Glass II\s[\s\S]*Completed/, /^\s*3[\s\S]*Harbor of Glass III[\s\S]*Not out yet/]);
  await expect(page.locator('#main-scroll')).toContainText('AniList has no official watch order');
  await isSound(ui);
  await isReadable(ui, 'on the watch order');
  // The ranking is a tab away, and Back leads to the title.
  await ui.act('setFranchiseTab', 'ranked').click();
  await expect(page.locator('.franchise-row')).toHaveCount(3);
  await ui.act('backFranchise').click();
  await expect(page.getByRole('heading', { name: 'Harbor of Glass', exact: true })).toBeVisible();
});

test('it follows your list: next, watching, finished', async ({ ui, page, anilist }) => {
  change(anilist, 1020, { status: 'FINISHED', episodes: 12, startDate: { year: 2016, month: 1, day: 1 } });
  anilist.edit(1002, { status: 'PLANNING', progress: 0 });
  await ui.open();
  await openOrder(ui, 'Harbor of Glass');
  await expect(next(page)).toContainText('Watch next');
  await expect(next(page)).toContainText('Harbor of Glass II');
  await expect(ui.act('planOrder')).toHaveCount(0);
  await ui.act('openRelation', 1002, next(page)).click();
  await ui.act('toggleStatusEditor').click();
  await ui.act('setStatus', 'watching').click();
  await expect.poll(() => anilist.entry(1002).status).toBe('CURRENT');
  await ui.settle();
  await ui.act('backView').click();
  await expect(next(page)).toContainText("You're watching");
  await expect(next(page)).toContainText('0 / 12 eps');
});

test('at the end it says what was dropped, and never claims the whole series', async ({ ui, page, anilist }) => {
  change(anilist, 1020, { status: 'FINISHED', episodes: 12, startDate: { year: 2016, month: 1, day: 1 } });
  Object.assign(anilist.entry(1002), { status: 'DROPPED' });
  anilist.entries.set(1020, { ...anilist.entry(1001), id: 701020, mediaId: 1020 });
  await ui.open();
  await openOrder(ui, 'Harbor of Glass');
  await expect(next(page)).toContainText("You're at the end of this list");
  await expect(next(page)).toContainText("You haven't finished Harbor of Glass II.");
  await expect(next(page)).not.toContainText(/caught up|whole series/);
  await isSound(ui);
  anilist.edit(1002, { status: 'COMPLETED' });
  await ui.reload();
  await openOrder(ui, 'Harbor of Glass');
  await expect(next(page)).toContainText("You're all caught up");
  await expect(next(page)).toContainText('Nothing numbered below is left to watch next.');
});

test('still to come does not say caught up when one was dropped, and a paused one says so', async ({ ui, page, anilist }) => {
  anilist.entry(1002).status = 'DROPPED';
  change(anilist, 1020, { status: 'NOT_YET_RELEASED' });
  change(anilist, 1002, { format: 'OVA' });
  await ui.open();
  await openOrder(ui, 'Harbor of Glass');
  await expect(next(page)).toContainText('Still to come');
  await expect(next(page)).toContainText("You haven't finished Harbor of Glass II.");
  await expect(next(page)).not.toContainText('caught up');
  anilist.edit(1001, { status: 'PAUSED', progress: 5 });
  await ui.reload();
  await openOrder(ui, 'Harbor of Glass');
  await expect(next(page)).toContainText('You paused this one');
  await expect(next(page)).toContainText('5 / 12 eps');
});

test('a title outside your library has one too, and its next can be added', async ({ ui, page, anilist }) => {
  longer(anilist);
  await ui.open();
  await ui.act('openSearch').click();
  await page.locator('#in-query').fill('lantern keepers: the movie');
  await page.evaluate("H.openRelation({dataset:{arg:'1022'}})");
  await ui.settle();
  await ui.act('openWatchOrder').click();
  await ui.settle();
  // From the film: the whole series it belongs to.
  await expect(next(page)).toContainText('Start with');
  await expect(next(page)).toContainText('Lantern Keepers');
  await expect(rows(page)).toHaveText([/1[\s\S]*Lantern Keepers/, /The Movie[\s\S]*May 2017 · You came from here[\s\S]*Optional/, /2[\s\S]*Marigold Protocol/, /Tin Whale[\s\S]*Recap/]);
  await isSound(ui);
  await page.setViewportSize({ width: 900, height: 600 });
  await isSound(ui);
  await ui.act('planOrder', 1021).click();
  await expect(ui.act('planOrder')).toHaveCount(0);
  await expect(rows(page).first()).toContainText('Planning');
  await expect.poll(() => anilist.entry(1021)?.status).toBe('PLANNING');
});

test('a series AniList could not finish telling names no next', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Harbor of Glass');
  anilist.down = true;
  ui.expectError(/Failed to load resource|could not reach AniList/);
  await ui.act('openWatchOrder').click();
  await expect(page.locator('#franchise-partial')).toBeVisible({ timeout: 20_000 });
  await expect(next(page)).toHaveCount(0);
  await isSound(ui);
  anilist.down = false;
  await ui.act('retryFranchise').click();
  await expect(next(page)).toContainText('Harbor of Glass III', { timeout: 20_000 });
});

test('only a title with a series offers it, also from the command palette', async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Clockwork Orchard');
  await expect(ui.act('openWatchOrder')).toHaveCount(0);
  await ui.openTitle('Harbor of Glass II');
  await expect(ui.act('openWatchOrder')).toBeVisible();
  await page.keyboard.press('Control+k');
  await page.keyboard.type('watch order');
  await page.keyboard.press('Enter');
  await expect(rows(page)).toHaveCount(3);
  await expect(rows(page).nth(1)).toContainText('You came from here');
});

test('manga has a reading order', async ({ ui, page, anilist }) => {
  change(anilist, 2001, { relations: [['ADAPTATION', 1001], ['SEQUEL', 2008]] });
  change(anilist, 2008, { startDate: { year: 2018, month: null, day: null }, relations: [['PREQUEL', 2001]] });
  await ui.open();
  await openOrder(ui, 'Harbor of Glass', 'manga');
  await expect(page.getByRole('tab', { name: 'Reading order' })).toHaveAttribute('aria-selected', 'true');
  await expect(next(page)).toContainText('Read next');
  await expect(next(page)).toContainText('Undertow');
});
