// On this day (PRD 4.66): on Home and on its own page. Each test sets its own
// dates, counted from today.

const { test, expect } = require('../lib/test');
const { YEAR } = require('../lib/catalog');

// A day this many years ago, and this many days after today's. Never a
// February 29, which has no day of its own in most years.
function ago(years, days = 0) {
  const now = new Date();
  const d = new Date(YEAR, now.getMonth(), now.getDate() + days, 12);
  return { year: d.getFullYear() - years, month: d.getMonth() + 1, day: d.getDate() };
}
const label = (d) => new Date(d.year, d.month - 1, d.day).toLocaleDateString('en-US', { month: 'long', day: 'numeric' });
const home = (page) => page.locator('[data-home="past"]');
const rows = (within) => within.locator('[data-past]');

test.skip(ago(0).month === 2 && ago(0).day === 29, 'past years have no such day');

test.beforeEach(({ anilist }) => anilist.clearDates());

test('Home shows today in past years, for anime and manga', async ({ ui, page, anilist }) => {
  Object.assign(anilist.entry(1001), { startedAt: ago(3, -20), completedAt: ago(3) });
  Object.assign(anilist.entry(1006), { startedAt: ago(1), completedAt: ago(1) });
  Object.assign(anilist.entry(2001), { startedAt: ago(2) });
  Object.assign(anilist.entry(1007), { completedAt: ago(4) }); // dropped
  // Neither has a day.
  Object.assign(anilist.entry(1002), { completedAt: { ...ago(1), day: null } });
  Object.assign(anilist.entry(1003), { completedAt: { ...ago(1), month: null, day: null } });
  await ui.openHome();
  await expect(rows(home(page))).toHaveCount(3);
  await expect(rows(home(page)).nth(0)).toContainText('Watched 1 year ago');
  await expect(rows(home(page)).nth(1)).toContainText('Started 2 years ago');
  await expect(rows(home(page)).nth(2)).toContainText(/Harbor of Glass.*Finished 3 years ago.*9\.1/s);
  await expect(home(page)).toContainText('And 1 more.');

  await ui.act('openPast', undefined, home(page)).click();
  await expect(page.getByRole('heading', { name: 'On this day' })).toBeVisible();
  await expect(rows(page)).toHaveCount(4);
  await expect(page.getByRole('region', { name: String(YEAR - 4) })).toContainText('Dropped');
  await rows(page).first().click();
  await ui.act('backView').click();
  await expect(rows(page)).toHaveCount(4);
  await ui.act('backPast').click();
  await expect(home(page)).toBeVisible();
});

test('a day with a whole list on it leaves room for the other years', async ({ ui, page, anilist }) => {
  for (const id of [1001, 1002, 1003, 1004, 1005]) anilist.entry(id).completedAt = ago(1);
  anilist.entry(2002).completedAt = ago(5);
  await ui.openHome();
  await expect(rows(home(page))).toHaveCount(3);
  await expect(rows(home(page)).last()).toContainText('5 years ago');
  await expect(home(page)).toContainText('And 3 more.');
});

test('the page goes to the other days that have something, and back to today', async ({ ui, page, anilist }) => {
  anilist.entry(1001).completedAt = ago(2, 30);
  anilist.entry(2001).completedAt = ago(2, -30);
  await ui.openHome();
  await ui.settle();
  await expect(home(page)).toHaveCount(0);
  await page.evaluate('H.openPast()');
  await expect(page.locator('#main-scroll')).toContainText(`Nothing on ${label(ago(1))} in past years. The next day with something is ${label(ago(1, 30))}.`);
  await ui.act('pastDay', 'next').focus();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: label(ago(1, 30)) })).toBeVisible();
  await expect(rows(page)).toHaveCount(1);
  await expect(ui.act('pastDay', 'next')).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: label(ago(1, -30)) })).toBeVisible();
  await ui.act('pastDay', 'today').click();
  await expect(rows(page)).toHaveCount(0);
  await expect(ui.act('pastDay', 'today')).toHaveCount(0);
});

test('a date changed on a title counts at once', async ({ ui, page, anilist }) => {
  anilist.entry(1003).completedAt = ago(1);
  await ui.openHome();
  await rows(home(page)).click();
  await page.getByRole('tab', { name: 'Tags & details' }).click();
  await ui.settle();
  const two = ago(1, 40);
  await page.locator('[data-change="setCompletedAt"]').fill([two.year, two.month, two.day].map((n) => String(n).padStart(2, '0')).join('-'));
  await ui.act('backView').click();
  await expect(home(page)).toHaveCount(0);
  await ui.settle();
  await expect(home(page)).toHaveCount(0);
});

test('without any dates it says what fills it, and a failure says so', async ({ ui, page }) => {
  await ui.open();
  await page.evaluate('H.openPast()');
  await expect(page.locator('#main-scroll')).toContainText('Nothing yet. This fills up from');
  await ui.act('backPast').click();
  await page.route('**/on-this-day*', (route) => route.fulfill({ status: 500, body: '{}' }));
  ui.expectError(/status of 500|on this day fetch failed/);
  await page.evaluate('_pastToday=null;H.openPast()');
  await expect(page.getByRole('alert')).toContainText("Couldn't load this page.");
});
