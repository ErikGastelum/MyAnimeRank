// The desktop widget: mini.html?widget in its own window (src-tauri/src/widget.rs).

const { test, expect } = require('../lib/test');

const row = (page, title) => page.locator('.row', { hasText: title });
const next = (page) => page.locator('.next');

async function openWidget(ui) {
  await ui.page.setViewportSize({ width: 340, height: 430 });
  await ui.page.goto(`${ui.url}/mini.html?widget`);
}

/** Has the page get today's air dates with a change made to them. */
async function answerUpcoming(ui, change) {
  const json = await (await ui.page.request.get(`${ui.url}/upcoming`)).json();
  change(json);
  await ui.page.route('**/upcoming', (route) => route.fulfill({ json }));
}

/** Has the page think it's in the desktop app, and notes what it asks of it. */
async function inTheDesktopApp(page) {
  await page.addInitScript(() => {
    window.asked = [];
    const tray = { available: true, close_to_tray: false, widget: { on: false, pinned: true } };
    const heard = {};
    const listen = async (name, fn) => { heard[name] = fn; };
    const answers = {
      api: async ({ method, path, body }) => {
        const r = await fetch(path, { method, headers: { 'Content-Type': 'application/json' }, body: body ?? undefined });
        return { status: r.status, body: await r.text() };
      },
      tray_info: async () => structuredClone(tray),
      set_widget: async ({ on }) => { tray.widget.on = on; heard['tray-changed']?.({}); },
    };
    window.__TAURI__ = {
      core: { invoke: async (name, args) => { window.asked.push([name, args]); return answers[name]?.(args) ?? null; } },
      event: { listen },
      app: { getVersion: async () => '0.0.0' },
      window: { getCurrentWindow: () => ({ listen }) },
    };
  });
}
const asked = (page, name) => page.evaluate((n) => window.asked.filter(([x]) => x === n).map(([, args]) => args), name);

test('the widget shows the next episode and counts what you watch', async ({ ui, page, anilist }) => {
  await ui.open();
  await openWidget(ui);
  await expect(next(page)).toContainText('Paper Comets');
  await expect(next(page)).toContainText('Episode 6 of 12');
  await expect(next(page).locator('.in')).toHaveText(/^in [12] days?$/);
  // Watching only, with the episodes out that you haven't seen.
  await expect(page.locator('.row')).toHaveCount(2);
  const count = row(page, 'Paper Comets').locator('.count');
  await expect(count).toHaveText('3 / 12 eps · 2 to watch');
  const plus = page.getByRole('button', { name: 'One more on Paper Comets' });
  await plus.click();
  await expect(count).toHaveText('4 / 12 eps · 1 to watch');
  await plus.click();
  await expect(count).toHaveText(/^5 \/ 12 eps · next in [12] days?$/);
  await expect.poll(() => anilist.entry(1010).progress).toBe(5);
  await page.getByRole('button', { name: 'One more on Nine Lives of Mio' }).click();
  await expect(row(page, 'Nine Lives of Mio')).toContainText('Finished');
  // Nothing sticks out of the small window.
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(340);
});

test('the countdown runs down until the episode is out', async ({ ui, page }) => {
  await ui.open();
  const airs = Math.floor(Date.now() / 1000) + 30 * 3600;
  await answerUpcoming(ui, (r) => { for (const a of r.airing) a.airing_at = airs; });
  await page.clock.install();
  await openWidget(ui);
  await expect(next(page)).toContainText('Paper Comets');
  await page.clock.fastForward('29:30:00');
  await expect(next(page).locator('.in')).toHaveText(/^in (29|30|31) min$/);
  await page.clock.fastForward('32:00');
  await expect(next(page).locator('.in')).toHaveText('Out now');
  await expect(row(page, 'Paper Comets')).toContainText('3 to watch');
});

test('without air dates the list still works', async ({ ui, page }) => {
  await ui.open();
  await answerUpcoming(ui, (r) => { r.airing = []; });
  await openWidget(ui);
  await expect(next(page)).toHaveText("No air dates right now for what you're watching.");
  await expect(row(page, 'Paper Comets').locator('.count')).toHaveText('3 / 12 eps');
});

test('when AniList is down it keeps the dates it has and says so', async ({ ui, page }) => {
  await ui.open();
  await answerUpcoming(ui, (r) => { r.airing_due = true; });
  await page.route('**/upcoming/airing', (route) => route.fulfill({ status: 502, json: { detail: 'could not reach AniList' } }));
  ui.expectError(/status of 502|checking air dates failed/);
  await openWidget(ui);
  await expect(page.getByRole('status')).toHaveText("Couldn't reach AniList, so air dates may be old.");
  await expect(next(page)).toContainText('Paper Comets');
});

test.describe('logged out', () => {
  test.use({ signedIn: false });
  test('it asks you to log in', async ({ ui, page }) => {
    await openWidget(ui);
    await expect(page.locator('main')).toContainText('Log in to AniList');
    await expect(next(page)).toHaveCount(0);
  });
});

test('its own buttons, by keyboard', async ({ ui, page }) => {
  await ui.open();
  await inTheDesktopApp(page);
  await openWidget(ui);
  const pin = page.getByRole('button', { name: 'Keep on top' });
  await expect(pin).toHaveAttribute('aria-pressed', 'true');
  // Its place is only remembered once the title bar has been held.
  await pin.dispatchEvent('mousedown');
  expect(await asked(page, 'widget_grabbed')).toEqual([]);
  await page.getByText('Next episode').dispatchEvent('mousedown');
  expect(await asked(page, 'widget_grabbed')).toHaveLength(1);
  await pin.focus();
  await page.keyboard.press('Enter');
  await expect(pin).toHaveAttribute('aria-pressed', 'false');
  await expect(pin).toBeFocused();
  expect(await asked(page, 'set_widget_pinned')).toEqual([{ pinned: false }]);
  await page.keyboard.press('Escape');
  expect(await asked(page, 'hide_mini_player')).toEqual([]);
  // The same show is in the list too: a redraw keeps the focus where it was.
  const title = row(page, 'Paper Comets').locator('.title');
  await title.focus();
  await page.getByRole('button', { name: 'One more on Paper Comets' }).dispatchEvent('click');
  await expect(row(page, 'Paper Comets')).toContainText('4 / 12');
  await expect(title).toBeFocused();
  await page.keyboard.press('Enter');
  expect(await asked(page, 'open_main')).toEqual([{ id: Number(await title.getAttribute('data-id')) }]);
  await page.getByRole('button', { name: 'Hide the widget' }).click();
  expect(await asked(page, 'set_widget')).toEqual([{ on: false }]);
});

test('the command palette and Settings turn it on and off', async ({ ui, page }) => {
  await inTheDesktopApp(page);
  await ui.open();
  await page.keyboard.press('Control+k');
  await page.keyboard.type('desktop widget');
  await page.getByText('Show the desktop widget').click();
  await expect.poll(() => asked(page, 'set_widget')).toEqual([{ on: true }]);
  await ui.openSettings();
  const widget = page.getByRole('switch', { name: /Desktop widget/ });
  await expect(widget).toHaveAttribute('aria-checked', 'true');
  await widget.click();
  await expect(widget).toHaveAttribute('aria-checked', 'false');
  expect(await asked(page, 'set_widget')).toEqual([{ on: true }, { on: false }]);
});
