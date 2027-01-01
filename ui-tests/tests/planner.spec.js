// The weekly planner (PRD 4.61): what to watch on each of the next seven days.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const DAYS = [0, 1, 2, 3, 4, 5, 6];
/** Starts with this much time on every day. */
const withTime = (page, minutes, more) => page.addInitScript(([time, rest]) => {
  if (!localStorage.getItem('mar_plan:Tester')) localStorage.setItem('mar_plan:Tester', JSON.stringify({ time, ...rest }));
}, [DAYS.map(() => minutes), more]);
/** Each day's titles and episodes, as the page has them. */
const plan = (page) => page.evaluate(() => planWeek().days.map((d) => d.items.map((x) => `${displayTitle(x.it)} ${x.eps.join()}`)));
/** Puts these shows in place of what's being watched: [title, progress, air date or null for finished]. */
const watching = (page, shows) => page.evaluate((list) => {
  _upcomingSeq = _upcomingShown += 1000; // no answer on its way comes in over it
  library.filter((x) => x.media_type === 'anime' && watchingNow(x)).forEach((x) => { x.status = 'paused'; });
  _upcoming = { airing: [], airing_unchecked: [], sequels: [], airing_due: false, sequels_due: false };
  list.forEach(([title, progress, next], i) => {
    const it = library.find((x) => x.media_type === 'anime' && displayTitle(x) === title);
    Object.assign(it, { status: 'watching', progress, updated_at: new Date(Date.now() - i * 1000).toISOString() });
    if (next) _upcoming.airing.push({ anilist_id: it.anilist_id, next_episode: next.episode, airing_at: next.at });
  });
  const p = planPrefs();
  savePlan({ ...p, day: null, start: [] });
  render();
}, shows);
/** Noon, this many days from today. */
const noon = (days) => { const d = new Date(); d.setHours(12, 0, 0, 0); d.setDate(d.getDate() + days); return d.getTime() / 1000; };
const openPlan = async (ui) => {
  await ui.openHome();
  await ui.act('openPlan').click();
  await expect(ui.page.getByRole('heading', { name: 'Your week' })).toBeVisible();
  await ui.settle();
};
const day = (page, n) => page.locator('[data-plan-day]').nth(n);

test('Home shows what to watch today, and +1 ticks it off without putting another in its place', async ({ ui, page, anilist }) => {
  await withTime(page, 60);
  await ui.openHome();
  const today = page.locator('[data-home="plan"]');
  // Out so far: 5 of Paper Comets, 3 watched. Nine Lives has one episode left.
  await expect(today).toContainText('Paper Comets');
  await expect(today).toContainText('Episode 12');
  const before = await plan(page);
  expect(before[0].slice().sort()).toEqual(['Nine Lives of Mio 12', 'Paper Comets 4']);
  await today.getByRole('button', { name: '+1 for Paper Comets' }).click();
  await expect.poll(() => anilist.entry(1010).progress).toBe(4);
  await ui.settle();
  await expect(today.locator('[data-plan="1010"]')).toContainText('Watched');
  // Finishing a show leaves it ticked off for the day too.
  await today.getByRole('button', { name: '+1 for Nine Lives of Mio' }).click();
  await ui.settle();
  await expect(today.locator('[data-plan="1011"]')).toContainText('Watched');
  expect((await plan(page))[0].sort()).toEqual(before[0].sort());
  await ui.reloadHome();
  await expect(today).toContainText('Watched');
  expect((await plan(page))[0].sort()).toEqual(before[0].sort());
});

test('a new episode waits for the day it airs, after the ones before it', async ({ ui, page }) => {
  await withTime(page, 30);
  await openPlan(ui);
  await watching(page, [['Paper Comets', 5, { episode: 6, at: noon(3) }], ['Salt and Thunder', 8, null]]);
  expect(await plan(page)).toEqual([['Salt and Thunder 9'], ['Salt and Thunder 10'], ['Salt and Thunder 11'], ['Paper Comets 6'], ['Salt and Thunder 12'], [], []]);
  await expect(day(page, 3)).toContainText('Airs 12:00 PM');
  // Behind, the older episodes come first, and never one that isn't out.
  await watching(page, [['Paper Comets', 3, { episode: 6, at: noon(1) }]]);
  expect(await plan(page)).toEqual([['Paper Comets 4'], ['Paper Comets 5'], ['Paper Comets 6'], [], [], [], []]);
  // No date known: it can't say what's out, so it says that instead.
  await watching(page, [['Paper Comets', 3, { episode: null, at: null }]]);
  expect((await plan(page)).flat()).toEqual([]);
  await expect(page.locator('#main-scroll')).toContainText('AniList has no date for their next episode');
  await expect(page.locator('#main-scroll')).toContainText('Nothing to plan');
  await isSound(ui);
});

test('shows take turns, and an episode longer than any day still gets one', async ({ ui, page }) => {
  await withTime(page, 60);
  await openPlan(ui);
  await watching(page, [['Salt and Thunder', 0, null], ['Moth Parade', 0, null], ['Clockwork Orchard', 0, null]]);
  const week = await plan(page);
  expect(week[0]).toEqual(['Salt and Thunder 1', 'Moth Parade 1']);
  expect(week[1]).toEqual(['Clockwork Orchard 1', 'Salt and Thunder 2']);
  expect(week.map((d) => d.length)).toEqual([2, 2, 2, 2, 2, 2, 2]);
  await watching(page, [['Last Train to Hoshimi', 0, null], ['Moth Parade', 10, null]]);
  expect((await plan(page)).slice(0, 3)).toEqual([['Last Train to Hoshimi 1'], ['Moth Parade 11,12'], []]);
  await expect(day(page, 0)).toContainText('Movie · 1h 50m');
});

test('they take turns within a long day too', async ({ ui, page }) => {
  await withTime(page, 120); // five episodes, so more than one round
  await openPlan(ui);
  await watching(page, [['Salt and Thunder', 0, null], ['Moth Parade', 0, null]]);
  expect((await plan(page)).slice(0, 3)).toEqual([
    ['Salt and Thunder 1,2,3', 'Moth Parade 1,2'], ['Moth Parade 3,4,5', 'Salt and Thunder 4,5'], ['Salt and Thunder 6,7,8', 'Moth Parade 6,7'],
  ]);
  // The newest episode of a show goes first once, and doesn't keep the others waiting.
  await watching(page, [['Salt and Thunder', 0, null], ['Paper Comets', 3, { episode: 6, at: noon(9) }]]);
  expect((await plan(page))[0]).toEqual(['Salt and Thunder 1,2,3', 'Paper Comets 4,5']);
});

test('the time for a weekday changes the plan, and is kept', async ({ ui, page }) => {
  await withTime(page, 60);
  await openPlan(ui);
  await day(page, 0).getByRole('combobox').selectOption('0');
  await expect(day(page, 0)).toContainText('A day off');
  expect((await plan(page))[0]).toEqual([]);
  expect((await plan(page))[1].length).toBeGreaterThan(0);
  await ui.act('backPlan').click();
  await expect(page.locator('[data-home="plan"]')).toContainText('Nothing planned for today. Next is');
  await ui.reloadHome();
  expect((await plan(page))[0]).toEqual([]);
});

test('on a new day, what was not watched comes first and what was goes to the back', async ({ ui, page }) => {
  await withTime(page, 60);
  await openPlan(ui);
  await watching(page, [['Salt and Thunder', 0, null], ['Moth Parade', 0, null], ['Clockwork Orchard', 0, null]]);
  await ui.act('planWatched').first().click();
  await expect(day(page, 0).getByText('Watched', { exact: false })).toHaveCount(1);
  await page.evaluate(() => { savePlan({ ...planPrefs(), day: '2020-01-01' }); render(); });
  const week = await plan(page);
  expect(week[0]).toEqual(['Moth Parade 1', 'Clockwork Orchard 1']);
  expect(week[1][0]).toBe('Salt and Thunder 2');
});

test('a title can be left out and put back, without changing its status', async ({ ui, page, anilist }) => {
  await openPlan(ui);
  await page.getByRole('button', { name: 'Leave out Paper Comets' }).click();
  expect((await plan(page)).flat().join()).not.toContain('Paper Comets');
  await expect(page.getByRole('heading', { name: 'Left out' })).toBeVisible();
  await ui.reloadHome();
  await ui.act('openPlan').click();
  await page.getByRole('button', { name: 'Put back' }).click();
  expect((await plan(page)).flat().join()).toContain('Paper Comets');
  await expect(page.getByRole('heading', { name: 'Left out' })).toHaveCount(0);
  expect(anilist.entry(1010).status).toBe('CURRENT');
});

test('a Planning title can join the plan, and its first +1 starts it', async ({ ui, page, anilist }) => {
  await withTime(page, 60);
  await openPlan(ui);
  await ui.act('planAdd', '1014').click();
  await ui.settle();
  await expect(ui.act('planAdd', '1014')).toHaveCount(0);
  const row = day(page, 0).locator('[data-plan="1014"]');
  await expect(row).toContainText('New');
  expect(anilist.entry(1014).status).toBe('PLANNING');
  await row.getByRole('button', { name: '+1 for Rooftop Astronomers' }).click();
  await expect.poll(() => [anilist.entry(1014).status, anilist.entry(1014).progress]).toEqual(['CURRENT', 1]);
  await ui.settle();
  await expect(row).toContainText(/Watched|1 of/);
});

test('works from the keyboard and keeps the focus', async ({ ui, page }) => {
  await openPlan(ui);
  const time = day(page, 1).getByRole('combobox');
  await time.focus();
  await page.keyboard.press('Home');
  await expect(day(page, 1)).toContainText('A day off');
  await expect(time).toBeFocused();
  await ui.act('backPlan').focus();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: 'Home', exact: true })).toBeVisible();
});

test('a title that is not all out is not added', async ({ ui, page, anilist }) => {
  await withTime(page, 60);
  await openPlan(ui);
  ui.expectError(/502|plan failed/);
  anilist.down = true;
  await ui.act('planAdd', '1014').click();
  await expect(page.locator('#main-scroll')).toContainText("Couldn't reach AniList to check it's all out.");
  anilist.down = false;
  anilist.media.get(1014).status = 'RELEASING';
  await ui.act('planAdd', '1014').click();
  await expect(page.locator('#main-scroll')).toContainText("Hasn't finished airing.");
  await expect(ui.act('planAdd', '1014')).toHaveCount(0);
  expect((await plan(page)).flat().join()).not.toContain('Rooftop Astronomers');
  await isSound(ui);
});

test('nothing is planned on a guess while AniList can not be asked what is out', async ({ ui, page }) => {
  ui.expectError(/502|airing check failed/);
  await page.route('**/upcoming/airing', (route) => route.fulfill({ status: 502, json: { detail: 'down' } }));
  await openPlan(ui);
  expect((await plan(page)).flat()).toEqual([]);
  await expect(page.getByRole('heading', { name: 'Not checked yet' })).toBeVisible();
  await expect(page.locator('#main-scroll')).toContainText("Couldn't reach AniList");
  // One checked when it was added stays, also once its first +1 makes it a show you're watching.
  await ui.act('planAdd', '1014').click();
  await ui.settle();
  await day(page, 0).getByRole('button', { name: '+1 for Rooftop Astronomers' }).click();
  await ui.settle();
  expect((await plan(page))[0].join()).toContain('Rooftop Astronomers 1');
});

test('a failed first check is tried again by itself, and the page says what is happening', async ({ ui, page }) => {
  ui.expectError(/502|airing check failed/);
  let asked = 0, answer = (route) => route.fulfill({ status: 502, json: { detail: 'down' } });
  await page.route('**/upcoming/airing', (route) => { asked++; return answer(route); });
  await page.clock.install();
  await openPlan(ui);
  const main = page.locator('#main-scroll');
  await expect(main).toContainText("planned once AniList has said which episodes are out. It's asked again every few minutes.");
  await expect(main).not.toContainText('Nothing to plan');
  expect(asked).toBe(1);
  await page.clock.fastForward(61e3);
  await expect.poll(() => asked).toBe(2);
  await ui.settle();
  // Failing again waits longer, and then the week fills in on Home as well.
  await ui.act('backPlan').click();
  const home = page.locator('[data-home="plan"]');
  await expect(home).toContainText("AniList hasn't said which episodes are out yet.");
  let go;
  const held = new Promise((done) => { go = done; });
  answer = async (route) => { await held; await route.continue(); };
  await page.clock.fastForward(61e3);
  expect(asked).toBe(2);
  await page.clock.fastForward(61e3);
  await expect.poll(() => asked).toBe(3);
  await ui.act('openPlan').click();
  await expect(main).toContainText('Asking AniList which episodes are out');
  await ui.act('backPlan').click();
  await expect(home).toContainText('Asking AniList which episodes are out');
  go();
  await expect(home).toContainText('Paper Comets');
  await page.clock.fastForward(10 * 60e3);
  await ui.settle();
  expect(asked).toBe(3);
});

test('with no time on any day, Home still leads to the planner', async ({ ui, page }) => {
  await withTime(page, 0);
  await ui.openHome();
  await expect(page.locator('[data-home="plan"]')).toContainText('No day of the week has time');
  await ui.act('openPlan').click();
  await expect(day(page, 0)).toContainText('A day off');
});

test('fits the smallest window and is readable in each theme', async ({ ui, page }) => {
  await withTime(page, 60);
  await openPlan(ui);
  await ui.act('planWatched').first().click();
  await page.getByRole('button', { name: /^Leave out/ }).last().click();
  await ui.settle();
  await page.setViewportSize({ width: 900, height: 600 });
  await isSound(ui);
  for (const theme of await page.evaluate(() => allThemes().map(([id]) => id))) {
    await page.evaluate((id) => H.setTheme({ dataset: { arg: id } }), theme);
    await isReadable(ui, theme);
  }
});
