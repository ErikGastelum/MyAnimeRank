# MyAnimeRank — Project Status

*Updated 2026-10-31: Friend Comparison (M10) is on `main`, and the fixes from
its independent audit are on `feature/friend-compare`. The port to Tauri 2 +
Rust replaced the Python app earlier (branch `remove-python`, merged); the
2026-10-25 Python status (cleanup and hardening, phases 1–7) is in git
history (`bea0e17`). 2026-10-30: Pick an anime (FR-84, branch
`feature/pick-an-anime`). 2026-12-09: This or That? re-ranking (PRD 4.15,
FR-87 to FR-94).*

---

## 1. What this project is

A personal, local desktop app for ranking anime and manga through **anchored
relative scoring**: you score each title on several criteria by comparing it
against titles you've already scored in the same genre and media type. It's
also an AniList client: login is required (FR-47), status, progress and
overall score sync both ways, and Discover, Feed, Characters/Staff/Studios/
Users, Favorites, Profile, Stats and Pick an anime are backed by AniList's
GraphQL API. The spec is `docs/PRD.md` (v2, through M11: M10 is Friend
Comparison, M11 Pick an anime).

| Layer | Tech |
|---|---|
| Desktop shell | Tauri 2 (frameless window, custom titlebar) |
| Language | Rust (edition 2021) |
| API | axum router, run in-process through one Tauri command (no server, no port) |
| HTTP client | reqwest (native TLS) |
| DB | SQLite via rusqlite (bundled), same schema as the Python app |
| Frontend | single vanilla HTML/JS file, no build step |
| Login | AniList implicit grant, built-in client ID, no secret |
| Tests / lint | `cargo test` (338), `cargo clippy --all-targets` (clean) |
| UI tests | Playwright in `ui-tests/`: `npm test` |
| On GitHub | both run on every pull request (`.github/workflows/tests.yml`) |

Platforms: Windows (WebView2), macOS (WebKit), Linux (WebKitGTK).

---

## 2. Why the port happened

The goal was a lighter, faster app. The Python version ran three things: a
Python interpreter, a uvicorn server in a subprocess, and a pywebview window
talking to it over HTTP. The Rust version is one native process (an ~8.5 MB
release binary) plus the OS webview. On Windows the whole app measured about
100 MB in Task Manager.

Tauri was chosen over a pure-Rust UI (GPUI, Iced, Slint) because it keeps the
existing frontend, which made the port a backend rewrite rather than a full
UI rebuild. A native UI would use less memory still, at the cost of
rebuilding every screen.

---

## 3. How it's organized

```text
src-tauri/src/main.rs     entry point; `--serve <port>` = browser dev mode
src-tauri/src/lib.rs      app state, Tauri setup, `api` and `start_login` commands
src-tauri/src/api.rs      every route (same paths/JSON/status codes as PRD §7), auth gate
src-tauri/src/db.rs       schema, migration of older DBs, rating math, queries
src-tauri/src/review.rs   Year in Review: the yearly recap built from stored ratings
src-tauri/src/season.rs   Seasonal tracker (idea 15, PRD 4.34): a season ranked week by week from score history
src-tauri/src/stalled.rs  Stalled shows (PRD 4.63): what you're watching but haven't got further in for 3 weeks
src-tauri/src/past.rs     On this day (PRD 4.66): what you started and finished on a date in past years
src-tauri/src/watch_order.rs  Watch order (PRD 4.67): a series in release order, and what's next for you
src-tauri/src/upcoming.rs Sequel radar and airing calendar (ideas 28, 29, PRD 4.43): what's due a check, what's news
src-tauri/src/insights.rs Insights batch (ideas 19-23): taste profile, studios, tags, drops, bias trends
src-tauri/src/group.rs    Group consensus (idea 31, PRD 4.20): group ranking, harmony, what's new to all of you
src-tauri/src/together.rs Watch together (idea 85, PRD 4.56): titles on both your and a friend's Planning list
src-tauri/src/calibration.rs  Calibration health and cross-genre anchors (ideas 11, 12, PRD 4.21)
src-tauri/src/predict.rs  Predicted score (idea 24): the blended guess and how close kept guesses got
src-tauri/src/franchise.rs  Franchise view and adaptation face-off (ideas 16, 10, PRD 4.24, 4.25)
src-tauri/src/duel.rs     This or That? (PRD 4.15): pair picking and suggested 0.5-step fixes
src-tauri/src/friend_codes.rs  Friend duels and recommendations as codes to paste (ideas 86, 87, PRD 4.57, 4.58)
src-tauri/src/bulk_add.rs  Add many titles: matching a pasted list of names (PRD 4.59)
src-tauri/src/daily.rs    Daily duel streaks and achievements (ideas 42, 45, PRD 4.28)
src-tauri/src/guess.rs    Guess the community score: picking a round's titles (idea 43, PRD 4.33)
src-tauri/src/anilist.rs  all GraphQL through one graphql() (errors/404/429 handling)
src-tauri/src/limiter.rs  the shared AniList budget: 27 per rolling 60 s, by priority (FR-86)
src-tauri/src/sync.rs     Pull, guarded push, conflicts, saved retry queue, friend
                          sync, the friend-list queue (one fetch per friend at a time)
src-tauri/src/oauth.rs    one-shot callback listener on 8931 (implicit grant)
src-tauri/src/cache.rs    TTL cache: Discover 10 min, Feed 60 s, pick lists 24 h
src-tauri/src/config.rs   built-in AniList client ID + optional overrides
src-tauri/tests/backend.rs  integration tests: in-memory DB, fake AniList server
frontend/themes.css       every color, one block per theme (idea 40, PRD 4.45)
frontend/themes.js        your own themes: all their colors, from the ones picked (idea 88, PRD 4.49)
ui-tests/                 the app's pages in a real browser, against a fake AniList
frontend/index.html       entire UI; talks to the API via Tauri, or fetch under --serve
```

**Data flow:** the page calls `apiFetch(path)`. In the app that becomes
`invoke('api', {method, path, body})`, which hands the request to the axum
router in-process. In `--serve` mode it's a normal same-origin fetch. Every
route except `/`, `/auth/status`, `/auth/anilist/login` and `/auth/logout` is
behind the login gate. Local edits (status, progress, repeat, rating, import)
write SQLite, then push to AniList in the background with a pre-push conflict
check (FR-58).

**Where data lives:** `library.db` in the OS app-data folder for
`com.erikgastelum.myanimerank` (Windows: `%APPDATA%\com.erikgastelum.myanimerank\`),
or wherever `MYANIMERANK_DB` points. The app creates the folder if it's
missing, and shows an error dialog instead of crashing if it can't open the
database.

---

## 4. How it was verified

- **Parity with the Python app:** both backends were run on copies of the same
  fixture database and sent the same requests, including writes and error
  cases. Responses and final database state were identical (46/46 in the first
  run, 80 requests in a later review), apart from error-detail wording.
- **Tests:** 221 Rust tests (209 in `tests/backend.rs`, 2 in `backup.rs`, 1 in `config.rs`, and the rest in the lib unit tests; 13 of them cover backup and restore, PRD 4.17, and 5 the Insights batch, FR-116 to FR-120);
  the shared limiter's 13 (FR-86) are listed under its own heading below.
  Pick an anime's 28 run against a fake AniList that pages like the real
  one (5000-entry limit included) and, for the prequel check (FR-85), has
  relations and per-id lookups that return related entries in full; its
  queries were also run against the live API, logged out
  (`docs/anilist-api-notes.md` #19-#30, Re:Zero's chain and query
  complexity included).
  Before the Python app was deleted, its 174 pytest cases were read through
  and everything not yet covered was ported: the full conflict-detection
  table, Pull imports of both media types (seeded ratings, values copied
  as-is, local-only rows untouched), guarded push (two-request clean push,
  score-format recheck, conflict leaves the retry queue, unrated never sends
  a score), media_type from AniList on import, NULL-criterion anchors,
  per-type status and score validation, AniList error classes (GraphQL
  errors, 404, 5xx, 429 with and without Retry-After), the login gate on
  every route enumerated from `api.rs`, and no CORS headers. No ported test
  found a behavior difference.
- **Not ported:** the Python retry-loop logging test (the Rust loop sleeps a
  real 30 s; testing it would need tokio's `test-util` feature) and the
  FastAPI lifespan tests (no Rust equivalent).
- **By hand:** Windows (window controls, library, login, writes, adding a
  title syncs to AniList, ~100 MB memory) and Linux (fresh user with no
  config, an existing library, login URL).
- **Shared AniList limiter (FR-86, `fix/rate-limit-budget`):** 13 tests
  against the fake AniList, on windows scaled down from a minute: each
  priority stops at its share (27/23/19), a click goes ahead of queued
  normal and background work, a raised background request goes at once,
  background waits while higher work is in flight, a 429 pauses every
  request and they resume highest priority first, a Retry-After over 30 s
  fails fast for everyone, `X-RateLimit-Remaining` below the limiter's own
  count slows it down, the push retry round stops at a 429 and with no
  spare budget and spaces titles, Discover is cached 10 minutes across
  toggles and waits at normal priority while a search goes, a pick that
  can't send its 4 now answers 429 with the wait and sends nothing, the
  debug endpoint's shape, and a mixed load through the routes (Pull and
  friend sync, the queue, rapid picks, Discover, searches, comparisons,
  ratings, push retries) that never puts more than 27 in any window as
  AniList counts them, on arrival. Ten hand mutations (budget, priority
  order, reserves, header reading, background 429 retries, counting from
  send instead of answer, the in-flight rule, head-of-line order, fail-fast,
  the shared pause) each fail at least one test.
  Headless smoke test: the real router and page (as `--serve`), real retry
  and friend-queue loops, on a temp DB, against a fake AniList logging every
  request, driven from two windows of the page for 130 s (Reroll whenever
  enabled, Discover toggled every 1.5 s, a rating, status change, search
  and comparison every 2.5 s). Busiest 60 s window: `main` 143 requests
  (75 and 79 429s with the fake enforcing 30/min, 10 failed picks); this
  branch 27, no 429s, no failed picks. The whole first burst (two Pulls,
  10 Discover shelves, picks, ratings, a comparison) fits in the first 4 s,
  after which a Reroll showed up to "Reroll in 57s": the limiter allows a
  full 27 at once and then waits for the window. Live, logged out: the
  app's client read `X-RateLimit-Remaining` 29, 28, 27 over three requests,
  matching its own count. Not verified: a real 429 (`Retry-After`,
  `X-RateLimit-Reset`), and the desktop window itself (no display here).
- **Friend Comparison (M10):** 34 more tests (84 in `tests/backend.rs`): the
  friend tables added to an existing `library.db` with its other tables
  byte-identical, the pre-FR-79 `friend` table migrated without a value
  changing, cascade on removal, no token and no mutation on friend fetches,
  score normalization (POINT_5/POINT_3 read in the friend's own format),
  private/unknown/own-account refusals, an empty public list, the comparison
  math, friend sync (pagination, mutual only by `isFollower` with your token
  and its followers-list fallbacks, unfollow vs manual, hide, unhide), the
  list queue (one friend per turn, pauses for other calls and after a 429, a
  failing friend doesn't block it, private friends wait a week, both waits
  survive a restart), a
  comparison fetching first, a comparison or Refresh during a fetch reusing
  it, one sync per login plus its Pull, the comparison's rules (always the 5
  largest gaps however small, "rarely disagree" only within half a point,
  completed lists tied by popularity, rows carrying your criteria and
  whether you rated in the app), popularity from Search imports and Pull,
  Pull never changing `rating.source`, the `rating.source` migration leaving
  every row intact, and every PRD §7 shape. The UI was driven in headless
  Chromium against the real router: before/after screenshots of each
  comparison change against a fake AniList, the bottom nav on every page at
  900 and 1440 px, Back keeping scroll, open rows and the lit tab through a
  comparison, a title's friend chips catching up after the queue fetches a
  friend, and "Rate it now" saving through the stepper.
  Checked against the live AniList API (logged out) on temp DBs: public,
  private, unknown and empty-list users, every score format, lists of 11,905
  and 19,944 entries, add/compare/refresh/remove, two requests per fetch, a
  56-follow sync, mutual only, the queue's pace, a comparison jumping the
  queue, the migration on a database the earlier build wrote, and the
  comparison page with real data (no requests while expanding rows or
  showing whole lists). Findings in
  `docs/anilist-api-notes.md` #17 and #18.

---

## 5. Differences from the Python app (deliberate)

- Login uses the implicit grant with a built-in client ID. No secret and no
  config file needed, and the login page opens in the system browser. A
  different client ID can come from `ANILIST_CLIENT_ID` or `local_config.toml`.
- Adding a title (`POST /media`) now pushes it to AniList right away. Python
  only pushed on the next status/progress/rating change.
- Pull imports each new entry atomically and skips a failing entry instead of
  aborting the whole pull, and it runs right after login.
- `/insights` treats a NULL criterion as 0, where Python returned 500.
- The database lives in the app-data folder, not the repo.
- Expanded/collapsed library sections persist between launches (the page
  origin is now fixed).
- Error-detail text on 422s is a single string, not FastAPI's list.

---

## 6. Git state

- Default branch: **`main`**, on GitHub at `26b4737`: the Rust/Tauri app
  with Friend Comparison (M10). `rebuild`, `tauri-port` and `remove-python`
  were merged in and deleted.
- Current branch: **`feature/friend-compare`**, pushed and not merged yet:
  the fixes from the independent audit of M10, on top of `main`.

| Commit | What |
|---|---|
| `7a2fab6` | Search imports store AniList's popularity (PRD §5) |
| `8598de6` | Tests: a sub-point disagreement; Pull keeps `rating.source` |
| `0010746` | Each Back target keeps its lit tab; comparison pages light Profile |
| `d4b192b` | A login syncs friends once, through its Pull (FR-79) |
| `9d2bd6d` | Friend chips refresh once a friend's list is fetched |
| `8ef4698` | One fetch per friend at a time; others reuse it (FR-81) |
| `90b0a98` | A private list's status is grey, not amber |

The port's own commits, all on `main`:

| Commit | What |
|---|---|
| `7c54c06` | Port the desktop app to Tauri 2 + Rust (`src-tauri/`) |
| `bc9f2e1` | Unclip detail Status/Progress menus; require title on import; clippy |
| `fe9c2c3` | Hooks use `$CLAUDE_PROJECT_DIR` |
| `6a6a9a8`, `29504b4` | Login: implicit grant, built-in client ID; Pull after login |
| `c948df3` | Pull: atomic per-entry import, skip failures |
| `8995800` | Create a missing DB folder; error dialog instead of panic |
| `5e322b1` | Push a newly added title to AniList (FR-24) |
| `1d9cd8c` | README: macOS and Linux setup |

---

## 7. Still open

Roughly by priority:

1. **Downloadable builds for friends:** a GitHub Actions release workflow
   (tauri-action) that builds Windows/macOS/Linux installers on a version tag.
   There is no `.github/` yet. Builds will be unsigned (SmartScreen and
   Gatekeeper warnings on first launch).
2. **`--serve` defaults to `./library.db`.** `.claude/launch.json` runs it
   from `src-tauri/`, so it uses `src-tauri/library.db` unless
   `MYANIMERANK_DB` is set. Consider requiring `MYANIMERANK_DB` in that mode.
3. ~~**Retry queue is in memory only (FR-26).**~~ Fixed (backlog 46): the
   queue is saved in the library's `push_queue` table and survives a restart.
4. **Wire FR-25/FR-28:** the score-format consent dialog on first login, and a
   drift message when a push reports `score_format_drift`.
5. **Token expiry:** `token_expires_at` is stored but never checked (implicit
   grant tokens last about a year); show a clear re-login prompt.
6. ~~**Persist the retry queue** across restarts (FR-26).~~ Done, see item 3.
7. **macOS look:** the custom Windows-style titlebar buttons; consider native
   traffic-light controls on macOS only.
8. **Schema defects** (each a migration against live data): nullable
   `rating.animation`, no `ON DELETE CASCADE`.
9. **Hero tint CSS** is invalid and silently dropped; fixing it changes the look.
10. **UI labels use `text-transform:uppercase`**, against the CLAUDE.md convention.
11. **Request volume** (AniList's limit is 30 req/min): every request now
    goes through one shared limiter (FR-86, `src-tauri/src/limiter.rs`): at
    most 27 in any rolling 60 s, interactive > normal > background, a 429
    pauses everything and resumes in priority order, and it slows down when
    `X-RateLimit-Remaining` is lower than its own count. Discover loads its
    shelves one at a time and caches them 10 minutes; the push retry loop
    runs at background priority, one title per 5 s, and stops a round at a
    429 or when there's no spare budget. Still open, though now they only
    cost budget rather than risk a 429: debounce rapid +1 progress clicks;
    use the single-entry lookup in `resolve(remote)` and pending conflicts
    instead of the whole list; Discover's 6 shelves could be one aliased
    request. Open question: the limiter lets the whole 27 go at once, so a busy start can
    spend it in seconds and leave clicks waiting up to a minute (seen as
    "Reroll in 57s" in the smoke test); smoothing (say, half the budget per
    30 s) would trade that for slower first loads.
12. **Friend Comparison, still unverified:** the desktop window by hand
    (Friends section, Compare page, taste-match tooltip, friend chips on a
    detail page, expanding rows, "Rate it now", the bottom nav highlight),
    and WebKit/WebKitGTK rendering of the two-card grid; adding a private
    user *by name* (only by id was possible); a real 429's `Retry-After`; whether AniList lists private users in a
    following list at all.
13. **Mutual only with a real token is unverified:** it reads your own
    following list with your token for `isFollower` (`docs/anilist-api-notes.md`
    #18), tested only against the fake server. If AniList doesn't confirm the
    viewer, it falls back to reading every followers page, which a popular
    account can't afford in one minute.
14. **`rating.source` backfill can misfile old ratings:** a rating made in the
    app before the column existed, with every criterion equal (all 8s), is
    classed as from AniList, so the comparison offers "Rate it now" for it
    instead of showing its criteria until it's rated again (PRD §5).
15. **Pick an anime limits:** AniList pages through 5,000 results at most, so
    with more matches than that, picks come from the 5,000 oldest or newest
    entries (the picker says so). The first pick on a new set of filters
    that matches more than 50 titles costs two to three requests, and up to
    ~5 s with tag filters (probes past the end of the matches are full scans
    on AniList's side); rerolls after that are one request. A pick never
    sends more than 4 requests, 429 retries included, and the prequel check
    (FR-85) shares them: extra pages and the walk back to a next-up stop
    when they run out. Each next-up lookup brings the entry's related
    entries in full, so it settles two entries: a first pick from more than
    50 matches (one request left) reaches 2 entries back, enough for Re:Zero
    S3 -> "Next up: S2" with only S1 seen, and a reroll up to 6. Picks go
    through the shared limiter at interactive priority (FR-86); a pick
    starts only when its 4 requests could all go now, else it answers 429
    with the wait. Reroll waits 2 s after each pick, longer when the
    backend's `wait_ms` says so.
16. **Reroll's pacing uses the shared limiter** (`fix/rate-limit-budget`).
    The client-side counting (`PICK_RATE`, the 20-a-minute log) is gone:
    `POST /pick` returns `wait_ms`, or 429 with `wait_ms` when a pick can't
    run yet, so Discover, Feed and sync traffic count too. The 4-request cap
    per pick (`PICK_BUDGET` in `anilist.rs`) and the 2 s minimum gap stay.
