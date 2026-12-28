// The bigger features outside the everyday flows, each once from end to end.

const { test, expect, PIXEL } = require('../lib/test');
const { YEAR } = require('../lib/catalog');
const { isSound } = require('../lib/looks');

test('compares lists with a friend', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('social');
  await ui.act('openSocial', 'friends').click();
  await ui.act('toggleManageFriends').click();
  await ui.act('refreshFriend', 9002).click();
  await expect(page.locator('[data-friend="9002"]')).toContainText('fetched just now');
  await ui.act('toggleManageFriends').click();
  await expect(page.locator('[data-friend="9002"]')).toContainText('6 anime in common');
  await page.locator('[data-friend="9002"]').click();
  await expect(page.getByRole('heading', { name: 'You vs Aiko' })).toBeVisible();
  await expect(page.locator('#main-scroll')).toContainText(/Rated by both\s*6/);
  await ui.act('setCompareTab', 'categories').click();
  await expect(page.locator('#main-scroll')).toContainText('By category');
  await isSound(ui);
  await ui.act('setCompareTab', 'titles').click();
  await ui.act('toggleCompareRow').filter({ hasText: 'Moth Parade' }).click();
  await expect(ui.act('openRelation', 1005)).toHaveText('Open details');
  await expect(page.locator('#main-scroll')).toContainText('Animation · high');
  await isSound(ui);
});

test('hides a sequel, brings it back and plans it', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.act('openSeason').click();
  await ui.act('setSeasonTab', 'sequels').click();
  await ui.act('hideSequel', 1020).click();
  await ui.act('toggleHiddenSequels').click();
  await ui.act('unhideSequel', 1020).click();
  await ui.act('planSequel', 1020).click();
  await expect(page.locator('.sequel-row')).toContainText('In Planning');
  await expect.poll(() => anilist.entry(1020)?.status).toBe('PLANNING');
});

// The Planning titles in the fake AniList's lists.
const PICKS = {
  anime: /Winter Cartographers|The Umbrella Court|Rooftop Astronomers|Dust Mote Opera/,
  manga: /Cinder Alphabet|Pale Orchard/,
};

/** Every source a pick was asked for, in order. */
function sources(page) {
  const asked = [];
  page.on('request', (r) => { if (r.url().endsWith('/pick')) asked.push(r.postDataJSON().source); });
  return asked;
}

for (const type of ['anime', 'manga']) {
  test(`picks ${type} from Planning on Home, and from the rest after a switch`, async ({ ui, page }) => {
    await ui.open();
    const asked = sources(page);
    const modal = page.locator('#modal-pick');
    await ui.nav('home');
    await ui.act('openPickHome', type).click();
    await expect(modal).toContainText(PICKS[type]);
    await expect(modal).toContainText('on your Planning list');
    // Right away, with Reroll still counting down: the old title goes and the new pick comes by itself.
    await ui.act('setPickSource', 'not_planning').click();
    await expect(modal).not.toContainText(PICKS[type]);
    await expect(ui.act('pickAdd')).toHaveText('Add to Planning');
    expect(asked).toEqual(['planning', 'not_planning']);
  });

  test(`Home opens the ${type} picker On Planning and leaves the tab's own source alone`, async ({ ui, page }) => {
    await ui.open();
    const asked = sources(page);
    const reroll = page.locator('#pick-reroll');
    await ui.nav(type);
    await ui.act('openPick', type).click();
    await expect(reroll).toHaveText('Reroll');
    await ui.act('closePick').first().click({ position: { x: 5, y: 5 } });
    await ui.nav('home');
    await ui.act('openPickHome', type).click();
    await expect(reroll).toHaveText('Reroll');
    await ui.act('closePick').first().click({ position: { x: 5, y: 5 } });
    await ui.nav(type);
    await ui.act('openPick', type).click();
    await expect(page.locator('#modal-pick')).toContainText('that aren’t in your library');
    await expect.poll(() => asked).toEqual(['not_planning', 'planning', 'not_planning']);
  });

  test(`switching the ${type} source mid-pick drops the answer for the old one`, async ({ ui, page }) => {
    await ui.open();
    const asked = sources(page);
    let release;
    const held = new Promise((ok) => { release = ok; });
    await page.route('**/pick', async (route) => {
      if (route.request().postDataJSON().source === 'planning') await held;
      await route.continue();
    });
    await ui.nav('home');
    await ui.act('openPickHome', type).click();
    await expect(page.locator('#pick-reroll')).toHaveText('Picking…');
    await ui.act('setPickSource', 'not_planning').click();
    release();
    await expect(ui.act('pickAdd')).toHaveText('Add to Planning');
    await expect(page.locator('#modal-pick')).not.toContainText(PICKS[type]);
    expect(asked).toEqual(['planning', 'not_planning']);
  });
}

test('plays the year wrap through to the share image', async ({ ui, page }) => {
  await ui.open();
  // The app fetches this one itself, and only from AniList's image host.
  await page.route('**/wrap/cover?*', (route) => route.fulfill({ json: { data_url: `data:image/png;base64,${PIXEL.toString('base64')}` } }));
  await ui.nav('profile');
  await ui.act('openReview').click();
  await ui.act('reviewYear', YEAR - 1).click();
  await ui.act('openWrap').click();
  const wrap = page.getByRole('dialog', { name: `Your ${YEAR - 1} wrap` });
  const [, cards] = (await wrap.getByLabel(/^Card 1 of/).getAttribute('aria-label')).match(/of (\d+)/);
  for (let i = 2; i <= Number(cards); i++) {
    await page.keyboard.press('ArrowRight');
    await expect(wrap.getByLabel(`Card ${i} of ${cards}`)).toBeVisible();
    await expect(wrap).not.toContainText(/undefined|NaN/);
  }
  await expect(wrap).toContainText(`That was your ${YEAR - 1}.`);
  await page.keyboard.press('Escape');
  await expect(wrap).toHaveCount(0);
});

test('the mini-player counts episodes up and down', async ({ ui, page, anilist }) => {
  await ui.open();
  await page.goto(`${ui.url}/mini.html`);
  await expect(page.locator('.row')).toHaveCount(2);
  const comets = page.locator('.row', { hasText: 'Paper Comets' });
  const plus = page.getByRole('button', { name: 'One more on Paper Comets' });
  await plus.click();
  await plus.click();
  await page.getByRole('button', { name: 'One less on Paper Comets' }).click();
  await expect(comets).toContainText('4 / 12 eps');
  await expect.poll(() => anilist.entry(1010).progress).toBe(4);
  await page.getByRole('button', { name: 'One more on Nine Lives of Mio' }).click();
  await expect(page.locator('.row', { hasText: 'Nine Lives of Mio' })).toContainText('Finished');
  await page.getByRole('tab', { name: /Reading/ }).click();
  await expect(page.locator('.row', { hasText: 'Seven Bells' })).toContainText('12 / 40 ch');
});
