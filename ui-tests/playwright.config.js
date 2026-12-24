const { defineConfig } = require('@playwright/test');

// node:sqlite works, but says it's experimental on every start.
process.env.NODE_OPTIONS = `${process.env.NODE_OPTIONS ?? ''} --disable-warning=ExperimentalWarning`.trim();

module.exports = defineConfig({
  testDir: 'tests',
  globalSetup: require.resolve('./lib/build'),
  fullyParallel: true,
  workers: '100%',
  forbidOnly: !!process.env.CI,
  // A test that only passes the second time is a bug, here or in the app.
  retries: 0,
  timeout: 30_000,
  expect: { timeout: 10_000 },
  reporter: process.env.CI ? [['list'], ['github'], ['html', { open: 'never' }]] : [['list'], ['html', { open: 'never' }]],
  use: {
    // The desktop window's own size (tauri.conf.json).
    viewport: { width: 1180, height: 760 },
    locale: 'en-US',
    actionTimeout: 10_000,
    contextOptions: { reducedMotion: 'reduce' },
    screenshot: 'only-on-failure',
    trace: process.env.CI ? 'retain-on-failure' : 'off',
  },
});
