// Time left (PRD 4.62): how long a show takes from where you are to its end.
// Paper Comets (1010) is airing: 3 of 12 seen, episode 6 in 30 hours.

const { test, expect } = require('../lib/test');

const change = (anilist, id, fields) => anilist.media.set(id, { ...anilist.media.get(id), ...fields });
const inHours = (h) => Math.floor(Date.now() / 1000) + h * 3600;
const left = (ui, title) => ui.row(title).locator('[data-left]');
const fact = (page, label) => page.locator('#main-scroll').getByText(label, { exact: true }).locator('xpath=following-sibling::span');
const total = (ui, status) => ui.act('toggleSec', `anime:${status}`).locator('[data-left-total]');
const dayOf = (seconds) => new Date(seconds * 1000).toLocaleDateString('en-US', { month: 'short', day: 'numeric' });

test('the Anime tab and Home say how much is left, and +1 takes an episode off', async ({ ui, page }) => {
  await ui.openHome();
  const cards = page.locator('[data-home="now"] [data-left]');
  await expect(cards).toHaveText(['3h 36m left', '24 min left'], { useInnerText: true });
  await ui.toAnime();
  await expect(left(ui, 'Paper Comets')).toHaveText('3h 36m left');
  await expect(left(ui, 'Paper Comets')).toHaveAttribute('title', /^9 episodes to go, 2 of them out now \(48 min\), the last one airs around /);
  await expect(total(ui, 'watching')).toHaveText('4h left');
  await expect(total(ui, 'planning')).toHaveText('19h 12m');
  await expect(total(ui, 'completed')).toHaveCount(0);
  await expect(total(ui, 'dropped')).toHaveCount(0);
  await ui.row('Paper Comets').locator('[data-act="incProgress"]').click();
  await expect(left(ui, 'Paper Comets')).toHaveText('3h 12m left');
  // The last episode finishes it, and nothing is left.
  await ui.row('Nine Lives of Mio').locator('[data-act="incProgress"]').click();
  await ui.unfold('anime:completed');
  await expect(ui.row('Nine Lives of Mio')).toBeVisible();
  await expect(left(ui, 'Nine Lives of Mio')).toHaveCount(0);
  await expect(total(ui, 'watching')).toHaveText('3h 12m left');
});

test('a title page says what is left, what is out now and when the last one airs', async ({ ui, page, anilist }) => {
  const airs = anilist.media.get(1010).nextAiring.airingAt;
  await ui.open();
  await ui.openTitle('Paper Comets');
  await expect(fact(page, 'Time left')).toHaveText('3h 36m, 9 episodes');
  await expect(fact(page, 'Out now')).toHaveText('48 min, 2 episodes');
  await expect(fact(page, 'Last episode')).toContainText(`around ${dayOf(airs + 6 * 7 * 86400)}`);
  await ui.openTitle('Winter Cartographers');
  await expect(fact(page, 'Time to watch')).toHaveText('4h 48m, 12 episodes');
  await expect(page.getByText('Out now', { exact: true })).toHaveCount(0);
  await ui.openTitle('Clockwork Orchard');
  await expect(page.getByText('Released', { exact: true })).toBeVisible();
  await expect(page.getByText(/^Time (left|to watch)$/)).toHaveCount(0);
});

test('caught up with an airing show, and its last episode has a date', async ({ ui, page, anilist }) => {
  const airingAt = inHours(30);
  change(anilist, 1010, { nextAiring: { episode: 12, airingAt } });
  anilist.entry(1010).progress = 11;
  await ui.open();
  await ui.openTitle('Paper Comets');
  await expect(fact(page, 'Time left')).toHaveText('24 min, 1 episode');
  await expect(fact(page, 'Out now')).toHaveText("You're caught up");
  await expect(fact(page, 'Last episode')).toContainText(dayOf(airingAt));
  await expect(fact(page, 'Last episode')).not.toContainText('around');
});

test('without an episode count it says what is out, or nothing', async ({ ui, page, anilist }) => {
  change(anilist, 1010, { episodes: null });
  change(anilist, 1011, { episodes: null });
  await ui.open();
  await expect(left(ui, 'Paper Comets')).toHaveText('48 min out now');
  await expect(ui.row('Nine Lives of Mio')).toBeVisible();
  await expect(left(ui, 'Nine Lives of Mio')).toHaveCount(0);
  await expect(total(ui, 'watching')).toHaveCount(0);
  await ui.openTitle('Paper Comets');
  await expect(fact(page, 'Out now')).toHaveText('48 min, 2 episodes');
  await expect(page.getByText(/^(Time left|Last episode)$/)).toHaveCount(0);
});

test('without an episode length the time is a guess, and says so', async ({ ui, page, anilist }) => {
  change(anilist, 1011, { duration: null });
  change(anilist, 1012, { duration: null, format: 'TV_SHORT' });
  change(anilist, 1013, { duration: null, format: 'MOVIE', episodes: 1 });
  await ui.open();
  await ui.unfold('anime:planning');
  await expect(left(ui, 'Nine Lives of Mio')).toHaveText('about 24 min left');
  await expect(left(ui, 'Winter Cartographers')).toHaveText('about 1h');
  await expect(left(ui, 'The Umbrella Court')).toHaveText('about 1h 40m');
  await expect(total(ui, 'watching')).toHaveText('about 4h left');
  await ui.openTitle('Nine Lives of Mio');
  await expect(fact(page, 'Time left')).toHaveText('about 24 min, 1 episode');
});

test('a total names only the titles without an episode count', async ({ ui, anilist }) => {
  // One at its last episode that AniList still has as Watching, one past it.
  anilist.entry(1011).progress = 12;
  Object.assign(anilist.entry(1012), { status: 'CURRENT', progress: 14 });
  await ui.open();
  await expect(total(ui, 'watching')).toHaveText('3h 36m left');
  await expect(total(ui, 'watching')).toHaveAttribute('title', 'To watch all of these to the end');
});

test('a total says how many titles have no episode count', async ({ ui, anilist }) => {
  anilist.entry(1011).progress = 12;
  change(anilist, 1012, { episodes: null });
  Object.assign(anilist.entry(1012), { status: 'CURRENT' });
  await ui.open();
  await expect(total(ui, 'watching')).toHaveAttribute('title', 'To watch all of these to the end, without 1 that AniList has no episode count for');
});

test('starting an airing show on its page brings in its dates', async ({ ui, page, anilist }) => {
  anilist.entry(1010).status = 'PLANNING';
  await ui.open();
  await ui.openTitle('Paper Comets');
  await expect(fact(page, 'Time left')).toHaveText('3h 36m, 9 episodes');
  await expect(page.getByText('Out now', { exact: true })).toHaveCount(0);
  await ui.act('toggleStatusEditor').click();
  await ui.act('setStatus', 'watching').click();
  await expect(fact(page, 'Out now')).toHaveText('48 min, 2 episodes');
  await expect(fact(page, 'Last episode')).toContainText('around');
});

test('a rewatch counts from its own start', async ({ ui, anilist }) => {
  Object.assign(anilist.entry(1003), { status: 'REPEATING', progress: 2 });
  await ui.open();
  await expect(left(ui, 'Clockwork Orchard')).toHaveText('4h left');
});

test('sorting by time left puts the shortest first, and manga keeps to the score', async ({ ui, page, anilist }) => {
  change(anilist, 1012, { episodes: null });
  change(anilist, 1013, { episodes: 24 });
  change(anilist, 1014, { episodes: 3 });
  await ui.open();
  await ui.unfold('anime:planning');
  await ui.act('toggleLibMenu', 'Sort').click();
  await ui.act('setLibSort', 'left').click();
  await expect.poll(async () => (await page.locator('[data-act="openDetail"]').allInnerTexts()).map((t) => t.split('\n').find((l) => l.length > 2)))
    .toEqual(['Nine Lives of Mio', 'Paper Comets', 'Rooftop Astronomers', 'Dust Mote Opera', 'The Umbrella Court', 'Winter Cartographers']);
  await ui.nav('manga');
  await expect(ui.act('toggleLibMenu', 'Sort')).toHaveText('Sort: Score');
  await expect(page.locator('[data-left],[data-left-total]')).toHaveCount(0);
  await ui.act('toggleLibMenu', 'Sort').click();
  await expect(ui.act('setLibSort', 'left')).toHaveCount(0);
});
