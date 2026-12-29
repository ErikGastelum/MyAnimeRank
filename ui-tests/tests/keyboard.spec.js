// The app without a mouse: every control can be reached, seen and pressed.

const { test, expect } = require('../lib/test');

const THEMES = ['midnight', 'twilight', 'sakura', 'lantern', 'daylight', 'manga'];
const CONTROLS = '[data-act]:not([data-act=""]):not([data-act="stop"]):not([id^="modal-"]), a[href], button, input, select, textarea';

/** Presses Tab all the way round, and returns the controls it never stopped at. */
async function skippedByTab(page) {
  // By place, not by element: an answer from AniList can redraw the page meanwhile.
  const now = () => page.evaluate((controls) => {
    const all = [...document.querySelectorAll(controls)].filter((el) => el.checkVisibility() && !el.closest('[inert]') && !el.disabled);
    return { at: all.indexOf(document.activeElement), names: all.map((el) => `${el.dataset.act ?? el.id} ${el.textContent.trim().slice(0, 40)}`) };
  }, CONTROLS);
  await page.evaluate(() => document.activeElement.blur());
  const { names } = await now();
  expect(names.length).toBeGreaterThan(3);
  const left = new Set(names.keys());
  // A date field takes several.
  for (let i = 0; left.size && i < names.length + 25; i++) {
    await page.keyboard.press('Tab');
    const { at, names: seen } = await now();
    // More of the page came in, such as Discover's shelves: start over with all of it.
    if (seen.length !== names.length) return skippedByTab(page);
    left.delete(at);
  }
  return [...left].map((i) => names[i]);
}

/** Presses Tab until the control has the focus. */
async function tabTo(page, control) {
  for (let i = 0; i < 150; i++) {
    // A redraw can swap the element just as it's looked up: then look again.
    const at = await control.evaluate((el) => (el.isConnected ? el === document.activeElement : null));
    if (at) return;
    if (at === false) await page.keyboard.press('Tab');
  }
  throw new Error(`Tab never reached ${control}`);
}

test('Tab reaches every control on the main pages', async ({ ui, page }) => {
  await ui.open();
  for (const go of [
    async () => {},
    () => ui.nav('discover'),
    () => ui.nav('social'),
    () => ui.nav('profile'),
    () => ui.openTitle('Harbor of Glass'),
    () => ui.act('editCurrent').click(),
  ]) {
    await go();
    await ui.settle();
    expect(await skippedByTab(page)).toEqual([]);
  }
});

for (const theme of THEMES) {
  test(`what has the focus stands out in ${theme}`, async ({ ui, page }) => {
    await page.addInitScript((t) => localStorage.setItem('mar_theme', t), theme);
    await ui.open();
    const problems = new Set();
    const check = async (presses) => {
      for (let i = 0; i < presses; i++) {
        await page.keyboard.press('Tab');
        const problem = await page.evaluate(() => {
          const pen = document.createElement('canvas').getContext('2d');
          const light = (color) => {
            pen.fillStyle = color;
            pen.fillRect(0, 0, 1, 1);
            const [r, g, b] = [...pen.getImageData(0, 0, 1, 1).data].map((c) => c / 255).map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
            return 0.2126 * r + 0.7152 * g + 0.0722 * b;
          };
          const el = document.activeElement;
          if (el === document.body) return null;
          const name = `${el.dataset.act ?? el.id}`;
          const drawn = el.type === 'range' ? el.parentElement.querySelector('[id$="thumb"]') : el;
          const { outlineStyle, outlineWidth, outlineColor } = getComputedStyle(drawn);
          if (outlineStyle !== 'solid' || parseFloat(outlineWidth) < 2) return `${name} has no outline`;
          let behind = drawn.parentElement;
          while (behind && getComputedStyle(behind).backgroundColor === 'rgba(0, 0, 0, 0)') behind = behind.parentElement;
          const [a, b] = [light(outlineColor), light(getComputedStyle(behind ?? document.body).backgroundColor)];
          const contrast = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
          return contrast < 3 ? `the outline on ${name} is ${contrast.toFixed(1)} to 1` : null;
        });
        if (problem) problems.add(problem);
      }
    };
    await check(25);
    await ui.openTitle('Harbor of Glass');
    await check(25);
    await ui.act('editCurrent').click();
    await check(25);
    await ui.act('cancelRating').click();
    await ui.openSettings();
    await check(15);
    expect([...problems]).toEqual([]);
  });
}

test('a click draws no outline', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('manga');
  await expect(ui.act('nav', 'manga')).toBeFocused();
  await expect(ui.act('nav', 'manga')).toHaveCSS('outline-style', 'none');
  await page.keyboard.press('Tab');
  await expect(ui.act('nav', 'discover')).toHaveCSS('outline-style', 'solid');
});

test('rates a title from the library to the last score', async ({ ui, page, anilist }) => {
  await ui.open();
  await tabTo(page, ui.act('nav', 'manga'));
  await page.keyboard.press('Enter');
  await expect(page.locator('#main-scroll')).toContainText('Your Manga');
  // Still on the tab just pressed, though the page was redrawn.
  await expect(ui.act('nav', 'manga')).toBeFocused();
  await tabTo(page, page.locator('#in-libSearch'));
  await page.keyboard.type('Long Corridor');
  await expect(page.locator('#in-libSearch')).toHaveValue('Long Corridor');
  await tabTo(page, ui.row('The Long Corridor'));
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: 'The Long Corridor' })).toBeVisible();
  await ui.settle();
  await tabTo(page, ui.act('editCurrent'));
  await page.keyboard.press(' ');
  for (let i = 0; i < 4; i++) {
    await tabTo(page, page.locator('#rs-track-input'));
    // From 5.0, half a point each.
    for (let n = 0; n < 6; n++) await page.keyboard.press('ArrowRight');
    await expect(page.locator('#rs-score-track')).toHaveText('8.0');
    await tabTo(page, ui.act('nextStep'));
    await page.keyboard.press('Enter');
  }
  await expect(ui.act('editCurrent')).toHaveText('Your score 8.0');
  await expect.poll(() => anilist.entry(2005)).toMatchObject({ score: 8, advanced: [8, 8, 8, 8] });
});

test('+1 keeps the focus, and Back returns to the same row', async ({ ui, page, anilist }) => {
  await ui.open();
  const plus = ui.act('incProgress', undefined, ui.row('Paper Comets'));
  await tabTo(page, plus);
  await page.keyboard.press('Enter');
  await expect(ui.row('Paper Comets')).toContainText('4 / 12 eps');
  await expect(plus).toBeFocused();
  await page.keyboard.press(' ');
  await expect.poll(() => anilist.entry(1010).progress).toBe(5);
  await ui.settle();
  await expect(plus).toBeFocused();

  await page.keyboard.press('Shift+Tab');
  await expect(ui.row('Paper Comets')).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: 'Paper Comets' })).toBeVisible();
  await ui.settle();
  await tabTo(page, ui.act('backView'));
  await page.keyboard.press('Enter');
  await expect(ui.row('Paper Comets')).toBeFocused();
});

test('a menu opens, takes the arrows and closes, and is skipped while shut', async ({ ui, page }) => {
  await ui.open();
  const button = ui.act('toggleLibMenu', 'Sort');
  const menu = page.locator('#menu-libSort');
  await tabTo(page, button);
  await expect(button).toHaveAttribute('aria-expanded', 'false');
  await page.keyboard.press('Tab');
  expect(await menu.evaluate((el) => el.contains(document.activeElement))).toBe(false);
  await page.keyboard.press('Shift+Tab');

  await page.keyboard.press('Enter');
  await expect(button).toHaveAttribute('aria-expanded', 'true');
  await page.keyboard.press('Tab');
  await expect(ui.act('setLibSort', 'score')).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(ui.act('setLibSort', 'title')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(menu).toHaveCSS('opacity', '0');
  await expect(button).toBeFocused();

  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('Enter');
  await expect(button).toContainText('Title');
  await expect(button).toBeFocused();

  // Tabbing away closes it.
  await page.keyboard.press('Enter');
  await expect(menu).toHaveCSS('opacity', '1');
  await page.keyboard.press('Shift+Tab');
  await expect(menu).toHaveCSS('opacity', '0');
});

test("a title's status and progress change from their menus", async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  await tabTo(page, ui.act('toggleProgressEditor'));
  await page.keyboard.press('Enter');
  await tabTo(page, page.locator('#in-dprogress'));
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.type('7');
  await page.keyboard.press('Tab');
  await expect.poll(() => anilist.entry(1010).progress).toBe(7);
  await page.keyboard.press('Escape');
  await tabTo(page, ui.act('toggleStatusEditor'));
  await page.keyboard.press('Enter');
  await tabTo(page, ui.act('setStatus', 'dropped'));
  await page.keyboard.press('Enter');
  await expect(ui.act('toggleStatusEditor')).toBeFocused();
  await expect.poll(() => anilist.entry(1010).status).toBe('DROPPED');
});

test('a dialog holds the focus, closes on Escape and gives it back', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('profile');
  await ui.settle();
  const gear = ui.act('openProfileSettings');
  await tabTo(page, gear);
  await page.keyboard.press('Enter');
  await ui.isOpen('#modal-profileSettings');
  await expect(page.getByRole('dialog', { name: 'Settings' })).toBeFocused();
  const inside = () => page.evaluate(() => !!document.activeElement.closest('#modal-profileSettings, #titlebar') || document.activeElement === document.body);
  for (let i = 0; i < 25; i++) {
    await page.keyboard.press('Tab');
    expect(await inside()).toBe(true);
  }
  await tabTo(page, ui.act('setTheme', 'manga'));
  await page.keyboard.press('Enter');
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'manga');
  await expect(ui.act('setTheme', 'manga')).toBeFocused();

  // One dialog opens another.
  await tabTo(page, ui.act('openBackups'));
  await page.keyboard.press('Enter');
  await ui.isOpen('#modal-backups');
  await expect(ui.act('createBackup')).toBeVisible();
  await page.keyboard.press('Escape');
  await ui.isClosed('#modal-backups');
  await expect(gear).toBeFocused();
});

test('the search dialog is ready to type in', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('discover');
  await ui.settle();
  await tabTo(page, ui.act('openDiscoverSearch'));
  await page.keyboard.press('Enter');
  await expect(page.locator('#in-dquery')).toBeFocused();
  await page.keyboard.type('lantern');
  const result = page.locator('#modal-search [data-act="openImport"]').first();
  await expect(result).toBeVisible();
  await ui.settle();
  await tabTo(page, result);
  await page.keyboard.press('Enter');
  await expect(page.getByRole('dialog', { name: 'Add to list' })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(page.locator('#modal-import')).toHaveCount(0);
  await expect(page.locator('#modal-search')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.locator('#modal-search')).toHaveCount(0);
  await expect(ui.act('openDiscoverSearch')).toBeFocused();
});

test('Enter on a button in Guess the score presses only that button', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('discover');
  await ui.act('openGuess').click();
  await expect(page.locator('#guess-progress')).toContainText('1 /');
  await tabTo(page, ui.act('guessLock'));
  await page.keyboard.press('Enter');
  // The answer is showing: the same press didn't go on to the next title.
  await expect(ui.act('guessNext')).toBeVisible();
  await expect(page.locator('#guess-progress')).toContainText('1 /');
  await page.keyboard.press('Enter');
  await expect(page.locator('#guess-progress')).toContainText('2 /');
});

test('Alt and the arrows move a title in your ranking', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.unfold('anime:completed');
  const order = () => page.locator('[data-rank-id]').evaluateAll((rows) => rows.map((r) => r.dataset.rankId));
  const before = await order();
  const row = page.locator('[data-rank-id][draggable]').nth(1);
  const id = await row.getAttribute('data-rank-id');
  const moved = page.locator(`[data-rank-id="${id}"]`);
  await tabTo(page, moved);
  await page.keyboard.press('Alt+ArrowDown');
  expect(await order()).not.toEqual(before);
  await expect(moved).toBeFocused();
  await page.keyboard.press('Escape');
  await expect.poll(order).toEqual(before);

  await expect(moved).toBeFocused();
  await page.keyboard.press('Alt+ArrowUp');
  await page.keyboard.press('Enter');
  await expect(ui.act('reorderApply')).toBeVisible();
  expect(anilist.saved).toEqual([]);
});

test('This or That still answers to the arrows', async ({ ui, page }) => {
  await ui.open();
  await ui.act('toggleLibMenu', 'Rank').click();
  await ui.act('openDuel').click();
  await expect(ui.act('duelPick', 'left')).toBeVisible();
  const main = page.locator('#main-scroll');
  await expect(main).toContainText(/1 \/ \d/);
  await tabTo(page, ui.act('duelPick', 'left'));
  await page.keyboard.press('ArrowRight');
  await expect(main).toContainText(/2 \/ \d/);
  await expect(ui.act('duelPick', 'left')).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(main).toContainText(/3 \/ \d/);
});

for (const [title, tab] of [['Quiet Signal', 'anime'], ['The Long Corridor', 'manga']]) {
  test(`the Next button stays put whatever the score (${tab})`, async ({ ui, page }) => {
    await ui.open();
    await ui.openTitle(title, tab);
    await ui.act('editCurrent').click();
    for (const size of [{ width: 1180, height: 760 }, { width: 900, height: 600 }]) {
      await page.setViewportSize(size);
      for (const scope of ['genre', 'all']) {
        await ui.act('setAnchorScope', scope).last().click();
        const inScope = new Set();
        for (let score = 1; score <= 10; score += 1.5) {
          await page.locator('#rs-track-input').fill(String(score));
          await ui.placed(score);
          // From the row of steps above, as the whole page slides in when it opens.
          inScope.add(await ui.act('nextStep').evaluate((el) => Math.round(el.getBoundingClientRect().top - document.getElementById('rs-steps').getBoundingClientRect().top)));
        }
        expect([...inScope]).toHaveLength(1);
      }
    }
    await page.setViewportSize({ width: 1180, height: 760 });
    await ui.act('cancelRating').click();
  });
}

test.describe('the mini-player', () => {
  test('counts, moves and switches lists', async ({ ui, page, anilist }) => {
    await ui.open();
    await page.goto(`${ui.url}/mini.html`);
    const row = page.locator('.row', { hasText: 'Paper Comets' });
    await expect(row).toBeVisible();
    expect(await skippedByTab(page)).toEqual([]);
    const plus = row.getByRole('button', { name: 'One more on Paper Comets' });
    await tabTo(page, plus);
    await expect(plus).toHaveCSS('outline-style', 'solid');
    for (let n = 3; n < 12; n++) {
      await page.keyboard.press('Enter');
      await expect(row.locator('.count')).toContainText(`${n + 1} / 12`);
    }
    await expect.poll(() => anilist.entry(1010).progress).toBe(12);
    // Finished, so +1 is gone: the focus stays on its row.
    await expect(row.locator('.title')).toBeFocused();
    await tabTo(page, page.getByRole('tab', { name: 'Watching' }));
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('Enter');
    await expect(page.getByRole('tab', { name: 'Reading' })).toHaveAttribute('aria-selected', 'true');
    await expect(page.getByRole('tab', { name: 'Reading' })).toBeFocused();
  });
});

test("the search page's category menu is skipped while shut, and closes on Escape", async ({ ui, page }) => {
  await ui.open();
  await ui.act('openSearch').click();
  const button = ui.act('toggleSearchCategoryMenu');
  const menu = page.locator('#menu-searchCategory');
  await tabTo(page, button);
  await page.keyboard.press('Tab');
  await expect(page.locator('#in-query')).toBeFocused();
  await page.keyboard.press('Shift+Tab');
  for (const close of ['Escape', 'Shift+Tab']) {
    await tabTo(page, button);
    await page.keyboard.press('Enter');
    await expect(menu).toHaveCSS('opacity', '1');
    await expect(button).toHaveAttribute('aria-expanded', 'true');
    await page.keyboard.press(close);
    await expect(menu).toHaveCSS('opacity', '0');
  }
  await tabTo(page, button);
  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('Enter');
  await expect(button).toContainText('Manga');
  await expect(button).toBeFocused();
  await expect(menu).toHaveCSS('opacity', '0');
  // And with the mouse, by clicking elsewhere.
  await button.click();
  await expect(menu).toHaveCSS('opacity', '1');
  await page.getByRole('heading', { name: 'Find something to rate' }).click();
  await expect(menu).toHaveCSS('opacity', '0');
});

test.describe('typing a date', () => {
  const start = (page) => page.locator('[data-change="setStartedAt"]');
  const finish = (page) => page.locator('[data-change="setCompletedAt"]');
  const date = (year, month, day) => ({ year, month, day });
  let sent;

  test.beforeEach(async ({ ui, page, anilist }) => {
    Object.assign(anilist.entry(1003), { startedAt: date(2024, 6, 1), completedAt: date(2024, 7, 1) });
    sent = [];
    page.on('request', (r) => { if (r.url().endsWith('/dates')) sent.push(r.postDataJSON()); });
    await ui.open();
    await ui.openTitle('Clockwork Orchard');
    await page.getByRole('tab', { name: 'Tags & details' }).click();
    await ui.settle();
    await tabTo(page, start(page));
  });

  test('saves both dates once each, when you leave the field or press Enter', async ({ ui, page, anilist }) => {
    await page.keyboard.type('03152024', { delay: 30 });
    await expect(start(page)).toHaveValue('2024-03-15');
    expect(sent).toEqual([]);
    // Past the calendar button. The save's redraw comes while the next one is typed.
    await page.keyboard.press('Tab');
    await page.keyboard.press('Tab');
    await page.keyboard.type('04202024', { delay: 30 });
    await page.keyboard.press('Enter');
    await expect.poll(() => anilist.entry(1003)).toMatchObject({ startedAt: date(2024, 3, 15), completedAt: date(2024, 4, 20) });
    await ui.settle();
    await expect(finish(page)).toBeFocused();
    expect(sent).toEqual([{ started_at: '2024-03-15', completed_at: '2024-07-01' }, { started_at: '2024-03-15', completed_at: '2024-04-20' }]);
  });

  test('both dates can move later, start first', async ({ ui, page, anilist }) => {
    ui.expectError(/422|date save failed/);
    await page.keyboard.type('08012024');
    await page.keyboard.press('Tab');
    await page.keyboard.press('Tab');
    await page.keyboard.type('08202024');
    await page.keyboard.press('Enter');
    await expect.poll(() => anilist.entry(1003)).toMatchObject({ startedAt: date(2024, 8, 1), completedAt: date(2024, 8, 20) });
    await ui.settle();
    await expect(start(page)).toHaveValue('2024-08-01');
    await expect(page.locator('#watch-dates [role="alert"]')).toHaveCount(0);
  });

  test('a refused date stays, says so, and can be put back', async ({ ui, page, anilist }) => {
    ui.expectError(/422|date save failed/);
    const alert = page.locator('#watch-dates [role="alert"]');
    await page.keyboard.type('08012024');
    await page.keyboard.press('Enter');
    await expect(alert).toContainText("Not saved: the start date can't be after the finish date.");
    await expect(start(page)).toHaveValue('2024-08-01');
    await tabTo(page, ui.act('dropDates'));
    await page.keyboard.press('Enter');
    await expect(alert).toHaveCount(0);
    await expect(start(page)).toHaveValue('2024-06-01');
    expect(anilist.entry(1003).startedAt).toEqual(date(2024, 6, 1));

    // Leaving at once: the bar says it, and leads back.
    await tabTo(page, start(page));
    await page.keyboard.type('08012024');
    await ui.nav('manga');
    const bar = page.locator('#sync-warning');
    await expect(bar).toContainText('Date not saved');
    await expect(bar).toContainText('Clockwork Orchard');
    await ui.act('openUnsavedDates').click();
    await expect(start(page)).toHaveValue('2024-08-01');
    await expect(alert).toBeVisible();
    await expect(bar).toBeHidden();
  });

  test('a date that failed to save can be tried again', async ({ ui, page, anilist }) => {
    ui.expectError(/500|date save failed/);
    await page.route('**/dates', (route) => route.fulfill({ status: 500, json: { detail: 'no' } }), { times: 1 });
    await page.keyboard.type('03152024');
    await page.keyboard.press('Enter');
    await expect(page.locator('#watch-dates [role="alert"]')).toContainText("Couldn't save the date.");
    await ui.act('retryDates').click();
    await expect.poll(() => anilist.entry(1003).startedAt).toEqual(date(2024, 3, 15));
    await expect(page.locator('#watch-dates [role="alert"]')).toHaveCount(0);
  });

  test('never saves half a date', async ({ ui, page, anilist }) => {
    // Half a year; a day wiped out; and Escape on a whole one.
    for (const keys of [['0', '3', '1', '5', '2', '0'], ['ArrowRight', 'Backspace'], ['0', '3', '1', '5', '2', '0', '2', '4', 'Escape']]) {
      await tabTo(page, start(page));
      for (const key of keys) await page.keyboard.press(key);
      await ui.act('setDetailTab').first().focus();
      await expect(start(page)).toHaveValue('2024-06-01');
      await ui.settle();
    }
    expect(sent).toEqual([]);
    expect(anilist.entry(1003).startedAt).toEqual(date(2024, 6, 1));
  });

  test('the arrows step a part, and erasing every part clears the date', async ({ ui, page, anilist }) => {
    await page.keyboard.press('ArrowRight');
    for (let i = 0; i < 3; i++) await page.keyboard.press('ArrowUp');
    await expect(start(page)).toHaveValue('2024-06-04');
    await page.keyboard.press('Enter');
    await expect.poll(() => anilist.entry(1003).startedAt).toEqual(date(2024, 6, 4));
    await ui.settle();
    await page.keyboard.press('ArrowLeft'); // still on the day; back to the month
    for (let i = 0; i < 3; i++) {
      await page.keyboard.press('Backspace');
      await page.keyboard.press('ArrowRight');
    }
    await page.keyboard.press('Enter');
    await expect.poll(() => anilist.entry(1003).startedAt?.year ?? null).toBe(null);
  });

  test('a redraw leaves what is typed, and the part you are on', async ({ page }) => {
    await page.keyboard.type('0315');
    await page.evaluate('render()');
    await page.keyboard.type('2024');
    await expect(start(page)).toHaveValue('2024-03-15');
    await page.keyboard.press('Enter');
    // On the day, with nothing typed yet.
    await page.keyboard.press('ArrowLeft');
    await page.evaluate('render()');
    await page.keyboard.type('20');
    await expect(start(page)).toHaveValue('2024-03-20');
  });

  test('"Put it back" wins over a try that is still running', async ({ ui, page, anilist }) => {
    ui.expectError(/500|date save failed/);
    const alert = page.locator('#watch-dates [role="alert"]');
    for (const status of [500, 200]) {
      let answer;
      let tries = 0;
      const held = new Promise((ok) => { answer = ok; });
      await page.route('**/dates', async (route) => {
        tries += 1;
        if (tries === 1) return route.fulfill({ status: 500, json: { detail: 'no' } });
        if (tries === 2) {
          await held;
          if (status === 500) return route.fulfill({ status, json: { detail: 'no' } });
        }
        return route.continue();
      });
      await start(page).focus();
      await page.keyboard.type('03152024');
      await page.keyboard.press('Enter');
      await ui.act('retryDates').click();
      await expect.poll(() => tries).toBe(2);
      await ui.act('dropDates').click();
      await expect(start(page)).toHaveValue('2024-06-01');
      answer();
      await expect.poll(() => tries).toBe(status === 200 ? 3 : 2);
      await ui.settle();
      await expect(alert).toHaveCount(0);
      await expect(start(page)).toHaveValue('2024-06-01');
      await expect.poll(() => anilist.entry(1003).startedAt).toEqual(date(2024, 6, 1));
      await page.unroute('**/dates');
    }
  });

  test('"Try again" keeps a newer date that came in meanwhile', async ({ ui, page, anilist }) => {
    ui.expectError(/500|date save failed/);
    await page.route('**/dates', (route) => route.fulfill({ status: 500, json: { detail: 'no' } }), { times: 1 });
    await page.keyboard.type('03152024');
    await page.keyboard.press('Enter');
    await expect(ui.act('retryDates')).toBeVisible();
    anilist.edit(1003, { completedAt: date(2024, 9, 9) });
    await page.evaluate('api.syncPull().then(loadRealLibrary)');
    await ui.act('retryDates').click();
    await expect.poll(() => anilist.entry(1003)).toMatchObject({ startedAt: date(2024, 3, 15), completedAt: date(2024, 9, 9) });
    await expect(finish(page)).toHaveValue('2024-09-09');
  });

  test("the outline stays on the field at its calendar button", async ({ page }) => {
    for (let i = 0; i < 3; i++) await page.keyboard.press('Tab');
    await expect(start(page)).toHaveCSS('outline-style', 'solid');
    await expect(finish(page)).toHaveCSS('outline-style', 'none');
  });
});

test('holding Escape closes one dialog, not the one under it', async ({ ui, page }) => {
  await ui.open();
  await ui.nav('discover');
  await ui.act('openDiscoverSearch').click();
  await page.locator('#in-dquery').fill('lantern');
  await page.locator('#modal-search [data-act="openImport"]').first().click();
  await expect(page.getByRole('dialog', { name: 'Add to list' })).toBeVisible();
  await page.keyboard.down('Escape');
  await page.keyboard.down('Escape');
  await page.keyboard.up('Escape');
  await expect(page.locator('#modal-import')).toHaveCount(0);
  await expect(page.locator('#modal-search')).toBeVisible();
});

test('a redraw waits until a title is dropped with the keyboard', async ({ ui, page }) => {
  await ui.open();
  await ui.unfold('anime:completed');
  const row = page.locator('[data-rank-id][draggable]').nth(1);
  const moved = page.locator(`[data-rank-id="${await row.getAttribute('data-rank-id')}"]`);
  await tabTo(page, moved);
  await page.keyboard.press('Alt+ArrowUp');
  await page.evaluate('render()');
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: 'Move it here?' })).toBeVisible();
});

test.describe('a save finishing', () => {
  test("keeps a rewatch's date being typed, and its field", async ({ ui, page, anilist }) => {
    Object.assign(anilist.entry(1003), { repeat: 1, startedAt: { year: 2024, month: 6, day: 1 }, completedAt: { year: 2024, month: 7, day: 1 } });
    await ui.open();
    await ui.openTitle('Clockwork Orchard');
    await page.getByRole('tab', { name: 'Tags & details' }).click();
    const finish = page.locator('[data-change="setCompletedAt"]');
    const again = page.locator('[data-change="setRewatchStart"]');
    await expect(again).toBeVisible();
    await ui.settle();
    const sent = [];
    page.on('request', (r) => { if (r.method() === 'PUT' && r.url().endsWith('/rewatches')) sent.push(r.postDataJSON().started_at); });
    // Typed at once; after the save is in; and on either side of it.
    for (const [day, before, midway] of [['11', 0, 0], ['12', 400, 0], ['13', 0, 400]]) {
      await finish.focus();
      await page.keyboard.type(`07${day}2024`);
      // Past the calendar button and "I only remember the month or year".
      for (let i = 0; i < 3; i++) await page.keyboard.press('Tab');
      await page.waitForTimeout(before);
      await expect(again).toBeFocused();
      await page.keyboard.type(`08${day}`);
      await page.waitForTimeout(midway);
      await page.evaluate('render()');
      await page.keyboard.type('2025');
      await page.keyboard.press('Enter');
      await expect.poll(() => sent.at(-1)).toBe(`2025-08-${day}`);
      await expect.poll(() => anilist.entry(1003).completedAt).toEqual({ year: 2024, month: 7, day: Number(day) });
      await ui.settle();
      await expect(again).toHaveValue(`2025-08-${day}`);
      await expect(again).toBeFocused();
    }
    expect(sent).toHaveLength(3);
  });

  // One tab each: going through every control of both takes too long on a busy computer.
  for (const tab of ['rating', 'details']) {
    test(`keeps the focus wherever it is on a title's ${tab} tab`, async ({ ui, page }) => {
      await ui.open();
      await ui.openTitle('Moth Parade');
      await ui.act('editCurrent').click();
      for (let i = 0; i < 5; i++) await ui.score(9);
      await ui.act('toggleScoreHistory').click();
      await page.locator(`[role="tab"][data-arg="${tab}"]`).click();
      await ui.settle();
      const controls = page.locator('#main-scroll').locator(CONTROLS);
      const count = await controls.count();
      for (let i = 0; i < count; i++) {
        const control = controls.nth(i);
        if (!(await control.isVisible()) || (await control.evaluate((el) => !!el.closest('[inert]') || el.disabled))) continue;
        await control.focus();
        await page.evaluate('invalidateInsights(); render()');
        await ui.settle();
        await expect(control).toBeFocused();
      }
    });
  }

  test('keeps a half-typed progress number', async ({ ui, page, anilist }) => {
    await ui.open();
    await ui.openTitle('Paper Comets');
    await ui.act('toggleProgressEditor').click();
    const field = page.locator('#in-dprogress');
    await field.focus();
    await page.keyboard.press('ControlOrMeta+a');
    await page.keyboard.type('1');
    await page.evaluate('render()');
    await page.keyboard.type('0');
    await expect(field).toHaveValue('10');
    await page.keyboard.press('Enter');
    await expect.poll(() => anilist.entry(1010).progress).toBe(10);
    // Too high is put right in the field.
    await page.keyboard.press('ControlOrMeta+a');
    await page.keyboard.type('99');
    await page.keyboard.press('Enter');
    await expect(field).toHaveValue('12');
  });
});

test("a studio's list can be searched", async ({ ui, page }) => {
  await ui.open();
  await ui.nav('profile');
  await ui.act('openStudio', 5001).click();
  const field = page.locator('[data-input="workListSearch"]');
  await field.click();
  await page.keyboard.type('lantern');
  await expect(field).toHaveValue('lantern');
});
