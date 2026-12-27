// The detailed taste profile and the taste map (PRD 4.52).

const { test, expect } = require('../lib/test');
const { isSound, isReadable } = require('../lib/looks');

const card = (page, title) => page.locator(`[data-stat="${title}"]`);

async function openStats(ui, tab) {
  await ui.open();
  await ui.nav('profile');
  await ui.act('openInsights').click();
  if (tab) await ui.act('setStatsTab', tab).click();
  await expect(ui.page.locator('[data-stat]').first()).toBeVisible();
  await ui.settle();
}

test('the profile says what your scores say', async ({ ui, page }) => {
  await openStats(ui);
  const profile = page.locator('[data-stat$=" person"]');
  await expect(profile).toContainText(/Drawn to\s*Drama\s\+1\.0/);
  await expect(profile).toContainText('Kindest and strictest');
  // 7 anime have scores of their own; Ink and Ember only has an overall.
  await expect(profile).toContainText('From 7 titles you rated here');
  // Eight rated titles are too few for a usual range.
  await expect(profile).not.toContainText('Your usual range');
  // Only the movie isn't a TV show, and one title makes no average.
  await expect(card(page, 'Formats and lengths')).toHaveCount(0);
  await expect(page.locator('#stats-missing')).toContainText('Formats and lengths');
});

test('a row opens to the titles behind it, and Back finds it open', async ({ ui, page }) => {
  await openStats(ui);
  const studio = ui.act('toggleTasteRow', 'studio:Studio Heron');
  await studio.click();
  await expect(studio).toHaveAttribute('aria-expanded', 'true');
  const behind = page.getByRole('group', { name: 'Studio Heron' });
  await expect(behind.locator('[data-act="openDetail"]')).toHaveText([/Salt and Thunder.*8\.0/, /Moth Parade.*5\.8/]);
  await isSound(ui);
  await isReadable(ui, 'with a row open');

  await ui.page.setViewportSize({ width: 900, height: 600 });
  // Read at the click itself: Playwright may scroll further to make it.
  await page.evaluate(() => {
    const read = () => { window.leftAt = document.getElementById('main-scroll').scrollTop; };
    document.addEventListener('click', read, { capture: true, once: true });
  });
  await behind.getByText('Moth Parade').click();
  const top = await page.evaluate(() => window.leftAt);
  expect(top).toBeGreaterThan(0);
  await expect(page.getByRole('heading', { name: 'Moth Parade' })).toBeVisible();
  await ui.act('backView').first().click();
  await expect(behind).toBeVisible();
  expect(await page.locator('#main-scroll').evaluate((n) => n.scrollTop)).toBe(top);

  // Only one is open at a time, and a second click closes it.
  const category = ui.act('toggleTasteRow', 'category:audio');
  await category.click();
  await expect(behind).toHaveCount(0);
  await expect(page.getByRole('group', { name: 'Audio' })).toContainText('Harbor of Glass');
  await category.click();
  await expect(category).toHaveAttribute('aria-expanded', 'false');
});

test('a change made on a title opened from Stats is there on Back', async ({ ui, page }) => {
  await openStats(ui);
  await ui.act('toggleTasteRow', 'studio:Studio Heron').click();
  await page.getByRole('group', { name: 'Studio Heron' }).getByText('Moth Parade').click();
  await page.locator('[data-detailmenu]').first().waitFor();
  await page.evaluate(() => api.putStatus(state.current.item.id, 'paused')); // eslint-disable-line no-undef
  await ui.act('backView').first().click();
  await expect(page.locator('[data-stat$=" person"]')).toBeVisible();
  await expect(page.locator('#main-scroll')).not.toContainText('Loading stats');
});

test('the map groups your titles, and a group shows them', async ({ ui, page }) => {
  await openStats(ui, 'map');
  const groups = page.locator('[data-map-group]');
  await expect(groups).toHaveCount(2);
  // Everything but the four planned ones.
  await expect(page.locator('[data-map-id]')).toHaveCount(11);
  await isSound(ui);
  await isReadable(ui, 'on the taste map');

  const other = page.locator('[data-map-group][aria-pressed="false"]');
  const name = await other.locator('div > div').first().textContent();
  const id = await other.getAttribute('data-arg');
  const picked = ui.act('pickTasteGroup', id);
  await picked.focus();
  await page.keyboard.press('Enter');
  await expect(picked).toHaveAttribute('aria-pressed', 'true');
  await expect(picked).toBeFocused();
  await expect(card(page, name)).toBeVisible();
  const dots = page.locator(`[data-map-in="${id}"]`);
  await expect(page.locator('#taste-group > *')).toHaveCount(await dots.count());

  // Pointing at a dot names it; clicking one in the picked group opens it.
  await dots.first().hover();
  const title = await page.locator('#map-tip > div').first().textContent();
  await expect(page.locator('#map-tip')).toHaveCSS('opacity', '1');
  await dots.first().click();
  await expect(page.getByRole('heading', { name: title, exact: true })).toBeVisible();
  await ui.act('backView').first().click();
  await expect(picked).toHaveAttribute('aria-pressed', 'true');

  // A dot of another group picks that group first.
  await page.locator(`[data-map-id]:not([data-map-in="${id}"])`).first().click();
  await expect(picked).toHaveAttribute('aria-pressed', 'false');
  await expect(groups).toHaveCount(2);
});

test('the map says what it needs, and tries again after failing', async ({ ui, page }) => {
  await openStats(ui);
  await page.route('**/taste-map*', (route) => route.abort());
  ui.expectError(/taste map|Failed to load resource/);
  await ui.act('setStatsTab', 'map').click();
  await expect(page.getByText("Couldn't load your taste map")).toBeVisible();
  await page.unroute('**/taste-map*');
  await ui.act('setStatsTab', 'map').click();
  await expect(page.locator('#taste-map')).toBeVisible();
  // Five manga that aren't planned.
  await ui.act('setStatsType', 'manga').click();
  await expect(page.locator('#stats-missing')).toContainText('have at least 8 manga on your list besides planned ones, 5 so far');
});

test('the palette opens the map', async ({ ui, page }) => {
  await ui.open();
  await page.keyboard.press('Control+k');
  await page.locator('#in-palette').fill('taste map');
  await page.keyboard.press('Enter');
  await expect(page.locator('#taste-map')).toBeVisible();
});

test('from Home to a title on the map, and all the way back', async ({ ui, page }) => {
  await ui.openHome();
  await ui.act('openInsights').click();
  await ui.act('setStatsTab', 'map').click();
  await page.locator('#taste-group [data-act="openDetail"]').first().click();
  await ui.act('backView').first().click();
  await expect(page.locator('#taste-map')).toBeVisible();
  await ui.act('backInsights').click();
  await expect(page.getByRole('heading', { name: 'Home', exact: true })).toBeVisible();
});

test('a map that comes in while the mouse is down does not take the click', async ({ ui, page }) => {
  await openStats(ui, 'map');
  let answer;
  const held = new Promise((resolve) => { answer = resolve; });
  await page.route('**/taste-map?*', async (route) => { await held; await route.continue(); });
  // As after an edit in the widget: the old map stays up until the new one is in.
  await page.evaluate(() => { _tasteMapGen++; render(); }); // eslint-disable-line no-undef
  const other = page.locator('[data-map-group][aria-pressed="false"]').first();
  const name = await other.innerText();
  const box = await ui.place(other);
  await page.mouse.move(box.x + box.width / 2, box.y + 10);
  await page.mouse.down();
  const answered = page.waitForResponse('**/taste-map?*');
  answer();
  await answered;
  await page.waitForTimeout(100); // for a redraw that doesn't wait
  await page.mouse.up();
  await expect(page.locator('[data-map-group][aria-pressed="true"]')).toHaveText(name, { useInnerText: true });
});
