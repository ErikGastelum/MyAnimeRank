// Friend duels and recommendations: two apps with a library each, and nothing
// between them but the messages one copies and the other pastes.

const { DatabaseSync } = require('node:sqlite');
const { test: base, expect } = require('../lib/test');
const { AppServer } = require('../lib/server');
const { FRIENDS } = require('../lib/catalog');
const { isSound, isReadable } = require('../lib/looks');

const AIKO = FRIENDS[0];

const test = base.extend({
  /** Another computer, with Aiko signed in and their list in the library. */
  aiko: async ({ anilist, ui, page }, use) => {
    const app = new AppServer(anilist.url);
    await app.start();
    app.signIn();
    const db = new DatabaseSync(app.db, { timeout: 5000 });
    db.prepare('UPDATE anilist_auth SET anilist_user_id = ?, anilist_username = ?').run(AIKO.id, AIKO.name);
    db.close();
    await page.context().route(`${app.url}/**`, (route) => route.continue());
    const tab = await page.context().newPage();
    const theirs = new ui.constructor(tab, app.url);
    tab.on('pageerror', (e) => ui.errors.push(e.stack));
    tab.on('console', (m) => { if (m.type() === 'error') ui.errors.push(m.text()); });
    await use(theirs);
    await app.stop();
  },
});

const swap = async (ui) => {
  await ui.nav('social');
  await ui.act('openSocial', 'swap').click();
  await expect(ui.page.getByRole('heading', { name: 'Your duels' })).toBeVisible();
  await ui.settle();
};
const paste = async (ui, text) => {
  await swap(ui);
  await ui.page.locator('#in-swap').fill(text);
  await ui.act('openCode').click();
};
const message = (ui) => ui.page.locator('#in-code').inputValue();
const library = async (ui) => (await (await ui.page.request.get(`${ui.url}/library`)).json()).results;
/** Answers every pair with the title first in the alphabet, or the last. */
async function answer(ui, first, look = async () => {}) {
  const counter = ui.page.getByText(/^\d+ \/ \d+$/);
  const total = Number((await counter.innerText()).split(' / ')[1]);
  for (let i = 1; i <= total; i++) {
    await expect(counter).toHaveText(`${i} / ${total}`);
    if (i === 1) await look();
    const names = await Promise.all(['left', 'right'].map((side) => ui.act('fduelPick', side).locator('> div:nth-child(2)').innerText()));
    await ui.act('fduelPick', (names[0] < names[1]) === first ? 'left' : 'right').click();
  }
  return total;
}

test('a duel goes to a friend and back, and changes no score', async ({ ui, page, anilist, aiko }) => {
  test.slow();
  await ui.open();
  const before = await library(ui);
  await swap(ui);
  await ui.act('startFriendDuel', AIKO.id).click();
  await expect(page.getByRole('heading', { name: 'Friend duel with Aiko' })).toBeVisible();
  const total = await answer(ui, true, () => isSound(ui));
  expect(total).toBeGreaterThan(3);
  await expect(page.getByText("Waiting for Aiko's answers.")).toBeVisible();
  await isSound(ui);
  await ui.act('copyCode').click();
  await expect(page.locator('#code-copied')).toContainText('Copied');
  const challenge = await message(ui);
  expect(challenge.length).toBeLessThan(400);

  await aiko.open();
  const theirs = await library(aiko);
  await paste(aiko, `fwd:\n${challenge}\n`);
  await expect(aiko.page.getByRole('heading', { name: 'Friend duel with Tester' })).toBeVisible();
  // Tester's picks don't show before Aiko's own are in.
  await expect(aiko.page.locator('#main-scroll')).toContainText("Tester already answered these. You'll see their picks after yours.");
  // Leaving keeps the duel to answer later.
  await aiko.act('fduelExit').click();
  await expect(aiko.page.getByText('Tester challenged you')).toBeVisible();
  await aiko.act('openDuelRow').click();
  // All the same but the first, which Aiko can't say.
  await aiko.page.keyboard.press('s');
  const counter = aiko.page.getByText(/^\d+ \/ \d+$/);
  for (let i = 2; i <= total; i++) {
    await expect(counter).toHaveText(`${i} / ${total}`);
    const names = await Promise.all(['left', 'right'].map((side) => aiko.act('fduelPick', side).locator('> div:nth-child(2)').innerText()));
    await aiko.page.keyboard.press((names[0] < names[1]) === (i > 2) ? 'ArrowLeft' : 'Shift+ArrowRight');
  }
  const result = `You agreed on ${total - 2} of ${total - 1}`;
  await expect(aiko.page.getByText(result)).toBeVisible();
  await expect(aiko.page.getByText("Tester: can't say")).toHaveCount(0);
  await expect(aiko.page.getByText("You: can't say")).toHaveCount(1);
  await isSound(aiko);
  await isReadable(aiko, 'the result');

  await paste(ui, await message(aiko));
  await expect(page.getByText(result)).toBeVisible();
  await expect(page.locator('.fduel-row')).toHaveCount(total);
  await expect(page.locator('.fduel-row').getByText('Agreed')).toHaveCount(total - 2);
  await expect(page.locator('.fduel-row').getByText('Split')).toHaveCount(1);
  await expect(page.getByText("Aiko: can't say")).toHaveCount(1);
  await page.setViewportSize({ width: 900, height: 600 });
  await isSound(ui);

  // A title opens, and Back is the result again.
  await ui.act('openRelation').first().click();
  await ui.act('backView').click();
  await expect(page.getByText(result)).toBeVisible();
  await ui.act('fduelExit').click();
  await expect(page.getByText(`${result} with Aiko`)).toBeVisible();
  await isSound(ui);
  // Still there after a restart, and gone once removed.
  await ui.reload();
  await swap(ui);
  await expect(page.getByText(`${result} with Aiko`)).toBeVisible();
  await ui.act('removeDuel').click();
  await expect(page.getByText('None yet. Pick a friend above')).toBeVisible();

  expect((await library(ui)).map((m) => [m.id, m.status, m.rating])).toEqual(before.map((m) => [m.id, m.status, m.rating]));
  expect((await library(aiko)).map((m) => [m.id, m.status, m.rating])).toEqual(theirs.map((m) => [m.id, m.status, m.rating]));
  expect(anilist.saved).toEqual([]);
});

test('a comparison starts a duel in its media type, and leads back', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('social');
  await ui.act('openSocial', 'friends').click();
  await ui.act('openCompare', AIKO.id).click();
  await ui.act('startFriendDuel').click();
  await expect(ui.act('fduelPick', 'left')).toBeVisible();
  await page.keyboard.press('ArrowLeft');
  await expect(page.getByText(/^2 \/ /)).toBeVisible();
  await page.keyboard.press('Backspace');
  await expect(page.getByText(/^1 \/ /)).toBeVisible();
  await ui.act('fduelExit').click();
  await expect(page.getByRole('heading', { name: 'You vs Aiko' })).toBeVisible();
  // One manga in common isn't enough for a pair.
  await ui.act('setCompareType', 'manga').click();
  await ui.act('startFriendDuel').click();
  await expect(page.locator('#main-scroll')).toContainText('This needs at least two manga');
  await isSound(ui);
});

test('skipping every pair sends nothing', async ({ ui, page }) => {
  ui.expectError(/422/);
  await ui.open();
  await swap(ui);
  await ui.act('startFriendDuel', AIKO.id).click();
  const total = Number((await page.getByText(/^1 \/ \d+$/).innerText()).split(' / ')[1]);
  for (let i = 1; i <= total; i++) {
    await expect(page.getByText(`${i} / ${total}`, { exact: true })).toBeVisible();
    await page.keyboard.press('s');
  }
  await expect(page.getByRole('alert')).toContainText('You skipped every pair');
  await ui.act('fduelRetry').click();
  await expect(ui.act('fduelPick', 'left')).toBeVisible();
});

test('a recommendation arrives with its note, and is added only when asked', async ({ ui, page, anilist, aiko }) => {
  await ui.open();
  await ui.openTitle('Quiet Signal');
  await ui.act('openRecommend').click();
  const dialog = page.getByRole('dialog', { name: 'Recommend to a friend' });
  await expect(dialog).toContainText('Recommend Quiet Signal');
  const note = 'Watch it <img src=x onerror=alert(1)> 🔥\n\n__Trust__ me';
  await page.locator('#in-recnote').fill('x'.repeat(281));
  await expect(page.locator('#rec-count')).toHaveText('1 too many');
  await ui.act('makeRecommend').click();
  await expect(page.locator('#in-code')).toHaveCount(0);
  await page.locator('#in-recnote').fill(note);
  await isSound(ui);
  // Closing it by accident keeps what was typed.
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await ui.act('openRecommend').click();
  await expect(page.locator('#in-recnote')).toHaveValue(note);
  await ui.act('makeRecommend').click();
  const text = await message(ui);
  expect(text).toMatch(/^Tester recommends the anime Quiet Signal\./);
  await isSound(ui);

  await aiko.open();
  await paste(aiko, text);
  await expect(aiko.page.getByRole('status')).toContainText('Tester recommends Quiet Signal');
  // As typed: no markup of any kind comes to life.
  expect(await aiko.page.locator('.rec-note').innerText()).toBe(note);
  await expect(aiko.page.locator('.rec-note *')).toHaveCount(0);
  await isSound(aiko);
  await isReadable(aiko, 'a recommendation');
  await aiko.page.setViewportSize({ width: 900, height: 600 });
  await isSound(aiko);
  expect((await library(aiko)).some((m) => m.anilist_id === 1008)).toBe(false);
  expect(anilist.saved).toEqual([]);

  await aiko.act('addRec').click();
  await expect(aiko.page.getByText('On your list: Planning')).toBeVisible();
  expect((await library(aiko)).find((m) => m.anilist_id === 1008).status).toBe('planning');
  await aiko.act('removeRec').click();
  await expect(aiko.page.getByText('Nothing yet. To recommend')).toBeVisible();
  expect((await library(aiko)).some((m) => m.anilist_id === 1008)).toBe(true);
});

test("a title that isn't in the library can be recommended too", async ({ ui, page }) => {
  await ui.open();
  await ui.nav('discover');
  await ui.act('openDiscover', 1021).first().click();
  await ui.act('openRecommend').click();
  await ui.act('makeRecommend').click();
  expect(await message(ui)).toMatch(/^Tester recommends the anime Lantern Keepers\. To add it/);
  // Your own code isn't for you.
  const own = await message(ui);
  await page.keyboard.press('Escape');
  ui.expectError(/409|422/);
  await paste(ui, own);
  await expect(page.getByRole('alert')).toContainText('a recommendation you made');
  // What was pasted stays, to look at or fix.
  await expect(page.locator('#in-swap')).toHaveValue(own);
  for (const [text, says] of [['hello', "There's no code in that"], [own.slice(0, -5), 'incomplete'], [own.replace('MAR-1-', 'MAR-7-'), 'Update the app']]) {
    await page.locator('#in-swap').fill(text);
    await ui.act('openCode').click();
    await expect(page.getByRole('alert')).toContainText(says);
  }
});
