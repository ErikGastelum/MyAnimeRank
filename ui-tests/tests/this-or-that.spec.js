// This or That?, and the games built like it. Which pairs come up is the
// backend's choice, so these look at what's on screen before they pick.

const { test, expect } = require('../lib/test');
const { MEDIA, ENTRIES, ANIME_CATEGORIES } = require('../lib/catalog');

const nameOf = (id) => { const { title } = MEDIA.find((m) => m.id === id); return title.english ?? title.romaji; };
const ANIME = ENTRIES.filter(([id, , , scores]) => id < 2000 && Array.isArray(scores));

const startRound = async (ui) => {
  await ui.open();
  await ui.act('toggleLibMenu', 'Rank').click();
  await ui.act('openDuel').click();
  await expect(ui.act('duelPick', 'left')).toBeVisible();
};

/** The pair on screen: each side's title, and its score on the criterion asked about. */
async function pairOnScreen(ui) {
  const asked = await ui.page.getByText('Which has the better', { exact: true }).locator('xpath=following-sibling::*[1]').innerText();
  const criterion = ANIME_CATEGORIES.indexOf(asked);
  expect(criterion, `the category "${asked}"`).not.toBe(-1);
  const side = async (arg) => {
    const card = await ui.act('duelPick', arg).first().innerText();
    // Longest name first: one title's name starts with another's.
    const [id, , , scores] = ANIME.toSorted((a, b) => nameOf(b[0]).length - nameOf(a[0]).length).find(([x]) => card.includes(nameOf(x)));
    return { id, score: scores[criterion] };
  };
  return { left: await side('left'), right: await side('right') };
}

/** Says the lower-scored title is way better until the round ends. Returns how many it asked. */
async function disagreeWithEverything(ui) {
  const { page } = ui;
  const counter = page.getByText(/^\d+ \/ \d+$/);
  const [, total] = (await counter.innerText()).split(' / ').map(Number);
  for (let i = 1; i <= total; i++) {
    await expect(counter).toHaveText(`${i} / ${total}`);
    const { left, right } = await pairOnScreen(ui);
    await ui.act('duelPickMargin', `${left.score <= right.score ? 'left' : 'right'}:way`).click();
  }
  await expect(page.getByText('Suggested changes')).toBeVisible();
  return total;
}

test('picks against your scores suggest changes; only the ones left ticked are applied', async ({ ui, page, anilist }) => {
  await startRound(ui);
  const total = await disagreeWithEverything(ui);
  await expect(page.getByText(`0 of ${total} picks matched your scores.`)).toBeVisible();
  expect(anilist.saved).toEqual([]);

  // Leave out all but the first, and set that one yourself.
  const rows = ui.act('duelToggle');
  const count = await rows.count();
  expect(count).toBeGreaterThan(1);
  for (let i = 1; i < count; i++) await rows.nth(i).click({ position: { x: 5, y: 5 } });
  await expect(ui.act('duelApply')).toHaveText('Apply 1 change');
  const lines = (await rows.first().innerText()).split('\n').map((line) => line.trim());
  const [, label, from, to] = lines.join(' ').match(/(Story|Characters|Animation|Audio|Enjoyment) ([\d.]+) → ([\d.]+)/);
  // The title is a line of its own; the reasons under it name other titles.
  const [id, , , scores] = ANIME.find(([x]) => lines.includes(nameOf(x)));
  const criterion = ANIME_CATEGORIES.indexOf(label);
  expect(Number(from)).toBe(scores[criterion]);
  const step = Number(to) >= 10 ? -0.5 : 0.5;
  await ui.act('duelAdjust', `0:${step}`).click();
  const mine = Number(to) + step;
  await expect(rows.first()).toContainText(`Suggested ${to}`);
  await ui.act('duelAdjust', '0:0').click();
  await expect(rows.first()).toContainText(`→ ${to}`);
  await ui.act('duelAdjust', `0:${step}`).click();

  await ui.act('duelApply').click();
  await expect(page.getByText('Updated 1 title.')).toBeVisible();
  const expected = scores.with(criterion, mine);
  await expect.poll(() => anilist.entry(id).advanced).toEqual(expected);
  expect(new Set(anilist.saved.map((s) => s.mediaId))).toEqual(new Set([id]));

  await ui.act('duelExit').last().click();
  await ui.openTitle(nameOf(id));
  const overall = Math.round(expected.reduce((a, b) => a + b) * 2) / 10;
  await expect(ui.act('editCurrent')).toHaveText(`Your score ${overall.toFixed(1)}`);
});

test('discarding a round changes nothing', async ({ ui, page, anilist }) => {
  await startRound(ui);
  await disagreeWithEverything(ui);
  await ui.act('duelExit').last().click();
  await expect(page.getByRole('heading', { name: 'Your Anime' })).toBeVisible();
  await ui.unfold('anime:completed');
  for (const [title, score] of [['Harbor of Glass', '9.1'], ['Moth Parade', '5.8'], ['Salt and Thunder', '8.0']]) {
    await expect(ui.row(title)).toContainText(score);
  }
  expect(anilist.saved).toEqual([]);
});

test('works from the keyboard, with undo', async ({ ui, page }) => {
  await startRound(ui);
  const counter = page.getByText(/^\d+ \/ \d+$/);
  for (const [key, at] of [['ArrowLeft', 2], ['Shift+ArrowRight', 3], ['ArrowDown', 4], ['s', 5], ['Backspace', 4], ['Alt+ArrowLeft', 5]]) {
    await page.keyboard.press(key);
    await expect(counter).toHaveText(new RegExp(`^${at} / `));
  }
  await ui.act('duelFinish').click();
  // Four picks, one of them undone and answered again; none skipped in the end.
  await expect(page.getByText(/^\d of 4 picks matched your scores\.$/)).toBeVisible();
});

test('one pick moves its own two titles, the right way', async ({ ui }) => {
  await startRound(ui);
  const { left, right } = await pairOnScreen(ui);
  const [side, winner, loser] = left.score <= right.score ? ['left', left, right] : ['right', right, left];
  await ui.act('duelPickMargin', `${side}:way`).click();
  await ui.act('duelFinish').click();
  const row = ui.act('duelToggle');
  await expect(row).toHaveCount(1);
  const lines = (await row.innerText()).split('\n').map((line) => line.trim());
  const [, from, to] = lines.join(' ').match(/ ([\d.]+) → ([\d.]+)/).map(Number);
  // Either the one you picked goes up, or the other comes down.
  expect(lines).toContain(nameOf(to > from ? winner.id : loser.id));
});

/** Answers one pair each time, then checks what was sent: { left, right or tie, margin }. */
async function sendsAsGiven(ui, answers) {
  const { page } = ui;
  await startRound(ui);
  const { results } = await (await page.request.get(`${ui.url}/library`)).json();
  const idHere = (anilistId) => results.find((m) => m.anilist_id === anilistId).id;
  const counter = page.getByText(/^\d+ \/ \d+$/);
  const given = [];
  for (const [answer, side, margin = 'slightly'] of answers) {
    const pair = await pairOnScreen(ui);
    const before = await counter.innerText();
    await answer();
    await expect(counter).not.toHaveText(before);
    if (side === 'undo') given.pop();
    else given.push(pair[side] ? { winner: idHere(pair[side].id), margin } : { result: side });
  }
  const sent = page.waitForRequest('**/duel/answers');
  await ui.act('duelFinish').click();
  const body = (await sent).postDataJSON();
  expect(body.answers.map(({ a_id, b_id, result, margin }) => (
    result === 'a' || result === 'b' ? { winner: result === 'a' ? a_id : b_id, margin } : { result }))).toEqual(given);
}

test('each answer is sent as given', async ({ ui }) => {
  const click = (action, arg) => () => ui.act(action, arg).first().click();
  await sendsAsGiven(ui, [
    [click('duelPick', 'left'), 'left'],
    [click('duelPick', 'right'), 'right'],
    [click('duelUndo'), 'undo'],
    [click('duelPickMargin', 'left:clearly'), 'left', 'clearly'],
    [click('duelPickMargin', 'right:way'), 'right', 'way'],
    [click('duelPick', 'tie'), 'tie'],
  ]);
});

test('the arrow keys answer for their own side', async ({ ui, page }) => {
  const press = (key) => () => page.keyboard.press(key);
  await sendsAsGiven(ui, [
    [press('ArrowLeft'), 'left'],
    [press('ArrowRight'), 'right'],
    [press('Shift+ArrowLeft'), 'left', 'clearly'],
    [press('Alt+ArrowRight'), 'right', 'way'],
    [press('ArrowDown'), 'tie'],
  ]);
});

test('a manga round asks about manga', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('manga');
  await ui.act('toggleLibMenu', 'Rank').click();
  await ui.act('openDuel').click();
  const manga = ENTRIES.filter(([id, , , scores]) => id > 2000 && scores).map(([id]) => nameOf(id));
  const counter = page.getByText(/^\d+ \/ \d+$/);
  const total = Number((await counter.innerText()).split(' / ')[1]);
  expect(total).toBeGreaterThan(1);
  for (let i = 1; i <= total; i++) {
    await expect(counter).toHaveText(`${i} / ${total}`);
    for (const side of ['left', 'right']) {
      const card = await ui.act('duelPick', side).first().innerText();
      expect(manga.some((name) => card.includes(name)), card).toBe(true);
    }
    await ui.act('duelPick', 'left').first().click();
  }
});

test('the daily duel takes one answer a day', async ({ ui, page }) => {
  await ui.open();
  await ui.act('dailyToggle', 'anime').first().click();
  await ui.act('dailyPick', 'anime:tie').click();
  await expect(page.locator('.daily-duel')).toContainText(/Your pick matches your scores|Your pick disagrees|Noted/);
  await ui.reload();
  await expect(page.locator('.daily-duel')).toContainText('Done for today');
});

test("the daily duel's change is applied", async ({ ui, page, anilist }) => {
  await ui.open();
  const { pair } = await (await page.request.get(`${ui.url}/daily?media_type=anime`)).json();
  const { results } = await (await page.request.get(`${ui.url}/library`)).json();
  const [a, b] = [pair.a, pair.b].map(({ id }) => results.find((m) => m.id === id));
  await ui.act('dailyToggle', 'anime').first().click();
  await ui.act('dailyPick', `anime:${a.rating[pair.criterion] <= b.rating[pair.criterion] ? 'a' : 'b'}:way`).click();
  await ui.act('dailyApply').click();
  await expect(page.locator('.daily-duel')).toContainText('Score updated.');
  await expect.poll(() => anilist.saved.length).toBe(1);
  const [{ mediaId, advancedScores }] = anilist.saved;
  expect([a.anilist_id, b.anilist_id]).toContain(mediaId);
  expect(advancedScores).not.toEqual(ENTRIES.find(([id]) => id === mediaId)[3]);
});

test('ranking the backlog orders Planning and touches nothing else', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.act('toggleLibMenu', 'Rank').click();
  await ui.act('openBacklog').click();
  await ui.act('backlogStart').click();
  // The Umbrella Court always wins; the rest are even.
  const list = page.getByText(/^Order updated from \d+ picks?\.$/);
  while (!(await list.isVisible())) {
    const card = ui.act('backlogPick').filter({ hasText: 'The Umbrella Court' });
    const counter = page.getByText(/^\d+ \/ \d+$/);
    const before = await counter.innerText();
    await ((await card.count()) ? card : ui.act('backlogPick', 'tie')).click();
    await expect(counter.filter({ hasText: before })).toHaveCount(0);
    await expect(ui.act('backlogPick', 'tie').or(list)).toBeVisible();
  }
  await expect(ui.act('openDetail').filter({ hasText: '#1' })).toContainText('The Umbrella Court');
  await ui.act('backlogExit').click();
  await ui.unfold('anime:planning');
  await expect(ui.row('The Umbrella Court')).toContainText('#1');
  expect(anilist.saved).toEqual([]);
});

test('guessing the exact community score is worth 100 points', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('discover');
  await ui.act('openGuess').click();
  const title = await page.locator('#guess-title').innerText();
  const { averageScore } = MEDIA.find((m) => m.type === 'ANIME' && nameOf(m.id) === title);
  await page.locator('#guess-input').fill(String(averageScore / 10));
  await ui.act('guessLock').click();
  await expect(page.locator('#guess-actual')).toHaveText((averageScore / 10).toFixed(1));
  await expect(page.locator('#guess-points')).toHaveText('+100');
});
