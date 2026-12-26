// When an edit can't be saved, and quitting with edits on their way (FR-326, FR-327).
const { test, expect } = require('../lib/test');

const bar = (page) => page.locator('#sync-warning');
const idOf = (page, title) => page.evaluate((t) => library.find((x) => x.title === t).id, title);
const count = (page, id) => page.evaluate((i) => library.find((x) => x.id === i).progress, id);
/** Saves through this path fail until the returned function is called. */
async function refuse(ui, page, path, method = 'PUT') {
  ui.expectError(/saving failed|reading what was saved failed|status of 500/);
  let on = true;
  await page.route(path, (route) => (on && route.request().method() === method
    ? route.fulfill({ status: 500, contentType: 'application/json', body: '{"detail":"the disk is full"}' })
    : route.continue()));
  return () => { on = false; };
}

test('a count that was not saved goes back, and the page says so', async ({ ui, page }) => {
  await ui.openHome();
  const id = await idOf(page, 'Paper Comets');
  const now = page.locator('[data-home="now"]');
  const plus = now.getByRole('button', { name: '+1 for Paper Comets' });
  const allow = await refuse(ui, page, `**/media/${id}/progress`);
  await plus.click();
  await plus.click();
  await expect(bar(page)).toContainText('Not saved');
  await expect(bar(page)).toContainText('Paper Comets is still Watching, 3 / 12 eps');
  await expect(now).toContainText('3 / 12 eps');

  allow();
  await plus.click();
  await expect(bar(page)).toBeHidden();
  await expect(now).toContainText('4 / 12 eps');
  await expect.poll(async () => (await (await page.request.get(`${ui.url}/media/${id}`)).json()).progress).toBe(4);
});

test('only the clicks that were lost go back', async ({ ui, page }) => {
  await ui.openHome();
  const id = await idOf(page, 'Paper Comets');
  ui.expectError(/saving failed|status of 500/);
  let saves = 0;
  await page.route(`**/media/${id}/progress`, (route) => (saves++
    ? route.fulfill({ status: 500, body: '{}' }) : route.continue()));
  await page.evaluate((i) => { const el = { dataset: { arg: i } }, e = new Event('x'); for (let n = 0; n < 4; n++) H.incProgress(el, e); }, id);
  await expect(bar(page)).toContainText('is still Watching, 4 / 12 eps');
  expect(await count(page, id)).toBe(4);
});

test('a status and a score go back too', async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Moth Parade');
  const id = await page.evaluate(() => state.current.item.id);
  await refuse(ui, page, `**/media/${id}/*`);
  const was = await page.evaluate(() => STATUS_LABEL[state.current.item.status]);
  await page.evaluate(() => H.setStatus({ dataset: { arg: 'paused' } }));
  await expect(bar(page)).toContainText(`Moth Parade is still ${was},`);
  await page.locator('#sync-warning').getByLabel('Hide').click();
  await expect(bar(page)).toBeHidden();

  await ui.act('editCurrent').click();
  for (const value of [9, 9, 9, 9, 9]) await ui.score(value);
  await expect(bar(page)).toContainText('Moth Parade still has a score of 5.8');
  await expect(ui.act('editCurrent')).toHaveText('Your score 5.8');
});

test('when what was saved can not be read either, it says so and tries again', async ({ ui, page }) => {
  await ui.openHome();
  const id = await idOf(page, 'Paper Comets');
  await refuse(ui, page, `**/media/${id}/progress`);
  const readable = await refuse(ui, page, `**/media/${id}`, 'GET');
  await page.locator('[data-home="now"]').getByRole('button', { name: '+1 for Paper Comets' }).click();
  await expect(bar(page)).toContainText('Your last change to Paper Comets');
  readable();
  await expect(bar(page)).toContainText('is still Watching, 3 / 12 eps');
  await ui.act('openNotSaved').click();
  await expect(bar(page)).toBeHidden();
  await expect(page.locator('#main-scroll')).toContainText('Paper Comets');
});

test('nothing is said when it was saved and only the answer was lost', async ({ ui, page }) => {
  await ui.openHome();
  const id = await idOf(page, 'Paper Comets');
  ui.expectError(/saving failed|status of 500/);
  await page.route(`**/media/${id}/progress`, async (route) => { await route.fetch(); await route.fulfill({ status: 500, body: '{}' }); });
  await page.locator('[data-home="now"]').getByRole('button', { name: '+1 for Paper Comets' }).click();
  await page.evaluate(() => editsSaved());
  await expect(bar(page)).toBeHidden();
  expect(await count(page, id)).toBe(4);
});

test('logging out waits when an edit was just lost', async ({ ui, page }) => {
  await ui.openHome();
  const id = await idOf(page, 'Paper Comets');
  await refuse(ui, page, `**/media/${id}/progress`);
  await page.evaluate((i) => { H.incProgress({ dataset: { arg: i } }, new Event('x')); H.disconnect(); }, id);
  await expect(bar(page)).toContainText('Not saved');
  expect(await page.evaluate(() => state.connected)).toBe(true);
  // The same title again, with the bar still up.
  await page.evaluate((i) => { H.incProgress({ dataset: { arg: i } }, new Event('x')); H.disconnect(); }, id);
  await page.evaluate(() => editsSaved());
  await page.waitForTimeout(100);
  expect(await page.evaluate(() => state.connected)).toBe(true);
  await page.evaluate(() => H.disconnect());
  await expect.poll(() => page.evaluate(() => state.connected)).toBe(false);
});

/** As in the desktop app: notes the answers, and lets a test ask. */
async function inTheDesktopApp(page) {
  await page.addInitScript(() => {
    window.answers = [];
    window.heard = {};
    const listen = async (name, fn) => { window.heard[name] = fn; };
    window.__TAURI__ = {
      core: { invoke: async (name, args) => {
        if (['quit_answer', 'quit_listening', 'edit_lost', 'widget_done'].includes(name)) window.answers.push(args?.reply ?? name);
        if (name === 'tray_info') return { available: false, close_to_tray: false, widget: { on: false, pinned: true } };
        if (name !== 'api') return null;
        const r = await fetch(args.path, { method: args.method, headers: { 'Content-Type': 'application/json' }, body: args.body ?? undefined });
        return { status: r.status, body: await r.text() };
      } },
      event: { listen },
      app: { getVersion: async () => '0.0.0' },
      window: { getCurrentWindow: () => ({ listen }) },
    };
  });
}
const answers = (page) => page.evaluate(() => window.answers);

for (const [where, open, click] of [
  ['the main window', (ui) => ui.openHome(), (page) => page.locator('[data-home="now"]').getByRole('button', { name: '+1 for Paper Comets' }).click()],
  ['the widget', async (ui) => { await ui.open(); await ui.page.goto(`${ui.url}/mini.html?widget`); }, (page) => page.getByRole('button', { name: 'One more on Paper Comets' }).click()],
]) {
  test(`quitting hears from ${where} once its edits are saved`, async ({ ui, page }) => {
    await inTheDesktopApp(page);
    await open(ui);
    await expect.poll(() => answers(page)).toEqual(['quit_listening']);
    let save;
    const held = new Promise((ok) => { save = ok; });
    let works = true;
    await page.route('**/media/*/progress', async (route) => {
      await held;
      return works ? route.continue() : route.fulfill({ status: 500, body: '{}' });
    });
    await click(page);
    await click(page);
    await page.evaluate(() => { window.heard['quit-asked']({ payload: 1 }); });
    await page.waitForTimeout(300);
    expect(await answers(page)).toEqual(['quit_listening', 'saving']);
    save();
    await expect.poll(() => answers(page)).toEqual(['quit_listening', 'saving', 'saved']);

    ui.expectError(/saving (progress )?failed|status of 500/);
    works = false;
    await click(page);
    await page.evaluate(() => { window.heard['quit-asked']({ payload: 2 }); });
    // The widget's failures are told by the main window, which outlives it.
    const failed = where === 'the widget' ? ['edit_lost', 'saved', 'saving'] : ['failed', 'saving'];
    await expect.poll(async () => (await answers(page)).slice(3).sort()).toEqual(failed);
  });
}

test('the main window tells what the widget could not save, until it is saved', async ({ ui, page }) => {
  await inTheDesktopApp(page);
  await ui.openHome();
  const id = await idOf(page, 'Paper Comets');
  await page.evaluate((i) => window.heard['edit-lost']({ payload: i }), id);
  await expect(bar(page)).toContainText('Paper Comets is still Watching, 3 / 12 eps');
  await page.evaluate(() => { window.heard['quit-asked']({ payload: 1 }); });
  await expect.poll(async () => (await answers(page)).slice(1)).toEqual(['saving', 'failed']);

  await page.request.put(`${ui.url}/media/${id}/progress`, { data: { progress: 4 } });
  await page.evaluate((i) => window.heard['library-changed']({ payload: `/media/${i}/progress` }), id);
  await expect(bar(page)).toBeHidden();
  await page.evaluate(() => { window.heard['quit-asked']({ payload: 2 }); });
  await expect.poll(async () => (await answers(page)).slice(3)).toEqual(['saving', 'saved']);
});

test('the widget stops saying so once it is saved from another window', async ({ ui, page }) => {
  await inTheDesktopApp(page);
  await ui.open();
  const id = await idOf(page, 'Paper Comets');
  await page.goto(`${ui.url}/mini.html?widget`);
  const allow = await refuse(ui, page, `**/media/${id}/progress`);
  ui.expectError(/saving progress failed/);
  await page.getByRole('button', { name: 'One more on Paper Comets' }).click();
  await expect(page.getByText("Couldn't save. Try again.")).toBeVisible();
  allow();
  await page.request.put(`${ui.url}/media/${id}/progress`, { data: { progress: 4 } });
  await page.evaluate((i) => window.heard['library-changed']({ payload: `/media/${i}/progress` }), id);
  await expect(page.getByText("Couldn't save. Try again.")).toBeHidden();
});

test('a widget being closed saves its last clicks first', async ({ ui, page }) => {
  await inTheDesktopApp(page);
  await ui.open();
  await page.goto(`${ui.url}/mini.html?widget`);
  let save;
  const held = new Promise((ok) => { save = ok; });
  await page.route('**/media/*/progress', async (route) => { await held; await route.continue(); });
  const plus = page.getByRole('button', { name: 'One more on Paper Comets' });
  for (let n = 0; n < 3; n++) await plus.click();
  await page.evaluate(() => { window.heard['widget-closing']({}); });
  await page.waitForTimeout(200);
  expect(await answers(page)).toEqual(['quit_listening']);
  save();
  await expect.poll(() => answers(page)).toEqual(['quit_listening', 'widget_done']);
  const rows = await (await page.request.get(`${ui.url}/library?media_type=anime&status=watching`)).json();
  expect(rows.results.find((x) => x.title === 'Paper Comets').progress).toBe(6);
});

test('rating again after a score was lost clears it, and a count does not', async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Moth Parade');
  const id = await page.evaluate(() => state.current.item.id);
  const allow = await refuse(ui, page, `**/media/${id}/rating`);
  const rate = async (value) => {
    await ui.act('editCurrent').click();
    for (let i = 0; i < 5; i++) await ui.score(value);
  };
  await rate(9);
  await expect(bar(page)).toContainText('Moth Parade still has a score of 5.8');
  allow();
  await page.evaluate(() => api.putProgress(state.current.item.id, state.current.item.progress));
  await expect(bar(page)).toContainText('Moth Parade still has a score of 5.8');
  await rate(8);
  await expect(ui.act('editCurrent')).toHaveText('Your score 8.0');
  await expect(bar(page)).toBeHidden();
  expect(await page.evaluate(() => lostEdits().length)).toBe(0);
});

test('a change to many titles clears it too', async ({ ui, page }) => {
  await ui.openHome();
  const id = await idOf(page, 'Paper Comets');
  await refuse(ui, page, `**/media/${id}/progress`);
  await page.locator('[data-home="now"]').getByRole('button', { name: '+1 for Paper Comets' }).click();
  await expect(bar(page)).toContainText('Not saved');
  await page.evaluate((i) => api.putStatuses([i], 'paused'), id);
  await expect(bar(page)).toBeHidden();
});

test('redone while what was saved could not be read, it is not reported', async ({ ui, page }) => {
  await ui.openHome();
  const id = await idOf(page, 'Paper Comets');
  const allow = await refuse(ui, page, `**/media/${id}/progress`);
  const readable = await refuse(ui, page, `**/media/${id}`, 'GET');
  const plus = page.locator('[data-home="now"]').getByRole('button', { name: '+1 for Paper Comets' });
  await plus.click();
  await expect(bar(page)).toContainText('Your last change to Paper Comets');
  allow();
  await plus.click();
  await expect(bar(page)).toBeHidden();
  const read = page.waitForResponse((r) => r.url().endsWith(`/media/${id}`) && r.ok());
  readable();
  await read;
  await ui.settle();
  await expect(bar(page)).toBeHidden();
  expect(await count(page, id)).toBe(5);
});
