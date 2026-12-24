// Builds the app before the tests run: the pages are compiled into it, so an
// old build would test old pages. MYANIMERANK_BIN tests a build you already
// have instead.

const { spawnSync } = require('node:child_process');
const path = require('node:path');

module.exports = () => {
  if (process.env.MYANIMERANK_BIN) return;
  const manifest = path.join(__dirname, '..', '..', 'src-tauri', 'Cargo.toml');
  const cargo = spawnSync('cargo', ['build', '--manifest-path', manifest, '--message-format=json-render-diagnostics'], {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], maxBuffer: 256 * 1024 * 1024,
  });
  if (cargo.error) throw cargo.error;
  if (cargo.status !== 0) throw new Error('The app did not build; see the errors above.');
  const built = cargo.stdout.split('\n').filter(Boolean).map((line) => JSON.parse(line)).findLast((m) => m.executable);
  process.env.MYANIMERANK_BIN = built.executable;
};
