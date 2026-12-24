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
    await page.reload();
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
    await page.reload();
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
