// The cleanup page (PRD 4.54): titles with no score, a missing date or missing progress.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const NONE = { year: null, month: null, day: null };
const date = (year, month, day) => ({ year, month, day });
const row = (page, title) => page.locator('[data-clean]').filter({ has: page.getByText(title, { exact: true }) });
const tab = (page, name) => page.getByRole('tab', { name });
const listed = (page) => page.locator('[data-clean] [title]:not([data-act])').evaluateAll((all) => all.map((el) => el.title).filter((t) => t && !/^(Set|Rate) /.test(t)));

async function openCleanup(ui, mt = 'anime') {
  if (mt !== 'anime') await ui.nav(mt);
  await ui.act('toggleLibMenu', 'Rank').click();
  await ui.act('openCleanup').click();
  await expect(ui.page.getByRole('heading', { name: `Clean up your ${mt}` })).toBeVisible();
  await ui.settle();
}

test.beforeEach(async ({ anilist }) => {
  // Finished at 9 of 12, dropped at nothing, and dates in every state.
  anilist.entry(1003).progress = 9;
  anilist.entry(1007).progress = 0;
  Object.assign(anilist.entry(1004), { startedAt: NONE, completedAt: NONE });
  Object.assign(anilist.entry(1005), { startedAt: NONE, completedAt: NONE });
  Object.assign(anilist.entry(1006), { startedAt: date(2024, 2, 3), completedAt: NONE });
  Object.assign(anilist.entry(1002), { startedAt: date(2019, null, null), completedAt: date(2019, null, null) });
});

test('lists what is missing, and changes nothing by itself', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.act('toggleLibMenu', 'Rank').click();
  await expect(ui.act('openCleanup')).toContainText('without a score, 2 with progress missing, 3 without dates');
  await ui.act('openCleanup').click();
  // Planning titles are missing nothing.
  await expect(row(page, 'Quiet Signal')).toContainText('Completed · 12 / 12 eps');
  await expect(row(page, 'Dust Mote Opera')).toHaveCount(0);
  await expect(row(page, 'Moth Parade')).toHaveCount(0);

  await tab(page, 'Progress').click();
  expect((await listed(page)).sort()).toEqual(['Clockwork Orchard', 'Two Left Shoes']);
  await tab(page, 'Dates').click();
  // A year alone is a date AniList keeps, so Harbor of Glass II is left alone.
  expect((await listed(page)).sort()).toEqual(['Last Train to Hoshimi', 'Moth Parade', 'Salt and Thunder']);
  await expect(page.locator('section').filter({ hasText: 'No dates' })).toContainText('Normal for titles finished before you kept track');
  expect(anilist.saved).toEqual([]);

  await ui.act('backCleanup').click();
  await expect(page.getByRole('heading', { name: 'Your Anime' })).toBeVisible();
});

test('progress is set in full with one press, or typed', async ({ ui, page, anilist }) => {
  await ui.open();
  await openCleanup(ui);
  await tab(page, 'Progress').click();
  await row(page, 'Clockwork Orchard').getByText('Watched all 12').click();
  await expect(row(page, 'Clockwork Orchard')).toContainText('Done');
  // Leaving the field by clicking something else saves it, and the click counts too.
  const field = row(page, 'Two Left Shoes').getByRole('spinbutton');
  await field.fill('4');
  await tab(page, 'Dates').click();
  await expect(tab(page, 'Dates')).toHaveAttribute('aria-selected', 'true');
  await expect.poll(() => [anilist.entry(1003).progress, anilist.entry(1007).progress]).toEqual([12, 4]);
  expect(anilist.entry(1003).status).toBe('COMPLETED');
  expect(anilist.entry(1007).status).toBe('DROPPED');
  await tab(page, 'Progress').click();
  await expect(page.locator('#main-scroll')).toContainText('No anime is missing its progress.');
});

test('a number can be dropped with Escape, and never passes the last episode', async ({ ui, page, anilist }) => {
  await ui.open();
  await openCleanup(ui);
  await tab(page, 'Progress').click();
  const field = row(page, 'Two Left Shoes').getByRole('spinbutton');
  await field.fill('7');
  await field.press('Escape');
  await expect(field).toHaveValue('0');
  await field.fill('99');
  await field.press('Enter');
  await expect(field).toHaveValue('12');
  await expect.poll(() => anilist.entry(1007).progress).toBe(12);
  expect(anilist.entry(1007).status).toBe('DROPPED');
});

test('Escape shows a count that came in from AniList while typing', async ({ ui, page }) => {
  await ui.open();
  await openCleanup(ui);
  await tab(page, 'Progress').click();
  const field = row(page, 'Two Left Shoes').getByRole('spinbutton');
  await field.click();
  await page.keyboard.press('Control+a');
  await page.keyboard.type('7');
  await page.evaluate(() => {
    /* global library, render */
    library.find((x) => x.title === 'Two Left Shoes').progress = 5;
    render();
  });
  await expect(field).toHaveValue('7');
  await page.keyboard.press('Escape');
  await expect(field).toHaveValue('5');
  await expect(field).toBeFocused();
});

test('dates are typed in place, and the row stays until both are in', async ({ ui, page, anilist }) => {
  await ui.open();
  await openCleanup(ui);
  await tab(page, 'Dates').click();
  await ui.settle();
  const before = await listed(page);
  const start = row(page, 'Moth Parade').locator('[data-change="setStartedAt"]');
  await start.click({ position: { x: 14, y: 16 } });
  await page.keyboard.type('03152024', { delay: 30 });
  await page.keyboard.press('Tab');
  await page.keyboard.press('Tab');
  await page.keyboard.type('04202024', { delay: 30 });
  await page.keyboard.press('Enter');
  await expect.poll(() => anilist.entry(1005)).toMatchObject({ startedAt: date(2024, 3, 15), completedAt: date(2024, 4, 20) });
  await ui.settle();
  await expect(row(page, 'Moth Parade')).toContainText('Done');
  await expect(row(page, 'Moth Parade').locator('[data-change="setCompletedAt"]')).toBeFocused();
  expect(await listed(page)).toEqual(before);
  // Only that title.
  expect(anilist.entry(1004)).toMatchObject({ startedAt: NONE, completedAt: NONE });
  expect(anilist.entry(1006).completedAt).toEqual(NONE);
});

test('a finish before the start is refused on its own row', async ({ ui, page, anilist }) => {
  ui.expectError(/422|date save failed/);
  await ui.open();
  await openCleanup(ui);
  await tab(page, 'Dates').click();
  await row(page, 'Last Train to Hoshimi').locator('[data-change="setCompletedAt"]').fill('2023-01-01');
  await expect(row(page, 'Last Train to Hoshimi')).toContainText("Not saved: the start date can't be after the finish date.");
  await expect(page.locator('#sync-warning')).toBeHidden();
  // Anywhere else, the bar says it.
  await tab(page, 'Progress').click();
  await expect(page.locator('#sync-warning')).toContainText('Date not saved');
  await tab(page, 'Dates').click();
  await row(page, 'Last Train to Hoshimi').getByText('Put it back').click();
  await expect(row(page, 'Last Train to Hoshimi').getByRole('alert')).toHaveCount(0);
  expect(anilist.entry(1006).completedAt).toEqual(NONE);
});

test('dates you don\'t remember stay out, and can come back', async ({ ui, page, anilist }) => {
  await ui.open();
  await openCleanup(ui);
  await tab(page, 'Dates').click();
  await page.getByText("I don't remember these 2").click();
  expect(await listed(page)).toEqual(['Last Train to Hoshimi']);
  await ui.act('cleanupLeave').click();
  await expect(page.locator('#main-scroll')).toContainText('No anime is missing a date.');

  await ui.reload();
  await ui.act('toggleLibMenu', 'Rank').click();
  await expect(ui.act('openCleanup')).not.toContainText('dates');
  await ui.act('openCleanup').click();
  await tab(page, 'Dates').click();
  await page.getByText("Show the 3 you don't remember").click();
  await page.getByRole('button', { name: 'Put back Moth Parade' }).click();
  expect(await listed(page)).toEqual(['Moth Parade']);
  await expect(page.locator('#main-scroll')).toContainText("Hide the 2 you don't remember");
  expect(anilist.saved).toEqual([]);
});

test('rating all of them goes title by title, and comes back here', async ({ ui, page }) => {
  await ui.open();
  await openCleanup(ui);
  const n = (await listed(page)).length;
  await page.getByText(`Rate all ${n}`).click();
  await expect(page.locator('#main-scroll')).toContainText(`Rate unrated · 1 of ${n}`);
  for (let i = 0; i < n; i++) {
    await ui.settle();
    await ui.act('queueSkip').click();
  }
  await page.getByText('Back to the cleanup page').click();
  await expect(page.getByRole('heading', { name: 'Clean up your anime' })).toBeVisible();

  await row(page, 'Quiet Signal').getByText('Rate', { exact: true }).click();
  for (const value of [8, 8, 8, 8, 8]) await ui.score(value);
  await expect(page.getByRole('heading', { name: 'Quiet Signal' })).toBeVisible();
  await ui.act('backView').click();
  await expect(row(page, 'Quiet Signal')).toContainText('8.0');
  await expect(row(page, 'Quiet Signal')).toContainText('Done');
});

test('a title opened from a long list leads back to its place', async ({ ui, page }) => {
  await ui.open();
  await page.evaluate(() => {
    /* global library, render */
    const like = library.find((x) => x.title === 'Moth Parade');
    for (let i = 0; i < 120; i++) library.push({ ...like, id: 9000 + i, anilist_id: 90000 + i, title: `Old Title ${i}`, updated_at: `2020-01-01T00:00:${String(i % 60).padStart(2, '0')}Z` });
    render();
  });
  await openCleanup(ui);
  await tab(page, 'Dates').click();
  await expect(page.locator('[data-clean]')).toHaveCount(50);
  await page.getByText('Show 50 more').click();
  await expect(page.locator('[data-clean]')).toHaveCount(100);
  const name = (await listed(page))[70];
  await row(page, name).scrollIntoViewIfNeeded();
  const at = await page.locator('#main-scroll').evaluate((el) => el.scrollTop);
  expect(at).toBeGreaterThan(500);
  await page.locator('[data-clean]').nth(70).locator('[data-act="openDetail"]').click();
  await ui.act('backView').click();
  await expect(page.locator('[data-clean]')).toHaveCount(100);
  await expect.poll(() => page.locator('#main-scroll').evaluate((el) => el.scrollTop)).toBe(at);
  // A fake title has nothing in the library to read.
  ui.expectError(/404|failed/);
});

test('manga counts chapters, and every theme is readable', async ({ ui, page, anilist }) => {
  anilist.entry(2002).progress = 0;
  Object.assign(anilist.entry(2003), { startedAt: NONE, completedAt: NONE });
  await ui.open();
  await openCleanup(ui, 'manga');
  await tab(page, 'Progress').click();
  await expect(row(page, 'Bone China')).toContainText('Read all 40');
  for (const theme of ['midnight', 'twilight', 'sakura', 'lantern', 'daylight', 'manga']) {
    await page.evaluate((t) => { document.documentElement.dataset.theme = t; }, theme);
    for (const name of ['Scores', 'Progress', 'Dates']) {
      await tab(page, name).click();
      await ui.settle();
      await isReadable(ui, `on ${name} in ${theme}`);
    }
  }
  for (const name of ['Scores', 'Progress', 'Dates']) {
    await tab(page, name).click();
    await isSound(ui);
    await page.setViewportSize({ width: 900, height: 600 });
    await isSound(ui);
    await page.setViewportSize({ width: 1180, height: 760 });
  }
  await ui.act('backCleanup').click();
  await expect(page.getByRole('heading', { name: 'Your Manga' })).toBeVisible();
});

test('progress you leave out keeps its own words', async ({ ui, page }) => {
  await ui.open();
  await openCleanup(ui);
  await tab(page, 'Progress').click();
  await row(page, 'Two Left Shoes').getByRole('button', { name: 'Leave out Two Left Shoes' }).click();
  await expect(page.locator('#main-scroll')).toContainText('Show the 1 left out');
});

test('just a year, or a month and a year, is enough', async ({ ui, page, anilist }) => {
  await ui.open();
  await openCleanup(ui);
  await tab(page, 'Dates').click();
  const moth = row(page, 'Moth Parade');
  await moth.getByText('I only remember the month or year').click();
  await expect(moth.getByLabel('Started, month')).toBeFocused();
  // The other rows keep their calendars.
  await expect(row(page, 'Salt and Thunder').locator('input[type="date"]')).toHaveCount(2);
  await moth.getByLabel('Started, year').fill('2019');
  await page.keyboard.press('Tab');
  await expect.poll(() => anilist.entry(1005).startedAt).toEqual(date(2019, null, null));
  await moth.getByLabel('Finished, year').fill('2020');
  await moth.getByLabel('Finished, month').selectOption('03');
  await expect.poll(() => anilist.entry(1005).completedAt).toEqual(date(2020, 3, null));
  await ui.settle();
  await expect(moth).toContainText('Done');

  // Both switch, and a whole date is kept until it's changed.
  const train = row(page, 'Last Train to Hoshimi');
  await train.getByText('I only remember the month or year').click();
  await expect(train.getByLabel('Finished, month')).toBeFocused();
  await expect(train.getByLabel('Started, year')).toHaveValue('2024');
  await expect(train).toContainText('Feb 3, 2024');
  await expect(train.getByText('Save as Feb 2024')).toBeVisible();
  await isSound(ui);
  await isReadable(ui);
  await train.getByLabel('Finished, year').fill('2023');
  await page.keyboard.press('Enter');
  ui.expectError(/422|date save failed/);
  await expect(train).toContainText("Not saved: the start date can't be after the finish date.");
  await train.getByLabel('Finished, year').fill('2024');
  await page.keyboard.press('Enter');
  await expect.poll(() => anilist.entry(1006)).toMatchObject({ startedAt: date(2024, 2, 3), completedAt: date(2024, null, null) });
  await ui.settle();
  await isSound(ui);
  await isReadable(ui);
});
