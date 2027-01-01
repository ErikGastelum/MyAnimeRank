// Making a theme of your own, and that no choice of colors makes the app unreadable.

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const MAKER = '#modal-themeMaker';
const root = (page) => page.locator('html');
const saved = (page) => page.evaluate(() => JSON.parse(localStorage.getItem('mar_themes')) ?? []);
const color = (page, name, on = 'html') => page.locator(on).first().evaluate((el, n) => getComputedStyle(el).getPropertyValue(`--${n}`), name);
const code = (page, key) => page.locator(`#in-theme-hex-${key}`);

/** Starts the app with these themes of yours, wearing the last one. */
async function withThemes(page, ...themes) {
  await page.addInitScript((list) => {
    if (localStorage.getItem('mar_themes')) return;
    localStorage.setItem('mar_themes', JSON.stringify(list));
    localStorage.setItem('mar_theme', list.at(-1).id);
  }, themes);
}

async function openMaker(ui) {
  await ui.openSettings();
  await ui.act('newTheme').click();
  await ui.isOpen(MAKER);
  await ui.isClosed('#modal-profileSettings');
}

test('makes a theme, wears it, and keeps it', async ({ ui, page }) => {
  await ui.open();
  await openMaker(ui);
  await isSound(ui);
  await expect(page.locator('#in-theme-name')).toHaveValue('My theme');
  await page.locator('#in-theme-name').fill('Deep <sea>');
  await page.locator('#in-theme-page').fill('#06202a');
  await expect(code(page, 'page')).toHaveValue('#06202a');
  await code(page, 'accent').fill('4DE');
  await expect(page.locator('#in-theme-accent')).toHaveValue('#44ddee');
  // Only the preview wears it so far.
  expect(await color(page, 'bg1', '[data-theme="draft"]')).toBe('#06202a');
  await expect(root(page)).toHaveAttribute('data-theme', 'midnight');

  await ui.act('themeSave').click();
  await ui.isClosed(MAKER);
  await expect(root(page)).toHaveAttribute('data-theme', /^my-/);
  expect(await color(page, 'bg1')).toBe('#06202a');
  expect(await color(page, 'accent')).toBe('#44ddee');
  expect(await saved(page)).toMatchObject([{ name: 'Deep <sea>', base: 'midnight', picks: { page: '#06202a', accent: '#44ddee' } }]);

  await ui.reload();
  expect(await color(page, 'bg1')).toBe('#06202a');
  await ui.openSettings();
  await isSound(ui);
  const tile = page.getByRole('radio', { name: 'Deep <sea>' });
  await expect(tile).toHaveAttribute('aria-checked', 'true');
  await ui.act('setTheme', 'sakura').click();
  await expect(tile).toHaveAttribute('aria-checked', 'false');
  await tile.click();
  expect(await color(page, 'accent')).toBe('#44ddee');
  await page.goto(`${ui.url}/mini.html`);
  await expect(page.locator('body')).toHaveCSS('background-color', 'rgb(6, 32, 42)');
});

test('changes and deletes a theme', async ({ ui, page }) => {
  await withThemes(page, { id: 'my-a', name: 'First', base: 'lantern', picks: {} }, { id: 'my-b', name: 'Second', base: 'sakura', picks: { accent: '#88ff88' } });
  await ui.open();
  await ui.openSettings();
  await page.getByRole('button', { name: 'Edit Second' }).click();
  await ui.isOpen(MAKER);
  await expect(code(page, 'accent')).toHaveValue('#88ff88');
  await page.getByRole('button', { name: 'Reset You' }).click();
  await expect(code(page, 'accent')).toHaveValue('#ff9ec4');
  await expect(page.locator('#theme-reset-accent')).toBeHidden();
  // The colors left alone follow the theme it starts from.
  await ui.act('themeBase', 'twilight').click();
  await expect(code(page, 'accent')).toHaveValue('#a893ff');
  await ui.act('themeSave').click();
  await expect(root(page)).toHaveAttribute('data-theme', 'my-b');
  expect(await color(page, 'accent')).toBe('#a893ff');
  expect((await saved(page)).map((t) => t.name)).toEqual(['First', 'Second']);

  await ui.openSettings();
  await page.getByRole('button', { name: 'Edit Second' }).click();
  await ui.act('themeAsk', 'delete').click();
  await expect(page.locator(MAKER)).toContainText('Delete this theme?');
  await ui.act('themeAsk', '').click();
  await ui.act('themeAsk', 'delete').click();
  await ui.act('themeDelete').click();
  await ui.isClosed(MAKER);
  await expect(root(page)).toHaveAttribute('data-theme', 'twilight');
  expect((await saved(page)).map((t) => t.name)).toEqual(['First']);
  await ui.reload();
  await expect(root(page)).toHaveAttribute('data-theme', 'twilight');
});

test('leaving asks first once something changed', async ({ ui, page }) => {
  await ui.open();
  await openMaker(ui);
  await page.keyboard.press('Escape');
  await ui.isClosed(MAKER);

  await openMaker(ui);
  await code(page, 'text').fill('#ffeecc');
  await page.keyboard.press('Escape');
  await expect(page.locator(MAKER)).toContainText('Leave without saving?');
  await ui.act('themeAsk', '').click();
  await expect(code(page, 'text')).toHaveValue('#ffeecc');
  await ui.act('closeThemeMaker').last().click();
  await ui.act('themeDiscard').click();
  await ui.isClosed(MAKER);
  await expect(root(page)).toHaveAttribute('data-theme', 'midnight');
  expect(await saved(page)).toEqual([]);
});

test('says when a color is shown differently, or two look alike', async ({ ui, page }) => {
  await ui.open();
  await openMaker(ui);
  await code(page, 'accent').fill('#101040');
  await expect(page.locator('#theme-note-accent')).toHaveText(/^Shown lighter, as #[0-9a-f]{6}, so it can be read$/);
  await code(page, 'page').fill('#808080');
  await expect(page.locator('#theme-note-page')).toHaveText(/^Shown (lighter|darker), as #/);
  await code(page, 'friend').fill('#101040');
  await expect(page.locator('#theme-alike')).toContainText('You and your friends look almost the same');

  // Half a code changes nothing, and is gone once you leave the field.
  await code(page, 'good').fill('#12');
  await expect(code(page, 'good')).toHaveAttribute('aria-invalid', 'true');
  await code(page, 'good').blur();
  await expect(code(page, 'good')).toHaveAttribute('aria-invalid', 'false');
  await expect(code(page, 'good')).not.toHaveValue('#12');
});

test('a page that redraws meanwhile leaves the maker alone', async ({ ui, page }) => {
  await ui.open();
  await openMaker(ui);
  await page.locator('#in-theme-page').focus();
  await page.locator('#in-theme-page').evaluate((el) => { window.picker = el; });
  await page.evaluate('render()');
  expect(await page.evaluate(() => window.picker.isConnected)).toBe(true);
  await code(page, 'page').fill('#1');
  await page.evaluate('render()');
  await page.evaluate('render()');
  await expect(code(page, 'page')).toBeFocused();
  await expect(code(page, 'page')).toHaveValue('#1');
  // Still gone once you leave the field, though it's a new one by now.
  await code(page, 'page').blur();
  await expect(code(page, 'page')).not.toHaveValue('#1');
});

test('a redraw that waited for the color never takes the next click away', async ({ ui, page }) => {
  await ui.open();
  await openMaker(ui);
  const pick = page.locator('#in-theme-accent');
  await pick.focus();
  await pick.fill('#44ddee');
  await page.evaluate('render()');
  await ui.act('themeSave').hover();
  await page.mouse.down();
  await page.waitForTimeout(80);
  await page.mouse.up();
  await ui.isClosed(MAKER);
  expect(await color(page, 'accent')).toBe('#44ddee');
});

test('a click from one color code to the next is never sent back', async ({ ui, page }) => {
  await ui.open();
  await openMaker(ui);
  await code(page, 'page').fill('#402010');
  await code(page, 'accent').fill('#77ffee');
  // On this page color the other one needs a note, which comes while typing.
  await code(page, 'page').click();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.type('#e0f0ff');
  await expect(page.locator('#theme-note-accent')).toContainText('Shown darker');
  await code(page, 'accent').click();
  await expect(code(page, 'accent')).toBeFocused();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.type('#aa0044');
  await expect(code(page, 'accent')).toHaveValue('#aa0044');
  await expect(code(page, 'page')).toHaveValue('#e0f0ff');
});

test('when it can’t be saved it says so and keeps your colors', async ({ ui, page }) => {
  await ui.open();
  await openMaker(ui);
  await code(page, 'accent').fill('#44ddee');
  ui.expected.push(/saving a theme failed/);
  await page.evaluate(() => { Storage.prototype.setItem = () => { throw new Error('full'); }; });
  await ui.act('themeSave').click();
  await expect(page.locator(MAKER)).toContainText("Couldn't save this on your computer");
  await expect(code(page, 'accent')).toHaveValue('#44ddee');
  await expect(root(page)).toHaveAttribute('data-theme', 'midnight');
});

test('the command palette makes and picks themes', async ({ ui, page }) => {
  await withThemes(page, { id: 'my-a', name: 'Harvest', base: 'lantern', picks: {} }, { id: 'my-b', name: 'Night', base: 'midnight', picks: {} });
  await ui.open();
  await page.keyboard.press('ControlOrMeta+k');
  await page.keyboard.type('Harvest');
  await page.keyboard.press('Enter');
  await expect(root(page)).toHaveAttribute('data-theme', 'my-a');
  await page.keyboard.press('ControlOrMeta+k');
  await page.keyboard.type('Make your own theme');
  await page.keyboard.press('Enter');
  await ui.isOpen(MAKER);
  // A new one starts from the one you're wearing.
  await expect(page.locator('[data-act="themeBase"][aria-checked="true"]')).toHaveAttribute('data-arg', 'lantern');
});

test('nothing run from the command palette loses colors being picked', async ({ ui, page }) => {
  await ui.open();
  await openMaker(ui);
  await code(page, 'accent').fill('#44ddee');
  for (const what of ['Export rankings', 'Make your own theme']) {
    await page.keyboard.press('ControlOrMeta+k');
    await page.keyboard.type(what);
    await page.keyboard.press('Enter');
    await expect(page.locator(MAKER)).toContainText('Leave without saving?');
    await ui.isOpen(MAKER);
    await ui.isClosed('#modal-export');
  }
  await ui.act('themeAsk', '').click();
  await expect(code(page, 'accent')).toHaveValue('#44ddee');
});

test('broken or unknown saved themes are left out', async ({ ui, page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('mar_theme', 'my-bad');
    localStorage.setItem('mar_themes', JSON.stringify([null, { id: 'my-bad', name: 'Bad', base: 'gone', picks: {} }, { id: 'x"]{}', name: 'Worse', base: 'sakura' },
      { id: 'my-ok', name: 'Fine', base: 'sakura', picks: { accent: 'red;}', page: '#000000' } }]));
  });
  await ui.open();
  await ui.openSettings();
  await expect(ui.act('setTheme')).toHaveCount(7);
  await expect(page.locator('[data-act="setTheme"][aria-checked="true"]')).toHaveAttribute('data-arg', 'midnight');
  expect(await color(page, 'accent', '[data-theme="my-ok"]')).toBe('#ff9ec4');
});

test('any colors at all keep text readable', async ({ ui, page }) => {
  await ui.open();
  const low = await page.evaluate(() => {
    /* global MyThemes */
    const luminance = (hex) => {
      const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const contrast = (a, b) => (Math.max(luminance(a), luminance(b)) + 0.05) / (Math.min(luminance(a), luminance(b)) + 0.05);
    let seed = 7;
    const random = (n) => { seed = (seed * 1103515245 + 12345) % 2147483648; return Math.floor((seed / 2147483648) * n); };
    const bases = Object.keys(MyThemes.built);
    const found = [];
    // Untouched, each of the six is exactly itself.
    for (const base of bases) {
      const { colors } = MyThemes.colorsOf({ base, picks: {} });
      for (const [name, value] of Object.entries(MyThemes.built[base])) if (colors[name] !== value) found.push(`${base}: ${name} became ${colors[name]}`);
    }
    for (let i = 0; i < 2000; i++) {
      const picks = {};
      for (const key of Object.keys(MyThemes.PICKS)) {
        if (random(10) < 6) picks[key] = random(5) ? `#${random(16777216).toString(16).padStart(6, '0')}` : ['#ffffff', '#000000', '#808080', '#ff0000', '#0000ff', '#ffff00'][random(6)];
      }
      const theme = { base: bases[random(6)], picks };
      const { colors } = MyThemes.colorsOf(theme);
      const check = (text, on, least) => { if (!(contrast(colors[text], colors[on]) >= least)) found.push(`${text} on ${on} in ${JSON.stringify(theme)}`); };
      for (const surface of ['bg0', 'bg1', 'glow', 's1', 's2', 's3']) {
        for (const text of ['t1', 't2', 't3', 't4', 'accent', 'friend', 'good', 'bad', 'warn', 'streak', 'fav']) check(text, surface, 4.5);
      }
      for (const fill of ['accent', 'accent-hover', 'warn', 'streak']) check('on', fill, 4.5);
      check('on-soft', 'accent', 4.5);
      for (let n = 1; n <= 8; n++) check(`hue${n}`, 'bg1', 3);
    }
    return found.slice(0, 10);
  });
  expect(low).toEqual([]);
});

const HARD = {
  'cards darker than the page': { page: '#1f2a44', cards: '#0a0f1c', text: '#8d99b3' },
  'grey on grey': { page: '#808080', cards: '#808080', text: '#808080', accent: '#808080', friend: '#808080', warn: '#808080', fav: '#808080' },
  'white with yellow': { page: '#ffffff', cards: '#ffffff', text: '#ffff00', accent: '#ffff00', warn: '#ffff00', bad: '#ffff00' },
  'saturated blue': { page: '#0000ff', cards: '#2020ff', accent: '#ff0000', friend: '#0000ff', good: '#004400' },
};
for (const [name, picks] of Object.entries(HARD)) {
  test(`everything can be read in ${name}`, async ({ ui, page }) => {
    await withThemes(page, { id: 'my-hard', name, base: 'midnight', picks });
    await ui.open();
    await isReadable(ui, 'on the Anime tab');
    await ui.nav('social');
    await ui.settle();
    await isReadable(ui, 'on Social');
    await ui.nav('profile');
    await ui.settle();
    await isReadable(ui, 'on Profile');
    await ui.openTitle('Harbor of Glass');
    await isReadable(ui, 'on a title');
    await ui.openSettings();
    await isReadable(ui, 'in Settings');
    await page.getByRole('button', { name: `Edit ${name}` }).click();
    await ui.isOpen(MAKER);
    await isReadable(ui, 'in the theme maker');
  });
}

for (const [name, picks] of Object.entries(HARD)) {
  test(`Home, the taste map, friends' pages and the widget can be read in ${name}`, async ({ ui, page }) => {
    test.slow();
    await withThemes(page, { id: 'my-hard', name, base: 'midnight', picks });
    await ui.openHome();
    await isReadable(ui, 'on Home');
    // Again when Home is redrawn meanwhile, which replaces the section.
    await expect(() => page.locator('[data-home="stats"]').scrollIntoViewIfNeeded({ timeout: 2000 })).toPass({ timeout: 15000 });
    await isReadable(ui, 'at the end of Home');
    await ui.act('homeCustomize').click();
    await ui.act('homeToggle', 'daily').click();
    await isReadable(ui, 'customizing Home');

    await ui.nav('profile');
    await ui.act('openInsights').click();
    await ui.act('toggleTasteRow', 'category:audio').click();
    await isReadable(ui, 'on the taste profile');
    await ui.act('setStatsTab', 'map').click();
    await expect(page.locator('[data-map-id]').first()).toBeVisible();
    await isReadable(ui, 'on the taste map');

    await ui.nav('social');
    await ui.act('openSocial', 'friends').click();
    await ui.act('toggleManageFriends').click();
    await ui.act('refreshFriend', 9002).click();
    await expect(page.locator('[data-friend="9002"]')).toContainText('fetched just now');
    await ui.settle();
    await ui.act('openSocial', 'together').click();
    await ui.act('toggleTogetherFriend', 9002).click();
    await isReadable(ui, 'on Watch together');
    await ui.act('openSocial', 'swap').click();
    await ui.settle();
    await isReadable(ui, 'on Duels & recs');
    await ui.act('startFriendDuel', 9002).click();
    await expect(ui.act('fduelPick', 'left')).toBeVisible();
    await isReadable(ui, 'in a friend duel');
    await ui.openTitle('Harbor of Glass');
    await ui.act('openRecommend').click();
    await expect(page.getByRole('dialog', { name: /recommend/i })).toBeVisible();
    await isReadable(ui, 'recommending a title');

    await page.setViewportSize({ width: 340, height: 430 });
    await page.goto(`${ui.url}/mini.html?widget`);
    await expect(page.locator('.next')).toContainText('Paper Comets');
    await expect(root(page)).toHaveAttribute('data-theme', 'my-hard');
    await isReadable(ui, 'in the widget', 'body');
  });
}

test('an open widget changes along when a theme is made and edited', async ({ ui, page }) => {
  await ui.open();
  const widget = await page.context().newPage();
  // The desktop app tells the widget's window by an event; see set_theme in tray.rs.
  await widget.addInitScript(() => {
    window.heard = {};
    const listen = async (name, fn) => { window.heard[name] = fn; };
    window.__TAURI__ = { core: { invoke: async (name) => (name === 'tray_info' ? { widget: { on: true, pinned: false } } : { status: 200, body: '{}' }) }, event: { listen }, window: { getCurrentWindow: () => ({ listen }) } };
  });
  await widget.goto(`${ui.url}/mini.html?widget`);
  const tell = async () => widget.evaluate((id) => window.heard['theme-changed']({ payload: id }), await root(page).getAttribute('data-theme'));
  await openMaker(ui);
  await code(page, 'page').fill('#102030');
  await ui.act('themeSave').click();
  await tell();
  expect(await color(widget, 'bg1')).toBe('#102030');
  await ui.openSettings();
  await ui.act('editTheme').click();
  await code(page, 'page').fill('#302010');
  await ui.act('themeSave').click();
  await tell();
  expect(await color(widget, 'bg1')).toBe('#302010');
});

test('fits the smallest window, and works from the keyboard', async ({ ui, page }) => {
  await page.setViewportSize({ width: 900, height: 600 });
  await ui.open();
  await openMaker(ui);
  await isSound(ui);
  await isReadable(ui, 'in the theme maker');
  await expect(page.locator(MAKER).getByRole('dialog')).toBeInViewport({ ratio: 1 });
  await page.locator('#in-theme-name').focus();
  await page.keyboard.type(' two');
  await page.keyboard.press('Enter');
  await ui.isClosed(MAKER);
  await expect(root(page)).toHaveAttribute('data-theme', /^my-/);
});
