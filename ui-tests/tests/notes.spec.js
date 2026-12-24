// The note on a title, which is also its note on AniList.

const { test, expect } = require('../lib/test');

const note = (page) => page.locator('#in-note');

test('saves to AniList, and Cancel goes back to what was saved', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  await expect(ui.act('saveNote')).toHaveCount(0);
  await note(page).fill('Two lines,\nand <b>no</b> markup');
  await ui.act('saveNote').click();
  await expect(ui.act('saveNote')).toHaveCount(0);
  await expect.poll(() => anilist.entry(1010).notes).toBe('Two lines,\nand <b>no</b> markup');

  await note(page).fill('never mind');
  await ui.act('cancelNote').click();
  await expect(note(page)).toHaveValue('Two lines,\nand <b>no</b> markup');
  await ui.reload();
  await ui.openTitle('Paper Comets');
  await expect(note(page)).toHaveValue('Two lines,\nand <b>no</b> markup');
});

test('a note can be cleared', async ({ ui, page, anilist }) => {
  anilist.edit(1010, { notes: 'an old thought' });
  await ui.open();
  await ui.openTitle('Paper Comets');
  await expect(note(page)).toHaveValue('an old thought');
  await note(page).fill('');
  await ui.act('saveNote').click();
  await expect(ui.act('saveNote')).toHaveCount(0);
  await expect.poll(() => anilist.entry(1010).notes || '').toBe('');
  await ui.reload();
  await ui.openTitle('Paper Comets');
  await expect(note(page)).toHaveValue('');
});

test('a draft outlives leaving the page', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  await note(page).fill('half a thought');
  await ui.act('setDetailTab', 'relations').click();
  await ui.act('setDetailTab', 'rating').click();
  await expect(note(page)).toHaveValue('half a thought');
  await ui.openTitle('Nine Lives of Mio');
  await expect(note(page)).toHaveValue('');
  await ui.openTitle('Paper Comets');
  await expect(note(page)).toHaveValue('half a thought');
  expect(anilist.saved).toEqual([]);
});

test("a note over AniList's limit can't be saved", async ({ ui, page }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  await note(page).fill('x'.repeat(6001));
  await expect(page.locator('#note-footer')).toContainText('6,001 / 6,000');
  await expect(ui.act('saveNote')).toHaveAttribute('aria-disabled', 'true');
});

test('a note that came in while you were writing is never overwritten unseen', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  await note(page).fill('my draft');
  // Another window of the app pulls a note written on the website.
  anilist.edit(1010, { notes: 'written on the site' });
  expect((await page.request.post(`${ui.url}/sync/pull`)).ok()).toBe(true);

  ui.expectError(/409|note save failed/);
  await ui.act('saveNote').click();
  await expect(page.locator('#note-footer')).toContainText('This note changed on AniList while you were writing');
  await expect(page.locator('#note-footer')).toContainText('written on the site');
  await expect(note(page)).toHaveValue('my draft');
  expect(anilist.entry(1010).notes).toBe('written on the site');

  await ui.act('saveNote').click();
  await expect.poll(() => anilist.entry(1010).notes).toBe('my draft');
});

test('notes changed on both sides are a conflict', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  anilist.edit(1010, { notes: 'theirs' });
  await note(page).fill('mine');
  await ui.act('saveNote').click();
  await ui.act('openConflicts', undefined, page.locator('#sync-warning')).click();
  await expect(page.locator('#modal-conflict')).toContainText(/Note\s*mine[\s\S]*Note\s*theirs/);
  expect(anilist.entry(1010).notes).toBe('theirs');
  await ui.act('resolveConflict', 'remote').click();
  await expect(note(page)).toHaveValue('theirs');
  expect(anilist.saved).toEqual([]);
});

test('a note that fails to save is kept, exactly as written', async ({ ui, page, anilist }) => {
  await ui.open();
  await ui.openTitle('Paper Comets');
  const text = '\nstarts with a blank line </textarea><b id="loose">and markup</b>';
  await note(page).fill(text);
  await page.route('**/media/*/notes', (route) => route.abort());
  ui.expectError(/note save failed|ERR_FAILED/);
  await ui.act('saveNote').click();
  await expect(page.locator('#note-footer')).toContainText('Couldn’t save the note. Try again.');
  await expect(note(page)).toHaveValue(text);
  await expect(page.locator('#loose')).toHaveCount(0);

  await page.unroute('**/media/*/notes');
  await ui.act('saveNote').click();
  await expect.poll(() => anilist.entry(1010).notes).toBe(text.trim());
  await expect(ui.act('saveNote')).toHaveCount(0);
  await expect(note(page)).toHaveValue(text.trim());
});
