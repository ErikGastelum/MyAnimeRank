// What every test starts from: a fake AniList, the app signed in to it with an
// empty library, and a page. Nothing is shared, so tests run in any order and
// side by side.

const fs = require('node:fs');
const base = require('@playwright/test');
const { FakeAniList } = require('./anilist');
const { AppServer } = require('./server');

const { expect } = base;
const PIXEL = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkmPm/HgAFJwKBmQbF6wAAAABJRU5ErkJggg==', 'base64');

// The app's own fonts, so text takes the same room on every computer.
const FONTS = [['Overpass', 'overpass'], ['Overpass Mono', 'overpass-mono']].map(([family, name]) => {
  const file = require.resolve(`@fontsource-variable/${name}/files/${name}-latin-wght-normal.woff2`);
  return `@font-face{font-family:'${family}';font-weight:300 800;src:url(data:font/woff2;base64,${fs.readFileSync(file, 'base64')})}`;
}).join('\n');

/** The app's page, and how to get around in it. */
class Ui {
  constructor(page, url) {
    this.page = page;
    this.url = url;
    this.errors = [];
    this.expected = [];
    this.loading = new Set();
    const isApp = (request) => new URL(request.url()).origin === url && request.resourceType() !== 'document';
    page.on('request', (r) => { if (isApp(r)) this.loading.add(r); });
    for (const end of ['requestfinished', 'requestfailed']) page.on(end, (r) => this.loading.delete(r));
    page.on('framenavigated', () => this.loading.clear());
  }

  /**
   * Opens the app, waits for its first Pull to fill the library and goes on to
   * the Anime tab, where most tests start.
   */
  async open() {
    await this.openHome();
    await this.toAnime();
  }

  /** Opens it again, as closing and starting it would. */
  async reload() {
    await this.reloadHome();
    await this.toAnime();
  }

  /** The same two, staying on Home, where the app opens. */
  async openHome() {
    await this.page.goto(this.url);
    await this.started();
  }

  async reloadHome() {
    await this.page.reload();
    await this.started();
  }

  async started() {
    await expect(this.act('nav', 'anime')).toBeVisible();
    await this.settle();
  }

  // Without a click, which would leave the focus on the tab.
  async toAnime() {
    await this.page.evaluate(() => {
      /* global H */
      H.nav({ dataset: { arg: 'anime' } });
    });
    await this.settle();
  }

  /**
   * Waits until the page has everything it asked the app for. Each answer can
   * redraw the page, and a click is lost when its button is redrawn between
   * press and release.
   */
  async settle() {
    await this.page.evaluate(async () => { await document.fonts.ready; });
    for (let quiet = 0; quiet < 3; quiet = this.loading.size ? 0 : quiet + 1) await this.page.waitForTimeout(20);
  }

  /** Whatever runs this action when clicked, e.g. act('nav', 'manga'). */
  act(name, arg, within = this.page) {
    return within.locator(`[data-act="${name}"]${arg === undefined ? '' : `[data-arg="${arg}"]`}`);
  }

  /**
   * Where something is, for pressing the mouse there by hand. A redraw can take
   * it away between finding and measuring it, or move it just after, so this
   * waits until two looks agree.
   */
  async place(locator) {
    let box = null;
    await expect(async () => {
      const before = await locator.boundingBox();
      await this.page.waitForTimeout(50);
      box = await locator.boundingBox();
      expect(box).not.toBeNull();
      expect(box).toEqual(before);
    }).toPass({ timeout: 10_000 });
    return box;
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
    await this.settle();
  }

  async openSettings() {
    await this.nav('profile');
    await this.act('openProfileSettings').click();
    await this.isOpen('#modal-profileSettings');
  }

  /** Moves the criterion on screen to a score with the slider, then goes on. */
  async score(value) {
    await this.settle();
    await this.page.locator('#rs-track-input').fill(String(value));
    await expect(this.page.locator('#rs-score-track')).toHaveText(value.toFixed(1));
    await this.act('nextStep').click();
  }

  /** Waits for the titles beside the score to follow it, a moment later. */
  async placed(value) {
    await expect(this.page.locator('#rs-anchor-divider')).toHaveText(`— ${value.toFixed(1)} —`);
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
    // Only the app itself is reachable: covers are a dot, and the fonts are the
    // same ones from disk. Logging in opens a tab that would go on to AniList,
    // so it stays blank.
    await page.context().route(`${app.url}/auth/anilist/login`, (route) => route.fulfill({ contentType: 'text/html', body: 'AniList login' }));
    await page.context().route((url) => url.origin !== app.url, (route) => {
      if (route.request().url().startsWith('https://fonts.googleapis.com/')) return route.fulfill({ contentType: 'text/css', body: FONTS });
      return route.request().resourceType() === 'image' ? route.fulfill({ contentType: 'image/png', body: PIXEL }) : route.abort();
    });
    page.on('pageerror', (e) => ui.errors.push(e.stack));
    page.on('console', (m) => {
      if (m.type() === 'error') ui.errors.push(m.text());
    });
    await use(ui);
    expect(ui.errors.filter((e) => !ui.expected.some((p) => p.test(e))), 'errors on the page').toEqual([]);
  },
});

module.exports = { test, expect, PIXEL };
