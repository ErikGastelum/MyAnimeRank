// The real app, in its browser mode (`--serve`), on a library of its own.

const { spawn } = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { DatabaseSync } = require('node:sqlite');
const { ME } = require('./catalog');
const { TOKEN } = require('./anilist');

const DAY = 86400_000;

class AppServer {
  constructor(anilistUrl) {
    this.anilistUrl = anilistUrl;
    this.dir = fs.mkdtempSync(path.join(os.tmpdir(), 'myanimerank-ui-'));
    this.db = path.join(this.dir, 'library.db');
    this.log = '';
  }

  async start() {
    // Another program can take a free port before the app does, so try again.
    for (let attempt = 1; ; attempt++) {
      const port = await freePort();
      this.url = `http://127.0.0.1:${port}`;
      this.child = spawn(process.env.MYANIMERANK_BIN, ['--serve', String(port)], {
        cwd: this.dir,
        env: { ...process.env, MYANIMERANK_DB: this.db, MYANIMERANK_ANILIST_URL: this.anilistUrl, RUST_LOG: 'info' },
        stdio: ['ignore', 'pipe', 'pipe'],
      });
      for (const out of [this.child.stdout, this.child.stderr]) out.on('data', (text) => { this.log += text; });
      this.exited = new Promise((ok) => {
        this.child.once('exit', ok);
        this.child.once('error', (e) => { this.log += e; ok(); });
      });
      if (await this.answers()) return;
      await this.kill();
      if (attempt === 3) throw new Error(`The app did not start.\n${this.log}`);
    }
  }

  async answers() {
    let gone = false;
    this.exited.then(() => { gone = true; });
    for (const end = Date.now() + 15_000; !gone && Date.now() < end; ) {
      // The log line rules out some other program answering on this port.
      if (this.log.includes(`serving on ${this.url}`)) {
        const up = await fetch(`${this.url}/auth/status`).then((r) => r.ok, () => false);
        if (up) return true;
      }
      await new Promise((ok) => setTimeout(ok, 25));
    }
    return false;
  }

  /** Signs in to the fake account, as logging in through AniList would. */
  signIn({ daysLeft = 365 } = {}) {
    const db = new DatabaseSync(this.db, { timeout: 5000 });
    try {
      db.prepare(`INSERT OR REPLACE INTO anilist_auth (id, access_token, token_expires_at, anilist_user_id, anilist_username, score_format)
        VALUES (1, ?, ?, ?, ?, 'POINT_10_DECIMAL')`).run(TOKEN, new Date(Date.now() + daysLeft * DAY).toISOString(), ME.id, ME.name);
    } finally {
      db.close();
    }
  }

  async kill() {
    this.child.kill();
    await this.exited;
  }

  async stop() {
    await this.kill();
    fs.rmSync(this.dir, { recursive: true, force: true, maxRetries: 5 });
  }
}

function freePort() {
  return new Promise((ok, no) => {
    const probe = net.createServer().once('error', no);
    probe.listen(0, '127.0.0.1', () => {
      const { port } = probe.address();
      probe.close(() => ok(port));
    });
  });
}

module.exports = { AppServer };
