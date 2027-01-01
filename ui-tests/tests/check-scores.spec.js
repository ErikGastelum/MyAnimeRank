// The "Check scores" tab of the cleanup page (PRD 4.54): titles whose score came
// in wrong from AniList in an older version, and which of the two is right.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const row = (page, title) => page.locator('[data-clean]').filter({ has: page.getByText(title, { exact: true }) });
const WRONG = { 1001: 4, 1003: 9.8, 1004: 5 };

// The app starts with the lists as they are, each overall the mean of its
// categories. Then AniList's own shows up, with nothing newer about the entry:
// what a Pull in an older version left behind.
async function openWrong(ui, page, anilist) {
  await ui.open();
  for (const [id, score] of Object.entries(WRONG)) anilist.entry(+id).score = score;
  await page.evaluate('H.pull()');
  await expect.poll(() => page.evaluate('library.filter((x) => x.score_check).length')).toBe(3);
}
async function openTab(ui, page) {
  await ui.act('toggleLibMenu', 'Rank').click();
  await expect(ui.act('openCleanup')).toContainText('3 scores to check');
  await ui.act('openCleanup').click();
  await expect(page.getByRole('tab', { name: 'Check scores 3' })).toHaveAttribute('aria-selected', 'true');
  await ui.settle();
}

test('each score is picked by hand, and both answers can be undone', async ({ ui, page, anilist }) => {
  await openWrong(ui, page, anilist);
  await openTab(ui, page);
  const first = row(page, 'Harbor of Glass'), second = row(page, 'Clockwork Orchard');
  await expect(first).toContainText('This app 9.1');
  await expect(first).toContainText('AniList 4.0');
  await isSound(ui);
  await isReadable(ui, 'check scores');
  expect(anilist.saved).toEqual([]);

  await first.getByRole('button', { name: /^Use AniList's 4.0/ }).click();
  await expect(first).toContainText('Done');
  await expect(first).toContainText('4.0');
  expect(anilist.saved).toEqual([]);

  await second.getByRole('button', { name: /^Keep 7.4/ }).click();
  await expect(second).toContainText('Done');
  await expect.poll(() => anilist.entry(1003).score).toBe(7.4);

  await second.getByText('Undo').click();
  await expect(second.getByRole('button', { name: /^Keep 7.4/ })).toBeVisible();
  await expect.poll(() => anilist.entry(1003).score).toBe(9.8);
  await first.getByText('Undo').click();
  await expect(first).toContainText('This app 9.1');
  expect(anilist.entry(1001).score).toBe(4);
});

test('all at once is one change, in Recent changes too', async ({ ui, page, anilist }) => {
  await openWrong(ui, page, anilist);
  await openTab(ui, page);
  await ui.act('cleanupTheirsAll').click();
  await expect(page.locator('[data-clean]').getByText('Done')).toHaveCount(3);
  await page.evaluate(() => {
    /* global H */
    H.openChanges();
  });
  await expect(page.getByText("AniList's score used for 3 titles")).toBeVisible();
  await ui.act('undoChange').first().click();
  await expect(page.getByText('Undone', { exact: true })).toBeVisible();
  await expect.poll(() => page.evaluate(() => {
    /* global library */
    return library.filter((x) => x.score_check).length;
  })).toBe(3);
  expect(Object.keys(WRONG).map((id) => anilist.entry(+id).score)).toEqual(Object.values(WRONG));
});

test('the tab is only there when a score needs checking', async ({ ui, page }) => {
  await ui.open();
  await ui.act('toggleLibMenu', 'Rank').click();
  await ui.act('openCleanup').click();
  await expect(page.getByRole('tab', { name: 'Scores' })).toBeVisible();
  await expect(page.getByRole('tab', { name: /Check scores/ })).toHaveCount(0);
});
