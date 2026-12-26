// Watch together: the titles you and a friend both plan to watch (PRD 4.56).

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const AIKO = 9002;
const BEN = 9003;

/** Reads the friends' lists now, rather than when the queue gets to them. */
async function fetchLists(ui, page, friends) {
  await ui.act('openSocial', 'friends').click();
  await ui.act('toggleManageFriends').click();
  for (const id of friends) {
    await ui.act('refreshFriend', id).click();
    await expect(page.locator(`[data-friend="${id}"]`)).toContainText('fetched just now');
    await ui.settle();
  }
  await ui.act('toggleManageFriends').click();
}

async function openTogether(ui, page) {
  await ui.open();
  await ui.nav('social');
  await fetchLists(ui, page, [AIKO, BEN]);
  await ui.act('openSocial', 'together').click();
  await expect(ui.act('toggleTogetherFriend')).toHaveCount(2);
  await ui.settle();
}

test('lists what you both plan, narrowed to the friends you pick', async ({ ui, page }) => {
  await openTogether(ui, page);
  const titles = ui.act('openRelation');
  // Both plan the first one; the other two have the same average, so the more popular is first.
  await expect(titles).toHaveCount(3);
  await expect(titles.nth(0)).toContainText('Winter Cartographers');
  await expect(titles.nth(0)).toContainText('Aiko, Ben');
  await expect(titles.nth(0)).toContainText('TV · 12 eps');
  await expect(titles.nth(1)).toContainText('The Umbrella Court');
  await expect(titles.nth(2)).toContainText('Rooftop Astronomers');
  await isSound(ui);
  await isReadable(ui, 'on Watch together');

  const aiko = ui.act('toggleTogetherFriend', AIKO);
  await aiko.click();
  await expect(aiko).toHaveAttribute('aria-pressed', 'true');
  await expect(titles).toHaveCount(2);
  await expect(page.locator('#main-scroll')).not.toContainText('The Umbrella Court');
  // Only what both of them plan.
  await ui.act('toggleTogetherFriend', BEN).click();
  await expect(titles).toHaveCount(1);
  await expect(titles).toContainText('Winter Cartographers');
  await aiko.click();
  await ui.act('toggleTogetherFriend', BEN).click();
  await expect(titles).toHaveCount(3);

  await ui.act('setTogetherType', 'manga').click();
  await expect(page.locator('#main-scroll')).toContainText('both plan to read');
  await expect(titles).toHaveCount(1);
  await expect(titles).toContainText('Cinder Alphabet');
  await expect(titles).toContainText('Manga · 40 ch');
  await isSound(ui);
});

test('a friend with nothing in common there does not narrow the other type', async ({ ui, page }) => {
  await openTogether(ui, page);
  await ui.act('toggleTogetherFriend', BEN).click();
  await expect(ui.act('openRelation')).toHaveCount(2);
  await ui.act('setTogetherType', 'manga').click();
  // Ben plans no manga of yours, so there's no Ben to take off again.
  await expect(ui.act('toggleTogetherFriend')).toHaveCount(1);
  await expect(ui.act('openRelation')).toHaveCount(1);
});

test('a title you start is gone when you come back', async ({ ui, page }) => {
  await openTogether(ui, page);
  await ui.act('toggleTogetherFriend', AIKO).click();
  await ui.act('openRelation').filter({ hasText: 'Rooftop Astronomers' }).click();
  await expect(page.getByRole('heading', { name: 'Rooftop Astronomers', exact: true })).toBeVisible();
  await ui.settle();
  await ui.act('toggleStatusEditor').click();
  await ui.act('setStatus', 'watching').click();
  await ui.settle();
  await ui.act('backView').click();
  await expect(ui.act('openRelation')).toHaveCount(1);
  await expect(ui.act('openRelation')).toContainText('Winter Cartographers');
  // Still narrowed to the friend you picked.
  await expect(ui.act('toggleTogetherFriend', AIKO)).toHaveAttribute('aria-pressed', 'true');
});

test('says why there is nothing, and Retry works', async ({ ui, page }) => {
  await page.route('**/friends/together?*', (route) => route.fulfill({ status: 500, json: { detail: 'no' } }));
  ui.expectError(/Failed to load resource|watch together failed/);
  await ui.open();
  await ui.nav('social');
  await ui.act('openSocial', 'together').click();
  await expect(page.locator('#main-scroll')).toContainText("Couldn't load your friends' lists.");
  await ui.settle(); // the friends' list coming in asks once more
  const answer = { media_type: 'anime', planned: 4, not_fetched: 2, friends: [], titles: [] };
  await page.unroute('**/friends/together?*');
  await page.route('**/friends/together?*', (route) => route.fulfill({ json: answer }));
  await ui.act('retryTogether').click();
  await expect(page.locator('#main-scroll')).toContainText("None of the anime on your Planning list are on a friend's Planning list too.");
  await expect(page.locator('#main-scroll')).toContainText("2 friends' lists haven't been fetched yet.");
  await isSound(ui);
  answer.planned = 0;
  await ui.act('openSocial', 'friends').click();
  await ui.act('openSocial', 'together').click();
  await expect(page.locator('#main-scroll')).toContainText('Your anime Planning list is empty.');
});

test('friends with nothing in common between them, and a long list', async ({ ui, page }) => {
  const friends = [[1, 'Aiko', 30], [2, 'Benedikta Longname', 1], [3, 'Chidi', 30]].map(([anilist_user_id, name, shared]) => ({ anilist_user_id, name, shared, avatar_url: null, fetched_at: null }));
  const titles = Array.from({ length: 31 }, (_, i) => ({
    anilist_id: 100 + i, media_id: i + 1, media_type: 'anime', title: `A rather long title number ${i}`, title_english: null, cover_url: null,
    format: null, episodes: null, chapters: null, avg_score: null, friends: i === 30 ? [2] : [1, 3],
  }));
  await page.route('**/friends/together?*', (route) => route.fulfill({ json: { media_type: 'anime', planned: 31, not_fetched: 0, friends, titles } }));
  await ui.open();
  await ui.nav('social');
  await ui.act('openSocial', 'together').click();
  await expect(ui.act('openRelation')).toHaveCount(24);
  await isSound(ui);
  await ui.act('toggleTogetherAll').click();
  await expect(ui.act('openRelation')).toHaveCount(31);
  await ui.act('toggleTogetherFriend', 1).click();
  await expect(ui.act('openRelation')).toHaveCount(24);
  await ui.act('toggleTogetherFriend', 2).click();
  await expect(page.locator('#main-scroll')).toContainText('No anime on your Planning list is planned by all 2 of them.');
  await isSound(ui);
});
