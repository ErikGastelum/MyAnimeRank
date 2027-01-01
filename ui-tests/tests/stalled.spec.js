// Stalled shows (PRD 4.63): on Home and on the season page. In the catalog,
// Nine Lives of Mio was left at 11 of 12 over a year ago. Paper Comets, airing,
// has had episodes to catch up on for less than two weeks.

const { test, expect } = require('../lib/test');

const MIO = 1011;
const COMETS = 1010;
const home = (page) => page.locator('[data-home="stalled"]');
const row = (within, name) => within.locator('.stalled-row').filter({ hasText: name });

async function openTab(ui) {
  await ui.act('openSeason').click();
  await ui.act('setSeasonTab', 'stalled').click();
  await ui.settle();
}

test('Home lists what you dropped off, and not what just airs', async ({ ui, page }) => {
  await ui.openHome();
  await expect(row(home(page), 'Nine Lives of Mio')).toContainText(/11 of 12 watched · 1 left · no progress in 1 year/);
  await expect(home(page)).not.toContainText('Paper Comets');
  await home(page).getByText('See all').click();
  await expect(ui.act('setSeasonTab', 'stalled')).toHaveAttribute('aria-selected', 'true');
  await expect(row(page, 'Nine Lives of Mio')).toBeVisible();
  await row(page, 'Nine Lives of Mio').locator('[data-act="openDetail"]').click();
  await expect(page.getByRole('heading', { name: 'Nine Lives of Mio' })).toBeVisible();
});

test('"Still watching" leaves it out, and Undo brings it back', async ({ ui, page, anilist }) => {
  await ui.openHome();
  await ui.act('keepStalled', undefined, home(page)).click();
  await expect(row(home(page), 'Nine Lives of Mio')).toHaveCount(0);
  await expect(home(page)).toContainText('Nine Lives of Mio is left out for 3 weeks.');
  await ui.act('unkeepStalled').click();
  await expect(row(home(page), 'Nine Lives of Mio')).toBeVisible();
  await ui.act('keepStalled', undefined, home(page)).click();
  await expect(ui.act('unkeepStalled')).toBeVisible();
  await ui.reloadHome();
  await expect(page.locator('[data-home="airing"]')).toBeVisible();
  await expect(home(page)).toHaveCount(0);
  expect(anilist.saved).toEqual([]);
});

for (const [button, status, sent] of [['Pause', 'paused', 'PAUSED'], ['Drop', 'dropped', 'DROPPED']]) {
  test(`${button} moves it there and on AniList, and can be undone`, async ({ ui, page, anilist }) => {
    await ui.open();
    await openTab(ui);
    await row(page, 'Nine Lives of Mio').getByText(button, { exact: true }).click();
    await expect(row(page, 'Nine Lives of Mio')).toHaveCount(0);
    await expect(page.locator('#main-scroll')).toContainText('Nothing has stalled.');
    await expect(page.locator('#bulk-line')).toContainText(`Nine Lives of Mio is now ${status === 'paused' ? 'Paused' : 'Dropped'}.`);
    await expect.poll(() => anilist.entry(MIO).status).toBe(sent);
    expect(anilist.entry(MIO).progress).toBe(11);
    await ui.act('undoBulk').click();
    await expect(row(page, 'Nine Lives of Mio')).toBeVisible();
    await expect.poll(() => anilist.entry(MIO).status).toBe('CURRENT');
  });
}

test('a show watched lately on AniList is left out', async ({ ui, page, anilist }) => {
  anilist.edit(MIO, { progress: 10 });
  await ui.openHome();
  await expect(page.locator('[data-home="airing"]')).toContainText('Paper Comets');
  await expect(home(page)).toHaveCount(0);
});

test('an airing show stalls once the episode you stopped before is old', async ({ ui, page, anilist }) => {
  anilist.media.set(COMETS, { ...anilist.media.get(COMETS), nextAiring: { episode: 9, airingAt: Math.floor(Date.now() / 1000) + 86400 } });
  await ui.openHome();
  await expect(row(home(page), 'Paper Comets')).toContainText('5 to catch up on');
});

test('a save that fails changes nothing and says so', async ({ ui, page }) => {
  await ui.open();
  await openTab(ui);
  ui.expectError(/status of 500|changing a stalled show failed/);
  await page.route('**/library/status', (route) => route.fulfill({ status: 500, json: { detail: 'no' } }));
  const said = [];
  page.on('dialog', (d) => { said.push(d.message()); d.accept(); });
  await row(page, 'Nine Lives of Mio').getByText('Drop', { exact: true }).click();
  await expect.poll(() => said.length).toBe(1);
  await expect(row(page, 'Nine Lives of Mio')).toBeVisible();
});

test('the keyboard goes on from Undo, and back to the row', async ({ ui, page }) => {
  await ui.open();
  await openTab(ui);
  const keep = ui.act('keepStalled');
  await page.keyboard.press('Tab');
  await keep.focus();
  await page.keyboard.press('Enter');
  await expect(ui.act('unkeepStalled')).toBeFocused();
  await ui.settle();
  await expect(ui.act('unkeepStalled')).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(keep).toBeFocused();
  await ui.act('setStalled').first().focus();
  await page.keyboard.press('Enter');
  await expect(ui.act('undoBulk')).toBeFocused();
  await ui.settle();
  await expect(ui.act('undoBulk')).toBeFocused();
});
