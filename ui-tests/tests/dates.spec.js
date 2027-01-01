// Dates you only half remember (PRD 4.31): a month and a year, or just a year.
// Whole dates are typed in keyboard.spec.js.

const { test, expect } = require('../lib/test');

const date = (year, month = null, day = null) => ({ year, month, day });
const REMEMBER = 'I only remember the month or year';
let sent;

test.beforeEach(async ({ ui, page, anilist }) => {
  Object.assign(anilist.entry(1003), { startedAt: date(2024, 6, 1), completedAt: date(2024) });
  sent = [];
  page.on('request', (r) => { if (r.url().endsWith('/dates')) sent.push(r.postDataJSON()); });
  await ui.open();
  await ui.openTitle('Clockwork Orchard');
  await page.getByRole('tab', { name: 'Tags & details' }).click();
  await ui.settle();
});

test('a date AniList has in part opens as its month and year', async ({ page, anilist }) => {
  await expect(page.locator('[data-change="setStartedAt"]')).toHaveValue('2024-06-01');
  await expect(page.getByLabel('Finished, year')).toHaveValue('2024');
  await expect(page.getByLabel('Finished, month')).toHaveValue('');
  await page.getByLabel('Finished, month').selectOption('07');
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(2024, 7));
  // Back to no month, then to nothing at all.
  await page.getByLabel('Finished, month').selectOption('');
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(2024));
  await page.getByLabel('Finished, year').fill('');
  await page.keyboard.press('Enter');
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(null));
  expect(anilist.entry(1003).startedAt).toEqual(date(2024, 6, 1));
});

test('switching alone saves nothing, and goes back to the calendar', async ({ ui, page, anilist }) => {
  // The start is whole and the finish is a year: first both are switched, then both back.
  await page.getByText(REMEMBER).click();
  await page.getByText('Pick the exact dates').click();
  await expect(page.locator('[data-change="setCompletedAt"]')).toBeVisible();
  await expect(page.locator('#watch-dates')).toContainText('2024');
  await page.locator('[data-change="setCompletedAt"]').fill('2024-07-04');
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(2024, 7, 4));
  await ui.settle();
  // Both are whole now, so both switch, still showing the day until changed.
  sent.length = 0;
  await page.getByText(REMEMBER).click();
  await expect(page.getByLabel('Started, year')).toHaveValue('2024');
  await expect(page.getByLabel('Started, month')).toHaveValue('06');
  await page.getByText('Pick the exact dates').click();
  await expect(page.locator('[data-change="setStartedAt"]')).toHaveValue('2024-06-01');
  await ui.settle();
  expect(sent).toEqual([]);
});

test('a month waits for its year, and a wrong year is not saved', async ({ ui, page, anilist }) => {
  const year = page.getByLabel('Finished, year');
  await year.fill('');
  await page.keyboard.press('Enter');
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(null));
  await ui.settle();
  sent.length = 0;
  await page.getByLabel('Finished, month').selectOption('08');
  await page.evaluate('render()');
  await expect(page.getByLabel('Finished, month')).toHaveValue('08');
  for (const wrong of ['202', '1850', '9999', 'last']) {
    await year.fill(wrong);
    await page.keyboard.press('Enter');
    await expect(year).toHaveValue('');
  }
  await year.fill('2025');
  await page.keyboard.press('Escape');
  await expect(year).toHaveValue('');
  await year.blur();
  await ui.settle();
  expect(sent).toEqual([]);
  // A redraw while the year is typed leaves it alone.
  await year.click();
  await page.keyboard.type('20');
  await page.evaluate('render()');
  await page.keyboard.type('25');
  await page.keyboard.press('Enter');
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(2025, 8));
  await expect(year).toBeFocused();
});

test('a save does not take the list of months away', async ({ ui, page }) => {
  const month = page.getByLabel('Finished, month');
  await page.getByLabel('Finished, year').fill('2025');
  await month.focus();
  await month.evaluate((el) => { el.mine = true; });
  await expect.poll(() => sent.length).toBe(1);
  await ui.settle();
  expect(await month.evaluate((el) => el.mine === true && el === document.activeElement)).toBe(true);
});

test('undo puts a year back', async ({ ui, page, anilist }) => {
  await page.getByLabel('Finished, month').selectOption('09');
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(2024, 9));
  await ui.settle();
  await ui.nav('profile');
  await ui.act('openChanges').click();
  await expect(page.locator('#main-scroll')).toContainText('Sep 2024');
  await page.getByRole('button', { name: /^Undo/ }).first().click();
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(2024));
});

test('rewatches take a year too', async ({ ui, page }) => {
  await page.evaluate(async () => { const it = library.find((x) => x.anilist_id === 1003); await api.putRepeat(it.id, 1); await loadRealLibrary(); _rewatches[it.id] = undefined; render(); });
  const log = page.locator('#watch-dates');
  await expect(log).toContainText('Rewatch #1');
  await log.getByText(REMEMBER).last().click();
  await log.getByLabel('Finished, year').last().fill('2025');
  await page.keyboard.press('Enter');
  await expect.poll(() => page.evaluate(async () => (await api.getRewatches(library.find((x) => x.anilist_id === 1003).id)).items[0].finished_at)).toBe('2025');
});

test('the finish date switches too when completing the title just filled it in', async ({ ui, page, anilist }) => {
  // No start, and a finish stamped with the day it was marked as completed.
  await page.evaluate(async () => { const it = library.find((x) => x.anilist_id === 1003); await api.putDates(it.id, { started_at: null, completed_at: '2026-12-30' }); await loadRealLibrary(); render(); });
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(2026, 12, 30));
  await ui.settle();
  sent.length = 0;
  await page.getByText(REMEMBER).click();
  await expect(page.getByLabel('Started, month')).toBeFocused();
  await expect(page.getByLabel('Finished, year')).toHaveValue('2026');
  await expect(page.locator('#watch-dates')).toContainText('Dec 30, 2026');
  expect(sent).toEqual([]);
  await page.getByLabel('Finished, month').selectOption('');
  await expect.poll(() => anilist.entry(1003).completedAt).toEqual(date(2026));
  await page.getByLabel('Finished, year').fill('2019');
  await page.keyboard.press('Enter');
  await expect.poll(() => anilist.entry(1003)).toMatchObject({ startedAt: date(null), completedAt: date(2019) });
});

test('a whole date is cut to its own month in one press', async ({ ui, page, anilist }) => {
  await page.getByText(REMEMBER).click();
  // The finish is a year already, so only the start has a day to drop.
  const cut = page.getByText('Save as Jun 2024');
  await expect(page.getByText(/^Save as/)).toHaveCount(1);
  await cut.click();
  await expect(page.getByLabel('Started, month')).toBeFocused();
  await expect(cut).toHaveCount(0);
  await expect.poll(() => anilist.entry(1003)).toMatchObject({ startedAt: date(2024, 6), completedAt: date(2024) });
  await ui.settle();
  await expect(page.getByLabel('Started, month')).toHaveValue('06');
  await expect(page.getByLabel('Started, year')).toHaveValue('2024');
  expect(sent).toEqual([{ started_at: '2024-06', completed_at: '2024' }]);
});

test('a double click on the switch changes no date', async ({ ui, page }) => {
  await page.getByText(REMEMBER).dblclick();
  await ui.settle();
  expect(sent).toEqual([]);
  await expect(page.getByText(/^Save as/)).toHaveCount(0); // there and back
});

test('a rewatch is cut to its month too, with the keyboard', async ({ ui, page }) => {
  await page.evaluate(async () => { const it = library.find((x) => x.anilist_id === 1003); await api.putRepeat(it.id, 1); await api.putRewatch(it.id, { number: 1, started_at: '2025-02-03', finished_at: '2025-03-04' }); await loadRealLibrary(); _rewatches[it.id] = undefined; render(); });
  await expect(page.locator('#watch-dates')).toContainText('Rewatch #1');
  await ui.settle();
  await page.locator('#watch-dates').getByText(REMEMBER).last().click();
  await page.getByRole('button', { name: 'Finished: save as Mar 2025' }).focus();
  await page.keyboard.press('Enter');
  const saved = () => page.evaluate(async () => { const e = (await api.getRewatches(library.find((x) => x.anilist_id === 1003).id)).items[0]; return [e.started_at, e.finished_at]; });
  await expect.poll(saved).toEqual(['2025-02-03', '2025-03']);
});
