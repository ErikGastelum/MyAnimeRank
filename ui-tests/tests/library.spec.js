// The Anime and Manga tabs, and changing a title from them.

const { test, expect } = require('../lib/test');

const titles = (ui) => ui.act('openDetail').evaluateAll((rows) => rows.map((r) => r.querySelector('img')?.alt));

test('sorts, filters and searches', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('manga');
  await ui.unfold('manga:completed');
  await ui.unfold('manga:reading');
  await expect.poll(() => titles(ui)).toEqual(['Harbor of Glass', 'Bone China', 'Kites Over Kanda']);

  await ui.act('toggleLibMenu', 'Sort').click();
  await ui.act('setLibSort', 'title').click();
  await expect.poll(() => titles(ui)).toEqual(['Bone China', 'Harbor of Glass', 'Kites Over Kanda']);

  await ui.act('toggleLibMenu', 'Filter').click();
  await ui.act('setLibGenre', 'Drama').click();
  await expect(page.getByText('Filter: Drama')).toBeVisible();
  await ui.act('toggleLibMenu', 'Filter').click();
  await page.locator('#in-libSearch').fill('kan');
  await expect.poll(() => titles(ui)).toEqual(['Kites Over Kanda']);

  await page.locator('#in-libSearch').fill('zzz');
  await ui.act('clearLibSearch').click();
  await expect.poll(() => titles(ui)).toEqual(['Bone China', 'Harbor of Glass', 'Kites Over Kanda']);
});

test('+1 reaches AniList, and the last episode completes the title', async ({ ui, anilist }) => {
  await ui.open();
  await ui.act('incProgress', undefined, ui.row('Paper Comets')).click();
  await expect(ui.row('Paper Comets')).toContainText('4 / 12 eps');
  await expect.poll(() => anilist.entry(1010)).toMatchObject({ progress: 4, status: 'CURRENT' });

  await ui.act('incProgress', undefined, ui.row('Nine Lives of Mio')).click();
  await expect(ui.row('Nine Lives of Mio')).toHaveCount(0);
  await expect.poll(() => anilist.entry(1011)).toMatchObject({ progress: 12, status: 'COMPLETED' });
  expect(anilist.entry(1011).completedAt.year).not.toBeNull();
});

test('status and progress change from the title page', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  await ui.act('toggleStatusEditor').click();
  await ui.act('setStatus', 'paused').click();
  await expect(ui.act('toggleStatusEditor')).toHaveText('Paused');
  await ui.act('toggleProgressEditor').click();
  await page.locator('#in-dprogress').fill('7');
  await page.locator('#in-dprogress').press('Enter');
  await expect(ui.act('toggleProgressEditor')).toHaveText('7 / 12 eps');
  await expect.poll(() => anilist.entry(1010)).toMatchObject({ progress: 7, status: 'PAUSED' });

  // The box is still open, for its buttons.
  await ui.act('dDecProgress').click();
  await ui.act('dDecProgress').click();
  await ui.act('dIncProgress').click();
  await expect(ui.act('toggleProgressEditor')).toHaveText('6 / 12 eps');
  await expect.poll(() => anilist.entry(1010).progress).toBe(6);
});

test('a rewatch asks before it resets the progress', async ({ ui, anilist }) => {
  await ui.open();
  await ui.openTitle('Clockwork Orchard');
  const rewatch = async () => {
    await ui.act('toggleStatusEditor').click();
    await ui.act('setStatus', 'rewatching').click();
    await ui.isOpen('#modal-rewatch');
  };
  await rewatch();
  await ui.act('rewatchCancel').last().click();
  await ui.isClosed('#modal-rewatch');
  await expect(ui.act('toggleProgressEditor')).toHaveText('12 / 12 eps');

  await rewatch();
  await ui.act('rewatchConfirm').click();
  await expect(ui.act('toggleProgressEditor')).toHaveText('0 / 12 eps');
  await expect.poll(() => anilist.entry(1003)).toMatchObject({ progress: 0, status: 'REPEATING' });
});

test('Search and Discover offer the closest titles for a name with a wrong word', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('discover');
  await ui.act('openDiscoverSearch').click();
  await page.locator('#in-dquery').fill('lantern keeperz');
  await expect(page.locator('#modal-search .near-note')).toContainText('Nothing matches “lantern keeperz” exactly');
  await expect(ui.act('openImport', 1022)).toBeVisible();
  await page.keyboard.press('Escape');
  await ui.nav('anime');
  await ui.act('openSearch').click();
  await page.locator('#in-query').fill('lantrn keepers');
  await expect(page.locator('.near-note')).toBeVisible();
  await expect(ui.act('openImport', 1022)).toBeVisible();
  await page.locator('#in-query').fill('no such show');
  await expect(page.getByText('no titles match "no such show"')).toBeVisible();
  await expect(page.locator('.near-note')).toHaveCount(0);
});

test('the Search page keeps its own results when Discover is searched', async ({ ui, page }) => {
  await ui.open();
  await ui.act('openSearch').click();
  await page.locator('#in-query').fill('tin whale');
  await expect(ui.act('openImport', 1023)).toBeVisible();
  await ui.nav('discover');
  await ui.act('openDiscoverSearch').click();
  await page.locator('#in-dquery').fill('lantrn keepers');
  await expect(page.locator('.near-note')).toBeVisible();
  // Added from the dialog, it's the dialog's title.
  await ui.act('openImport', 1022).click();
  await expect(ui.act('confirmAdd')).toBeVisible();
  await page.keyboard.press('Escape');
  await page.keyboard.press('Escape');
  await ui.nav('anime');
  await ui.act('openSearch').click();
  await expect(page.getByText('1 catalog results')).toBeVisible();
  await expect(ui.act('openImport', 1023)).toBeVisible();
  await expect(ui.act('openImport', 1022)).toHaveCount(0);
  await expect(page.locator('.near-note')).toHaveCount(0);
  // Opened from Manga, the same words are looked up among manga.
  await ui.nav('manga');
  await ui.act('openSearch').click();
  await expect(ui.act('openImport', 1023)).toHaveCount(0);
  await expect(page.getByText('no titles match "tin whale"')).toBeVisible();
});

test('adds a title found on AniList, then removes it', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.act('openSearch').click();
  await page.locator('#in-query').fill('tin whale');
  await ui.act('openImport', 1023).click();
  await ui.act('setImportStatus', 'watching').click();
  await ui.act('confirmAdd').click();
  await expect(ui.row('Tin Whale')).toBeVisible();
  await expect.poll(() => anilist.entry(1023)?.status).toBe('CURRENT');

  await ui.row('Tin Whale').click();
  await ui.act('toggleDetailMenu').click();
  // The app looks at a title again shortly after a change; this one is gone by then.
  ui.expectError(/status of 404|push check failed: .* 404/);
  await ui.act('deleteCurrent').click();
  await expect(page.getByRole('heading', { name: 'Your Anime' })).toBeVisible();
  await expect(ui.row('Tin Whale')).toHaveCount(0);
  expect(anilist.entry(1023)).toBeUndefined();
});

test('dragging a title up suggests scores, and applies them', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.unfold('anime:completed');
  // 8.0, dropped on the top half of the 9.1 above it.
  await ui.row('Salt and Thunder').dragTo(ui.row('Harbor of Glass'), { targetPosition: { x: 200, y: 8 } });
  await expect(page.getByRole('heading', { name: 'Move it here?' })).toBeVisible();
  await expect(page.locator('#main-scroll')).toContainText('You put it at the top, above Harbor of Glass (9.1).');
  expect(anilist.saved).toEqual([]);
  await ui.act('reorderApply').click();
  await ui.act('reorderExit').last().click();
  await expect.poll(async () => (await titles(ui)).filter((t) => ['Salt and Thunder', 'Harbor of Glass'].includes(t))).toEqual(['Salt and Thunder', 'Harbor of Glass']);
  await expect.poll(() => anilist.entry(1004).score).toBeGreaterThan(9);
});

test('filters by year', async ({ ui }) => {
  await ui.open();
  await ui.unfold('anime:completed');
  await ui.act('toggleLibMenu', 'Filter').click();
  await ui.act('setLibYear', 2017).click();
  await expect.poll(() => titles(ui)).toEqual(['Last Train to Hoshimi']);
});

test('dates and favorites reach AniList', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Clockwork Orchard');
  await page.getByRole('tab', { name: 'Tags & details' }).click();
  await page.locator('[data-change="setStartedAt"]').fill('2020-02-03');
  await expect.poll(() => anilist.entry(1003).startedAt).toEqual({ year: 2020, month: 2, day: 3 });
  await ui.settle();
  await page.locator('[data-change="setCompletedAt"]').fill('2020-03-04');
  await expect.poll(() => anilist.entry(1003)).toMatchObject({
    startedAt: { year: 2020, month: 2, day: 3 }, completedAt: { year: 2020, month: 3, day: 4 },
  });
  await ui.settle();
  await ui.act('toggleFav').click();
  await expect.poll(() => anilist.favourites.anime).toEqual([1001, 1003]);
});

test('leaving while the new scores are being applied still shows them', async ({ ui, page }) => {
  await ui.open();
  await ui.unfold('anime:completed');
  await ui.row('Salt and Thunder').dragTo(ui.row('Harbor of Glass'), { targetPosition: { x: 200, y: 8 } });
  let answer;
  const held = new Promise((ok) => { answer = ok; });
  await page.route('**/reorder/apply', async (route) => { await held; await route.continue(); });
  await ui.act('reorderApply').click();
  await expect(page.locator('#main-scroll')).toContainText('Updating scores');
  await ui.act('reorderExit').click();
  await expect(ui.row('Harbor of Glass')).toBeVisible();
  answer();
  await expect.poll(async () => (await titles(ui)).filter((t) => ['Salt and Thunder', 'Harbor of Glass'].includes(t))).toEqual(['Salt and Thunder', 'Harbor of Glass']);
});

test('a change you untick after dragging is left out', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.act('toggleLibMenu', 'Sort').click();
  await ui.act('setLibSort', 'story').click();
  await ui.unfold('anime:completed');
  // Between an 8.0 and a 7.5 for Story, half a point apart, so another title has to make room.
  await ui.row('Moth Parade').dragTo(ui.row('Clockwork Orchard'), { targetPosition: { x: 200, y: 8 } });
  await expect(page.getByRole('heading', { name: 'Move it here?' })).toBeVisible();
  const changes = ui.act('reorderToggle');
  await expect(changes).toHaveCount(2);
  await changes.filter({ hasNot: page.getByText('Moth Parade', { exact: true }) }).click();
  await ui.act('reorderApply').click();
  await expect(page.locator('#main-scroll')).toContainText('Updated 1 title.');
  await expect.poll(() => anilist.saved.map((s) => s.mediaId)).toEqual([1005]);
});
