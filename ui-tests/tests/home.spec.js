// Home (PRD 4.50): the page the app opens on, and arranging it.

const { test, expect } = require('../lib/test');

const ALL = ['now', 'plan', 'airing', 'stalled', 'daily', 'past', 'backlog', 'lists', 'rate', 'sequels', 'top', 'stats'];
// Without a smart list, or a date in a past year, their sections have nothing to show.
const filled = (ids) => ids.filter((id) => id !== 'lists' && id !== 'past');
const shown = (page) => page.locator('[data-home]').evaluateAll((els) => els.map((el) => el.dataset.home));
const listed = (page) => page.locator('[data-home-row]').evaluateAll((els) => els.map((el) => el.dataset.homeRow));
const section = (page, id) => page.locator(`[data-home="${id}"]`);
const saveLayout = (page, layout) => page.addInitScript((v) => { if (!sessionStorage.seeded) { sessionStorage.seeded = '1'; localStorage.setItem('mar_home', v); } }, typeof layout === 'string' ? layout : JSON.stringify(layout));

// Or On this day would be there on some days of the year (past.spec.js has it).
test.beforeEach(({ anilist }) => anilist.clearDates());

test('the app opens on Home with every section', async ({ ui, page }) => {
  await ui.openHome();
  await expect(page.getByRole('heading', { name: 'Home', exact: true })).toBeVisible();
  await expect.poll(() => shown(page)).toEqual(filled(ALL));
  await expect(ui.act('homeReset')).toHaveCount(0);
});

test('sections move and hide, and stay that way', async ({ ui, page }) => {
  await ui.openHome();
  await ui.act('homeCustomize').click();
  expect(await listed(page)).toEqual(ALL);
  await ui.act('homeMove', 'top:-1').click();
  await ui.act('homeMove', 'top:-1').click();
  await ui.act('homeMove', 'now:-1').click({ force: true }); // first already: stays
  await ui.act('homeToggle', 'daily').click();
  const order = ['now', 'plan', 'airing', 'stalled', 'daily', 'past', 'backlog', 'lists', 'top', 'rate', 'sequels', 'stats'];
  expect(await listed(page)).toEqual(order);
  await ui.act('homeCustomize').click();
  const without = order.filter((id) => id !== 'daily');
  await expect.poll(() => shown(page)).toEqual(filled(without));
  await ui.reloadHome();
  await expect.poll(() => shown(page)).toEqual(filled(without));

  // Shown again, it's back in its place.
  await ui.act('homeCustomize').click();
  await ui.act('homeToggle', 'daily').click();
  await ui.act('homeCustomize').click();
  await expect.poll(() => shown(page)).toEqual(filled(order));

  await ui.act('homeCustomize').click();
  await ui.act('homeReset').click();
  expect(await listed(page)).toEqual(ALL);
  await expect(ui.act('homeReset')).toHaveCount(0);
});

test('a section can be dragged down and up', async ({ ui, page }) => {
  await page.setViewportSize({ width: 1180, height: 3600 }); // the whole page, so nothing scrolls mid-drag
  await ui.openHome();
  await ui.act('homeCustomize').click();
  const row = (id) => page.locator(`[data-home-row="${id}"]`);
  await row('now').dragTo(row('backlog'), { targetPosition: { x: 200, y: 200 } });
  await expect.poll(() => listed(page)).toEqual(['plan', 'airing', 'stalled', 'daily', 'past', 'backlog', 'now', 'lists', 'rate', 'sequels', 'top', 'stats']);
  await row('stats').dragTo(row('plan'), { targetPosition: { x: 200, y: 5 } });
  await expect.poll(() => listed(page)).toEqual(['stats', 'plan', 'airing', 'stalled', 'daily', 'past', 'backlog', 'now', 'lists', 'rate', 'sequels', 'top']);
  await expect(page.locator('[data-drop-mark]')).toHaveCount(0);
  await expect(row('stats')).toHaveCSS('opacity', '1');
});

test('customizing shows the sections themselves, which open nothing', async ({ ui, page }) => {
  await page.setViewportSize({ width: 1180, height: 3600 });
  await ui.openHome();
  const size = (sel) => page.locator(`${sel} [data-act="openDetail"]`).first().boundingBox();
  const before = await size('[data-home="top"]');
  await ui.act('homeCustomize').click();
  const row = (id) => page.locator(`[data-home-row="${id}"]`);
  await expect(row('top')).toContainText('Last Train to Hoshimi');
  await expect(row('lists')).toContainText('Nothing to show right now.');
  const after = await size('[data-home-row="top"]');
  expect([after.x, after.width, after.height]).toEqual([before.x, before.width, before.height]);
  await page.mouse.click(after.x + 40, after.y + 10);
  await expect(ui.act('homeMove', 'top:1')).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Home', exact: true })).toBeVisible();

  // Hidden, it's one line in its place; shown, it's back at once.
  await ui.act('homeToggle', 'top').click();
  await expect(row('top')).not.toContainText('Last Train to Hoshimi');
  await expect(row('top')).toContainText('Hidden.');
  await ui.act('homeToggle', 'top').click();
  await expect(row('top')).toContainText('Last Train to Hoshimi');
});

test('a section hidden when the app opened fills in when shown', async ({ ui, page }) => {
  await saveLayout(page, { order: ALL, hidden: ['stats'] });
  await ui.openHome();
  await ui.act('homeCustomize').click();
  await ui.act('homeToggle', 'stats').click();
  await expect(page.locator('[data-home-row="stats"]')).toContainText('Your anime average');
});

test('a moved section keeps its place on screen', async ({ ui, page }) => {
  await ui.openHome();
  await ui.act('homeCustomize').click();
  const down = ui.act('homeMove', 'daily:1');
  await down.evaluate((el) => el.scrollIntoView({ block: 'center' }));
  const at = await ui.place(down);
  for (let i = 0; i < 3; i++) await page.mouse.click(at.x + 10, at.y + 10);
  expect((await listed(page)).indexOf('daily')).toBe(7);
  expect(Math.abs((await ui.place(down)).y - at.y)).toBeLessThan(2);
  await expect(ui.act('homeCustomize')).toBeInViewport(); // Done stays at hand
});

test('dragging to the edge scrolls the page', async ({ ui, page }) => {
  await ui.openHome();
  await ui.act('homeCustomize').click();
  const main = await page.locator('#main-scroll').boundingBox();
  const from = await ui.place(page.getByRole('heading', { name: 'Continue watching and reading' }));
  const drag = async (y) => { await page.mouse.move(400, y); await page.mouse.move(402, y + 1); };
  const top = () => page.locator('#main-scroll').evaluate((el) => [el.scrollTop, el.scrollHeight - el.clientHeight]);
  await page.mouse.move(from.x + 5, from.y + 5);
  await page.mouse.down();
  await drag(main.y + main.height - 20);
  await expect.poll(async () => { const [at, end] = await top(); return end - at; }).toBeLessThan(2);
  await drag(main.y + main.height - 20);
  await page.mouse.up();
  await expect.poll(async () => (await listed(page)).at(-1)).toBe('now');
  await expect(page.getByRole('heading', { name: 'Continue watching and reading' })).toBeInViewport();
});

test('a section dropped just above the first one goes first', async ({ ui, page }) => {
  await ui.openHome();
  await ui.act('homeCustomize').click();
  const from = await ui.place(page.getByRole('heading', { name: 'Watch today' }));
  const first = await ui.place(page.locator('[data-home-row="now"]'));
  await page.mouse.move(from.x + 5, from.y + 5);
  await page.mouse.down();
  for (const x of [300, 302, 304]) await page.mouse.move(x, first.y - 7);
  await expect(page.locator('[data-home-row="now"]')).toHaveAttribute('data-drop-mark', '');
  await page.mouse.up();
  await expect.poll(async () => (await listed(page)).slice(0, 2)).toEqual(['plan', 'now']);
});

test('a drop shows at once, even when the end of the drag is reported late or never', async ({ ui, page }) => {
  await ui.openHome();
  await ui.act('homeCustomize').click();
  await page.evaluate(() => {
    const row = (id) => document.querySelector(`[data-home-row="${id}"]`);
    const send = (el, type, y) => el.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, clientX: 300, clientY: y, dataTransfer: new DataTransfer() }));
    row('airing').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
    send(row('airing'), 'dragstart', 0);
    send(row('now'), 'drop', row('now').getBoundingClientRect().top + 5);
  });
  await expect.poll(async () => (await listed(page)).slice(0, 2)).toEqual(['airing', 'now']);
});

test('a drag outlives a redraw, and dropping it elsewhere changes nothing', async ({ ui, page }) => {
  await page.setViewportSize({ width: 1180, height: 3600 }); // the whole page, so nothing scrolls mid-drag
  await ui.openHome();
  await ui.act('homeCustomize').click();
  const row = (id) => page.locator(`[data-home-row="${id}"]`);
  await row('now').hover();
  await page.mouse.down();
  await row('daily').hover();
  await row('daily').hover();
  await page.evaluate(() => {
    /* global render */
    render();
  });
  await expect(row('now')).toHaveCSS('opacity', '0.4');
  await page.getByRole('heading', { name: 'Home', exact: true }).hover();
  await page.mouse.up();
  await expect(row('now')).toHaveCSS('opacity', '1');
  expect(await listed(page)).toEqual(ALL);
});

test('arranging works from the keyboard and keeps the focus', async ({ ui, page }) => {
  await ui.openHome();
  await ui.act('homeCustomize').focus();
  await page.keyboard.press('Enter');
  await expect(ui.act('homeCustomize')).toBeFocused();
  const down = ui.act('homeMove', 'now:1');
  await down.focus();
  for (let i = 0; i < ALL.length + 1; i++) await page.keyboard.press('Enter');
  expect((await listed(page)).at(-1)).toBe('now');
  await expect(down).toBeFocused();
  await expect(down).toHaveAccessibleName(`Move Continue watching and reading down, now ${ALL.length} of ${ALL.length}`);
  await ui.act('homeToggle', 'now').focus();
  await page.keyboard.press('Space');
  await expect(ui.act('homeToggle', 'now')).toHaveAccessibleName('Show Continue watching and reading');
  await expect(ui.act('homeToggle', 'now')).toBeFocused();
});

test('a layout from another version keeps its order, and new sections find their place', async ({ ui, page }) => {
  await saveLayout(page, { order: ['stats', 'gone', 'backlog', 'now', 'now'], hidden: ['gone', 'stats'] });
  await ui.openHome();
  await expect.poll(() => shown(page)).toEqual(['backlog', 'rate', 'sequels', 'top', 'now', 'plan', 'airing', 'stalled', 'daily']);
});

for (const broken of ['not json', 'null', '[]', '{"order":3,"hidden":{}}']) {
  test(`a layout that can't be read falls back to the original: ${broken}`, async ({ ui, page }) => {
    await saveLayout(page, broken);
    await ui.openHome();
    await expect.poll(() => shown(page)).toEqual(filled(ALL));
  });
}

test('with everything hidden, it says how to get it back', async ({ ui, page }) => {
  await saveLayout(page, { order: [], hidden: ALL });
  await ui.openHome();
  await expect(page.locator('#main-scroll')).toContainText('Every section is hidden.');
  await expect(ui.act('homeCustomize')).toBeVisible();
});

test('an air date is not lost when the sequel check answers with an older list', async ({ ui, page }) => {
  // The sequels' answer, put together before the air dates were in, comes last.
  let airing;
  const checked = new Promise((ok) => { airing = ok; });
  await page.route('**/upcoming/airing', async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response });
    airing();
  });
  await page.route('**/upcoming/sequels', async (route) => {
    const response = await route.fetch();
    const list = await response.json();
    await checked;
    await new Promise((ok) => setTimeout(ok, 200));
    list.airing.forEach((a) => { a.airing_at = null; });
    await route.fulfill({ response, json: list });
  });
  await ui.openHome();
  await expect(section(page, 'sequels')).toBeVisible();
  await ui.settle();
  await expect(section(page, 'airing')).toContainText('Paper Comets');
});

test('+1 counts without the titles trading places', async ({ ui, page, anilist }) => {
  await ui.openHome();
  const titles = () => section(page, 'now').locator('[data-act="openDetail"]').evaluateAll((els) => els.map((el) => el.title));
  await ui.act('homeNowType', 'manga').click(); // two that are far from done
  const manga = await titles();
  expect(manga).toHaveLength(2);
  await ui.act('incProgress', undefined, section(page, 'now')).last().click();
  await ui.settle();
  expect(await titles()).toEqual(manga);
  await ui.act('homeNowType', 'anime').click();
  const before = await titles();
  expect(before).toHaveLength(2);
  await section(page, 'now').getByRole('button', { name: '+1 for Paper Comets' }).click();
  await expect(section(page, 'now')).toContainText('4 / 12 eps');
  await expect.poll(() => anilist.entry(1010).progress).toBe(4);
  await ui.settle();
  expect(await titles()).toEqual(before);
  // The last episode finishes it, and it leaves.
  await section(page, 'now').getByRole('button', { name: '+1 for Nine Lives of Mio' }).click();
  await expect.poll(async () => (await titles()).length).toBe(1);
});

test('Continue watching and reading shows anime or manga, never both', async ({ ui, page, anilist }) => {
  await ui.openHome();
  const now = section(page, 'now');
  const titles = async () => (await now.locator('[data-act="openDetail"]').evaluateAll((els) => els.map((el) => el.title))).sort();
  const anime = ['Nine Lives of Mio', 'Paper Comets'];
  const manga = await page.evaluate(() => library.filter((x) => x.media_type === 'manga' && x.status === 'reading').map((x) => displayTitle(x)).sort());
  expect(manga).toHaveLength(2);
  expect(await titles()).toEqual(anime);

  // From the keyboard, and the focus stays on the switch.
  await ui.act('homeNowType', 'manga').focus();
  await page.keyboard.press('Enter');
  expect(await titles()).toEqual(manga);
  await expect(ui.act('homeNowType', 'manga')).toBeFocused();

  // +1 counts there, and the pick outlives leaving the page and a restart.
  await now.getByRole('button', { name: '+1 for The Long Corridor' }).click();
  await expect(now).toContainText('61 / 100 ch');
  await expect.poll(() => anilist.entry(2005).progress).toBe(61);
  await ui.settle();
  await ui.nav('anime');
  await ui.nav('home');
  expect(await titles()).toEqual(manga);
  await ui.reloadHome();
  await expect.poll(titles).toEqual(manga);

  await ui.act('homeNowType', 'anime').click();
  expect(await titles()).toEqual(anime);
});

test('with only one of the two in progress, that one shows without a switch', async ({ ui, page }) => {
  await ui.openHome();
  const now = section(page, 'now');
  await ui.act('homeNowType', 'manga').click();
  const move = (type, status) => page.evaluate(([mt, to]) => {
    library.filter((x) => x.media_type === mt && inProgress(x)).forEach((x) => { x.status = to; });
    render();
  }, [type, status]);
  await move('manga', 'paused');
  await expect(now).toContainText('3 / 12 eps');
  await expect(ui.act('homeNowType')).toHaveCount(0);
  await move('anime', 'paused');
  await expect(now).toHaveCount(0);
});

for (const path of ['insights', 'year-review', 'upcoming']) {
  test(`no +1 is lost to an answer while the button is down: ${path}`, async ({ ui, page }) => {
    await ui.openHome();
    const plus = section(page, 'now').getByRole('button', { name: '+1 for Paper Comets' });
    const box = await ui.place(plus);
    await page.mouse.move(box.x + 8, box.y + 8);
    let answer;
    const held = new Promise((ok) => { answer = ok; });
    const asked = page.waitForRequest(`**/${path}`);
    await page.route(`**/${path}`, async (route) => {
      const response = await route.fetch();
      await held;
      await route.fulfill({ response });
    });
    await page.mouse.down();
    await page.mouse.up(); // the first +1 has it asked again
    await asked;
    await expect.poll(() => ui.loading.size, 'the other answers are in').toBe(1);
    await ui.place(plus);
    await page.mouse.down();
    const answered = page.waitForResponse(`**/${path}`);
    answer();
    await answered;
    await page.waitForTimeout(100);
    await page.mouse.up();
    await expect(section(page, 'now')).toContainText('5 / 12 eps');
    await ui.settle(); // that one asked again as well
    await page.unrouteAll({ behavior: 'wait' });
  });
}

test('fast +1 clicks are saved in order, whichever answer is slow', async ({ ui, page, anilist }) => {
  await ui.openHome();
  const id = await page.evaluate(() => library.find((x) => x.title === 'Paper Comets').id);
  const sent = [];
  let out = 0;
  // The first save takes longest: one sent beside it would arrive before it.
  let first;
  const held = new Promise((ok) => { first = ok; });
  await page.route(`**/media/${id}/progress`, async (route) => {
    sent.push(route.request().postDataJSON().progress);
    expect(++out, 'saves on their way at once').toBe(1);
    if (sent.length === 1) await held;
    const response = await route.fetch();
    out--;
    await route.fulfill({ response });
  });
  const plus = section(page, 'now').getByRole('button', { name: '+1 for Paper Comets' });
  for (let n = 4; n <= 8; n++) {
    await plus.click();
    await expect(section(page, 'now')).toContainText(`${n} / 12 eps`);
  }
  first();
  await expect.poll(() => anilist.entry(1010).progress).toBe(8);
  // The counts in between had been left behind before their turn came.
  expect(sent).toEqual([4, 8]);
  await ui.settle();
  await expect(section(page, 'now')).toContainText('8 / 12 eps');
  await page.unrouteAll({ behavior: 'wait' });
});

test('the last episode completes a title even when a -1 follows at once', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Nine Lives of Mio');
  const [id, anilistId] = await page.evaluate(() => [state.current.item.id, state.current.item.anilist_id]);
  const sent = [];
  await page.route(`**/media/${id}/progress`, async (route) => {
    sent.push(route.request().postDataJSON().progress);
    await new Promise((ok) => setTimeout(ok, 200));
    await route.continue();
  });
  // 10, 11, 12, 11: only the first 11 is passed over.
  await page.evaluate(() => { H.dDecProgress(); H.dIncProgress(); H.dIncProgress(); H.dDecProgress(); });
  await expect.poll(() => sent).toEqual([10, 12, 11]);
  await expect.poll(() => anilist.entry(anilistId).progress).toBe(11);
  await ui.settle();
  const row = await (await page.request.get(`${ui.url}/media/${id}`)).json();
  expect([row.status, row.progress]).toEqual(['completed', 11]);
  await page.unrouteAll({ behavior: 'wait' });
});

test('a +1 right after starting a rewatch is kept', async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Nine Lives of Mio');
  const id = await page.evaluate(() => state.current.item.id);
  await page.route(`**/media/${id}/status`, async (route) => {
    await new Promise((ok) => setTimeout(ok, 300));
    await route.continue();
  });
  await page.evaluate(() => { state.rewatchConfirm = 'rewatching'; H.rewatchConfirm(); H.dIncProgress(); });
  await page.evaluate(() => editsSaved());
  const row = await (await page.request.get(`${ui.url}/media/${id}`)).json();
  expect([row.status, row.progress]).toEqual(['rewatching', 1]);
  await page.unrouteAll({ behavior: 'wait' });
});

test('titles keep their places after Back too', async ({ ui, page }) => {
  await ui.openHome();
  const now = section(page, 'now');
  const titles = () => now.locator('[data-act="openDetail"]').evaluateAll((els) => els.map((el) => el.title));
  await ui.act('homeNowType', 'manga').click();
  const [first, last] = await titles();
  await ui.act('incProgress', undefined, now).last().click();
  await section(page, 'top').getByText('Last Train to Hoshimi').click();
  await ui.act('backView').click();
  await ui.settle();
  const back = await titles();
  expect(back).toEqual([last, first]); // the one counted last leads
  await now.getByRole('button', { name: `+1 for ${first}` }).click();
  await ui.settle();
  expect(await titles()).toEqual(back);
});

test('Stats and Year in Review lead back to where they were opened', async ({ ui, page }) => {
  await ui.openHome();
  for (const [tab, title] of [['home', 'Home'], ['profile', 'Tester']]) {
    await ui.nav(tab);
    for (const open of ['openInsights', 'openReview']) {
      await ui.act(open).click();
      await ui.act('backInsights').click();
      await expect(page.getByRole('heading', { name: title, exact: true })).toBeVisible();
    }
  }
});

test("logging out clears the last account's stats", async ({ ui, page }) => {
  await ui.openHome();
  await expect(section(page, 'stats')).toContainText('Your anime average');
  /* global _homeStats */
  await page.evaluate(() => H.disconnect());
  expect(await page.evaluate(() => _homeStats)).toBe('');
});

test('a title opened from Home leads back to it', async ({ ui, page }) => {
  await ui.openHome();
  await section(page, 'top').getByText('Last Train to Hoshimi').click();
  await expect(page.getByRole('heading', { name: 'Last Train to Hoshimi', exact: true })).toBeVisible();
  await ui.act('backView').click();
  await expect(page.getByRole('heading', { name: 'Home', exact: true })).toBeVisible();
  await ui.act('openSeason', 'airing').click();
  await expect(page.locator('#main-scroll')).toContainText('Paper Comets');
  await ui.act('backSeasonPage').click();
  await expect(page.getByRole('heading', { name: 'Home', exact: true })).toBeVisible();
});

test('ranking manga from Home ranks manga', async ({ ui, page }) => {
  await ui.openHome();
  await ui.act('homeRank', 'manga:openBacklog').click();
  await expect(page.locator('#main-scroll')).toContainText('Cinder Alphabet');
  await expect(page.locator('#main-scroll')).not.toContainText('Rooftop Astronomers');
});

test('the daily duel can be answered on Home', async ({ ui, page }) => {
  await ui.openHome();
  const daily = section(page, 'daily');
  await daily.locator('.daily-duel[data-media-type="anime"]').click();
  await ui.act('dailyPick', 'anime:tie', daily).click();
  await expect(daily.locator('[data-media-type="anime"]')).toContainText('1-day streak');
  await expect(daily.locator('[data-media-type="manga"]')).toContainText('Which has the better');
});

test('Ctrl+K opens Home, and Customize from any page', async ({ ui, page }) => {
  await ui.open();
  await page.keyboard.press('Control+k');
  await page.locator('#in-palette').fill('customize home');
  await page.keyboard.press('Enter');
  expect(await listed(page)).toEqual(ALL);
  // The Home tab leads back to the page itself.
  await ui.nav('home');
  await expect.poll(() => shown(page)).toEqual(filled(ALL));
});

// The page slides in, which would be measured along.
const slidIn = (page) => expect.poll(() => page.locator('#main-scroll').evaluate((el) => el.getAnimations({ subtree: true }).length)).toBe(0);

// The air dates come in late, and with them three sections. Gives what lets them in.
async function openWithoutDates(ui, page) {
  await page.setViewportSize({ width: 1000, height: 700 });
  const dates = /\/upcoming(\/|$)/;
  let answer;
  const late = new Promise((done) => { answer = done; });
  await page.route(dates, async (route) => { await late; await route.continue(); });
  await page.goto(ui.url);
  await expect(section(page, 'stats')).toBeVisible();
  await expect.poll(() => [...ui.loading].filter((r) => !dates.test(r.url())).length).toBe(0);
  await expect(section(page, 'airing')).toHaveCount(0);
  await slidIn(page);
  return async () => {
    answer();
    await expect(section(page, 'airing')).toHaveCount(1);
    await expect(section(page, 'stalled')).toHaveCount(1);
    await ui.settle();
  };
}
const scrolled = (page) => page.locator('#main-scroll').evaluate((el) => el.scrollTop);

test('what you look at stays in place when a section appears above it', async ({ ui, page }) => {
  const dates = await openWithoutDates(ui, page);
  const top = () => section(page, 'top').evaluate((el) => Math.round(el.getBoundingClientRect().top));
  await page.locator('#main-scroll').evaluate((el) => { el.scrollTop += el.querySelector('[data-home="top"]').getBoundingClientRect().top - 60; });
  const [y, before] = [await top(), await scrolled(page)];
  expect(before).toBeGreaterThan(300);
  await dates();
  await expect.poll(top).toBe(y); // once it has faded in
  expect(await scrolled(page)).toBeGreaterThan(before + 100);
});

test('at the end of Home, what you look at stays in place when a section above it goes away', async ({ ui, page }) => {
  const dates = await openWithoutDates(ui, page);
  await dates();
  await slidIn(page);
  await page.locator('#main-scroll').evaluate((el) => { el.scrollTop = el.scrollHeight; });
  const top = () => section(page, 'stats').evaluate((el) => Math.round(el.getBoundingClientRect().top));
  const [y, before] = [await top(), await scrolled(page)];
  // As when the only stalled show was finished on AniList.
  await page.evaluate(() => {
    /* global _upcoming, render */
    _upcoming.stalled = [];
    render();
  });
  await expect(section(page, 'stalled')).toHaveCount(0);
  await expect.poll(top).toBe(y);
  expect(await scrolled(page)).toBeLessThan(before - 50);
});

test('at the top of Home, a new section moves the rest down', async ({ ui, page }) => {
  const dates = await openWithoutDates(ui, page);
  await dates();
  expect(await scrolled(page)).toBe(0);
});
