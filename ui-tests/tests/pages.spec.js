// Every page opens, shows what it's for, and has nothing broken on it.

const { test, expect } = require('../lib/test');
const { YEAR } = require('../lib/catalog');

/** What must hold on any page, whatever it shows. */
async function isSound(ui) {
  const { page } = ui;
  // A value that didn't make it into the markup.
  await expect(page.locator('#app')).not.toContainText(/undefined|NaN|\[object |Infinity/);
  const broken = await page.evaluate(() => {
    /* global H */
    const found = [];
    // Everything that looks clickable or editable does something.
    for (const kind of ['act', 'input', 'change', 'enter']) {
      for (const el of document.querySelectorAll(`#app [data-${kind}]`)) {
        const name = el.dataset[kind];
        if (name && typeof H[name] !== 'function') found.push(`nothing handles data-${kind}="${name}"`);
      }
    }
    const main = document.getElementById('main-scroll');
    if (main && main.scrollWidth > main.clientWidth) found.push(`the page is ${main.scrollWidth - main.clientWidth}px too wide`);
    return found;
  });
  expect(broken).toEqual([]);
}

// name, how to get there from the Anime tab, what it must show.
const PAGES = [
  ['Anime', async () => {}, ['Your Anime', 'Paper Comets', '3 / 12 eps', 'Completed']],
  ['Manga', (ui) => ui.nav('manga'), ['Your Manga', 'The Long Corridor', '60 / 100 ch']],
  ['Discover', (ui) => ui.nav('discover'), ['Currently Trending', 'Current Season', 'Tin Whale', 'Upcoming Season', 'Marigold Protocol']],
  ['Activity', (ui) => ui.nav('social'), ['Tester watched episode 3 of Paper Comets']],
  ['Friends', async (ui) => { await ui.nav('social'); await ui.act('openSocial', 'friends').click(); }, ['2 friends', 'Aiko', 'Ben', '2 following']],
  ['Recommended', async (ui) => { await ui.nav('social'); await ui.act('openSocial', 'taste').click(); }, ["Your friends' favorites"]],
  ['Group ranking', async (ui) => { await ui.nav('social'); await ui.act('openSocial', 'group').click(); }, ['Pick at least one friend']],
  ['Achievements', (ui) => ui.nav('achievements'), ['1 of 12 earned', 'Getting started']],
  ['Profile', (ui) => ui.nav('profile'), ['Tester', '5 days watched', 'Favorites', 'Nagi Asakura']],
  ['Stats', async (ui) => { await ui.nav('profile'); await ui.act('openInsights').click(); }, ['Genres', 'Mystery', 'Studio Heron']],
  ['Stats, scoring', async (ui) => { await ui.nav('profile'); await ui.act('openInsights').click(); await ui.act('setStatsTab', 'scoring').click(); }, ['Score distribution', 'Two Left Shoes']],
  ['Stats, habits', async (ui) => { await ui.nav('profile'); await ui.act('openInsights').click(); await ui.act('setStatsTab', 'habits').click(); }, ['You usually drop at episode 4']],
  ['Year in review', async (ui) => { await ui.nav('profile'); await ui.act('openReview').click(); await ui.act('reviewYear', YEAR - 1).click(); }, [`${YEAR - 1} in Review`, 'Top Titles', 'Harbor of Glass']],
  ['Season', (ui) => ui.act('openSeason').click(), ['This season', 'Not scored yet', 'Paper Comets']],
  ['Airing next', async (ui) => { await ui.act('openSeason').click(); await ui.act('setSeasonTab', 'airing').click(); }, ['Paper Comets', 'Episode 6']],
  ['Sequels', async (ui) => { await ui.act('openSeason').click(); await ui.act('setSeasonTab', 'sequels').click(); }, ['Harbor of Glass III', 'You gave Harbor of Glass II an 8.4']],
  ['Guess the score', async (ui) => { await ui.nav('discover'); await ui.act('openGuess').click(); }, ['What does AniList rate it?', 'Lock in guess']],
  ['Rank your backlog', async (ui) => { await ui.act('toggleLibMenu', 'Rank').click(); await ui.act('openBacklog').click(); }, ['Your Planning list', 'Rooftop Astronomers', 'Start ranking']],
  ['Title', (ui) => ui.openTitle('Harbor of Glass'), ['硝子の港', '#1 in your rankings', 'Spring 2012', 'Studio Kite', '#11 all time']],
  ['Title, relations', async (ui) => { await ui.openTitle('Harbor of Glass'); await ui.act('setDetailTab', 'relations').click(); }, ['Sequel', 'Harbor of Glass II']],
  ['Title, characters', async (ui) => { await ui.openTitle('Harbor of Glass'); await ui.act('setDetailTab', 'characters').click(); }, ['Nagi Asakura', 'Main']],
  ['Title, similar', async (ui) => { await ui.openTitle('Harbor of Glass'); await ui.act('setDetailTab', 'similar').click(); }, ['Clockwork Orchard', '210']],
  ['Title, details', async (ui) => { await ui.openTitle('Harbor of Glass'); await ui.page.getByRole('tab', { name: 'Tags & details' }).click(); }, ['Ensemble Cast', 'Series info', '24 min']],
  ['Franchise', async (ui) => { await ui.openTitle('Harbor of Glass'); await ui.act('openFranchise').click(); }, ['Harbor of Glass II', 'Adaptation face-off', 'Too close to call|The (anime|manga) wins by']],
  ['Title not in the library', async (ui) => { await ui.nav('discover'); await ui.act('openDiscover', 1021).first().click(); }, ['Lantern Keepers', 'Add to your library as']],
  ['Character', async (ui) => { await ui.nav('profile'); await ui.act('openPerson', 3001).click(); }, ['About Nagi Asakura', 'Rin Okabe', 'Harbor of Glass II']],
  ['Staff', async (ui) => { await ui.nav('profile'); await ui.act('openPerson', 3001).click(); await ui.act('openPerson', 4001).click(); }, ['About Rin Okabe', 'Osaka', 'Clockwork Orchard']],
  ['Studio', async (ui) => { await ui.nav('profile'); await ui.act('openStudio', 5001).click(); }, ['Studio Kite', 'Lantern Keepers']],
  ['Search', async (ui) => { await ui.act('openSearch').click(); await ui.page.locator('#in-query').fill('lantern'); }, ['2 catalog results', 'Lantern Keepers: The Movie']],
];

for (const [name, go, shows] of PAGES) {
  test(name, async ({ ui, page }) => {
    await ui.open();
    await go(ui);
    for (const text of shows) await expect(page.locator('#main-scroll')).toContainText(new RegExp(text.includes('|') ? text : text.replace(/[.?()]/g, '\\$&')));
    await isSound(ui);
    // The smallest window the app allows.
    await page.setViewportSize({ width: 900, height: 600 });
    await isSound(ui);
  });
}

test.describe('logged out', () => {
  test.use({ signedIn: false });
  test('asks to connect AniList and shows nothing else', async ({ ui, page }) => {
    await page.goto(ui.url);
    await expect(ui.act('connect')).toBeVisible();
    await expect(ui.act('nav')).toHaveCount(0);
  });
});

test('AniList being down still opens your library', async ({ ui, page, anilist }) => {
  await ui.open();
  anilist.down = true;
  ui.expectError(/Failed to load resource|could not reach AniList/);
  await page.reload();
  await expect(ui.row('Paper Comets')).toBeVisible();
  await isSound(ui);
});
