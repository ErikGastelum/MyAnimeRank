# MyAnimeRank

A personal, local desktop app for ranking anime and manga by **anchored
relative scoring**: you rate each title on several criteria by comparing it
against titles you've already scored in the same genre and media type, instead
of picking an isolated 1–10.

It's also an AniList client. You log in with your AniList account, your lists
sync both ways (status, progress, overall score), and you can browse Discover,
your activity feed, characters, staff, studios and user profiles, or have it pick an
anime to watch next. All metadata comes from AniList's GraphQL API.

The product spec is [`docs/PRD.md`](docs/PRD.md).

## How it's built

A single native Rust binary built with Tauri 2, in [`src-tauri/`](src-tauri/).
The API runs in-process (no local web server, no open port), SQLite holds the
library, and the UI is the single-file `frontend/index.html`, shown in a
frameless Tauri window.

## Install

Each [release](https://github.com/ErikGastelum/MyAnimeRank/releases) has three
installers. The builds are unsigned, so each OS asks once on first launch.

- **Windows 10/11:** `MyAnimeRank_<version>_windows-x64-setup.exe`. If
  SmartScreen says "Windows protected your PC", click **More info**, then
  **Run anyway**. It installs for your user only, no admin needed.
- **macOS (Apple Silicon and Intel):** `MyAnimeRank_<version>_macos-universal.dmg`.
  Drag MyAnimeRank to Applications. On first launch macOS blocks it: open
  **System Settings → Privacy & Security** and click **Open Anyway**, or run
  `xattr -dr com.apple.quarantine /Applications/MyAnimeRank.app`.
- **Linux (any modern x86_64 distro):** `MyAnimeRank_<version>_linux-x86_64.AppImage`.
  Make it executable (`chmod +x MyAnimeRank_*.AppImage`) and run it. If it
  complains about FUSE, install `libfuse2` (Ubuntu 22.04+: `sudo apt install
  libfuse2`, on 24.04 the package is `libfuse2t64`).

After that the app keeps itself up to date: at launch it checks the latest
published release and, when there's a newer version, shows an **Update &
restart** banner. Settings shows your version and has a **Check for
updates** button. Updates are signed, and the app refuses one whose signature
doesn't match.

The tray icon opens a mini-player with +1 for everything you're watching or
reading. Closing the window quits the app; to keep it in the tray instead, turn
on **Keep running in the tray when closed** in Settings.

**Desktop widget** in Settings or the tray menu puts a small window on your
desktop with the next episode to air and what you're watching. It stays there
when you close the app, which keeps running until you hide the widget.

Settings also has six themes, four dark and two light, and **Make your own theme**
to choose the colors yourself.

The app opens on **Home**. **Customize** there lets you move its sections and
hide the ones you don't want, right on the page, so you see the result as you go.

**Your week**, from **Watch today** on Home, plans what to watch over the next seven
days: new episodes on the day they air, then the shows you're watching in turns,
in the time you set for each weekday.

**Watch order** on a title's page lists its series in the order it came out, films and
specials included, and says which one is next for you.

**Stalled shows** on Home lists the shows you dropped off: watching, with an episode
out, and no progress for 3 weeks. Keep, pause or drop each from there.

**On this day** on Home shows what you started and finished on today's date in past
years. Its page goes to other days too.

**Select** on the Anime and Manga tabs changes the status of many titles at once.
It says how many before it does, and names any title AniList didn't take.

**Time left** says how long an anime takes to finish from where you are, on its page,
in the Anime tab (which can sort by it) and on Home. For a show that's still airing, its
page also says how much is out now and about when the last episode airs.

**Smart lists** on the Anime and Manga tabs fill themselves: set rules such as
"unrated, up to 12 episodes" once, and the list always shows what matches.

**Duels & recs** on the Social tab is for friends who use the app too: answer the
same This or That questions and compare, or recommend a title with a note. Each
is a message to copy into any chat, which your friend pastes into their app.

**Clean up** in the Rank menu lists titles with no score, missing progress or missing
dates, to fill in from one page. It never fills in anything itself. Titles whose
score an older version brought in wrong from AniList are there too, with both
scores to pick from.

Everything works from the keyboard too: Tab to move, Enter or Space to press,
the arrows within a list or menu, Escape to close. Ctrl+K (Cmd+K on a Mac)
opens a search box over any page: type to jump to a title of yours, a page or an
action, such as "this or that" or "export".

## Setup (Windows)

1. Install Rust from <https://rustup.rs> (it sets up the MSVC build tools it
   needs). WebView2 is already part of Windows 10/11.
2. AniList login: no setup needed. Log in with your own AniList account; the
   app's AniList client ID is built in and there is no client secret.

   To use a different AniList client instead, set its ID in the
   `ANILIST_CLIENT_ID` environment variable, or as `ANILIST_CLIENT_ID = "12345"`
   in `local_config.toml` in `%APPDATA%\com.erikgastelum.myanimerank\` (the
   environment variable wins if both are set). Whichever client is used, its
   redirect URI on AniList must stay exactly
   `http://localhost:8931/callback`.
3. Your library: the app keeps its database at
   `%APPDATA%\com.erikgastelum.myanimerank\library.db`. To bring an existing
   library over, close the app and **copy** your `library.db` there. Or point
   it anywhere with the `MYANIMERANK_DB` environment variable.

## Setup (macOS / Linux)

Login works the same way: no setup needed.

- **macOS:** run `xcode-select --install`, then install Rust from
  <https://rustup.rs>. The app's files live in
  `~/Library/Application Support/com.erikgastelum.myanimerank/`.
- **Linux:** install Rust from <https://rustup.rs>, plus the WebKitGTK
  libraries Tauri builds against. On Debian/Ubuntu (tested):

  ```bash
  sudo apt install build-essential pkg-config libssl-dev libgtk-3-dev \
    libwebkit2gtk-4.1-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev \
    librsvg2-dev libayatana-appindicator3-dev
  ```

  For other distros, see Tauri's list at
  <https://v2.tauri.app/start/prerequisites/#linux>. The library database
  lives in `~/.local/share/com.erikgastelum.myanimerank/` and an optional
  `local_config.toml` in `~/.config/com.erikgastelum.myanimerank/`.

The commands below are the same on every platform (use `export
MYANIMERANK_DB=...` instead of PowerShell's `$env:` syntax).

## Run

```powershell
cd src-tauri
cargo run                      # desktop window (debug build)
cargo run --release            # optimized build
cargo run -- --serve 8420      # browser dev at http://127.0.0.1:8420 (uses ./library.db or MYANIMERANK_DB)
```

Opening a database may migrate its schema, so copy `library.db` somewhere safe
before trying a new build against it.

To build an installer: `cargo install tauri-cli --version "^2" --locked`,
then `cargo tauri build` from `src-tauri/`. It makes the one installer for the
platform you're on: a setup `.exe` on Windows, a `.dmg` on macOS (add
`--target universal-apple-darwin` for one that runs on both Apple Silicon and
Intel), or an `.AppImage` on Linux.

## Release

1. Bump `version` in `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`
   (the release workflow refuses a tag that doesn't match).
2. Tag and push: `git tag v2.1.0 && git push origin v2.1.0`.
3. The workflow builds the three installers plus the updater files
   (`latest.json` and the macOS `.app.tar.gz`) into a draft release.
4. Publish the draft. Installed apps see the update on their next launch.

Signing updates needs the `TAURI_SIGNING_PRIVATE_KEY` and
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` repository secrets. The matching public
key is `plugins.updater.pubkey` in `tauri.conf.json`. Keep a backup of the
private key: without it, no installed copy will accept a new update. Local
`cargo tauri build` doesn't sign anything and doesn't need the key.

## Test

```powershell
cd src-tauri
cargo test                     # in-memory databases and a fake AniList, never the network
cargo clippy --all-targets     # lint; kept warning-free
```

The UI tests open the app's pages in a real browser and click through them:
every page, rating, This or That, sync conflicts, notes, themes, settings, the
keyboard, the command palette, bulk edit, smart lists, adding many titles,
the cleanup page and undo.
Each test starts the real app (`--serve`) on a new, empty library with its own
fake AniList, so they never touch your library or anyone's AniList account.
They need Node 22.13 or newer.

```powershell
cd ui-tests
npm ci                                              # once
npx playwright install chromium-headless-shell      # once
npm test                       # builds the app, then takes about a minute
npm test -- notes              # only tests/notes.spec.js
npx playwright test --headed --workers 1    # watch it happen (needs `npx playwright install chromium`)
npm run report                 # screenshots and logs of the last run's failures
```

If a debug copy of the app is open on Windows, close it first: the build can't
replace a running program.

They also run on every pull request, along with `cargo test`. When you change what the app asks AniList
for, update `ui-tests/lib/anilist.graphql` and `anilist.js` to match: a request
the fake doesn't know fails the test that made it.

## License

MIT. See [LICENSE](LICENSE).
