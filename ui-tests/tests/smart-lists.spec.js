// Smart lists (PRD 4.55): lists that fill themselves by rules.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const rows = (page) => page.locator('#main-scroll [data-act="openDetail"]').evaluateAll((els) => els.map((el) => el.querySelector('div[style*="font-weight:600"]').textContent));
const bar = (page) => page.locator('#smart-bar');

async function openLists(ui, mt = 'anime') {
  await ui.nav(mt);
  await ui.act('openSmart', mt).click();
  await expect(ui.page.getByRole('heading', { name: `Smart ${mt} lists` })).toBeVisible();
  await ui.settle();
}

/** Saves the "Unrated, under 13 episodes" idea and stays on it. */
async function saveIdea(ui) {
  await openLists(ui);
  await ui.act('smartIdea', '0').click();
  await ui.act('smartSave').click();
  await expect(ui.page.getByRole('heading', { name: 'Unrated, under 13 episodes' })).toBeVisible();
  await ui.settle();
}

test('"Unrated, under 13 episodes" fills itself, and follows the library', async ({ ui, page, anilist }) => {
  await ui.open();
  await saveIdea(ui);
  const all = ['Dust Mote Opera', 'Nine Lives of Mio', 'Paper Comets', 'Quiet Signal', 'Rooftop Astronomers', 'The Umbrella Court', 'Winter Cartographers'];
  expect(await rows(page)).toEqual(all);
  await expect(page.locator('#main-scroll')).toContainText('Unrated, up to 12 episodes · 7 anime');
  await isSound(ui);
  expect(anilist.saved).toEqual([]);

  // Rating one from here takes it off the list and leads back to it.
  await expect(ui.act('smartRate')).toHaveText('Rate 3 unrated');
  await ui.act('smartRate').click();
  for (let i = 0; i < 5; i++) await ui.score(8);
  await ui.act('queueSkip').click();
  await ui.act('queueSkip').click();
  await page.getByText('Back to the list').click();
  await ui.settle();
  expect((await rows(page)).length).toBe(6);

  // A title opened from it leads back to it too.
  await page.getByText('Dust Mote Opera', { exact: true }).click();
  await ui.act('backView').click();
  await expect(page.getByRole('heading', { name: 'Unrated, under 13 episodes' })).toBeVisible();

  await ui.reload();
  await openLists(ui);
  await expect(ui.act('openSmartList')).toContainText('6 anime');
  // The idea is taken.
  await expect(page.getByText('Unrated, under 13 episodes', { exact: true })).toHaveCount(1);
});

test('each rule narrows it, with the titles changing as you go', async ({ ui, page }) => {
  await ui.open();
  await openLists(ui);
  await ui.act('smartNew').click();
  await expect(bar(page)).toContainText('Pick at least one rule');
  await expect(ui.act('smartSave')).toHaveCount(0);

  await ui.act('smartToggle', 'statuses:completed').click();
  await expect(bar(page)).toContainText('8 anime match');
  await ui.act('smartGenre', 'Fantasy').click();
  await expect(bar(page)).toContainText('Completed, Fantasy');
  expect(await rows(page)).toEqual(['Clockwork Orchard', 'Ink and Ember', 'Salt and Thunder']);
  await ui.act('smartGenre', 'Drama').click();
  await ui.act('smartGenre', 'Drama').click();
  await expect(bar(page)).toContainText('Completed, Fantasy, no Drama');
  expect(await rows(page)).toEqual(['Ink and Ember', 'Salt and Thunder']);
  await ui.act('smartGenre', 'Drama').click();
  await ui.act('smartGenre', 'Fantasy').click();
  await ui.act('smartGenre', 'Fantasy').click();
  await expect(bar(page)).toContainText('8 anime match');

  // Typing keeps the focus while the page changes around it.
  await page.locator('#in-smart-year_min').click();
  await page.keyboard.type('2016');
  await expect(page.locator('#in-smart-year_min')).toBeFocused();
  await expect(page.locator('#in-smart-year_min')).toHaveValue('2016');
  await expect(bar(page)).toContainText('Completed, 2016 or later');
  await page.locator('#in-smart-year_max').fill('2018');
  await expect(bar(page)).toContainText('from 2016 to 2018');
  await page.locator('#in-smart-score_min').fill('8');
  await page.locator('#in-smart-average_max').fill('8');
  expect(await rows(page)).toEqual(['Salt and Thunder']);
  // Unrated titles have no score, so its bounds go.
  await ui.act('smartRated', 'no').click();
  await expect(page.locator('#in-smart-score_min')).toHaveCount(0);
  await ui.act('smartRated', 'any').click();
  await expect(page.locator('#in-smart-score_min')).toHaveValue('');
  await page.locator('#in-smart-average_max').fill('');
  await ui.act('smartToggle', 'formats:MOVIE').click();
  expect(await rows(page)).toEqual(['Last Train to Hoshimi']);
  await ui.act('smartToggle', 'formats:MOVIE').click();
  await ui.act('smartSort', 'score').click();
  expect(await rows(page)).toEqual(['Last Train to Hoshimi', 'Salt and Thunder', 'Clockwork Orchard']);

  await page.locator('#in-smartTag').fill('ensem');
  await ui.act('smartTag', 'Ensemble Cast').click();
  await expect(page.locator('#in-smartTag')).toHaveValue('');
  await expect(bar(page)).toContainText('Ensemble Cast');
  await isSound(ui);
  // Enter in a field saves. Without a name, the rules are its name.
  await page.locator('#in-smart-year_max').press('Enter');
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('Completed, Ensemble Cast, from 2016 to 2018');
  expect(await rows(page)).toEqual(['Last Train to Hoshimi', 'Salt and Thunder', 'Clockwork Orchard']);
});

test('a list is renamed, changed, left alone and deleted', async ({ ui, page }) => {
  await ui.open();
  await saveIdea(ui);
  await ui.act('smartEdit').click();
  await page.locator('#in-smartName').fill('Something <b>short</b>');
  await ui.act('smartToggle', 'statuses:planning').click();
  // Half-way through, a look at another tab doesn't lose it.
  await ui.nav('manga');
  await ui.nav('anime');
  await ui.act('openSmart', 'anime').click();
  await expect(page.locator('#in-smartName')).toHaveValue('Something <b>short</b>');
  await ui.act('smartSave').click();
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('Something <b>short</b>');
  expect((await rows(page)).length).toBe(4);

  await ui.act('smartEdit').click();
  await ui.act('smartToggle', 'statuses:planning').click();
  await ui.act('smartCancel').click();
  expect((await rows(page)).length).toBe(4);

  await ui.act('smartDelete').click();
  await ui.act('smartKeep').click();
  await ui.act('smartDelete').click();
  await ui.act('smartDelete').click();
  await expect(page.locator('#main-scroll')).toContainText('No lists yet.');
  await ui.act('smartBack').click();
  await expect(ui.row('Paper Comets')).toBeVisible();
});

test('manga has its own lists, counted in chapters', async ({ ui, page }) => {
  await ui.open();
  await saveIdea(ui);
  await openLists(ui, 'manga');
  await expect(page.locator('#main-scroll')).toContainText('No lists yet.');
  await ui.act('smartNew').click();
  await page.locator('#in-smart-length_min').fill('41');
  await expect(bar(page)).toContainText('41 or more chapters');
  expect(await rows(page)).toEqual(['The Long Corridor']);
  await expect(ui.act('smartToggle', 'statuses:reading')).toBeVisible();
  await ui.act('smartSave').click();
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('41 or more chapters');

  // Home and the palette have both, apart.
  await ui.nav('home');
  const home = page.locator('[data-home="lists"]');
  await expect(home).toContainText('Unrated, under 13 episodes');
  await isSound(ui);
  await home.getByText('41 or more chapters').click();
  expect(await rows(page)).toEqual(['The Long Corridor']);
  await ui.act('smartBack').click();
  await expect(page.getByRole('heading', { name: 'Home', exact: true })).toBeVisible();
  await page.keyboard.press('Control+k');
  await page.locator('#in-palette').fill('under 13');
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('Unrated, under 13 episodes');
});

test('+1 works in a list, and a title that no longer fits leaves it', async ({ ui, page, anilist }) => {
  await ui.open();
  await openLists(ui);
  await ui.act('smartNew').click();
  await ui.act('smartToggle', 'statuses:watching').click();
  await ui.act('smartSave').click();
  await expect(ui.act('smartEdit')).toBeVisible();
  await ui.settle();
  expect(await rows(page)).toEqual(['Nine Lives of Mio', 'Paper Comets']);
  await ui.act('incProgress').first().click();
  await expect.poll(() => rows(page)).toEqual(['Paper Comets']);
  await expect.poll(() => anilist.saved.length).toBeGreaterThan(0);
});

test('a save that fails says so and keeps the rules', async ({ ui, page }) => {
  ui.expectError(/smart list|500/);
  await ui.open();
  await openLists(ui);
  await ui.act('smartIdea', '0').click();
  await page.route('**/smart-lists', (r) => r.fulfill({ status: 500, contentType: 'application/json', body: '{"detail":"the disk is full"}' }));
  await ui.act('smartSave').click();
  await expect(page.getByRole('alert')).toHaveText("Couldn't save the list: the disk is full");
  await page.unroute('**/smart-lists');
  await ui.act('smartSave').click();
  await expect(ui.act('smartEdit')).toBeVisible();
});

test('lists that did not load can be asked for again', async ({ ui, page }) => {
  ui.expectError(/smart lists|500/);
  await page.route('**/smart-lists', (r) => r.fulfill({ status: 500, contentType: 'application/json', body: '{}' }));
  await ui.open();
  await openLists(ui);
  await expect(page.locator('#main-scroll')).toContainText("Couldn't load your lists.");
  await page.unroute('**/smart-lists');
  await ui.act('smartRetry').click();
  await expect(page.locator('#main-scroll')).toContainText('No lists yet.');
});

test('every page of it fits the smallest window and is readable in each theme', async ({ ui, page }) => {
  await page.setViewportSize({ width: 900, height: 700 });
  await ui.open();
  await ui.nav('anime');
  await isSound(ui);
  await saveIdea(ui);
  const themes = await page.evaluate(() => {
    /* global allThemes */
    return allThemes().map(([id]) => id);
  });
  const looks = async (where) => {
    await isSound(ui);
    for (const theme of themes) {
      await page.evaluate((id) => H.setTheme({ dataset: { arg: id } }), theme);
      await isReadable(ui, `${where} in ${theme}`);
    }
  };
  await looks('a list');
  await ui.act('smartEdit').click();
  await ui.act('smartGenre', 'Drama').click();
  await ui.act('smartGenre', 'Horror').or(ui.act('smartGenre', 'Mystery')).first().dblclick();
  await looks('the editor');
  await ui.act('smartCancel').click();
  await ui.act('smartBack').click();
  await looks('all lists');
});

test('a range typed backwards is not saved', async ({ ui, page }) => {
  await ui.open();
  await openLists(ui);
  await ui.act('smartNew').click();
  await page.locator('#in-smart-length_min').fill('20');
  await page.locator('#in-smart-length_max').fill('10');
  await expect(bar(page)).toContainText('Episodes: the first number is higher than the second');
  await page.locator('#in-smart-length_max').press('Enter');
  await expect(ui.act('smartSave')).toHaveCount(0);
  await expect(bar(page)).toBeVisible();
  await page.locator('#in-smart-length_max').fill('20');
  await expect(ui.act('smartSave')).toBeVisible();
});

test('deleting a list that is gone already just leaves it', async ({ ui, page, app }) => {
  ui.expectError(/404/);
  await ui.open();
  await saveIdea(ui);
  const { lists } = await (await fetch(`${app.url}/smart-lists`)).json();
  await fetch(`${app.url}/smart-lists/${lists[0].id}`, { method: 'DELETE' });
  await ui.act('smartDelete').click();
  await ui.act('smartDelete').click();
  await expect(page.locator('#main-scroll')).toContainText('No lists yet.');
});

test('after a restore without the open manga list, Back leads to the manga lists', async ({ ui, page, app }) => {
  await ui.open();
  const { backups } = await (await fetch(`${app.url}/backups`, { method: 'POST' })).json();
  const { name } = backups.find((b) => b.kind === 'manual');
  await openLists(ui, 'manga');
  await ui.act('smartNew').click();
  await page.locator('#in-smart-length_min').fill('41');
  await ui.act('smartSave').click();
  await ui.act('openDetail').first().click();
  await ui.settle();
  await page.evaluate((arg) => {
    H.openBackups();
    H.askRestore({ dataset: { arg } });
    return H.confirmRestore();
  }, name);
  await ui.settle();
  await page.evaluate(() => H.closeBackups());
  await ui.act('backView').click();
  await expect(page.getByRole('heading', { level: 1 })).toHaveText('Smart manga lists');
  await expect(page.locator('#main-scroll')).toContainText('No lists yet.');
});
