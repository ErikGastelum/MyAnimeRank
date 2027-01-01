// Changes made on AniList, and what happens when both sides changed.

const { test, expect } = require('../lib/test');

test('Pull brings in what changed on AniList', async ({ ui, anilist }) => {
  await ui.open();
  anilist.edit(1010, { progress: 9 });
  anilist.edit(1012, { status: 'CURRENT', progress: 2 });
  await ui.openSettings();
  await ui.act('pull').click();
  await ui.act('closeProfileSettings').last().click();
  await ui.nav('anime');
  await expect(ui.row('Paper Comets')).toContainText('9 / 12 eps');
  await expect(ui.row('Winter Cartographers')).toContainText('2 / 12 eps');
  expect(anilist.saved).toEqual([]);
});

test.describe('a title changed here and on AniList', () => {
  // AniList moves to episode 8 after the app's last look; then +1 here.
  test.beforeEach(async ({ ui, page, anilist }) => {
    await ui.open();
    anilist.edit(1010, { progress: 8, status: 'PAUSED' });
    await ui.act('incProgress', undefined, ui.row('Paper Comets')).click();
    await expect(page.locator('#sync-warning')).toContainText('Paper Comets also changed there');
    expect(anilist.saved).toEqual([]);
    await ui.act('openConflicts', undefined, page.locator('#sync-warning')).click();
    await ui.isOpen('#modal-conflict');
    await expect(page.locator('#modal-conflict')).toContainText('Sync conflict (1/1)');
    await expect(page.locator('#modal-conflict')).toContainText(/This app\s*Watching\s*Progress: 4\s*AniList\s*Paused\s*Progress: 8/);
  });

  test("keeping this app's sends it to AniList", async ({ ui, page, anilist }) => {
    await ui.act('resolveConflict', 'local').click();
    await ui.isClosed('#modal-conflict');
    await expect(page.locator('#sync-warning')).toBeEmpty();
    await expect(ui.row('Paper Comets')).toContainText('4 / 12 eps');
    expect(anilist.entry(1010)).toMatchObject({ progress: 4, status: 'CURRENT' });
  });

  test("using AniList's changes only this app", async ({ ui, page, anilist }) => {
    await ui.act('resolveConflict', 'remote').click();
    await ui.isClosed('#modal-conflict');
    await expect(page.locator('#sync-warning')).toBeEmpty();
    await ui.openTitle('Paper Comets');
    await expect(ui.act('toggleStatusEditor')).toHaveText('Paused');
    await expect(ui.act('toggleProgressEditor')).toHaveText('8 / 12 eps');
    expect(anilist.saved).toEqual([]);
  });

  test('left open, it is still there after a restart', async ({ ui, page, anilist }) => {
    await ui.act('closeConflicts').click({ position: { x: 5, y: 5 } });
    await ui.isClosed('#modal-conflict');
    await ui.reload();
    await expect(page.locator('#sync-warning')).toContainText('Paper Comets also changed there');
    await ui.openSettings();
    await expect(page.locator('#modal-profileSettings')).toContainText('1 conflict needs review');
    expect(anilist.saved).toEqual([]);
    expect(anilist.entry(1010).progress).toBe(8);
  });
});

test.describe('criteria that differ on both sides', () => {
  const MINE = [6, 6, 6, 6, 6];
  const THEIRS = [9, 8, 9, 8, 9];
  // Rated here while AniList can't be reached, and there at the same time.
  test.beforeEach(async ({ ui, page, anilist }) => {
    await ui.open();
    await ui.openTitle('Clockwork Orchard');
    await ui.act('editCurrent').click();
    anilist.down = true;
    for (const value of MINE) await ui.score(value);
    await expect(ui.act('editCurrent')).toHaveText('Your score 6.0');
    await expect.poll(() => anilist.requests.some((r) => r.includes('"mediaId":1003'))).toBe(true);
    anilist.edit(1003, { advanced: THEIRS, score: 8.6 });
    anilist.down = false;
    await ui.reload();
    await ui.isOpen('#modal-criteria');
    await expect(page.locator('#modal-criteria')).toContainText('Clockwork Orchard');
    await expect(page.locator('#modal-criteria')).toContainText(/Story\s*6\.0\s*9\.0/);
  });

  test("using AniList's takes them here", async ({ ui, anilist }) => {
    await ui.act('resolveCriteria', 'anilist').click();
    await ui.isClosed('#modal-criteria');
    await ui.openTitle('Clockwork Orchard');
    await expect(ui.act('editCurrent')).toHaveText('Your score 8.6');
    expect(anilist.entry(1003).advanced).toEqual(THEIRS);
  });

  test("keeping this app's writes them to AniList", async ({ ui, anilist }) => {
    await ui.act('resolveCriteria', 'local').click();
    await ui.isClosed('#modal-criteria');
    await ui.openTitle('Clockwork Orchard');
    await expect(ui.act('editCurrent')).toHaveText('Your score 6.0');
    await expect.poll(() => anilist.entry(1003)).toMatchObject({ advanced: MINE, score: 6 });
  });
});

test('a change AniList refuses says so, and can be sent again', async ({ ui, page, anilist }) => {
  await ui.open();
  anilist.refuseSaves = 'Validation says no';
  await ui.act('incProgress', undefined, ui.row('Paper Comets')).click();
  await expect(ui.row('Paper Comets')).toContainText('AniList refused');
  await ui.row('Paper Comets').click();
  await expect(page.locator('#push-refused-banner')).toContainText('Validation says no');
  anilist.refuseSaves = null;
  await ui.act('retryRefusedPush').click();
  await expect(page.locator('#push-refused-banner')).toHaveCount(0);
  expect(anilist.entry(1010).progress).toBe(4);
});

test('Pull lists every conflict, and answering one leaves the rest', async ({ ui, page, anilist }) => {
  await ui.open();
  const { results } = await (await page.request.get(`${ui.url}/library`)).json();
  // Another window of the app changes both while AniList can't be reached. A
  // change made on this page would be followed up here, with or without a Pull.
  anilist.down = true;
  for (const id of [1010, 1011]) {
    const { id: here } = results.find((m) => m.anilist_id === id);
    expect((await page.request.put(`${ui.url}/media/${here}/status`, { data: { status: 'paused' } })).ok()).toBe(true);
    await expect.poll(() => anilist.requests.some((r) => r.includes(`"mediaId":${id}`))).toBe(true);
  }
  anilist.edit(1010, { progress: 8 });
  anilist.edit(1011, { progress: 9 });
  anilist.down = false;

  await ui.openSettings();
  await ui.act('pull').click();
  const settings = page.locator('#modal-profileSettings');
  await expect(settings).toContainText('2 conflicts need review');
  await ui.act('openConflicts', undefined, settings).click();
  const dialog = page.locator('#modal-conflict');
  await expect(dialog).toContainText('Sync conflict (1/2)');
  const first = (await dialog.innerText()).includes('Paper Comets') ? 1010 : 1011;
  const second = 1010 + 1011 - first;
  await ui.act('resolveConflict', 'local').click();
  await expect(dialog).toContainText('Sync conflict (1/1)');
  await expect(dialog).toContainText(second === 1010 ? 'Paper Comets' : 'Nine Lives of Mio');
  await ui.act('resolveConflict', 'remote').click();
  await ui.isClosed('#modal-conflict');
  await expect.poll(() => anilist.entry(first)).toMatchObject({ status: 'PAUSED', progress: first === 1010 ? 3 : 11 });
  expect(anilist.entry(second)).toMatchObject({ status: 'CURRENT', progress: second === 1010 ? 8 : 9 });
});

test('Pull lists every rating that differs, and answering one leaves the rest', async ({ ui, page, anilist }) => {
  await ui.open();
  // Titles opened while AniList is down have nothing of its own to show.
  ui.expectError(/status of 502|could not reach AniList/);
  anilist.down = true;
  for (const [id, title] of [[1003, 'Clockwork Orchard'], [1005, 'Moth Parade']]) {
    await ui.openTitle(title);
    await ui.act('editCurrent').click();
    for (const value of [6, 6, 6, 6, 7]) await ui.score(value);
    await expect(ui.act('editCurrent')).toHaveText('Your score 6.2');
    await expect.poll(() => anilist.requests.some((r) => r.includes(`"mediaId":${id}`))).toBe(true);
    anilist.edit(id, { advanced: [9, 9, 9, 9, 9], score: 8 });
  }
  anilist.down = false;

  await ui.openSettings();
  await ui.act('pull').click();
  await ui.act('openCriteriaConflicts').click();
  await ui.isOpen('#modal-criteria');
  const dialog = page.locator('#modal-criteria');
  await expect(dialog).toContainText('Rating differs from AniList (1/2)');
  // AniList's overall was set apart from its categories.
  await expect(dialog).toContainText(/Overall\s*6\.2\s*8\.0\s*Story\s*6\.0\s*9\.0/);
  const first = (await dialog.innerText()).includes('Clockwork Orchard') ? 1003 : 1005;
  const second = 1003 + 1005 - first;
  await ui.act('resolveCriteria', 'local').click();
  await expect(dialog).toContainText('Rating differs from AniList (1/1)');
  await ui.act('resolveCriteria', 'anilist').click();
  await ui.isClosed('#modal-criteria');
  await expect.poll(() => anilist.entry(first).advanced).toEqual([6, 6, 6, 6, 7]);
  expect(anilist.entry(second).advanced).toEqual([9, 9, 9, 9, 9]);
  await ui.openTitle(second === 1003 ? 'Clockwork Orchard' : 'Moth Parade');
  await expect(ui.act('editCurrent')).toHaveText('Your score 8.0');
});

test("using AniList's side with no score there takes the score away, and it can be put back", async ({ ui, page, anilist }) => {
  await ui.open();
  const { advanced, score } = anilist.entry(1003);
  await ui.openTitle('Clockwork Orchard');
  await ui.act('toggleStatusEditor').click();
  anilist.edit(1003, { score: 0, advanced: advanced.map(() => 0), notes: 'from the site' });
  await ui.act('setStatus', 'paused').click();
  await ui.act('openConflicts', undefined, page.locator('#sync-warning')).click();
  await ui.isOpen('#modal-conflict');
  await expect(page.locator('#modal-conflict')).toContainText('Score: none');
  await ui.act('resolveConflict', 'remote').click();
  await ui.isClosed('#modal-conflict');
  await expect(ui.act('toggleStatusEditor')).toHaveText('Completed');
  await ui.act('toggleScoreHistory').click();
  await expect(page.locator('#main-scroll')).toContainText('No score now.');
  await expect(ui.act('undoHistory')).toHaveCount(0);
  await ui.settle();

  // The next edit sends nothing of the old score.
  await ui.act('toggleStatusEditor').click();
  await ui.act('setStatus', 'dropped').click();
  await expect.poll(() => anilist.entry(1003).status).toBe('DROPPED');
  expect(anilist.entry(1003).score).toBe(0);

  await ui.nav('profile');
  await ui.act('openChanges').click();
  const rows = page.locator('[data-change-row]');
  await expect(rows.nth(1)).toContainText(`Score ${score.toFixed(1)} removed`);
  await expect(rows.nth(1)).toContainText("Used AniList's in a sync conflict");
  await rows.nth(0).getByRole('button', { name: /^Undo/ }).click();
  await expect(rows.nth(0)).toContainText('Undone');
  await ui.settle();
  await rows.nth(1).getByRole('button', { name: /^Undo/ }).click();
  await expect.poll(() => anilist.entry(1003)).toMatchObject({ score, advanced, status: 'PAUSED' });
});
