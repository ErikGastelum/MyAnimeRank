// What every test starts from: a fake AniList, the app signed in to it with an
// empty library, and a page. Nothing is shared, so tests run in any order and
// side by side.

const base = require('@playwright/test');
const { FakeAniList } = require('./anilist');
const { AppServer } = require('./server');

const { expect } = base;
const PIXEL = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkmPm/HgAFJwKBmQbF6wAAAABJRU5ErkJggg==', 'base64');

/** The app's page, and how to get around in it. */
class Ui {
  constructor(page, url) {
    this.page = page;
    this.url = url;
    this.errors = [];
    this.expected = [];
  }

  /** Opens the app and waits for its first Pull to fill the library. */
  async open() {
    await this.page.goto(this.url);
    await expect(this.act('nav', 'anime')).toBeVisible();
  }

  /** Whatever runs this action when clicked, e.g. act('nav', 'manga'). */
  act(name, arg, within = this.page) {
    return within.locator(`[data-act="${name}"]${arg === undefined ? '' : `[data-arg="${arg}"]`}`);
  }

  async nav(tab) {
    await this.act('nav', tab).click();
  }

  /** A title's row on the Anime or Manga tab. */
  row(title) {
    return this.act('openDetail').filter({ has: this.page.getByText(title, { exact: true }) });
  }

  /** Opens a status that starts folded, e.g. 'anime:completed'. */
  async unfold(section) {
    await this.act('toggleSec', section).click();
  }

  /** Opens a title of yours from its library tab, wherever it's listed. */
  async openTitle(title, tab = 'anime') {
    await this.nav(tab);
    await this.page.locator('#in-libSearch').fill(title);
    for (const section of await this.act('toggleSec').all()) {
      if (await this.row(title).count()) break;
      await section.click();
    }
    await this.row(title).click();
    await expect(this.page.getByRole('heading', { name: title, exact: true })).toBeVisible();
  }

  async openSettings() {
    await this.nav('profile');
    await this.act('openProfileSettings').click();
    await this.isOpen('#modal-profileSettings');
  }

  /** Moves the criterion on screen to a score with the slider, then goes on. */
  async score(value) {
    await this.page.locator('#rs-track-input').fill(String(value));
    await expect(this.page.locator('#rs-score-track')).toHaveText(value.toFixed(1));
    await this.act('nextStep').click();
  }

  // Dialogs are always on the page, and only fade in when open.
  async isOpen(dialog) {
    await expect(this.page.locator(dialog)).toHaveCSS('opacity', '1');
  }

  async isClosed(dialog) {
    await expect(this.page.locator(dialog)).toHaveCSS('opacity', '0');
  }

  /** Lets errors like this one through; any other fails the test. */
  expectError(pattern) {
    this.expected.push(pattern);
  }
}

const test = base.test.extend({
  /** Set false to start logged out. */
  signedIn: [true, { option: true }],

  anilist: async ({}, use, testInfo) => {
    const anilist = new FakeAniList();
    await anilist.start();
    await use(anilist);
    await anilist.stop();
    if (testInfo.status !== testInfo.expectedStatus) {
      await testInfo.attach('anilist-requests.txt', { body: anilist.requests.join('\n') });
    }
    expect(anilist.malformed, "AniList's schema has no answer for these requests").toEqual([]);
  },

  app: async ({ anilist, signedIn }, use, testInfo) => {
    const app = new AppServer(anilist.url);
    await app.start();
    if (signedIn) app.signIn();
    await use(app);
    await app.stop();
    if (testInfo.status !== testInfo.expectedStatus) await testInfo.attach('app.log', { body: app.log });
  },

  ui: async ({ page, app }, use) => {
    const ui = new Ui(page, app.url);
    // Only the app itself is reachable: covers are a dot, and fonts are left out.
    await page.route((url) => url.origin !== app.url, (route) => (
      route.request().resourceType() === 'image' ? route.fulfill({ contentType: 'image/png', body: PIXEL }) : route.abort()));
    page.on('pageerror', (e) => ui.errors.push(e.stack));
    page.on('console', (m) => {
      if (m.type() === 'error' && !m.location().url.startsWith('https://fonts.')) ui.errors.push(m.text());
    });
    await use(ui);
    expect(ui.errors.filter((e) => !ui.expected.some((p) => p.test(e))), 'errors on the page').toEqual([]);
  },
});

module.exports = { test, expect, PIXEL };
