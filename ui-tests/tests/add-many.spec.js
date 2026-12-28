// Add many: ticking popular titles or pasting a list, and adding them together.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const bar = (ui) => ui.page.locator('#add-bar');
const box = (ui, title) => ui.page.getByRole('checkbox', { name: title, exact: true });
const section = (ui, title) => ui.page.locator('section').filter({ has: ui.page.getByRole('heading', { name: title, exact: true }) });

async function openAddMany(ui) {
  await ui.open();
  await ui.act('openSearch').click();
  await ui.act('openAddMany').click();
  await expect(box(ui, 'Lantern Keepers')).toBeVisible();
}

async function paste(ui, text) {
  await ui.act('setAddTab', 'paste').click();
  await ui.page.locator('#in-addText').fill(text);
  await ui.act('addFind').click();
  await expect(ui.page.getByText('looked up.')).toBeVisible();
}

test('ticks titles from the popular ones and a search, and adds them in one go', async ({ ui, page, anilist }) => {
  await openAddMany(ui);
  // What's in the library can't be ticked.
  await expect(box(ui, 'Harbor of Glass')).toHaveCount(0);
  await expect(bar(ui)).toContainText('Tick titles to add');
  await box(ui, 'Lantern Keepers').click();
  await box(ui, 'Tin Whale').click();
  await box(ui, 'Tin Whale').click();
  await expect(box(ui, 'Tin Whale')).not.toBeChecked();
  await page.locator('#in-addQuery').fill('movie');
  await box(ui, 'Lantern Keepers: The Movie').click();
  await expect(bar(ui)).toContainText('2 ticked');
  await ui.act('addOnly').click();
  await expect(page.getByRole('checkbox')).toHaveCount(2);

  expect(anilist.saved).toEqual([]);
  // The list's own tab says how the sending goes. It hears of it only once it's open.
  let open;
  const opened = new Promise((ok) => { open = ok; });
  await page.route('**/sync/unsent', async (route) => { await opened; await route.continue(); });
  await ui.act('addAll').click();
  await expect(page.getByText('Added 2 anime as Completed')).toBeVisible();
  await ui.act('nav', 'anime').last().click();
  open();
  await expect(page.locator('#bulk-line')).toContainText('All 2 done.');
  await ui.unfold('anime:completed');
  await expect(ui.row('Lantern Keepers')).toContainText('12 / 12 eps');
  expect(anilist.saved.map((s) => [s.mediaId, s.status, s.progress])).toEqual([[1021, 'COMPLETED', 12], [1022, 'COMPLETED', 1]]);
  expect(anilist.entry(1021).completedAt.year).toBe(null);
  await ui.reload();
  await expect(ui.row('Lantern Keepers')).toHaveCount(1);
});

test('a pasted list is matched, shown and added, and only what is certain is ticked', async ({ ui, page, anilist }) => {
  await openAddMany(ui);
  await paste(ui, '1. Tin Whale\n- lantern\n\n* harbor of glass\nTIN WHALE\nNo Such Show');
  await expect(section(ui, 'Found (1)')).toContainText('Tin Whale');
  await expect(section(ui, 'Check these first (1)')).toContainText('you wrote “lantern”');
  await expect(section(ui, 'Already in your library (1)')).toContainText('Harbor of Glass');
  await expect(section(ui, 'Not found (1)')).toContainText('No Such Show');
  await expect(bar(ui)).toContainText('1 ticked');
  await expect(box(ui, 'Lantern Keepers')).not.toBeChecked();

  // It was the movie.
  await ui.act('addOthers').first().click();
  await ui.act('addSwap').filter({ hasText: 'The Movie' }).click();
  await expect(box(ui, 'Lantern Keepers: The Movie')).toBeChecked();
  await expect(section(ui, 'Found (2)')).toBeVisible();

  await ui.act('addAs', 'planning').click();
  await ui.act('addAll').click();
  await expect(page.getByText('Added 2 anime as Planning')).toBeVisible();
  await expect(ui.act('addRate')).toHaveCount(0);
  await expect.poll(() => anilist.saved.map((s) => [s.mediaId, s.status, s.progress]).sort()).toEqual([[1022, 'PLANNING', 0], [1023, 'PLANNING', 0]]);
});

test('a list that AniList only half answers keeps its matches, for you to tick', async ({ ui, page, anilist }) => {
  await openAddMany(ui);
  anilist.refuses = /relations \{ nodes/;
  await paste(ui, 'Tin Whale\nLantern Keepers');
  await expect(section(ui, 'Check these first (2)')).toContainText('Tin Whale');
  await expect(page.getByText("weren't checked for remakes")).toBeVisible();
  await expect(bar(ui)).toContainText('Tick titles to add');
  expect(anilist.requests.filter((r) => r.includes('SEARCH_MATCH'))).toEqual([]);
  await ui.act('addTickAll').click();
  await expect(bar(ui)).toContainText('2 ticked');
});

test('correcting one name leaves what the others ask for ticked', async ({ ui }) => {
  await openAddMany(ui);
  // Numbered without a space, and with a spreadsheet's other columns.
  await paste(ui, '1.lantern\n2\tLantern Keepers\t12\tTV');
  await expect(section(ui, 'Found (1)')).toContainText('you wrote “Lantern Keepers”');
  await ui.act('addOthers').first().click();
  await ui.act('addSwap').filter({ hasText: 'The Movie' }).click();
  await expect(bar(ui)).toContainText('2 ticked');
  await expect(box(ui, 'Lantern Keepers')).toBeChecked();
  await expect(box(ui, 'Lantern Keepers: The Movie')).toBeChecked();
});

test('a title ticked while others are being added stays ticked', async ({ ui, page }) => {
  await openAddMany(ui);
  await box(ui, 'Tin Whale').click();
  let go;
  const held = new Promise((ok) => { go = ok; });
  await page.route('**/library/add', async (route) => { await held; await route.continue(); });
  await ui.act('addAll').click();
  await box(ui, 'Lantern Keepers').click();
  go();
  await expect(page.getByText('Added 1 anime as Completed')).toBeVisible();
  await ui.act('addAgain').click();
  await expect(bar(ui)).toContainText('1 ticked');
  await expect(box(ui, 'Lantern Keepers')).toBeChecked();
});

test('a name that was not found can be searched for by hand', async ({ ui, page }) => {
  await openAddMany(ui);
  await paste(ui, 'No Such Show');
  await ui.act('addByHand').click();
  await expect(page.locator('#in-addQuery')).toHaveValue('No Such Show');
  await expect(page.getByText('No anime match “No Such Show”.')).toBeVisible();
});

test('a name with a wrong word is offered, unticked, for you to check', async ({ ui }) => {
  await openAddMany(ui);
  await paste(ui, 'Whale of Tin\nLantren Keepers');
  await expect(section(ui, 'Check these first (2)')).toContainText('you wrote “Whale of Tin”');
  await expect(box(ui, 'Tin Whale')).not.toBeChecked();
  await expect(box(ui, 'Lantern Keepers')).not.toBeChecked();
  await box(ui, 'Tin Whale').click();
  await expect(bar(ui)).toContainText('1 ticked');
});

test('the search box offers the closest titles, and says so', async ({ ui, page, anilist }) => {
  await openAddMany(ui);
  await page.locator('#in-addQuery').fill('Whale of Tin');
  await expect(page.locator('.near-note')).toContainText('Nothing matches “Whale of Tin” exactly');
  await expect(box(ui, 'Tin Whale')).not.toBeChecked();
  await expect(bar(ui)).toContainText('Tick titles to add');
  await box(ui, 'Tin Whale').click();
  await expect(bar(ui)).toContainText('1 ticked');
  // Typing on, only what it ends with is looked up, and a real match has no note.
  anilist.requests.length = 0;
  await page.locator('#in-addQuery').fill('');
  await page.locator('#in-addQuery').pressSequentially('zzz whale of lantern', { delay: 60 });
  await page.locator('#in-addQuery').fill('tin whale');
  await expect(box(ui, 'Tin Whale')).toBeChecked();
  await expect(page.locator('.near-note')).toHaveCount(0);
  expect(anilist.requests.filter((r) => r.includes('SEARCH_MATCH')).length).toBe(1);
});

test('a search goes on while you search the other type', async ({ ui, page }) => {
  await openAddMany(ui);
  await page.locator('#in-addQuery').fill('Whale of Tin');
  // Its first search is over, and the closest titles aren't there yet.
  await page.waitForResponse((r) => r.url().includes('/search?'));
  await ui.act('setAddType', 'manga').click();
  await page.locator('#in-addQuery').fill('undertow');
  await expect(box(ui, 'Undertow')).toBeVisible();
  await ui.act('setAddType', 'anime').click();
  await expect(page.locator('.near-note')).toContainText('Whale of Tin');
  await expect(box(ui, 'Tin Whale')).toBeVisible();
  // The same before the first one is even sent.
  await page.locator('#in-addQuery').fill('lantern');
  await ui.act('setAddType', 'manga').click();
  await page.locator('#in-addQuery').fill('under');
  await ui.act('setAddType', 'anime').click();
  await expect(box(ui, 'Lantern Keepers')).toBeVisible();
});

test("says so when the closest titles can't be looked up", async ({ ui, page }) => {
  ui.expectError(/failed|50\d/);
  await openAddMany(ui);
  await page.route('**/search/near?*', (route) => route.fulfill({ status: 502, json: { detail: 'AniList is down' } }));
  await page.locator('#in-addQuery').fill('Whale of Tin');
  await expect(page.getByText("Couldn't reach AniList. Try again shortly.")).toBeVisible();
});

test('goes on to rate what was added', async ({ ui, page }) => {
  await openAddMany(ui);
  await box(ui, 'Lantern Keepers').click();
  await box(ui, 'Tin Whale').click();
  await ui.act('addAll').click();
  await ui.act('addRate').click();
  await expect(page.locator('#rs-track-input')).toBeVisible();
  await expect(page.locator('#main-scroll')).toContainText('Lantern Keepers');
});

test('says so when AniList is down, and keeps what was ticked', async ({ ui, page, anilist }) => {
  ui.expectError(/failed|50\d/);
  await openAddMany(ui);
  await box(ui, 'Tin Whale').click();
  anilist.down = true;
  await ui.act('addAll').click();
  await expect(bar(ui)).toContainText('nothing was added');
  await paste(ui, 'Moon Garden');
  await expect(section(ui, "Couldn't be looked up (1)")).toContainText('Moon Garden');
  anilist.down = false;
  await ui.act('addRetry').click();
  await expect(section(ui, 'Not found (1)')).toBeVisible();
  await ui.act('addAll').click();
  await expect(page.getByText('Added 1 anime as Completed')).toBeVisible();
});

test('anime and manga keep their own ticks', async ({ ui, anilist }) => {
  await openAddMany(ui);
  await box(ui, 'Tin Whale').click();
  await ui.act('setAddType', 'manga').click();
  await box(ui, 'Undertow').click();
  await expect(ui.act('addAs', 'reading')).toBeVisible();
  await ui.act('addAll').click();
  await expect.poll(() => anilist.saved.map((s) => [s.mediaId, s.progress])).toEqual([[2008, 40]]);
  await ui.act('setAddType', 'anime').click();
  await expect(bar(ui)).toContainText('1 ticked');
});

for (const theme of ['midnight', 'daylight', 'manga']) {
  test(`every part can be read and reached in ${theme}`, async ({ ui, page }) => {
    await page.addInitScript((t) => localStorage.setItem('mar_theme', t), theme);
    await openAddMany(ui);
    await box(ui, 'Tin Whale').click();
    const looks = async (where) => {
      for (const [width, height] of [[1180, 760], [900, 600]]) {
        await page.setViewportSize({ width, height });
        await isSound(ui);
        await isReadable(ui, where);
      }
    };
    await looks('ticking titles');
    await ui.act('setAddTab', 'paste').click();
    await looks('pasting');
    await paste(ui, 'Lantern Keepers\nlantern\nharbor of glass\nNo Such Show');
    await ui.act('addOthers').first().click();
    await looks('the matches');
    await ui.act('addAll').click();
    await looks('when done');
  });
}
