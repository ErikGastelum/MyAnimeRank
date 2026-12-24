// The rating stepper: what you set is what's saved here and on AniList.

const { test, expect } = require('../lib/test');

test('rates an anime on five criteria', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Quiet Signal');
  await ui.act('editCurrent').click();
  await expect(page.locator('#rs-stepnum')).toHaveText('Criterion 1 / 5');
  // Titles of the same genre to place it against.
  await expect(page.locator('#rs-anchor-list')).toContainText('Harbor of Glass');

  for (const value of [8, 7.5, 9, 6.5]) await ui.score(value);
  await expect(page.locator('#rs-label')).toHaveText('Enjoyment');
  await expect(page.locator('#rs-next-label')).toHaveText('Finish');
  // The buttons move it by half a point.
  await ui.act('nudge', '0.5', page.locator('#score-widget-track')).click();
  await expect(page.locator('#rs-score-track')).toHaveText('5.5');
  await expect(page.locator('#rs-overall')).toHaveText('7.3');
  await ui.score(8.5);

  await expect(ui.act('editCurrent')).toHaveText('Your score 7.9');
  await expect.poll(() => anilist.entry(1008)).toMatchObject({ score: 7.9, advanced: [8, 7.5, 9, 6.5, 8.5] });
  // Still there after the app is opened again.
  await ui.open();
  await ui.openTitle('Quiet Signal');
  await expect(ui.act('editCurrent')).toHaveText('Your score 7.9');
});

test('rates a manga on four', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('The Long Corridor', 'manga');
  await ui.act('editCurrent').click();
  await expect(page.locator('#rs-stepnum')).toHaveText('Criterion 1 / 4');
  for (const value of [9, 8, 7]) await ui.score(value);
  await ui.score(8);
  await expect(ui.act('editCurrent')).toHaveText('Your score 8.0');
  await expect.poll(() => anilist.entry(2005)).toMatchObject({ score: 8, advanced: [9, 8, 7, 8] });
});

test('leaving half way saves nothing', async ({ ui, anilist }) => {
  await ui.open();
  await ui.openTitle('Harbor of Glass');
  await ui.act('editCurrent').click();
  await ui.score(2);
  await ui.act('cancelRating').click();
  await expect(ui.act('editCurrent')).toHaveText('Your score 9.1');
  expect(anilist.saved).toEqual([]);
});

test("an overall copied from AniList isn't saved until every criterion is set", async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Ink and Ember');
  await ui.act('editCurrent').click();
  await expect(page.locator('#rs-score-track')).toHaveText('~7.0');
  await ui.score(9);
  await ui.act('gotoStep', 4).click();
  await ui.act('nextStep').click();
  await expect(page.locator('#rs-copied-note')).toContainText('Set every criterion to save (4 left)');
  await expect(page.locator('#rs-label')).toHaveText('Characters');
  expect(anilist.saved).toEqual([]);

  await ui.act('useCopiedCrit').click();
  await expect(page.locator('#rs-score-track')).toHaveText('7.0');
  await ui.act('nextStep').click();
  for (const value of [8, 8, 8]) await ui.score(value);
  await expect(ui.act('editCurrent')).toHaveText('Your score 8.0');
  await expect.poll(() => anilist.entry(1009)).toMatchObject({ score: 8, advanced: [9, 7, 8, 8, 8] });
});

test('goes through the unrated titles in one run', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.act('toggleLibMenu', 'Rank').click();
  await ui.act('startUnratedQueue').click();
  await expect(page.locator('#main-scroll')).toContainText('Rate unrated · 1 of 3');
  for (const value of [7, 7, 7, 7, 7]) await ui.score(value);
  await expect(page.locator('#main-scroll')).toContainText('2 of 3');
  await ui.act('queueSkip').click();
  await expect(page.locator('#main-scroll')).toContainText('3 of 3');
  await ui.act('queueSkip').click();
  await expect(page.locator('#main-scroll')).toContainText('Rated 1 · Skipped 2');
  await expect.poll(() => [1008, 1010, 1011].filter((id) => anilist.entry(id).score === 7).length).toBe(1);
});

test('an earlier score can be brought back', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Moth Parade');
  await ui.act('editCurrent').click();
  for (const value of [9, 9, 9, 9, 9]) await ui.score(value);
  await expect(ui.act('editCurrent')).toHaveText('Your score 9.0');
  await expect.poll(() => anilist.entry(1005).score).toBe(9);
  await ui.act('toggleScoreHistory').click();
  await ui.act('undoHistory').click();
  await expect(ui.act('editCurrent')).toHaveText('Your score 5.8');
  await expect(page.locator('#main-scroll')).toContainText('Restored to');
  await expect.poll(() => anilist.entry(1005)).toMatchObject({ score: 5.8, advanced: [5, 6, 6.5, 6, 5.5] });
});

test('Previous goes back, and the dial sets a score too', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Moth Parade');
  await ui.act('editCurrent').click();
  await ui.score(7);
  await expect(page.locator('#rs-label')).toHaveText('Characters');
  await ui.act('prevStep').click();
  await expect(page.locator('#rs-label')).toHaveText('Story');
  await expect(page.locator('#rs-score-track')).toHaveText('7.0');
  await ui.act('setVariant', 'dial').click();
  await ui.act('nudge', '0.5', page.locator('#score-widget-dial')).click();
  await expect(page.locator('#rs-score-dial')).toHaveText('7.5');
  await ui.placed(7.5);
  for (let i = 0; i < 5; i++) await ui.act('nextStep').click();
  await expect.poll(() => anilist.entry(1005).advanced).toEqual([7.5, 6, 6.5, 6, 5.5]);
});

test('compares with the same genre, or with everything', async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Last Train to Hoshimi');
  await ui.act('editCurrent').click();
  const near = page.locator('#rs-anchor-list');
  await page.locator('#rs-track-input').fill('8');
  await ui.act('setAnchorScope', 'genre').first().click();
  await expect(near).toContainText('Clockwork Orchard');
  await expect(near).not.toContainText('Salt and Thunder');
  await ui.act('setAnchorScope', 'all').first().click();
  await expect(near).toContainText('Salt and Thunder');
});

test('any earlier score can be brought back, not only the last', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Moth Parade');
  for (const value of [9, 7]) {
    await ui.act('editCurrent').click();
    for (let i = 0; i < 5; i++) await ui.score(value);
    await expect(ui.act('editCurrent')).toHaveText(`Your score ${value}.0`);
    await expect.poll(() => anilist.entry(1005).score).toBe(value);
  }
  await ui.act('toggleScoreHistory').click();
  // The oldest of the three.
  await ui.act('restoreHistory').last().click();
  await expect(ui.act('editCurrent')).toHaveText('Your score 5.8');
  await expect.poll(() => anilist.entry(1005).advanced).toEqual([5, 6, 6.5, 6, 5.5]);
});

test.describe('after a rewatch', () => {
  test.beforeEach(async ({ ui, page, anilist }) => {
    Object.assign(anilist.entry(1003), { status: 'REPEATING', progress: 11 });
    await ui.open();
    await ui.act('incProgress', undefined, ui.row('Clockwork Orchard')).click();
    await ui.isOpen('#modal-rerate');
    await expect(page.locator('#modal-rerate')).toContainText('Clockwork Orchard');
    await ui.settle();
  });

  test('it can be rated again', async ({ ui, page }) => {
    await ui.act('rerateNow', undefined, page.locator('#modal-rerate')).click();
    await expect(page.locator('#rs-stepnum')).toHaveText('Criterion 1 / 5');
  });

  test('keeping the scores settles it for good', async ({ ui, page }) => {
    await ui.act('rerateKeep', undefined, page.locator('#modal-rerate')).click();
    await ui.isClosed('#modal-rerate');
    await ui.settle();
    await ui.reload();
    await ui.openTitle('Clockwork Orchard');
    await expect(ui.act('editCurrent')).toHaveText('Your score 7.4');
    // The reminder on its page is gone too.
    await expect(page.locator('[data-act="rerateNow"][data-arg]')).toHaveCount(0);
  });
});

test('Rate all takes in a Pull on the way, and saves only what you change', async ({ ui, page, anilist }) => {
  await ui.open();
  let finishPull;
  const held = new Promise((ok) => { finishPull = ok; });
  await page.route('**/sync/pull', async (route) => { await held; await route.continue(); });
  await ui.openSettings();
  await ui.act('pull').click();
  await ui.act('closeProfileSettings').last().click();

  await ui.nav('manga');
  await ui.act('toggleLibMenu', 'Rank').click();
  await ui.act('startRateAll').click();
  // The one without a score comes first.
  const main = page.locator('#main-scroll');
  await expect(main).toContainText('The Long Corridor');
  await ui.act('queueSkip').click();
  await expect(main).toContainText('2 of 5');
  // Which one is next hangs on when it was last changed.
  const scored = { 'Harbor of Glass': 2001, 'Bone China': 2002, 'Kites Over Kanda': 2003, 'Seven Bells': 2004 };
  const title = main.getByText(new RegExp(`^(${Object.keys(scored).join('|')})$`)).first();
  anilist.edit(scored[await title.innerText()], { advanced: [5, 5, 5, 5], score: 5 });
  finishPull();
  await expect(page.locator('#rs-score-track')).toHaveText('5.0');
  for (let i = 0; i < 4; i++) await ui.act('nextStep').click();
  await expect(main).toContainText('3 of 5');
  await ui.settle();
  expect(anilist.saved).toEqual([]);
});
