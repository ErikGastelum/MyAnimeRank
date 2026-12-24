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
