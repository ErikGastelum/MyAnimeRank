// Ctrl+K: any title, page or action from the keyboard, over any page.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const THEMES = ['midnight', 'twilight', 'sakura', 'lantern', 'daylight', 'manga'];
const box = (page) => page.locator('#in-palette');
const rows = (page) => page.locator('#pal-list [role="option"]');
const picked = (page) => page.locator('#pal-list [aria-selected="true"]');

/** Opens the palette, and types if there's something to find. */
async function find(page, text) {
  await page.keyboard.press('ControlOrMeta+k');
  await expect(box(page)).toBeFocused();
  if (text) await page.keyboard.type(text);
}

/** Finds an action by its name, and runs it. */
async function run(page, name) {
  await find(page, name);
  await expect(picked(page)).toHaveCount(1);
  await expect(picked(page)).toContainText(name);
  await expect(picked(page)).not.toContainText('Search AniList for');
  await page.keyboard.press('Enter');
  await expect(page.locator('#modal-palette')).toHaveCount(0);
}

/** Holds back the app's answers to these requests until the returned function is called. */
async function holdBack(page, pattern) {
  let release;
  const held = new Promise((ok) => { release = ok; });
  await page.route(pattern, async (route) => { await held; await route.continue(); });
  return release;
}

test('opens a title from any page, and Back returns there', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('discover');
  await ui.settle();
  await find(page, 'corridor');
  await expect(picked(page)).toContainText('The Long Corridor');
  await expect(picked(page)).toContainText('Manga · Reading');
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: 'The Long Corridor' })).toBeVisible();
  await expect(page.locator('#modal-palette')).toHaveCount(0);
  await ui.settle();
  await ui.act('backView').click();
  await expect(ui.act('openGuess')).toBeVisible();
});

test('finds a title by any of its names, however it is typed', async ({ ui, page }) => {
  await ui.open();
  await find(page);
  for (const [typed, title, sub] of [
    ['HARBOR', 'Harbor of Glass', 'Anime · 2012 · Completed'],
    ['garasu', 'Harbor of Glass', 'Garasu no Minato · Anime · 2012 · Completed'],
    ['硝子', 'Harbor of Glass', '硝子の港 · Anime · 2012 · Completed'],
    ['glass harbor', 'Harbor of Glass', 'Anime · 2012 · Completed'],
    ['harborof', 'Harbor of Glass', 'Anime · 2012 · Completed'],
    ['thé  long-corridor!', 'The Long Corridor', 'Manga · Reading'],
  ]) {
    await box(page).fill(typed);
    await expect(rows(page).first()).toHaveText(new RegExp(`${title}\\s*${sub}`));
  }
  // Letters that aren't on every keyboard.
  await page.evaluate("Object.assign(library.find((x) => x.anilist_id === 1005), { title: 'HUNTER×HUNTER Łódź', title_english: null })");
  for (const typed of ['hunter x hunter', 'hunterxhunter', 'hunter×hunter', 'hunterhunter', 'lodz']) {
    await box(page).fill(typed);
    await expect(rows(page).first()).toContainText('HUNTER×HUNTER');
  }
  // The anime and the manga of the same name are told apart, each with your score.
  await box(page).fill('Harbor of Glass');
  await expect(rows(page).filter({ hasText: 'Completed' })).toHaveCount(3);
  await expect(rows(page).nth(0)).toContainText('9.1');
  await expect(rows(page).nth(1)).toContainText('Manga');
  await expect(rows(page).nth(1)).toContainText('9.0');
});

test('says how many titles are left out of a long list', async ({ ui, page }) => {
  await ui.open();
  // Copies made on the page alone, the quick way to a big library.
  await page.evaluate(`for (let i = 0; i < 60; i++) library.push({ ...library[0], id: 90000 + i, anilist_id: 90000 + i, title: 'Big Shelf ' + i, title_english: null })`);
  await find(page, 'big shelf');
  await expect(rows(page)).toHaveCount(51);
  await expect(page.locator('#pal-list')).toContainText('10 more titles match.');
  await box(page).fill('big shelf 59');
  await expect(rows(page)).toHaveCount(2);
  await expect(page.locator('#pal-list')).not.toContainText('more title');
});

test('the arrows, the mouse and Tab pick a row; Escape and Ctrl+K close it', async ({ ui, page }) => {
  await ui.open();
  await ui.act('nav', 'manga').focus();
  await find(page);
  await expect(picked(page)).toHaveText(/^\s*Home\s*$/);
  await page.keyboard.press('ArrowDown');
  await expect(picked(page)).toHaveText(/^\s*Anime\s*$/);
  await expect(box(page)).toHaveAttribute('aria-activedescendant', 'pal-1');
  await expect(box(page)).toBeFocused();
  // Round the top to the last one, which scrolls into view.
  await page.keyboard.press('ArrowUp');
  await page.keyboard.press('ArrowUp');
  await expect(picked(page)).toContainText('theme');
  await expect(picked(page)).toBeInViewport();
  await page.keyboard.press('Escape');
  await expect(page.locator('#modal-palette')).toHaveCount(0);
  await expect(ui.act('nav', 'manga')).toBeFocused();

  await find(page);
  await page.keyboard.press('Tab');
  await page.keyboard.press('ArrowDown');
  await expect(rows(page).nth(1)).toBeFocused();
  await expect(picked(page)).toHaveText(/^\s*Anime\s*$/);
  // Typing carries on in the box.
  await page.keyboard.type('disc');
  await expect(box(page)).toHaveValue('disc');
  await page.keyboard.press('ControlOrMeta+k');
  await expect(page.locator('#modal-palette')).toHaveCount(0);

  await find(page, 'moth');
  await rows(page).first().click();
  await expect(page.getByRole('heading', { name: 'Moth Parade' })).toBeVisible();
  await ui.settle();
  await find(page);
  await page.mouse.click(5, 400);
  await expect(page.locator('#modal-palette')).toHaveCount(0);
});

test('every page opens, and has a way back', async ({ ui, page }) => {
  // Each from a rating and from the page before it, the two that Back could trip over.
  test.slow();
  await ui.open();
  await find(page);
  const pages = await rows(page).evaluateAll((all) => all.map((el) => el.dataset.arg));
  await page.keyboard.press('Escape');
  const shows = {
    anime: 'Your Anime', manga: 'Your Manga', discover: 'Discover', 'social-feed': 'Activity', 'social-friends': 'Aiko', 'social-taste': 'Recommended', 'social-together': 'Watch together', 'social-group': 'Group ranking', 'social-swap': 'Start a friend duel',
    achievements: 'Achievements', profile: 'Tester', stats: 'Stats', review: 'in Review', season: 'Ranking', airing: 'Paper Comets', sequels: 'Harbor of Glass III', stalled: 'Nine Lives of Mio', plan: 'Your week', past: 'On this day',
    'openDuel-anime': 'Which has the better', 'openDuel-manga': 'Which has the better', 'openBacklog-anime': 'Rank your backlog', 'openBacklog-manga': 'Rank your backlog',
    'openCleanup-anime': 'Clean up your anime', 'openCleanup-manga': 'Clean up your manga',
    'startUnratedQueue-anime': 'Story', 'startUnratedQueue-manga': 'Story', 'startRateAll-anime': 'Story', 'startRateAll-manga': 'Story', guess: 'Guess', search: 'Find something to rate',
  };
  expect(pages).toEqual(expect.arrayContaining(Object.keys(shows)));
  for (const [id, text] of Object.entries(shows)) {
    await run(page, 'Rate 3 unrated (anime)');
    await expect(ui.act('nextStep')).toBeVisible();
    await find(page);
    await ui.act('paletteRun', id).click();
    await expect(page.locator('#main-scroll'), id).toContainText(text);
    await ui.settle();
    for (const back of ['backInsights', 'backSeasonPage', 'backPlan', 'backPast', 'duelExit', 'backlogExit', 'backCleanup', 'guessExit', 'cancelRating']) {
      const button = ui.act(back).first();
      if (!(await button.count())) continue;
      await button.click();
      await expect(page.locator('#main-scroll'), `${back} from ${id}`).toContainText(/Your Anime|Your Manga|Tester|Discover/);
      break;
    }
  }
});

test('dialogs open over the page, one at a time', async ({ ui, page }) => {
  await ui.open();
  for (const [name, dialog, title] of [
    ['Settings', '#modal-profileSettings', 'Settings'],
    ['Backups & restore', '#modal-backups', 'Backups'],
    ['Export rankings', '#modal-export', 'Export rankings'],
    ['App logs', '#modal-logs', 'App logs'],
    ['Pick a manga', '#modal-pick', 'Pick a manga'],
  ]) {
    await run(page, name);
    await expect(page.getByRole('dialog', { name: title })).toBeVisible();
    await expect(page.locator(dialog)).toHaveCSS('opacity', '1');
    await expect.poll(() => page.evaluate('[...screenEl.children].filter((n) => /^modal-/.test(n.id) && !isShut(n)).length')).toBe(1);
    await ui.settle();
  }
  // Opened over a dialog, Escape goes back to it, where you were in it.
  await run(page, 'Settings');
  await ui.act('openLogs').focus();
  await find(page, 'zzz');
  await page.keyboard.press('Escape');
  await expect(ui.act('openLogs')).toBeFocused();
  await ui.isOpen('#modal-profileSettings');
  await find(page, 'Moth Parade');
  await page.keyboard.press('Enter');
  await ui.isClosed('#modal-profileSettings');
  await expect(page.getByRole('heading', { name: 'Moth Parade' })).toBeVisible();
});

test('a theme, a Pull and an AniList search run from it', async ({ ui, page, anilist }) => {
  await ui.open();
  await run(page, 'Sakura theme');
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'sakura');
  await find(page, 'sakura');
  await expect(picked(page)).toContainText('In use');
  await page.keyboard.press('Escape');

  anilist.edit(1010, { progress: 5 });
  await run(page, 'Pull from AniList');
  await ui.isOpen('#modal-profileSettings');
  await expect(ui.act('pull')).toHaveText('Pull from AniList');
  await page.keyboard.press('Escape');
  await expect(ui.row('Paper Comets')).toContainText('5 / 12');

  // Nothing of yours is called that, so the search is what's left.
  await find(page, 'lantern keepers');
  await expect(rows(page)).toHaveCount(1);
  await expect(picked(page)).toContainText('Search AniList for “lantern keepers”');
  await page.keyboard.press('Enter');
  await expect(page.locator('[data-input="searchQuery"]')).toHaveValue('lantern keepers');
  await expect(page.locator('#main-scroll')).toContainText('Lantern Keepers: The Movie');
});

test('changes the open title, and a rewatch still asks first', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  await run(page, '+1 episode');
  await expect.poll(() => anilist.entry(1010).progress).toBe(4);
  await run(page, 'Mark as Rewatching');
  const ask = page.locator('#modal-rewatch');
  await expect(ask).toHaveCSS('opacity', '1');
  await ui.settle();
  expect(anilist.entry(1010)).toMatchObject({ status: 'CURRENT', progress: 4 });
  await page.keyboard.press('Escape');
  await expect(ask).toHaveCSS('opacity', '0');
  // Going elsewhere from the question is a no as well.
  await run(page, 'Mark as Rewatching');
  await expect(ask).toHaveCSS('opacity', '1');
  await run(page, 'Quiet Signal');
  await expect(page.getByRole('heading', { name: 'Quiet Signal' })).toBeVisible();
  await expect(ask).toHaveCSS('opacity', '0');
  await ui.settle();
  expect(anilist.entry(1010)).toMatchObject({ status: 'CURRENT', progress: 4 });
  expect(anilist.entry(1008)).toMatchObject({ status: 'COMPLETED' });

  await run(page, 'Paper Comets');
  await ui.settle();
  await run(page, 'Mark as Rewatching');
  await page.locator('[data-act="rewatchConfirm"]').click();
  await expect.poll(() => anilist.entry(1010)).toMatchObject({ status: 'REPEATING', progress: 0 });

  // Nothing here asks before deleting or logging out, so neither is offered.
  for (const words of ['delete', 'remove', 'disconnect']) {
    await find(page, words);
    await expect(rows(page).filter({ hasText: /delete|disconnect/i }).filter({ hasNotText: 'Search AniList for' })).toHaveCount(0);
    await page.keyboard.press('Escape');
  }
});

test('Back goes through the titles jumped between', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('discover');
  const shows = (title) => expect(page.getByRole('heading', { name: title, exact: true })).toBeVisible();
  const jump = async (title) => { await run(page, title); await shows(title); await ui.settle(); };
  const back = async (act) => { await ui.settle(); await ui.act(act).click(); };
  await jump('Moth Parade');
  await page.getByRole('tab', { name: 'Tags & details' }).click();
  await jump('Two Left Shoes');
  await jump('Two Left Shoes'); // the one already open isn't a step
  // Through a rating, a person and a studio on the way.
  await run(page, 'Edit your rating');
  await back('cancelRating');
  await shows('Two Left Shoes');
  await page.evaluate("void H.openPerson({ dataset: { arg: '3001', kind: 'character' } })");
  await expect(ui.act('backPerson')).toBeVisible();
  await jump('Quiet Signal');
  await page.evaluate("void H.openStudio({ dataset: { arg: '5001' } })");
  await expect(ui.act('backStudio')).toBeVisible();
  await jump('Bone China');
  await back('backView');
  await back('backStudio');
  await shows('Quiet Signal');
  await back('backView');
  await back('backPerson');
  await shows('Two Left Shoes');
  await back('backView');
  await shows('Moth Parade');
  await expect(page.getByRole('tab', { name: 'Tags & details' })).toHaveAttribute('aria-selected', 'true');
  await back('backView');
  await expect(ui.act('openGuess')).toBeVisible();
});

test.describe('Back, after a jump from a title opened on another page,', () => {
  const heading = (page, name) => expect(page.getByRole('heading', { name, exact: true })).toBeVisible();
  const back = async (ui, act) => { await ui.settle(); await ui.act(act).click(); };

  test('goes through both franchise pages', async ({ ui, page }) => {
    const onFranchise = (title) => expect(page.locator('#main-scroll')).toContainText(new RegExp(`Franchise\\s*${title} ·`));
    await ui.open();
    await ui.nav('discover');
    await run(page, 'Harbor of Glass');
    await ui.act('openFranchise').click();
    await ui.settle();
    await ui.act('openRelation').filter({ hasText: 'Harbor of Glass II' }).first().click();
    await heading(page, 'Harbor of Glass II');
    await ui.settle();
    await run(page, 'Harbor of Glass');
    await heading(page, 'Harbor of Glass');
    await ui.act('openFranchise').click();
    await onFranchise('Harbor of Glass');
    await back(ui, 'backFranchise');
    await heading(page, 'Harbor of Glass');
    await back(ui, 'backView');
    await heading(page, 'Harbor of Glass II');
    await back(ui, 'backView');
    await onFranchise('Harbor of Glass');
    await back(ui, 'backFranchise');
    await heading(page, 'Harbor of Glass');
    await back(ui, 'backView');
    await expect(ui.act('openGuess')).toBeVisible();
  });

  test('goes through both comparisons, each with its own friend', async ({ ui, page }) => {
    const withFriend = (name) => expect(page.locator('#main-scroll')).toContainText(name);
    const compare = async (id) => { await page.evaluate(`H.openCompare({ dataset: { arg: '${id}', mt: 'anime' } })`); await expect(ui.act('backCompare')).toBeVisible(); await ui.settle(); };
    await ui.open();
    await ui.nav('social');
    await ui.settle();
    await ui.openTitle('Harbor of Glass');
    await compare(9002);
    await withFriend('Aiko');
    await page.evaluate("openDetail({ source: 'lib', item: library.find((x) => x.anilist_id === 1005) })");
    await heading(page, 'Moth Parade');
    await ui.settle();
    await run(page, 'Two Left Shoes');
    await heading(page, 'Two Left Shoes');
    await ui.settle();
    await compare(9003);
    await withFriend('Ben');
    await back(ui, 'backCompare');
    await heading(page, 'Two Left Shoes');
    await back(ui, 'backView');
    await heading(page, 'Moth Parade');
    await back(ui, 'backView');
    await withFriend('Aiko');
    await back(ui, 'backCompare');
    await heading(page, 'Harbor of Glass');
    await back(ui, 'backView');
    await heading(page, 'Your Anime');
  });

  test('goes through two people, studios and users', async ({ ui, page }) => {
    await ui.open();
    await ui.nav('discover');
    for (const [open, act, first, second] of [
      ['openPerson', 'backPerson', ['3001', 'character', 'Nagi Asakura'], ['4001', 'staff', 'Rin Okabe']],
      ['openStudio', 'backStudio', ['5001', '', 'Studio Kite'], ['5002', '', 'Studio Heron']],
      ['openUser', 'backUser', ['9002', '', 'Aiko'], ['9003', '', 'Ben']],
    ]) {
      const show = async ([arg, kind, name]) => {
        await page.evaluate(`void H.${open}({ dataset: { arg: '${arg}', kind: '${kind}' } })`);
        await expect(ui.act(act)).toBeVisible();
        await expect(page.locator('#main-scroll')).toContainText(name);
        await ui.settle();
      };
      await show(first);
      await run(page, 'Moth Parade');
      await heading(page, 'Moth Parade');
      await ui.settle();
      await show(second);
      await run(page, 'Two Left Shoes');
      await heading(page, 'Two Left Shoes');
      await back(ui, 'backView');
      await expect(page.locator('#main-scroll')).toContainText(second[2]);
      await back(ui, act);
      await heading(page, 'Moth Parade');
      await back(ui, 'backView');
      await expect(page.locator('#main-scroll')).toContainText(first[2]);
      await back(ui, act);
      await expect(ui.act('openGuess')).toBeVisible();
    }
  });
});

// The title's page is left through another page, a Pull changes the title, and
// Back returns to it. Adding an episode must count on from AniList's.
test.describe('after a Pull, Back to a title shows and edits what it brought in,', () => {
  const call = (page, fn, arg, more = {}) => page.evaluate(`void H.${fn}({ dataset: ${JSON.stringify({ arg, ...more })} })`);
  const compare = (page) => call(page, 'openCompare', '9002', { mt: 'anime' });
  const titleOn = (page, id) => page.evaluate(`openTitleByAnilistId(${id})`);
  for (const [name, leave, backs] of [
    ['from a comparison', compare, ['backCompare']],
    ['from a title in a comparison', async (page, ui) => { await compare(page); await ui.settle(); await titleOn(page, 1005); }, ['backView', 'backCompare']],
    ['from a franchise page', (page) => page.evaluate('H.openFranchise()'), ['backFranchise']],
    ['from a person', (page) => call(page, 'openPerson', '4001', { kind: 'staff' }), ['backPerson']],
    ['from a studio', (page) => call(page, 'openStudio', '5001'), ['backStudio']],
    ['from a user', (page) => call(page, 'openUser', '9002'), ['backUser']],
    ['from a title jumped to', (page) => run(page, 'Moth Parade'), ['backView']],
    ['from a rating', (page) => page.evaluate('H.editCurrent()'), ['cancelRating']],
  ]) {
    test(name, async ({ ui, page, anilist }) => {
      await ui.open();
      await ui.openTitle('Paper Comets');
      await leave(page, ui);
      await expect(ui.act(backs[0])).toBeVisible();
      await ui.settle();
      anilist.edit(1010, { status: 'PAUSED', progress: 7 });
      await page.evaluate('H.pull()');
      await ui.settle();
      for (const act of backs) { await ui.act(act).click(); await ui.settle(); }
      await expect(page.getByRole('heading', { name: 'Paper Comets', exact: true })).toBeVisible();
      await expect(ui.act('toggleProgressEditor')).toContainText('7 / 12');
      await expect(ui.act('toggleStatusEditor')).toContainText('Paused');
      await ui.act('toggleProgressEditor').click();
      await ui.act('dIncProgress').click();
      await expect.poll(() => anilist.entry(1010).progress).toBe(8);
      expect(anilist.entry(1010).status).toBe('PAUSED');
    });
  }

  test('or passes over it when it was deleted there', async ({ ui, page }) => {
    await ui.open();
    await ui.nav('discover');
    await run(page, 'Paper Comets');
    await ui.settle();
    await compare(page);
    await expect(ui.act('backCompare')).toBeVisible();
    await ui.settle();
    await page.evaluate('api.deleteMedia(library.find((x) => x.anilist_id === 1010).id).then(loadRealLibrary)');
    await ui.settle();
    await ui.act('backCompare').click();
    await expect(ui.act('openGuess')).toBeVisible();
  });
});

test('Back passes over a title deleted since', async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Moth Parade');
  await run(page, 'Two Left Shoes');
  await ui.settle();
  await page.evaluate('library.splice(library.findIndex((x) => x.anilist_id === 1005), 1)');
  await ui.act('backView').click();
  await expect(page.getByRole('heading', { name: 'Your Anime' })).toBeVisible();
});

test('leaves a rating without a dead end behind Back', async ({ ui, page }) => {
  await ui.open();
  await run(page, 'Rate all anime');
  await expect(ui.act('nextStep')).toBeVisible();
  await run(page, 'Moth Parade');
  await expect(page.getByRole('heading', { name: 'Moth Parade' })).toBeVisible();
  await ui.settle();
  await ui.act('backView').click();
  await expect(page.getByRole('heading', { name: 'Your Anime' })).toBeVisible();

  await ui.nav('discover');
  await run(page, 'Two Left Shoes');
  await ui.settle();
  await run(page, 'Edit your rating');
  await expect(ui.act('nextStep')).toBeVisible();
  await run(page, 'Moth Parade');
  await expect(page.getByRole('heading', { name: 'Moth Parade' })).toBeVisible();
  await ui.settle();
  await ui.act('backView').click();
  await expect(ui.act('openGuess')).toBeVisible();
});

test('keeps its keys from the page beneath', async ({ ui, page }) => {
  await ui.open();
  await run(page, 'This or That? (anime)');
  await expect(ui.act('duelPick', 'tie')).toBeVisible();
  const round = () => page.evaluate('state.duel.idx');
  await find(page);
  for (const key of ['ArrowDown', 'ArrowLeft', 'ArrowRight', 'Tab', 'ArrowDown', 'ArrowRight', 'Alt+ArrowLeft', 's', 'z']) await page.keyboard.press(key);
  await expect(box(page)).toHaveValue('sz');
  // Even when the focus has been lost to a click on the title bar.
  await page.evaluate('document.activeElement.blur()');
  for (const key of ['ArrowLeft', 'ArrowDown', 's']) await page.keyboard.press(key);
  await expect(box(page)).toHaveValue('szs');
  await page.keyboard.press('Escape');
  await expect(page.locator('#modal-palette')).toHaveCount(0);
  expect(await round()).toBe(0);
  await page.keyboard.press('ArrowLeft');
  await expect.poll(round).toBe(1);
});

test('a redraw keeps what is typed and picked', async ({ ui, page }) => {
  await ui.open();
  await find(page, 'gla');
  await page.keyboard.press('ArrowDown');
  const id = await picked(page).getAttribute('data-arg');
  // A row above it goes: the pick stays on its title, not on its place.
  await page.evaluate(`library.splice(library.findIndex((x) => x.id === +'${await rows(page).first().getAttribute('data-arg')}'.slice(6)), 1); render()`);
  await expect(picked(page)).toHaveAttribute('data-arg', id);
  await expect(picked(page)).toHaveAttribute('id', 'pal-0');
  await expect(box(page)).toBeFocused();
  await page.keyboard.type('ss');
  await expect(box(page)).toHaveValue('glass');
});

test('stays shut on the login page', async ({ ui, page }) => {
  await ui.open();
  await page.evaluate('H.disconnect()');
  await expect(ui.act('connect')).toBeVisible();
  await page.keyboard.press('ControlOrMeta+k');
  await expect(page.locator('#modal-palette')).toHaveCount(0);
});

test('closes the wrap, which would cover it', async ({ ui, page }) => {
  await ui.open();
  await run(page, `Your ${new Date().getFullYear()} wrap`);
  await expect(page.locator('#wrap-overlay')).toBeVisible();
  await find(page, 'manga');
  await expect(page.locator('#wrap-overlay')).toHaveCount(0);
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: 'Your Manga' })).toBeVisible();
});

for (const theme of THEMES) {
  test(`looks right in ${theme}`, async ({ ui, page }) => {
    await page.addInitScript((t) => localStorage.setItem('mar_theme', t), theme);
    await ui.open();
    await ui.openTitle('Harbor of Glass');
    await find(page);
    await isSound(ui);
    await isReadable(ui, `in the palette, ${theme}`);
    await box(page).fill('a');
    await isSound(ui);
    await isReadable(ui, `in the palette's results, ${theme}`);
    // The window at its smallest.
    await page.setViewportSize({ width: 820, height: 560 });
    await isSound(ui);
    await expect(page.locator('#modal-palette > div')).toBeInViewport({ ratio: 1 });
  });
}

test.describe('a date being typed', () => {
  const date = (year, month, day) => ({ year, month, day });
  const start = (page) => page.locator('[data-change="setStartedAt"]');

  test.beforeEach(async ({ ui, page, anilist }) => {
    for (const id of [1001, 1003]) Object.assign(anilist.entry(id), { startedAt: date(2024, 6, 1), completedAt: date(2024, 7, 1) });
    await ui.open();
    await ui.openTitle('Harbor of Glass');
    await page.getByRole('tab', { name: 'Tags & details' }).click();
    await ui.settle();
    await start(page).focus();
  });

  test('is saved on its own title when the palette opens another', async ({ ui, page, anilist }) => {
    await page.keyboard.type('03152024');
    await run(page, 'Clockwork Orchard');
    await expect(page.getByRole('heading', { name: 'Clockwork Orchard' })).toBeVisible();
    await expect.poll(() => anilist.entry(1001).startedAt).toEqual(date(2024, 3, 15));
    await ui.settle();
    expect(anilist.entry(1003).startedAt).toEqual(date(2024, 6, 1));
  });

  test('is saved on its own title when a slow one opens in its place', async ({ ui, page, anilist }) => {
    // Not in the library, so AniList is asked first: the old page can still be typed on.
    const answer = await holdBack(page, '**/media/by-anilist/1020');
    await page.evaluate('void openTitleByAnilistId(1020)');
    await page.keyboard.type('03152024');
    await expect(start(page)).toHaveValue('2024-03-15');
    answer();
    await expect(page.getByRole('heading', { name: 'Harbor of Glass III' })).toBeVisible();
    await expect.poll(() => anilist.entry(1001)).toMatchObject({ startedAt: date(2024, 3, 15), completedAt: date(2024, 7, 1) });
    expect(anilist.entry(1020)).toBeUndefined();
  });

  test('is never saved on the title that took its place, whole or half typed', async ({ ui, page, anilist }) => {
    const sent = [];
    page.on('request', (r) => { if (r.url().endsWith('/dates')) sent.push(r.url()); });
    const switchTo = (id) => page.evaluate(`openDetail({ source: 'lib', item: library.find((x) => x.anilist_id === ${id}) })`);
    await page.keyboard.type('03152'); // the year 2
    await switchTo(1003);
    await expect(page.getByRole('heading', { name: 'Clockwork Orchard' })).toBeVisible();
    await ui.settle();
    expect(sent).toEqual([]);

    await page.getByRole('tab', { name: 'Tags & details' }).click();
    await ui.settle();
    await start(page).focus();
    await page.keyboard.type('04202024');
    await switchTo(1001);
    await expect.poll(() => anilist.entry(1003).startedAt).toEqual(date(2024, 4, 20));
    await ui.settle();
    expect(anilist.entry(1001).startedAt).toEqual(date(2024, 6, 1));
    expect(sent).toHaveLength(1);
  });
});

test('a progress number being typed is saved on its own title too', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  await ui.act('toggleProgressEditor').click();
  await page.locator('#in-dprogress').fill('7');
  await page.evaluate("openDetail({ source: 'lib', item: library.find((x) => x.anilist_id === 1011) })");
  await expect(page.getByRole('heading', { name: 'Nine Lives of Mio' })).toBeVisible();
  await expect.poll(() => anilist.entry(1010).progress).toBe(7);
  await ui.settle();
  expect(anilist.entry(1011).progress).toBe(11);
});

test('a series that is slow to load never replaces a rating started since', async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Harbor of Glass');
  // The palette offers it once the title's relations are in, as the page does.
  await expect(ui.act('startRatingChain')).toBeVisible();
  const answer = await holdBack(page, '**/media/*/series');
  await run(page, 'Rate its series');
  await run(page, 'Two Left Shoes');
  await expect(page.getByRole('heading', { name: 'Two Left Shoes' })).toBeVisible();
  await run(page, 'Edit your rating');
  await page.locator('#rs-track-input').fill('9');
  await ui.act('nextStep').click();
  const answered = page.waitForResponse('**/media/*/series');
  answer();
  await answered;
  await ui.settle();
  expect(await page.evaluate('[state.rating.ids.length, curRatingItem().anilist_id, state.rating.step, state.rating.scores.story]')).toEqual([1, 1007, 1, 9]);
});

test('a title that is slow to add never pulls you back to it', async ({ ui, page, anilist }) => {
  await ui.open();
  const added = (id) => page.waitForResponse((r) => r.request().method() === 'POST' && r.url().endsWith('/media') && r.request().postDataJSON().anilist_id === id);
  let release;
  await page.route('**/media', async (route) => { await new Promise((ok) => { release = ok; }); await route.continue(); });
  // From its page.
  await page.evaluate('void openTitleByAnilistId(1021)');
  await expect(page.getByRole('heading', { name: 'Lantern Keepers' })).toBeVisible();
  await run(page, 'Add as Planning');
  await run(page, 'Moth Parade');
  let answered = added(1021);
  await expect.poll(() => !!release).toBe(true);
  release();
  await answered;
  await expect.poll(() => anilist.entry(1021)?.status).toBe('PLANNING');
  await ui.settle();
  await expect(page.getByRole('heading', { name: 'Moth Parade' })).toBeVisible();
  // From the dialog on the search page.
  release = null;
  await run(page, 'Search AniList');
  await page.locator('[data-input="searchQuery"]').fill('tin whale');
  await ui.act('openImport', 1023).click();
  await ui.act('confirmAddRate').click();
  await find(page, 'Two Left Shoes');
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: 'Two Left Shoes' })).toBeVisible();
  answered = added(1023);
  await expect.poll(() => !!release).toBe(true);
  release();
  await answered;
  await expect.poll(() => anilist.entry(1023)?.status).toBe('PLANNING');
  await ui.settle();
  await expect(page.getByRole('heading', { name: 'Two Left Shoes' })).toBeVisible();
});

test('a title that is slow to open never pulls you back from another', async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Harbor of Glass');
  const answer = await holdBack(page, '**/media/by-anilist/1020');
  await page.evaluate('void openTitleByAnilistId(1020)');
  await run(page, 'Moth Parade');
  await expect(page.getByRole('heading', { name: 'Moth Parade' })).toBeVisible();
  const answered = page.waitForResponse('**/media/by-anilist/1020');
  answer();
  await answered;
  await ui.settle();
  await expect(page.getByRole('heading', { name: 'Moth Parade' })).toBeVisible();
});
