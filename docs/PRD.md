*MyAnimeRank — PRD v2*

**Product Requirements Document**

**MyAnimeRank — A Personal Comparative Anime & Manga Ranking System**

*Local-first desktop app  •  Version 2.0 (Rebuild)  •  June 2026*

# 0. Why This Is a Rebuild, Not a Patch

Version 1 shipped anime-only, sourced from AniList for search/metadata. Manga support was added later as a series of incremental patches on top of that v1 code, and partway through, MAL (via the Jikan API) was introduced alongside AniList for import/export. That created two different ID spaces, two different field vocabularies (episodes vs. chapters, Watching vs. Reading), and two different type systems describing the same library — which is why manga entries started getting synced as anime: nothing in the data model forced "what kind of media is this" to be a single, unambiguous fact tracked from the moment an item enters the database.

This version fixes that at the architecture level instead of patching symptoms:

- **One API**: AniList only. No Jikan/MAL calls anywhere in the app.
- **One table**: anime and manga are both rows in a single `media` table, distinguished by a required `media_type` column — not parallel code paths that can drift apart.
- **`media_type` is set once**, at import, directly from AniList's own `MediaType` enum (`ANIME` / `MANGA`) — never inferred, guessed, or defaulted later.

# 1. Overview

MyAnimeRank is a personal, locally-hosted desktop app for ranking anime and manga through anchored relative scoring. Instead of isolated 1–10 ratings, you score one title per criterion, then rate each new title by judging it against titles you've already scored — anchored within the same genre and the same media type.

Example: if Naruto's Story is anchored at 8.0, adding Jujutsu Kaisen surfaces Naruto and other action anime you've rated so you can decide whether JJK's story is better or worse, and by how much. Manga anchors only against other manga — a manga is never compared against an anime's Animation/Audio criteria, because manga doesn't have those criteria.

The app runs entirely on your machine: a Rust backend running in-process inside a Tauri 2 desktop shell, a local SQLite database, and metadata pulled live from AniList's public GraphQL API. An active AniList login is required to use the app at all — see 4.6 — so the local library is always a mirror of a real AniList account, never a standalone dataset.

# 2. Goals & Non-Goals

## Goals

- Support both anime and manga as equal, first-class entries from a single AniList source.
- Rate anime on five criteria: Story, Characters, Animation, Audio, Enjoyment.
- Rate manga on four criteria: Story, Characters, Art, Enjoyment (no Audio).
- Score **1.0–10.0 in 0.5 increments**; overall = simple average of the active criteria for that media type.
- Drive new ratings through genre-based, same-media-type comparison against already-ranked titles.
- Autofill metadata (title, cover, genres, year, episodes/chapters) from AniList.
- Persist a local SQLite mirror of the connected AniList account so the app is fast and responsive, with restart-safe storage.
- Log in via AniList OAuth and keep status/progress/score in sync with your real AniList.co account (see 4.6).
- Browse Discover shelves, an activity feed of your own/following/global activity, and Character/Staff pages with live favoriting (see 4.7–4.9).
- Look up studios and other AniList users' public profiles from catalog Search (see 4.11).
- Compare your list against the public AniList lists of the people you follow (or anyone you add by username): taste match, score skew, disagreements, and what each of you has completed that the other hasn't (see 4.12).
- Pick a random anime to watch next, from the Planning list or from AniList titles not yet in the library (see 4.13).

## Non-Goals (v2 rebuild)

- No MAL/Jikan integration of any kind — removed entirely to eliminate the dual-source conflict.
- No user accounts, cloud hosting, or multi-user support — single local user, one AniList account connected at a time.
- No weighted criteria — averaging is unweighted.

# 3. Core Concept: Anchored Relative Scoring (Media-Type Aware)

- User selects a title to rate via AniList search (Anime tab or Manga tab).
- For each active criterion, the app shows the user's already-scored titles of the same `media_type`, filtered to shared genres, sorted by that criterion's score, as anchors.
- User places the new title relative to those anchors and assigns a 1.0–10.0 score (0.5 steps).
- Overall recomputes as the simple average of the criteria that apply to that media type (5 for anime, 4 for manga).
- The master ranking list re-sorts immediately by overall score.

*Anime and manga never anchor against each other — the comparison only makes sense within the same medium and the same criteria set.*

# 4. Functional Requirements

## 4.1 Search & Import

| **ID** | **Requirement** |
| --- | --- |
| FR-1 | User can search AniList by title, scoped to a media type toggle: Anime or Manga. When AniList finds nothing, the closest titles are looked up (as in FR-331) once the typing has stopped, and shown as such: "Nothing matches … exactly. These are the closest titles". The same goes for the search in Discover and in Add many titles (FR-329). |
| FR-2 | Selecting a result imports: title, native title, English title, cover image, genres, tags, producers, year, season, format, episodes (anime) or chapters/volumes (manga), average runtime per episode, synopsis, AniList average score. Tags and producers are stored the same way as genres — static metadata captured at import, refreshed only on re-import. |
| FR-3 | `media_type` is taken directly from the AniList result and stored immutably on import — it is never edited after the fact. |
| FR-4 | Duplicate import (same `anilist_id`) updates the existing row rather than creating a second entry. |

## 4.2 Rating Workflow

| **ID** | **Requirement** |
| --- | --- |
| FR-5 | Anime: 5-step rating stepper — Story, Characters, Animation, Audio, Enjoyment. |
| FR-6 | Manga: 4-step rating stepper — Story, Characters, Art, Enjoyment. The Audio step does not exist in the manga flow (not hidden — absent). The client must send `audio: 0.0` for manga; any non-zero value is rejected with 422 rather than silently ignored. Audio is stored as 0.0 and is always excluded from the manga average. |
| FR-7 | Each criterion: 1.0–10.0 **in 0.5 increments**. |
| FR-8 | While rating, the app shows anchors: same `media_type`, shared genre (default), sorted by that criterion. A pill switch labeled "Your calibration" (default: shared genre) lets the user manually flip to "All [Anime\|Manga]" — same `media_type`, no genre filter — or "Same Series" — the title's franchise (FR-69), same `media_type`, no genre filter — at any point during rating, without leaving the stepper. "Same Series" is offered when at least one other library title of the same `media_type` is in that franchise, rated or not (with none rated, it lists no anchors yet); it appears once the franchise arrives, without shifting the layout. Every scope lists its anchors the same way, sorted by the current criterion, and marks them on the score slider; the chosen scope stays selected when the criterion changes. When Same Genre has too few titles near the score being placed, other-genre titles are mixed in and marked (FR-139). |
| FR-9 | Overall = average of active criteria, rounded to one decimal; computed server-side from `media_type`, never trusted from the client. |
| FR-10 | Re-rating any title recomputes overall and re-sorts rankings immediately. |
| FR-44 | "Rate Series" (available from a title's detail view when it has a prequel or sequel relation of its own `media_type`) walks through every entry in that title's chain in release-date order (full start date; a missing month or day sorts after the known ones in that year or month; undated entries last; ties by AniList ID), running the normal rating stepper (FR-5/FR-6) for each one in turn. The chain is every entry reached over PREQUEL and SEQUEL edges in both directions, following every candidate, so it is the same from every entry in it. Recaps and alternate versions the relations reach are included, and each step shows its format as a label. If AniList can't be read for the whole chain, Rate Series shows "Couldn't load the whole series - Retry" instead of opening a short chain; Retry walks the whole series again. The chain is filtered to the same media_type as the title Rate Series was launched from — an Adaptation relation (e.g. an anime's manga adaptation) is never included, consistent with anime and manga never anchoring against each other elsewhere in the app. Only chain entries already in the local library are included; a chain entry that isn't imported yet is shown as a skipped step with an inline "Add & rate" option, not silently omitted. |
| FR-45 | Rate Series has two distinct back controls, not one: the existing per-criterion back (previous step within the current title's stepper) and a separate "back a season" control that returns to the previous title in the chain, with that title's already-entered scores still editable rather than reset. |
| FR-46 | Completing all criteria for one entry auto-advances to the next entry in the chain rather than exiting the flow; Rate Series only ends after the last chain entry or when the user explicitly exits. |
| FR-68 | "Rate unrated" queue: the Anime and Manga tabs' Rank menu (FR-207) has an entry labeled with a count (e.g. "Rate 12 unrated"), hidden when the count is 0. The queue is that tab's `media_type` titles with no rating whose status is Completed, Rewatching/Rereading, Watching/Reading, Paused or Dropped — never Planning, since an unseen title can't be rated. Entries run most recently updated first (grouping them by franchise would need an AniList request per title before the queue could start). The queue reuses the rating stepper (FR-5/FR-6) and Rate Series' banner ("Rate unrated · 3 of 12"), auto-advance (FR-46) and Back a Season (FR-45), plus a Skip control that moves to the next title without saving anything. A skip lasts only for that run of the queue: nothing is stored, so a skipped title is back in the queue the next time the button is pressed. Each finished title saves through the normal rating save (PUT /media/{id}/rating). Leaving mid-queue returns to the Library with the ratings already saved kept; finishing shows a short summary ("Rated 8 · Skipped 4") with a way back to the Library. |
| FR-191 | "Rate all" (backlog idea 54): a "Rate all anime" entry ("Rate all manga" on that tab) in the Rank menu (FR-207) walks every title of that tab one by one in the same stepper, titles already scored included. Unrated Planning titles are left out, since an unseen title can't be rated. Titles that still need a rating come first (unrated, then AniList-only, FR-82), then the scored ones, each group most recently updated first; the Library's search and filters don't narrow it. A scored title opens on its current scores, and the banner says so ("Rate all anime · 5 of 212 · scored 8.5, stays unless you change it"). Finishing it with nothing changed writes nothing and pushes nothing (a due rewatch re-rate settles as "Keep my scores"); finishing it with a change saves through the normal rating save; Skip never saves. If a Pull finishes while a title is open, the criteria that weren't moved take the new values. The place in the pass is kept per media type on the device (localStorage), so leaving or closing the app and pressing the button again carries on at the next title. "Start over" in the banner goes back to the first title and changes no score. The end shows "Rated 8 · Kept 190 · Skipped 14" and clears the pass. In both queues the "Same Series" lookup (FR-69) waits until a title has been open for 1.5 s and runs one at a time, so skipping quickly doesn't queue AniList requests ahead of saves and syncs. |
| FR-69 | A title's franchise, for "Same Series" (FR-8): the entries of its Rate Series chain (FR-44), plus the entries one hop away from any of them over PARENT, SIDE_STORY, ALTERNATIVE, SPIN_OFF and SUMMARY edges. Same `media_type` only, never crossing anime and manga, and only titles in the local library. There is no "another title must be rated" gate. It comes from GET /media/{id}/series (FR-49: walked live, never persisted); a complete answer is reused for every entry in it for the rest of the session, so those titles cost no repeat AniList request, and an incomplete one is never reused. |

## 4.3 Rankings & Views

| **ID** | **Requirement** |
| --- | --- |
| FR-11 | Master list shows all rated titles ranked by overall (rank, cover, title, media-type badge, scores). |
| FR-12 | Filter by media type (All / Anime / Manga), genre, and year. No season filter. |
| FR-13 | Sort by overall or any single criterion. |
| FR-14 | Episode/chapter count label adapts to media type: "12 eps" for anime, "84 ch" for manga — driven by which field is populated, not a separate flag. |
| FR-15 | Detail view shows all active criteria, metadata, and edit/delete actions, laid out as in 4.39. |
| FR-59 | Delete pushes to AniList before deleting locally, not the reverse: if the entry has an anilist_list_entry_id (has been synced at least once), the app calls AniList to remove it from the real list first, and only deletes the local row on that call's success. If the remote delete fails, the local row is NOT deleted — delete is not optimistic and not retry-queued, unlike FR-24's status/progress push. A never-synced entry (no anilist_list_entry_id) skips the AniList call entirely and deletes locally only. This keeps local and remote from ever silently diverging on a destructive action, the one place where FR-24's usual async-and-retry approach is deliberately NOT used. |
| FR-49 | Detail view's Relations, Characters and Similar titles tabs, and its volatile numbers (AniList members, favourites, all-time rank), load from GET /media/{id}/community on open — live, not stored. A brief loading state is expected here since it's a separate network call from the base detail data. |
| FR-16 | Search-within-rankings: a text field filters the currently displayed rankings list by title as you type. Separate from the AniList search screen used for import — this never calls AniList, it only filters titles already in the local library. |

## 4.4 Stats (nice-to-have)

Opened from the Stats card on Profile, which previews it (FR-206). The page was called Personal Insights until 2026-12; the code and `GET /insights` keep the old name. The page is laid out in tabs, one media type at a time (4.40). The Taste tab and the taste map are described in 4.52.

| **ID** | **Requirement** |
| --- | --- |
| FR-60 | By-genre breakdown: average overall score per genre, computed separately for anime and manga (a genre like Action can have different average scores across the two media types, and criteria differ, so they are never blended). |
| FR-61 | Top criterion: the single highest-averaging criterion across all rated titles, computed separately for anime (from Story/Characters/Animation/Audio/Enjoyment) and manga (from Story/Characters/Art/Enjoyment) — never combined into one cross-media number, since manga has no Audio. |
| FR-62 | Community divergence, per media type: for every rated title, compare your overall (FR-9) against avg_score, which each Pull refreshes (FR-23). Show an aggregate average divergence, plus the top 5 titles you rated highest ABOVE the community and the top 5 you rated LOWEST below it — not just a single number, since the interesting cases are the outliers, not the mean. |
| FR-63 | Score distribution: count of your overall ratings falling into each 0.5-point bucket from 1.0 to 10.0, split by media type (an anime-heavy vs. manga-heavy distribution shading differently is meaningful, per the same reasoning as FR-60). |

### Insights batch (backlog ideas 19 to 23)

Five more cards on the Stats page. Each one reads data the library already stores, so none needs a schema change or an AniList call. The math is in `src-tauri/src/insights.rs`.

| **ID** | **Requirement** |
| --- | --- |
| FR-116 | Taste profile (idea 19), per media type: how closely each criterion moves with the rest of your scores, as Pearson's r between the criterion and the average of the *other* criteria (so a criterion's own share of the overall can't make it look predictive). The strongest one is the headline ("You're a Characters person"); every criterion is listed with its r. Only ratings with real criteria (source 'app') count, and it needs at least 5; a criterion with no spread has no r and sorts last. |
| FR-117 | Studio affinity (idea 20), anime only: your average overall per studio (AniList's main studios, stored as `media.producers`), for studios with at least 2 rated titles, and how far each sits from your anime average. The card lists up to 6 you rate higher and 4 you rate lower; a difference under 0.05 counts as neither. Director, composer and voice actor are not stored, so they are left for later (they need a new AniList read and a column). |
| FR-118 | Tag-level insights (idea 21), per media type: the same comparison by AniList tag (`media.tags`), for tags with at least 3 rated titles; up to 8 higher and 5 lower. A tag repeated on one title counts that title once. |
| FR-119 | Drop analysis (idea 22), per media type, over every title in the library (rated or not): drop rate = dropped ÷ (dropped + finished, where finished is completed, rewatching or rereading); the median episode (anime) or chapter (manga) you drop at, and how far through that is when the total is known; a histogram of where drops happen (anime 0, 1, 2–3, 4–6, 7–12, 13–24, 25+; manga 0, 1–5, 6–20, 21–50, 51–100, 101+); and the 5 genres with the highest drop rate, for genres with at least one drop and at least 3 dropped-or-finished titles. Watching, paused and planning titles count for neither side. Changing a status or progress, importing or deleting refreshes Stats. |
| FR-120 | Bias trends (idea 23), per media type. "Do you rate older shows higher?": your average per release decade, and the trend line's change per decade of release year (needs 5 titles with a year; under ±0.25 reads as "barely moves"). "Are you getting harsher?": your average per quarter in which you first rated each title, from its oldest score history snapshot (FR-96), falling back to rating.updated_at, so re-rating a title doesn't move it; and the trend line's change per year. Only real ratings (source 'app') count for the time trend, it needs at least 5 spread over at least 60 days, and under ±0.25 a year reads as "held steady". The card shows the last 8 quarters. |

## 4.5 Library (Status Tracking)

Rankings (4.3) sorts by anchored score. Library is a separate view: it organizes titles by watch/read status, the way AniList's own list page does — this is the part of the app that makes it function as an AniList replacement rather than just a scoring tool.

*Anime and Manga are their own bottom-nav tabs, not one screen with a type toggle — each tab is that media type's Library, scoped to it automatically.*

| **ID** | **Requirement** |
| --- | --- |
| FR-17 | Every media row has a status: Watching, Completed, Paused, Dropped, Planning, Rewatching (anime) / Reading, Completed, Paused, Dropped, Planning, Rereading (manga). Set at import via a status picker (defaults to Planning) and editable anytime, independent of whether the title has been rated yet. |
| FR-18 | The Anime tab and Manga tab each show their entries grouped into collapsible accordion sections by status, stacked in one scroll — not tabs. Section order: Watching, Rewatching, Completed, Paused, Dropped, Planning (Reading/Rereading swapped in for manga mode). Each section header shows a count. A status with no titles is left out. |
| FR-19 | Each entry tracks progress: current episode (anime) or chapter (manga), separate from the total episode/chapter count from AniList. A quick +1 control increments progress without opening the detail view. |
| FR-57 | AniList returns null for episodes/chapters on titles that are hiatus, ongoing/irregularly-tracked, or otherwise unannounced (confirmed real case: Berserk's chapters/volumes are null in AniList's own data, not a bug). When total is null, progress displays as a bare read count — e.g. "142 ch read" — with no denominator, no "?" placeholder, no "Ongoing" label. Applies to both anime (null episodes) and manga (null chapters/volumes) equally, not just manga. FR-53's auto-complete-on-total-reached can never trigger for a null total, since there's nothing to compare progress against — status must be changed manually for these titles. |
| FR-53 | When progress reaches the title's total episode/chapter count while status is Watching/Reading, status auto-transitions to Completed — no confirmation prompt, matching AniList's own behavior. If status is Rewatching/Rereading when progress reaches the total, repeat_count (FR-51) increments by 1 and status returns to Completed rather than staying in Rewatching indefinitely. This applies via any progress-update path (quick +1, manual entry, detail view), not just one. |
| FR-56 | Manually changing a title's status TO Rewatching/Rereading (as opposed to FR-53's automatic transition away from it) shows a confirm dialog warning that progress will reset to 0, before applying the change. On confirm, progress resets to 0 and status becomes Rewatching/Rereading. On cancel, nothing changes — status stays at whatever it was. This is never silent in either direction (doesn't silently reset, and doesn't silently leave stale progress on old episode/chapter count). |
| FR-51 | Entries also track a repeat count (times rewatched/reread), mirroring AniList's own repeat field. Shown on the entry/detail view only when > 0 (e.g. "Rewatched 2x"); round-trips with Pull/Push (FR-23/FR-24) the same as status and progress. |
| FR-20 | Library supports the same List/Grid view toggle as Rankings. |
| FR-21 | A title can carry a status with no rating yet (e.g., Planning or early Watching) — Library must not require a rating to display an entry, since anchored scoring assumes you rate after forming an opinion, not on add. |
| FR-29 | The Completed section specifically splits into sub-sections by format (TV, Movie, OVA, ONA, TV Short, Special for anime / Manga, Novel, One Shot for manga), each with its own header, ordered TV/Manga first. Empty formats don't get a header. Every other status section stays a single flat list. |
| FR-30 | In-progress sections (Watching/Reading, Rewatching/Rereading) default expanded. All other sections (Completed, Paused, Dropped, Planning) default collapsed to just a header + count; tapping expands. Expand/collapse state persists between sessions. |
| FR-31 | A Sort button (score, title, progress, last updated, or one criterion), a Filter button (genre and year, FR-208) and a search-within-this-tab field sit at the top of the Anime and Manga tabs, searching only the entries already in that tab, same as FR-16's search-within-rankings but scoped to Library instead. |

## 4.6 AniList Account Sync

This is the feature that makes the app an actual AniList replacement rather than a local-only tracker sitting beside your real AniList list. It's also the highest-risk feature in this rebuild — it's the same general area (external sync) that contributed to the original bugs — so it gets an explicit, narrow contract instead of being folded silently into Library.

| **ID** | **Requirement** |
| --- | --- |
| FR-22 | User logs in via AniList OAuth. The app runs a small local HTTP listener on a fixed, hardcoded port dedicated solely to the OAuth callback, since the redirect URI registered with AniList must be exact and unchanging — e.g. http://localhost:8931/callback. The desktop (Tauri) app uses the Implicit Grant: the client_id is public by design (it's in the login URL), so it is built into the app (overridable via ANILIST_CLIENT_ID or local_config.toml) and there is no client_secret. AniList redirects there with the access token in the URL fragment, which never reaches a server, so the callback serves a static page that passes the token to the same listener, which validates it against AniList (Viewer) before storing it. The listener closes immediately after that one exchange. Only the access token is stored locally (anilist_auth); a client_secret never touches the database or version control. AniList logins last a year and can't be renewed without logging in again. In the last 30 days a warning says how long is left, with "Log in again"; hiding it lasts a week. It and the sync warning sit above the bottom bar but beneath menus and pop-ups, and the page ends with room to scroll clear of them. Once the login has expired it says changes are not syncing. Settings shows the date the login is valid until, and the same warning. Logging in again keeps the library on screen, and Pulls if the old login had expired. |
| FR-23 | On first login (or on demand), Pull imports the user's existing AniList anime + manga lists. Per entry, compare last_synced_at against both the local status/progress's own updated_at AND AniList's list-entry updatedAt: if only ONE side changed since last_synced_at, apply that side's value automatically (no prompt needed for a one-sided change). If BOTH sides changed since last_synced_at — a genuine conflict — show a per-entry prompt with both values (local vs. AniList) and let the user pick which one wins; Pull does not proceed past that entry silently. Picking AniList's makes the title what it is there, and what is empty there is empty here too: score, note, dates. Without a score there the title is unrated here, so no later edit sends the old one; criteria AniList still holds for a removed score stay there and are left alone here when this app had them already, also by later Pulls, and are taken as the rating otherwise. When AniList's score isn't the mean of its advanced scores, both are taken as they are, so a 9 over criteria of 4 stays a 9. When its score differs and it has no advanced scores on a list that keeps them, the criteria here are copied from it (FR-82) and never sent. Everything replaced can be put back (FR-290), and the score history stays. New AniList entries with no local counterpart import directly, no prompt. Pull also backfills anilist_list_entry_id (FR-59) onto any existing local row that matches a real AniList entry but never had it recorded — needed so delete/push know which rows are truly synced versus local-only. Each Pull also refreshes every listed title's community score (`avg_score`) and popularity from the same requests, without counting as an edit; a title AniList has no average for keeps the last one. |
| FR-24 | Any local status or progress change automatically pushes to AniList in the background. Local is authoritative for anything edited inside this app — UNLESS the automatic push detects a genuine conflict (FR-58), in which case it doesn't push at all until resolved. Edits to the same title are saved one at a time, in the order they were made, so quick +1 clicks end on the number shown; a count that a newer one replaced while it waited is skipped. Logging out and quitting (FR-327) wait for them. |
| FR-326 | A status, count, rewatch or score that couldn't be saved here is taken back: the page reads the title again and shows what was really saved, and a bar over any screen says so ("Not saved: Paper Comets is still Watching, 4 / 12 eps"), with Open and a way to hide it. It goes when a later edit of the same kind (count and status, or scores) is saved for that title, from any window. A count the mini-player or the widget couldn't save is told there too, as those can be gone from the screen. If the title can't be read either, the bar says the last change wasn't saved and it's read again every 5 seconds. Logging out stops when an edit was lost while it waited. |
| FR-25 | This app's overall score pushes to AniList's score field, converted explicitly for the account's scoreFormat in one place (`scoring.rs`): POINT_10_DECIMAL keeps one decimal (7.9 → 7.9), POINT_10 rounds to whole points (7.9 → 8, halves up), POINT_100 multiplies by ten (7.9 → 79). The local overall always keeps its decimal; a Pull that reads back exactly the converted copy (8 for a pushed 7.9) leaves the local 7.9 alone. On first login the app may still request consent to set the account's scoreFormat to POINT_10_DECIMAL (1:1 with this app's scale). Each rating save also sends the criteria as AniList advanced scores (`advancedScores`), matched BY NAME to the account's own categories for that list (`mediaListOptions.animeList/mangaList.advancedScoring`, in AniList's order): Story ↔ Story, Characters ↔ Characters, Animation ↔ Visuals (manga Art ↔ Visuals or Art), Audio ↔ Audio (anime only), Enjoyment ↔ Enjoyment. A category with no matching criterion keeps the value AniList already has. Advanced scores are sent only when advanced scoring is on for that list, the format is POINT_10_DECIMAL or POINT_100 (AniList has none for the others), and the rating was made in the app (source 'app'): a rating seeded from AniList's overall (FR-82) never overwrites AniList's real advanced scores. **Pull reads them back (FR-23):** the import/sync query also reads each entry's `advancedScores` and the list owner's categories, mapped to criteria by the same names (Visuals → Animation for anime, Visuals or Art → Art for manga; manga's Audio and unknown categories ignored; POINT_100 ÷ 10; kept exactly, e.g. 8.3, never snapped on the way in). A criterion snaps to a 0.5 step only when moved in the stepper (8.3: + is 8.5, − is 8.0), and a save accepts a criterion left exactly as stored, so a pull followed by a save never changes a score nobody touched. A difference that disappears when both sides are snapped (local 8.5 vs AniList 8.3) is not a conflict and changes nothing. A new title with a complete set gets them as its real criteria, next to AniList's own overall, which can be set apart from them (so a 9 over criteria of 4 stays a 9, as whenever AniList's criteria are taken; without one it's computed from them); otherwise its criteria are copied from the overall and marked as copied, which are never pushed as advanced scores. A copied rating is replaced by AniList's real criteria whenever a Pull finds them. Each title remembers the criteria this app and AniList last agreed on (taken from AniList, pushed, or found equal). A Pull decides by that record, never by the entry's updatedAt, which moves for any change and with clock skew: when only AniList's criteria changed since then, they're taken; when only this app's did, they stay (criteria and overall) and the next push sends them; when both changed, or the title was never compared (every rating saved before advanced scores were read counts as real and is in this position the first time), the title is changed on neither side and listed (title, criterion, this app vs AniList) for the user to pick: AniList's (taken locally, nothing pushed; when its overall isn't the mean of its criteria, the overall is listed too and kept as it is there) or this app's (pushed to AniList). Until answered, every Pull keeps asking. **Stepper:** copied criteria open as unrated (dimmed, "~8.0") with "Previous: <old overall>" under Live Overall, which counts only the criteria set so far; each counts as set once moved, nudged or confirmed with "Use", and a copied rating saves only when all of them are set. |
| FR-26 | Once logged in, brief network loss doesn't log you out or block the app — failed pushes queue and retry silently when connectivity returns. The queue is saved in the library (`push_queue`), and every push is on it from the moment of the edit until AniList takes it, so a push still waiting when the app closes, whether it failed or never got its turn, is sent on the next run. An edit made while the title's previous push is on its way keeps the title queued, and edits already covered by a push that went out aren't sent twice. A retry round stops early when AniList's answer would be the same for every title (a sign-in it won't take, a score format this app can't write), and keeps them queued; deleting a title drops its queued push, and a restore (FR-105) empties the queue. Only transient failures are retried (unreachable, timeout, 429, 5xx, and sign-in trouble: 401/403 or an invalid token, which clear on reconnecting). A hard rejection, where AniList refuses the edit itself (HTTP 400 or another 4xx, a GraphQL validation error, a title it doesn't have), leaves the queue at once instead of being retried every round, and the title is flagged with AniList's reason (`media.push_rejected`): Library rows show an "AniList refused" tag and Detail shows a banner with the reason and Try again. The local edit is kept, and the flag clears when a push of the title goes through. This is distinct from FR-47: a *deliberate* logged-out state (never logged in, or logged out) blocks the app entirely; a *transient* dropped connection while logged in does not. |
| FR-47 | The app requires an active AniList login to be used at all. On launch, if not connected, only a login/connect screen is shown — no tab (Anime, Manga, Discover, Social, Achievements, Profile), no local library, and no cached data from a previous session is reachable until login completes. |
| FR-48 | Logging out (FR-27) returns immediately to the login-gate screen, same as a fresh launch — logout no longer drops into a disconnected-but-usable local mode. Logging in always opens Home (FR-262), whichever page you logged out on. |
| FR-27 | Logout clears the stored token only. No local library data is deleted. Signing in to a different account afterwards: FR-234. |
| FR-28 | Every sync re-checks the account's scoreFormat (and advanced-scoring categories) before pushing a score. Formats with an explicit conversion (FR-25: POINT_10_DECIMAL, POINT_10, POINT_100) push converted. For any other format (POINT_5, POINT_3) nothing is pushed and the push reports `score_format_drift`; the app then shows a fresh confirm dialog before switching it back — the original first-login consent (FR-25) does NOT cover this; every drift correction gets its own explicit approval, since it's a real change to the account each time, not a one-time grant. Never silently re-applies. |
| FR-58 | Every AUTOMATIC push path (the background task fired after PUT status/progress/repeat/rating succeeds, and the retry queue) runs the same conflict check Pull uses before pushing. If AniList's copy of this entry changed since last_synced_at (independent of the local edit that just happened), the push is skipped — never silently overwritten, never silently dropped — and the entry is flagged pending_conflict. This does NOT apply to sync/resolve's own push: once the user has explicitly chosen a winner for a conflict, that push is final and unconditional — re-checking it would make conflict resolution circular and impossible to complete. Pushes of one title never overlap: each waits for the one before it to finish and reads the title only then, so a second fast click never takes the first push's own save for a change made on AniList. A push looks the title up only once the request budget (FR-86) has room for its save too, and holds that room, so the save follows at once: a change made on AniList while a push waits for budget is always found. When a 429 comes between the two, the title is looked up again before it's saved. Keeping this app's rating (FR-23) holds that room too. A push belongs to the account that was signed in when it began: if you log out or switch accounts while it waits, it isn't sent, and it's never queued for the next account. Each side is compared on its own clock: the local edit time with last_synced_at (this machine's clock at the sync), and AniList's updatedAt with remote_synced_at (AniList's updatedAt for the entry at that sync, from the save's reply or the Pull). However far apart the two clocks are, our own save never reads as a change on AniList, and a real AniList change is never missed or overwritten. Rows synced before remote_synced_at existed compare the remote side with last_synced_at until their next push or Pull. An entry changed on both sides that already holds exactly what the push would send (status, progress, repeats, dates, score, criteria) is not a conflict: it's our own save, with the app closed before it could record the sync. Pull treats it the same way while the title is still queued. A Pull never records a title as synced while its push is still queued (FR-26), and never applies AniList's side over it: a change on AniList before the queued edit goes out is a conflict. A flagged title stays a conflict on every Pull and automatic push until the user settles it, including a "keep mine" that never got sent; it clears by itself only when both sides have come to match. Answering a "Rating differs from AniList" question with "Keep this app's" sends only the rating while the title's status, progress, repeats, dates or note are a conflict or changed on AniList since the last sync: the conflict stays open, and a change made only there still comes in. If AniList can't be reached with a conflict open, the question stays and is asked again by the next Pull. |

## 4.7 Discover

A new tab, separate from the AniList-catalog search used for import. Discover is for browsing — trending, seasonal, and top-ranked shelves — the way AniList's own Discover page works.

| **ID** | **Requirement** |
| --- | --- |
| FR-32 | Discover tab shows horizontal shelves: Currently Trending Anime/Manga, Current Season, Upcoming Season, Top Ranked Anime, Top Ranked Anime Movies, Popular Anime/Manga — scoped to whichever media type (Anime/Manga) is active. |
| FR-50 | Discover and Feed responses are cached server-side per unique query (per shelf and media type, per feed type and page) to stay within AniList's 30 req/min limit during normal tab-switching: Discover shelves for 10 minutes, Feed for 60 seconds. Revisiting within that window serves the cached response instead of re-querying AniList; after it the next visit refetches. The Discover page keeps the shelves it has for the same 10 minutes, so switching Anime/Manga back and forth refetches nothing. It loads missing shelves one at a time, never in parallel: the active media type's first, in the order they're shown, so the visible shelves come first. Discover and Feed requests go through the shared limiter (FR-86) at normal priority. |
| FR-33 | If a shelf title is already in the local library, its cover shows a small status label ("Reading", "Completed", "Planned", etc.) instead of nothing, so Discover doubles as a quick at-a-glance library check. |
| FR-55 | Discover shelves must be strictly scoped to the active Anime/Manga toggle — both the underlying title data AND its cover image. A title existing as both an anime and a manga (e.g. One Piece) has a DIFFERENT anilist_id and DIFFERENT cover art per media_type; any image lookup must key on (anilist_id, media_type) together, never on title text alone, or entries cross-contaminate between the two tabs. |
| FR-52 | Tapping any Discover card opens that title's detail view, same as tapping a Library entry. If the title isn't in the local library yet, the detail view shows an "Add to Library" action with the status picker (FR-17) in place of the status/progress/score pills — Discover never leaves a title without a path to actually add it, matching the existing Search flow (FR-2) rather than requiring a separate re-search by name. |

## 4.8 Feed

Friend/social activity — previously deferred, now in scope. Unlike Library and Rankings, Feed is read-only and never persisted locally: it's a live window into AniList's own Activity API, scoped to the connected account's follow graph.

| **ID** | **Requirement** |
| --- | --- |
| FR-34 | Feed is the Activity page of the Social tab (FR-204). It has a Yours / Following / Global picker, matching AniList's own three scopes. |
| FR-35 | Activity items render as "{username} watched episode X–Y of {title}", "{username} completed {title}", "{username} rewatched episode X–Y of {title}", etc., each with a relative timestamp and cover thumbnail. Tapping an item opens that title's detail view. |
| FR-36 | Feed is fetched (subject to the 60-second cache in FR-50) and paginated on scroll; nothing about other users' activity is persisted in the local database beyond that short-lived cache. |
| FR-37 | Feed requires an active AniList connection (FR-22) — automatically satisfied by FR-47's app-wide login gate, so Feed never needs its own separate connect prompt. |

## 4.9 Characters, Staff & Favorites

New entity types the app has never modeled before. To avoid opening a second sync-conflict surface, these are handled as a live pass-through to AniList rather than a locally-cached, locally-editable copy — AniList stays the single source of truth for who's favorited, with nothing to drift out of sync.

| **ID** | **Requirement** |
| --- | --- |
| FR-38 | Character and Staff (voice actor / mangaka) detail pages are fetched live from AniList on open — bio, member-favorites count, voice actors by language (characters) or filmography (staff), anime/manga appearances. Nothing here is stored in the local database. |
| FR-39 | A heart/favorite icon appears on anime, manga, character, staff, and studio pages. Tapping it calls AniList's favorite toggle directly on the connected account — there is no local-only favorite state to fall out of sync. |
| FR-40 | Profile shows your favorites with a switch between All, open by default, and each category (Anime, Manga, Characters, Staff, Studios), each with its count, pulled live from the connected account. All puts every cover in one grid, each labeled with what it is, with the studios under them; past 24 covers it starts with the first 8 of each category and a "Show all (N)". A single category is one scrolling shelf. A category is offered only if it has at least one favorite; with none at all, the shelf is left out. Another user's profile (FR-66) shows one shelf per non-empty category instead. |
| FR-54 | Every card on every Profile favorite shelf is tappable: Anime/Manga cards open that title's detail view (FR-52's in-library or not-yet-imported state, whichever applies); Character/Staff cards open the respective detail view (FR-38). No favorite card is a dead end. |
| FR-41 | Favorite hearts always have somewhere to live — FR-47's login gate means the app is never reachable in a disconnected state where a favorite toggle would be meaningless. |

## 4.10 Profile

A dedicated tab, not previously speced as its own screen.

| **ID** | **Requirement** |
| --- | --- |
| FR-42 | Profile shows stats — total anime, total manga, days watched, chapters read — in one line under the name, pulled live from AniList's viewer statistics. No disconnected fallback is needed — FR-47 guarantees Profile is only ever reached while connected. Followers and following are on Social's Friends page (FR-205). |
| FR-43 | A Settings button on Profile opens Settings — connection status, manual Pull (FR-23), your data, app options and disconnecting AniList (FR-22), grouped as in 4.42 — rather than this living as a separate tab. |

## 4.11 Studios & Users (M9)

Same live pass-through model as 4.9: nothing here is stored in the local database, and nothing here can write to another user's data.

| **ID** | **Requirement** |
| --- | --- |
| FR-64 | Catalog Search (FR-1) has a category picker: Anime, Manga, Characters, Staff, Studios, Users. Only Anime and Manga results feed the import flow (FR-2); the other categories are live lookups that open the matching detail view. |
| FR-65 | Studio search returns AniList studios by name. Studio detail shows name, animation studio vs. production company, member-favorites count, a favorite heart (FR-39), and the studio's works. Each work opens that title's detail view (FR-52's in-library or not-yet-imported state). Favorite Studio cards on any Profile shelf open this view (extends FR-54). |
| FR-66 | User search returns AniList users by name. A user's public profile shows avatar, banner, about text, join year, anime/manga counts, mean scores, episodes watched, chapters read, and their favorite shelves (same shelf rules and click-through as FR-40/FR-54). |
| FR-67 | User profiles are read-only browsing of public AniList data. No follow/unfollow, messaging, or other social write features: nothing in this app ever writes to another user's AniList data. The only other-user data stored locally is Friend Comparison's (4.12): the names and avatars of the people you follow, and friends' public lists, all read without the token (FR-71, FR-79–FR-81), with one exception: the mutual-only friend sync reads your own following list with your token (FR-79). |

## 4.12 Friend Comparison

Compare your list against a friend's. Your friends are the AniList users you follow, read from your following list (FR-79: without the token, except one read for mutual follows), plus anyone you add by username. A friend is a local record, not an AniList follow: adding, hiding or removing one changes nothing on AniList, and nothing here follows or unfollows anyone. Unlike 4.8–4.11, a friend's list IS stored locally (`friend`, `friend_entry`), because a comparison needs the whole list and refetching it on every view would burn AniList's rate limit; lists are fetched by a slow background queue (FR-80), when a comparison needs one (FR-81), or on Refresh. Friend data is read-only and isolated: it never feeds rankings, anchors, Stats, or sync, and is never pushed anywhere Group consensus (4.20) reads it on its own page under the same rules.

| **ID** | **Requirement** |
| --- | --- |
| FR-70 | The Social tab has a Friends page (FR-205 has its layout): a "Sync from AniList" button with when the friends list last synced, the friends setting (FR-79), an add-by-username field, and a list of friends. Each row shows avatar, name, where the friend came from ("From AniList" or "Added by you"), their list's status ("Not fetched yet", "Fetching their list…", "12 anime · 3 manga · fetched 3 days ago", or "Private list, can't compare"; a friend whose list turned private after it was fetched shows "Private list now · 12 anime · 3 manga · fetched 3 days ago" and can still be compared from that copy, FR-81), and Refresh, Remove or Hide, and Compare actions. The second action is "Remove" for a friend you added by username, which deletes them; for a friend from AniList it's "Hide", which hides them, so a sync doesn't bring them back while you still follow them. Compare is disabled for a private friend with no stored list. Hidden friends are listed under a collapsed "Hidden (N)", each with an Unhide action, which checks your following list right away (a friend sync): if you still follow them they're back on the spot, their list next in line; if you don't, the hidden record is simply removed. If AniList can't be reached they're unhidden and the next sync settles it. Adding someone by username always makes them a manual friend, visible and kept even if you unfollow them (this also un-hides a hidden one). A user's public profile (FR-66) has a "Compare lists" button that adds that user by username if they aren't a friend yet and opens the comparison. Your own account can't be added. |
| FR-71 | Fetching a friend's list reads their anime and manga lists from AniList without the access token (public data only, so the app can never act as or for them) and replaces that friend's stored entries in one transaction. It happens from the background queue (FR-80), when a comparison needs it (FR-81), when you add a friend by username, and on Refresh; a detail page never calls AniList and reads the stored copy. Each fetch is two AniList requests (the user lookup, which also gives their score format, then both lists in one query; for a user the lookup can't find, the second request asks whether they're private or missing), within AniList's shared 30 req/min limit. Every request goes through the shared limiter (FR-86): at interactive priority when you add, Refresh or open a comparison, at background priority from the queue (FR-80). A 429 is handled as for every other AniList call (FR-86): everything pauses for Retry-After, and an add, Refresh or comparison then retries (at most twice), while a wait over 30 seconds fails the fetch with a "try again shortly" message. |
| FR-72 | Scores are normalized before comparing. For a friend on POINT_100, POINT_10_DECIMAL or POINT_10, AniList converts each entry's score to POINT_10_DECIMAL server-side, the same way Pull reads your own list. POINT_5 and POINT_3 are instead read in the friend's own format and converted by the app, because AniList's conversion tops them out below 10 (5 stars is 9.0, :) is 8.5): POINT_5 is stars × 2 (1 → 2 … 5 → 10); POINT_3 is 1 → 4, 2 → 7, 3 → 10. The friend's format comes with the user lookup (FR-71), so this costs no extra request. A score of 0 means "unscored" and is stored as NULL. Both sides are clamped to this app's 1.0–10.0 scale. Your side is always your local overall (FR-9), which already includes scores Pull brought in from AniList. |
| FR-73 | If AniList has no user by that name, an add by username fails with "No AniList user named X". If their list is private, the add fails with a clear "X's list is private on AniList" message and nothing is stored. A friend already in the list (from AniList, or added earlier) whose list turns out private stays, marked "Private list, can't compare"; the background queue doesn't ask again for 7 days, and Refresh always asks. A fetch that fails this way keeps the previously stored list and its last-fetched time. |
| FR-74 | A comparison is laid out in three tabs (4.41) and covers one media type at a time (the Anime/Manga toggle) and never mixes the two. Titles match on anilist_id. "Rated" means a non-null score on that side. The comparison shows: overlap (titles both of you rated); taste match = 100 × (1 − mean \|yours − theirs\| / 9), rounded to a whole percent, where 9 is the largest possible gap on a 1–10 scale, hidden when overlap is under 5, with a tooltip explaining the formula; and skew = mean(yours − theirs) over the overlap, positive when you score higher. |
| FR-75 | Biggest disagreements: the 5 shared titles with the largest \|yours − theirs\|, however small that gap is. Strongest agreements: up to 5 of the remaining shared titles, smallest gap first. Ties in both go to the higher average of the two scores, then AniList id. A title never appears in both lists, and each media type uses its own pool. When every shared title is within 0.5 (each gap at most 0.5), the disagreements card says "You two rarely disagree" above its titles. Each shows cover, title, both scores, and the delta, and expands in place (FR-82). |
| FR-76 | A full table of shared rated titles (cover, title, your score, their score, delta), sortable by your score, their score, or delta, in either direction. Clicking a row expands it in place (FR-82) rather than leaving the page. |
| FR-77 | "They've completed, you haven't": titles the friend has Completed or Rewatching/Rereading with a score of 8.0 or higher that aren't in your library or are only on your Planning list. "You've completed, they haven't": the reverse, from your Completed/Rewatching/Rereading titles with an overall of 8.0 or higher that aren't on their list or are only on their Planning list. Each is ordered by that person's score, highest first, ties going to the more popular title (AniList popularity: how many members have it on their list; unknown counts as least popular), then AniList id. Each shows its first 6 in a wrapping grid, with "Show all (N)" to expand the full list and "Show less" to collapse it; each item shows cover, title, the score, and a note when the title is on a Planning list (yours in the first list, theirs in the second). Every title in these lists opens its detail view (FR-52's in-library or not-yet-imported state); Back returns to the comparison as you left it: the same scroll position, expanded lists and expanded row. |
| FR-78 | Genre comparison: per genre, your average overall and theirs, each over that side's own rated titles of this media type, with counts, side by side; a genre one side has no rated titles in shows a dimmed "— (0)" and an empty bar for that side. A title's detail view (FR-15) shows a chip for each friend who has scored that title, with their name and score; their status is in the chip's tooltip. Chips read the stored lists only: friends whose lists haven't been fetched yet don't appear, and hidden friends never do. |
| FR-79 | Friend sync reads the AniList users you follow (`Page.following` for your own user id, 50 per page, every page) without the access token and stores only their id, name and avatar; it fetches no lists (FR-80 does that). It runs after every Pull (FR-23), including the one the page makes right after login, so a login syncs once, and from the "Sync from AniList" button, and records when it last succeeded. A setting chooses who counts: "Everyone I follow" (the default) or "Only mutual follows" (people you follow who follow you back), with a tooltip saying so. For mutual only, the sync reads your own following list with your access token, the one exception to 4.12's no-token rule: a read query only, never a mutation, and for your own following list only, so that AniList fills each user's `isFollower` (whether they follow you) and no followers pages are needed. That answer counts only when the same response's `Viewer` is your account, because without a viewer AniList says false for everyone; if AniList refuses the token or doesn't confirm the viewer, the sync reads your followers (`Page.followers`) without the token instead. The everyone sync, friends' lists and everything else in 4.12 never send the token. Each friend records its source: `anilist` (from sync) or `manual` (added by username). A sync adds new follows, updates names and avatars, and removes `anilist` friends you no longer follow (or who are no longer mutual), with their stored lists. It never removes a `manual` friend, a `manual` friend who is also followed stays `manual`, and hidden friends (FR-70) stay hidden. A sync that fails part-way changes nothing. It costs one request per 50 follows either way, plus one per 50 followers only in the mutual-only fallback; when AniList refuses the token, the refused tokened request is spent too, and the following list is read again without the token. A sync failing after a Pull is logged and never fails it. |
| FR-80 | Friends' lists are fetched in the background, one friend (two requests, FR-71) at a time, at most one every 12 seconds: at most 5 friends or 10 requests a minute, a cap on top of the shared limiter (FR-86), whose background priority it runs at, so it only ever uses spare budget. Next in line: friends whose list has never been fetched first, then the oldest fetch, among lists older than 24 hours; a private friend waits 7 days after AniList last said so (FR-73); a hidden friend never. A friend whose fetch fails for any reason other than not reaching AniList (say, their account is gone) is skipped for an hour, so they can't hold up everyone behind them. Both waits (the hour and a private friend's 7 days) are stored, so restarting the app doesn't retry anyone early. A turn starts only when the limiter would send a background request at once: no other AniList call queued or in flight, no 429 in the last 60 seconds (longer if Retry-After says so), and room for both requests within the background share of the last minute's budget. A comparison, Refresh or add that needs a friend the queue is fetching joins that fetch and raises it to interactive priority (FR-81), so it never waits behind background work. A 429 during a queue fetch isn't retried: the fetch fails without marking the friend, and a later turn tries again. It runs only while logged in and is idle when every list is fresh. |
| FR-81 | Opening a comparison first fetches the friend's list, ahead of the queue, if it has never been fetched or is older than 24 hours, unless they're marked private (FR-73). If that fetch fails, the comparison uses the stored copy, or fails with the fetch's error when there isn't one. A private friend with no stored list can't be compared. Only one fetch of a friend's lists runs at a time: a comparison, Refresh or the queue that needs them while one is running waits for it and uses its answer, with no requests of its own (if that fetch is cut off without an answer, the waiting one fetches). A comparison or Refresh that joins a queue fetch raises its remaining requests to interactive priority (FR-86). |
| FR-82 | Clicking a title in Biggest disagreements, Strongest agreements, or the shared table expands it in place; clicking it again collapses it, and only one title is expanded at a time across the whole page. Expanding keeps the table's sort and the page's scroll position. Each of the two cards has its own height, so an item opened in one leaves no gap inside the other. The expanded view shows your per-criterion scores, in the rating stepper's labels and order (Story, Characters, Animation, Audio, Enjoyment for anime; Story, Characters, Art, Enjoyment for manga), as mono numbers with small bars, with your highest and lowest criterion marked, plus your overall. A rating that came from AniList (rating.source = 'anilist', §5) has no real category scores, so it shows "Rated on AniList only, no category scores" and a "Rate it now" button that opens the rating stepper for that title and comes back to the refreshed comparison; saving it pushes through the usual sync (FR-24). The view also shows the friend's overall, their status and progress, their category scores when they gave them on AniList (FR-176) or a quiet note that they didn't, and an "Open details" link to the title's detail view. Nothing in an expanded row calls AniList. |
| FR-83 | The friend has a color of their own, `--friend` (amber, #f2a65a, with `--friend-dim` for gradients), next to your `--accent` blue: their column header and scores in the shared table, their scores in both cards and the completed lists, their overall in an expanded row, their genre bars (the same gradient style as yours), genre numbers and legend dot, and the score on a friend chip on a detail page. Delta green and red stay as they are. |

## 4.13 Pick an Anime

Picks one anime at random for "what should I watch next?". Like 4.7–4.11, its filtering is a live pass-through to AniList: nothing new is stored (popularity stays unstored, per Section 5), and its only writes are the existing add and status routes.

| **ID** | **Requirement** |
| --- | --- |
| FR-84 | "Pick an anime": a button in the Anime tab's Library header opens a picker modal; there is no new nav tab (Section 8 keeps five). Anime only, in both sources; manga is never offered. A source toggle picks from **On Planning** (the library's Planning anime) or **Not on Planning** (AniList anime not in the library under any status). Optional, combinable filters apply to both sources: genres and tags, each include (must have all) or exclude (must have none); popularity in AniList members, as Hidden gem (<10k), Niche (10k–50k), Popular (50k–200k), Mainstream (200k+) or a custom range; minimum average score on the app's 1–10 scale; format (TV, TV Short, Movie, OVA, ONA, Special); start-year range and season; episode count (≤13, 14–49, 50+ or a custom range); airing status (Finished, Releasing, Not yet released); adult titles excluded unless turned on. The tag list hides spoiler tags unless "Show spoiler tags" is on, and lists adult tags only while adult titles are included. AniList applies every filter to its own live data for both sources (On Planning limits the same query to the Planning titles), and each pick is a random title from everything that matches, not the most popular first. AniList can't page past its first 5,000 matches, so when more than 5,000 match, the pick comes from the 5,000 oldest or the 5,000 newest AniList entries and the picker says so. Within an app session the same title is not offered twice for the same source and filters until every match has been shown; then the picker says so, and the next pick starts over. With no matches it says so, suggests loosening a filter, and offers Reset filters. The result card shows cover, title, year, format, episodes, members, genres, top tags (spoiler tags only when shown), average score and synopsis, with Reroll, Add to Planning (Not on Planning results), Start Watching and Open details. Adding and Start Watching reuse POST /media and PUT /media/{id}/status, so they sync to AniList like any other change (FR-24). AniList allows 30 requests a minute, so one pick never sends more than 4 requests to AniList, 429 retries included (FR-85's checks come out of the same 4), and one Reroll is one pick. Picks go through the shared limiter (FR-86) at interactive priority, and a pick starts only when the limiter could send all 4 now; otherwise it sends nothing and answers with how long until it can. Every pick's answer also says how long until the next one could. Reroll is disabled while a pick is running and for at least 2 seconds after it, longer when the limiter's answer says so, and the button counts the wait down. Switching the source while a pick is running or Reroll is counting down clears the old result, and the new source's pick runs by itself as soon as it can; an answer for a source no longer selected is dropped. The last-used source and filters are remembered between launches, except that "Pick for me" on Home always opens On Planning, for anime and manga; the source remembered for the tab's own button only changes when you pick one by hand. |
| FR-85 | Pick an anime never offers a sequel you aren't caught up on, from either source. A title is eligible only if every direct PREQUEL relation to an anime in TV, TV Short, Movie or ONA format is in the library as Completed or Rewatching. OVA, Special and Music prequels, manga relations, and every other relation type (side story, alternative, spin-off, parent…) never block. AniList's filters can't express this, so it's checked on each fetched page of matches against the library: the pick takes that page's titles in random order, and when a page has nothing usable it tries another random page while the pick has requests left (4 per pick, FR-84), then reports no matches and suggests the toggle below or looser filters. When the pick lands on a blocked title, it walks back that title's PREQUEL chain (the same counting rule at each step) to the earliest entry not yet completed. Each lookup brings the entry's related entries in full as well, so one request settles two entries of the chain; the lookups come out of the same 4 requests, so the walk reaches 2 entries back on the first pick from more than 50 matches and up to 6 when the pick has more requests left. They go through the shared limiter (FR-86) at interactive priority like the rest of the pick. That entry is offered instead, on the result card as "You haven't seen the prequel. Next up: <title>" with the normal buttons. A next-up is offered only if it passes the adult setting and the genre and tag filters and hasn't already been shown this session. An "Include sequels I'm not caught up on" toggle, off by default and remembered with the other filters, skips the check. |

## 4.14 AniList Request Budget

AniList allows 30 requests a minute per client (`X-RateLimit-Limit: 30`), across everything the app does. Each feature's own caps (4 requests per pick, FR-84; the friend-list queue's 10 a minute, FR-80) stay, but they don't add up to a guarantee on their own, so one limiter sits under all of them.

| **ID** | **Requirement** |
| --- | --- |
| FR-86 | Every AniList request in the app goes through one shared limiter in the backend, which sends at most 27 in any rolling 60 seconds: under AniList's 30, with 3 to spare. Each request has a priority. **Interactive** (you clicked something: search, Pick an anime, opening a comparison, a detail page, Refresh, adding a title, and the pushes that follow your edits) may use the whole 27. **Normal** (Pull, Discover, Feed, friend sync) only while fewer than 23 went out in the last minute, so 4 stay free for a pick. **Background** (the friend-list queue, FR-80, and push retries, FR-26) only while fewer than 19 went out, so 8 stay free, and only while no interactive or normal request is queued or in flight. Waiting requests go out highest priority first, oldest first within a priority, so a click never waits behind queued background work. The limiter reads `X-RateLimit-Remaining` on every response: when AniList has counted more requests than the limiter has (another client on the same connection, or a run that just closed), the difference counts as sent just now, for 60 seconds or until `X-RateLimit-Reset` when AniList sends it. On a 429 everything pauses for Retry-After (2 seconds when it's missing or unusable): nothing is sent until then, and then waiting requests resume in priority order. Interactive and normal requests retry a 429 at most twice; background requests don't retry, and background work stays off for 60 seconds after any 429 (longer if Retry-After says so, up to an hour). A request that would have to wait more than 30 seconds for a pause to end fails at once with "try again shortly" rather than leaving you waiting. The push retry loop (FR-26) runs every 30 seconds at background priority, one title at a time, at least 5 seconds apart, and stops for that round as soon as there's no spare background budget or a 429 has paused requests. Startup traffic (the Pull, its friend sync, the queue and anything the page opens) goes through the same limiter, so the first minute stays within it too. `GET /debug/rate-limit` reports the limiter's state for testing. On the page's side, a title's own lookups (community data, franchise) are sent once each and at most 4 at a time, so they never hold up saving an edit. |

## 4.15 This or That? Re-ranking

Anchors (FR-8) calibrate a title only when it is first rated, so older scores drift as your scale settles. This mode shows two titles you've already rated, side by side, and asks which is better on one criterion. When a pick contradicts the stored scores, the app suggests a small fix, and you decide at the end of the round whether to keep it. Nothing changes a score without that review.

| **ID** | **Requirement** |
| --- | --- |
| FR-87 | Pairing: both titles have the same media_type and are judged on one of that type's criteria (5 for anime, 4 for manga). Scope "Shared genre" (default) also requires at least one shared genre; "All anime/manga" drops that rule. Pairs within 1.0 of each other come first, exact ties before 0.5 before 1.0, and within a gap the pair with the stalest rating (oldest rating.updated_at) first. If that leaves the round short, pairs up to 2.0 apart fill it. A round is 10 pairs by default (1 to 30); the same two titles appear at most once per round, and any one title at most twice. |
| FR-88 | Only titles rated in the app's stepper take part (rating.source = 'app'). An AniList-only rating (source = 'anilist') copies one number into every criterion, so a duel on it means nothing; it's left out of rounds, refused by POST /duel/answers, and skipped by POST /duel/apply. A pair answered on a criterion (in either order, skips included) isn't asked again on that criterion for 30 days. |
| FR-89 | Blind duel: two covers side by side, title, year and format, with the criterion large above them and its description underneath. Scores stay hidden until the round ends. Which title shows on which side is random. Keys: Left / Right pick, Down is "about equal", S is "don't remember it well enough" (skip), Backspace undoes the last pick. Buttons do the same, plus "Finish round now" to end early with the picks so far. The scope switch can only change before the first pick. Leaving mid-round discards that round's picks. |
| FR-90 | When a round ends, every answer is stored in `comparison` (§5) with both titles' scores at that moment, in one transaction, before any score changes. Stored answers drive the cooldown (FR-88), the history check (FR-91), and the consistency stat (FR-94). Deleting a title deletes its comparisons. |
| FR-91 | A contradiction is picking the title with the lower or equal score, or "about equal" when the two are 1.5 or more apart. Each gets the smallest 0.5-step move that resolves it: a picked title moves to 0.5 above the other, a passed-over one to 0.5 below, and "about equal" closes the gap to 1.0. The title rated longer ago moves; the other moves only if that one can't (it would leave 1.0–10.0, or break an earlier pick that the scores currently agree with). If neither full fix fits on 1.0–10.0, the move is clamped to the end of the scale (10.0 or 1.0), older title first, so a suggestion is still made as long as it moves the right way and breaks no earlier pick (manager decision, 2026-12-09); otherwise nothing is suggested for that pick. Scores may carry one decimal (AniList advanced scores), so every comparison is made in tenths (8.2 − 7.2 is exactly 1.0), and every target is snapped onto the 0.5 grid in the direction that satisfies the pick (7.8 + 0.5 → 8.5, 7.2 − 0.5 → 6.5). Picks are worked through in order, each seeing the moves before it, so a title moved twice in a round shows one suggestion with both reasons; a move that ends where it started is dropped. A pick the scores already agree with suggests nothing, and skips count for nothing. |
| FR-92 | The end-of-round review (decided 2026-12-09: suggest and review, not apply instantly or wait for repeated evidence) opens with "N of M picks matched your scores", then lists each suggestion: cover, title, criterion, old → new score, the title's overall before and after the changes ticked for it, and why ("You picked it over X (8.5)", "You picked X (8.0) over it", "You called it about equal to X (6.0)"). All start ticked; clicking a row toggles it. Each row has − and + buttons that change the score it would apply in 0.5 steps, from 1.0 to 10.0 (backlog idea 53): a suggested Audio 9.0 can go in as 8.5. The overall preview follows, "Suggested 9.0" under the buttons puts the suggestion back, adjusting an unticked row ticks it, and a row moved back to its old score unticks itself because there is nothing to change. Your score doesn't have to fit the pick: when the suggestion settled a pick and your score doesn't, the row says so, and it can still be applied. "Apply N changes" writes the ticked ones at the scores shown; "Discard all" writes nothing. With no suggestions it says so and offers another round. Every overall shown before a save rounds as the saved one does (FR-9): exact halves go to the even digit, 7.25 to 7.2. |
| FR-93 | Applying goes through the same upsert as the rating stepper (FR-9/FR-10): overall recomputed server-side, rating.updated_at and media.updated_at bumped, source stays 'app'. A change is skipped, not forced, when the title's score for that criterion is no longer the `from` the round saw (re-rated in the meantime), when a target is off the 1.0–10.0 half-step scale, or when the resulting rating wouldn't validate; a skipped title is reported with its reason and never fails the rest of the request. Criteria the round didn't move keep their exact values, decimals included. A title pushes to AniList when its overall actually changed, or when its criteria are already on AniList as advanced scores (it has a criteria_synced row, FR-25/FR-28), through the guarded push (FR-58) at background priority (FR-86), so a round's pushes never crowd out what you're doing. A title whose changes cancel out pushes nothing unless its criteria are on AniList; otherwise a later Pull would read AniList's old criteria as the unchanged side. |
| FR-94 | "This or That?" in the Anime and Manga tabs' Rank menu (FR-207) opens a round for that tab's media type, shown once there are 2 rated titles. It gets a dot when 10 or more titles have been rated or re-rated since the last finished round of that type. Stats adds "This or That? Consistency" per media type: the share of answered picks (skips excluded) that agreed with the scores at the time, as a percentage and "N of M picks matched your scores", or "No rounds yet". |
| FR-95 | Margin ("how much better"): a pick of one title can say how much better it is. **Slightly** (the default: clicking a card, or the arrow key) means the picked title should lead by at least 0.5, **Clearly** (the card's Clearly button, or Shift+arrow) by 1.0, **Way** (the Way button, or Alt+arrow) by 2.0. A pick that leads by less than its margin is a contradiction (FR-91), and the fix moves the older title to exactly that gap: up to the other's score plus the gap if it was picked, down to the other's minus the gap if not; when that leaves 1.0–10.0, or breaks an earlier pick, the other title moves instead. "About equal" and skips take no margin. The margin is stored with the answer (§5); answers from before margins read as Slightly. Agreement (FR-94) uses the same rule, so a Clearly pick only counts as agreeing when the scores are at least 1.0 apart. The review names the margin: "You picked it clearly over X (7.5)". (Decided 2026-12-09; shipped in PR #3, 2026-12-09.) |

## 4.16 Score History

Backlog idea 4. Every score change is recorded, so each title has a timeline ("Story 7.5 → 8.5, after rewatch") and any change can be undone. Year in Review's biggest risers, the seasonal tracker and bias trends read the same history.

| **ID** | **Requirement** |
| --- | --- |
| FR-96 | Every write to a title's rating records a snapshot of the whole rating (every criterion, overall, source) in `rating_history` (§5), in the same transaction as the write: the rating stepper and Rate Series (cause `rating`), This or That's applied suggestions (`duel`), a Pull or import taking AniList's score or advanced scores (`pull`), picking AniList's side of a sync or criteria conflict (`conflict`), undo/restore (`undo`), and drag to reorder's applied suggestions (`reorder`, FR-124). A write that leaves every value and the source as the latest snapshot has them records nothing, so a Pull that finds no change adds no row. |
| FR-97 | Ratings that existed before score history get one `baseline` snapshot on the first open, dated by the rating's own updated_at, so their first real change has a "before". Deleting a title deletes its history. |
| FR-98 | The title's Detail page has a "Score history" link under the category scores that opens the list, newest first: the date, what moved since the snapshot before (each criterion and the overall, old → new, green up / red down), what wrote it (Rated, This or That, Reordered, From AniList, Took AniList's, Restored to <date and time>, Before history), and "After rewatch" when the rewatch count went up since the snapshot before. Five rows show; "Show all N changes" expands. |
| FR-99 | "Undo last change" puts the rating back to the snapshot before the newest one; each older row has "Restore" to put back that snapshot. Either is a local edit: the values (source included, so a rating copied from AniList stays copied with AniList's exact overall) are written, media.updated_at moves, it pushes like any rating change (FR-24, through the guarded push), and the restore is itself recorded, so undoing twice redoes. The scores keep the date they were first given (Year in Review goes by it). A title that lost its score to "Use AniList's" (FR-23) keeps its history, says it has no score now, and has Restore on every row. Only scores made under the AniList account that's signed in are listed and can be put back (FR-297). Restoring the values the rating already has writes nothing. |
| FR-100 | `GET /history/changes?from=&to=` reports how each title's overall moved in the window: the overall just before it, the latest inside it, the delta, and how many changes fell inside; biggest rise first, titles first rated inside the window last. Year in Review's risers are the rows with a positive delta. (Shipped in the score history PR, 2026-12.) |

## 4.17 Local Backup & Restore

Everything the app knows lives in one file, `library.db`, and the auto-updater can now install a build that migrates it with nobody watching. Backups make every risky moment undoable. (Backlog idea 38; shipped 2026-12-15.)

| **ID** | **Requirement** |
| --- | --- |
| FR-101 | Snapshots: a backup is a full, consistent copy of `library.db` (SQLite `VACUUM INTO`) in a `backups` folder next to it, named `library-YYYYMMDD-HHMMSS-mmm-<kind>.db` (UTC). The name alone carries the time and the reason, so there is no index file. |
| FR-102 | Automatic backups: before every Pull (`pull`, only when logged in), before an app update installs (`update`, taken by the version being left), when an existing library is opened by a build with a newer schema (`migration`, before any migration runs; see §5), and once a day at launch (`daily`, when the newest daily is over 20 hours old). A failed `pull`, `update` or `daily` backup is logged and never blocks the Pull or update. A failed `migration` backup stops the app from opening the library, which is then left exactly as it was. |
| FR-103 | Retention: each kind keeps its newest 10 files; older ones of that kind are deleted after each new one, so frequent Pulls can never push out a migration or manual backup. |
| FR-104 | Settings has a Backups & restore button that opens the list, newest first, each row with its reason, local time, title and rated counts, and size, plus Back up now (`manual`). The backups folder's path is shown under the list. |
| FR-105 | Restore: a row's Restore asks for confirmation, then replaces the whole library with that backup. The backup is read and checked first (it must pass `quick_check` and have the media and rating tables); a bad file changes nothing. The current library is then backed up as `restore` ("Before restore"), so a restore can be undone from the same list. The copy goes into the open connection, an older backup is migrated up to the current schema, and queued pushes for the replaced library are dropped. Nothing is sent to AniList; the next Pull reconciles as usual. |

## 4.18 Drag to Reorder

Backlog idea 1. Drag a title up or down in a ranked list, and the app suggests the smallest score changes that make the new order hold. You approve them on a review screen, as with This or That (4.15), and nothing changes before that.

| **ID** | **Requirement** |
| --- | --- |
| FR-121 | Where: the Anime and Manga tabs, when sorted By Score (ranked by overall) or by one criterion (ranked by that criterion). Other sorts (title, progress, last updated) have no dragging. A row rated in the app (rating.source = 'app') shows a grip in its left margin and can be dragged; a title rated only on AniList (source = 'anilist', FR-88's reason) can't be picked up and is never moved, but still counts as a neighbour. A title drops only within the list it's in (a status section, or one format group under Completed). A note in the Sort menu says dragging is available. Dropping a title where it was does nothing. Drag uses the webview's native HTML5 drag and drop; the window sets `dragDropEnabled: false` so Tauri's file-drop handling doesn't swallow those events (WebView2). |
| FR-122 | The goal: the dropped title ends strictly below the title now above it and strictly above the title now below it, compared in tenths (the same rounding the list shows). The page sends every rated title in the list, top first, as dropped; the server ranks the others again by their current value (ties keep the sent order), so a stale page can't ask for a different order than the drop. First choice is moving only the dropped title, by the least change: sorted by a criterion, only that criterion moves, onto the 0.5 grid (a decimal 7.2 goes to 7.5 or 7.0); sorted by overall, criteria move one 0.5 step at a time, the lowest criterion first on the way up and the highest first on the way down (criteria order breaks ties), until the recomputed overall lands in place. Criteria that don't move keep their exact values, decimals included. If it already sits there by its scores, the review says so and nothing changes. |
| FR-123 | Making room: when there's no value strictly between the new neighbours (8.2 and 8.1 overall), two plans are tried. Up: the title goes just above the one below it, and the titles above it shift up, each to just above the one under it, stopping at the first that is already clear. Down: the mirror, just below the one above it, with the titles below shifting down. The plan that changes fewer titles wins, then the one with fewer 0.5 steps in all. A plan that would move an AniList-only rating, or leave 1.0 to 10.0, is out. Dropped at the very top or bottom, the title goes just past its one neighbour (just above the old leader). When no plan fits, the drop is refused with a plain message and nothing changes. |
| FR-124 | Review: "Move it here?" lists one row per title (cover, title, each criterion old → new, overall before → after, and why: "You put it below X (8.2) and above Y (8.0)", "Makes room: moves down to stay below X (8.1)"), all ticked; clicking a row toggles that title. "Apply N titles" writes the ticked titles; Cancel writes nothing. Applying goes through the same apply as This or That (FR-93): per title, all or nothing, skipped with a reason when a score changed since the suggestion, a target is off the 0.5 grid, or the title's rating came from AniList; pushes at background priority when the overall changed or the criteria are on AniList. Each applied title gets a score history snapshot with cause `reorder` (FR-96), so it can be undone from its Detail page. |

## 4.19 Predicted Score

Before you start a title, the app guesses the overall you'll give it; once you've scored it, you can see how close the guess got. (Backlog idea 24.) The math is a pure function in `src-tauri/src/predict.rs`, over data the library and friends' lists already store.

| **ID** | **Requirement** |
| --- | --- |
| FR-127 | The guess, for one media type at a time, blends four estimates by weight. **Similar titles** (weight up to 2): your overalls for the 8 rated titles most like it, by similarity = 0.5 × genre Jaccard + 0.35 × tag Jaccard + 0.15 × studio Jaccard (a facet the target has nothing for is left out and the rest are renormalized), keeping only similarity ≥ 0.2, each weighted by similarity squared; the weight scales with the summed similarity, full at 3. **Community** (weight 1): AniList's average plus your usual offset from it (your mean overall minus community average over your rated titles that have one; 0 under 5 such titles). **Friends** (weight up to 2): each non-hidden friend who scored it, with a taste match (FR-74, needs 5 shared titles) over 60%, their score shifted by their skew (your mean score minus theirs on shared titles), weighted ((match − 60) ÷ 40)²; the group weight is 1.5 × the summed weights, capped at 2. **Your average** (weight 0.5, always). The result is clamped to 1.0–10.0 and rounded to 0.1. The title itself never counts as its own neighbour or shared title. Under 5 rated titles of that media type there is no prediction, and the page says how many are needed. |
| FR-128 | Confidence: the total weight of the signals other than your average; 3 or more is High, 1.5 or more Medium, otherwise Low. |
| FR-129 | Detail page, any title you haven't scored (in the library or not, e.g. from Discover): a Predicted score card under the friends row, on the first tab, with the guess, its confidence, and each signal's estimate and share. "Why?" expands the 3 most similar titles (each opens its page), the friends used (score, taste match, and the shifted score), and the community calibration. |
| FR-130 | Kept prediction: the guess is stored once per title (`prediction` table) the first time the title moves to a started status (watching/reading, completed, rewatching/rereading, paused or dropped, including when it's added with one), or, if that never happened, just before its first score is saved, but only while it has no score. It's never rewritten. A title already scored when started keeps nothing. Deleting the title deletes it. |
| FR-131 | How close it got: on a scored title with a kept prediction, the Detail card shows predicted → the first score recorded after it (from score history, FR-96, so later rescores don't move it), the current score when it has changed since, the difference, and a verdict (Spot on ≤ 0.25, Close ≤ 0.75, A bit off ≤ 1.5, else Way off). Stats adds a Predicted Score card: titles checked, average miss, % within 0.5 and within 1.0, your average lean (score minus prediction), and the 10 biggest surprises. |

## 4.20 Group Consensus

Backlog idea 31. Pick a few friends, and the app ranks what you've all seen together, shows what splits the group, and suggests what none of you has seen yet that would suit everyone. It builds on Friend Comparison (4.12) and reads only its stored lists, your library, and nothing else: it never writes anything, and its own numbers are never stored or pushed.

| **ID** | **Requirement** |
| --- | --- |
| FR-132 | Group consensus is the Group ranking page of the Social tab (FR-204). The group is you plus 1 to 8 friends, picked by toggling chips of your friends; a private friend with no stored list can't be picked, and a ninth can't be added. The pick is remembered on this device for next time (friends you no longer have are dropped from it). One media type at a time (Anime/Manga toggle), never mixed. As FR-81, each picked friend's list is fetched first, all at once at interactive priority, if it's never been fetched or is older than 24 hours and they aren't marked private; a failed fetch falls back to the stored copy, and a friend with nothing stored fails the page with that fetch's error. A title opened from the page comes back to it. |
| FR-133 | Group ranking: every title of that media type scored by at least 2 of the group, or half the group rounded up when that's more. Scores are FR-72's (your local overall; friends' normalized scores). Each title's group score = the average of the scores it has minus 0.5 × their standard deviation (population), so agreement beats a split ("everyone gave it 8" outranks "10 and 6"). Ordered by group score, then more scores behind it, then the plain average, then AniList id. Each row shows rank, cover, title, average and spread (highest minus lowest), each member's score (· when they haven't scored it), and the group score; the top 25 show, with "Show all (N)". A tooltip on the Group column explains the formula. |
| FR-134 | Splits the group: up to 5 titles scored by at least 2 members with the largest spread, ties to the higher average, then AniList id; a title everyone scored the same is never listed. Group harmony: FR-74's taste match for every pair in the group (you included) with at least 5 shared rated titles, averaged and rounded to a whole percent; "—" when no pair qualifies. Next to it, the most and least in-sync pairs (the least only when 2 or more pairs qualify; ties go to the pair listed first: you, then friends in the order picked). |
| FR-135 | New to all of you (called Watch together until 4.56, which now has that name for titles you've planned; the answer's field is still `watch_together`): titles nobody in the group has on their list with any status other than Planning. Candidates are the titles friends outside the group (every other visible friend) have scored, and titles on any member's Planning list. Fit = the outside friends' average score, pulled toward the group's own average score as if that were one more score; for a title no outside friend scored, AniList's community average (only known for titles in your library), and a title with neither isn't listed. Fit then moves by the group's genre lean, clamped to ±1.5: for each member, their average in a genre (with at least 2 rated titles) minus their own overall average, averaged over the members who have one, then averaged over the title's genres. Fit is clamped to 1.0–10.0. Ordered by fit, then on more members' Planning lists, then more outside scores, then AniList popularity (unknown least), then id; the top 30 show as covers with the fit, and "Planned: …" or "Rated by N friends" underneath. A tooltip explains fit. |
| FR-136 | `GET /friends/group?ids=&media_type=` (§7) serves the whole page in one response. Group consensus reads friends' data but stays isolated like the rest of 4.12: it never feeds rankings, anchors, Stats or sync. (Shipped in the group consensus PR, 2026-12.) |

## 4.21 Calibration Health and Cross-Genre Anchors

Backlog ideas 11 and 12. Calibration health puts one number on how consistent your list is, from two things the app already stores: This or That? answers (FR-90) and score history (FR-96). The cross-genre fallback keeps the rating stepper useful for a title whose genres you've barely rated, which settles the old open question of whether anchors should fall back to other genres or stay strict: they fall back, but only to fill a gap, and the extra titles are marked. The math is in `src-tauri/src/calibration.rs`; neither part needs a schema change or an AniList call.

| **ID** | **Requirement** |
| --- | --- |
| FR-137 | Calibration health, per media type, as a whole number from 0 to 100. It blends two parts. **Agreement** is FR-94's share of answered This or That? picks (skips excluded) that matched your scores at the time; it counts once there are at least 5 answered picks. **Stability** is 1 − (average drift ÷ 2.0), floored at 0, where a title's drift is how far its overall now sits from its first score (its oldest score history snapshot). Only titles that were re-scored (2 or more snapshots) count, since a title rated once says nothing about drift, and stability counts once there are at least 3 of them. With both parts the health is 60% agreement and 40% stability; with one, it is that part alone; with neither, there is no number and the card says what's missing ("Answer 5 This or That? picks, or re-score 3 titles"). |
| FR-138 | Stats shows a "Calibration health" card per media type, on the Habits tab beside This or That? consistency: the number out of 100, a label (90 and up "Very consistent", 75 to 89 "Mostly consistent", 60 to 74 "Some drift", under 60 "Needs a recalibration"), one line for each part ("86% of 7 picks matched your scores"; "re-scored titles moved 0.64 on average (7 re-scored, 3 by 1.0 or more)", or how many more are needed), and the 3 biggest moves (title, first score → now; moves under 0.05 aren't listed; ties go to the lower id). |
| FR-139 | Cross-genre anchor fallback (decided 2026-12-16). In the stepper's Same Genre scope (FR-8), when fewer than 3 same-genre titles sit within 1.5 of the score being placed, the closest titles of the same media type from other genres inside that window are added, just enough to make 3 near titles (ties: higher score first, then lower id). They're listed and ticked on the slider with the rest, each marked "other genre" (a dotted tick), and the thin-genre note says how many were mixed in, still offering "Try All Anime/Manga". The list follows the slider, so the fallback appears and disappears as the score moves. All Anime/Manga and Same Series never fall back. Anime and manga still never anchor against each other. |
| FR-140 | `GET /media/{id}/anchors` takes an optional `value` (1.0 to 10.0; anything else is 400). With `scope=genre` and a `value`, it applies FR-139: added anchors carry `cross_genre: true` and the response adds `fallback` (how many were added). Without `value`, or with `scope=all`, it is unchanged. |
## 4.22 Rank Your Backlog

Backlog idea 25. This or That? (4.15) asks which of two rated titles is better; this asks which of two titles on your Planning list you'd rather start next, and puts the Planning list in that order. The order is the app's own: nothing here changes a score, a status or anything on AniList. Pick an anime can draw from the top of it. The math is in `src-tauri/src/backlog.rs`.

| **ID** | **Requirement** |
| --- | --- |
| FR-143 | Where: "Rank your backlog" in the Anime and Manga tabs' Rank menu (FR-207), shown when that tab has 2 or more Planning titles, opens the Rank your backlog page for that media type. A round is 10 pairs by default (1 to 30), both titles of the pair on that media type's Planning list; anime and manga are never mixed. |
| FR-144 | Pairing: titles compared least come first (the pair whose two titles have the fewest counted answers between them), then the pair whose Elo (FR-145) is closest, in 25-point buckets; the title added to the library first breaks a tie. The same two titles appear at most once per round, and any one title at most twice. A pair answered in either order, skips included, isn't asked again for 14 days. |
| FR-145 | Answers: the page shows the two covers side by side (random sides) with title, year, format, episodes or chapters and up to 3 genres, under "Which would you rather watch next?" ("read" for manga). Keys: Left / Right pick, Down is "Either is fine", S is "Not sure" (a skip), Backspace undoes the last pick; buttons do the same, plus "Finish round now". Leaving mid-round discards the round. At the end every answer is stored in `backlog_comparison` (§5) in one transaction; a round with an answer about a title not on that media type's Planning list, or a title against itself, is refused whole (422). The order is an Elo rating replayed over every stored answer of that media type, oldest first: everyone starts at 1500, K = 32, "Either is fine" counts as half a win each, a skip counts for nothing. Replaying means a newer answer can outweigh an older one, so the order follows your mood. |
| FR-146 | The page lists "Up next": every Planning title with at least one counted answer, best Elo first (equal Elo: more wins, then the title added first), with its rank, cover, year, format and record (picked–passed over–even). Below it, "Not compared yet" lists the rest in the order they were added. After a round it says how many picks counted and marks each title's move (↑2, ↓1, or NEW for a title ranked for the first time). A title that leaves Planning drops off the list, but its answers still count for the titles it was compared with. Titles open their Detail page. In the Anime and Manga tabs, every Planning row carries its rank ("#3"), in the flat list and in any grouped sub-list alike, and under By Score (which can't order unrated titles) the Planning section shows ranked titles first in backlog order, then the rest as before. |
| FR-147 | Pick an anime (FR-84): on On Planning, once at least one Planning anime is ranked, an "Only the top of my backlog" toggle (remembered with the other filters) limits the pool to the 10 best-ranked Planning anime; every filter, the prequel check (FR-85) and the no-repeat rule still apply. With no match it says none of the top 10 match and how to widen it. A picked Planning anime shows "#N in your backlog". |
| FR-148 | "Start over" (two clicks: it asks first) deletes every backlog answer of that media type, so every title goes back to Not compared yet. Titles stay on Planning. Deleting a title deletes its answers. |


## 4.23 Rewatch Re-rate

Backlog idea 5. Finishing a rewatch (or reread) of a rated title offers to re-rate it, opening the rating stepper with the old scores in view so you adjust them instead of starting over. It reads the rewatch count FR-53 already keeps and the count score history stores with each snapshot (FR-106); there is no schema change and no AniList call.

| **ID** | **Requirement** |
| --- | --- |
| FR-149 | A title is due for a re-rate when it has a rating, it isn't Rewatching or Rereading right now, and its rewatch count is above the count stored with its newest score history snapshot. So a rewatch finished here (FR-53), one logged on AniList and brought in by a Pull, or a count raised by hand all count, and any later change to the rating settles it, since that change is stored at the new count. A Pull that brings a new score along with the rewatch is already the re-rate. Unrated titles are never due. |
| FR-150 | When progress finishes a rewatch of a rated title (any progress path, FR-53), a "Rewatch finished" (or "Reread finished") dialog says which rewatch it was and the old overall, with Re-rate, Keep my scores, and Not now. While a title is due, its Detail page shows a banner with the same Re-rate and Keep my scores. Not now leaves the banner. Keep my scores settles it for that rewatch count; since keeping the same scores writes no history, the choice is saved with the library (`rerate_kept`, `POST /rerate/{id}/keep`), so it holds on every device and in backups. Choices an earlier build kept in the browser's storage move into the library once, on the next launch. A later rewatch makes the title due again. |
| FR-151 | Re-rate opens the rating stepper on the current scores, with a "Re-rating after rewatch #N" banner. Each criterion shows "Before rewatch: X" with how far it has moved (green up, red down, or "unchanged"), and the old value is marked with a diamond on the score slider. Under Live Overall, "Before rewatch: X" shows the old overall and the change. For a rating that only copied AniList's overall (FR-82) there are no real criteria before, so only the existing "Previous" overall shows. Finishing saves like any rating (cause `rating`); the Score history row then says "After rewatch" (FR-108). Finishing with every score unchanged counts as keeping them. Back saves nothing and leaves the title due. |
| FR-152 | `GET /rerate` (§7) lists the titles due, most recently updated first. |

## 4.24 Franchise View

Backlog idea 16. One page that ranks every entry of a franchise together: seasons, movies, OVAs, specials and side stories. It reads the franchise Rate Series already walks (FR-44, FR-69); there is no schema change and nothing is stored.

| **ID** | **Requirement** |
| --- | --- |
| FR-153 | A title's franchise page lists its Rate Series chain (FR-44) and its side entries (FR-69: one PARENT, SIDE_STORY, ALTERNATIVE, SPIN_OFF or SUMMARY edge from any chain entry), same `media_type` only, in the library or not. Each row shows the entry's format, start year, whether it is a side entry, and "Not rated yet" or "Not in your library" when that applies. |
| FR-154 | Rated entries are ranked by your overall, highest first, ties in release order with chain entries before side entries; unrated entries and entries not in the library follow, unranked, in that same order. Each row shows every criterion of its media type and the overall, and when at least two entries have real criteria the best score in each column is highlighted. A rating that only copied AniList's overall (FR-82) shows its overall and ranks by it, with no criteria. |
| FR-155 | Detail shows a "Franchise" button for a library title that has a chain or side relation of its own media type, or an ADAPTATION or SOURCE relation to the other one. Clicking a row opens that title's Detail, and Back from it returns to the franchise page, reloaded. Back from the franchise page returns to the Detail it was opened from. The page has two tabs, this ranking and the watch order (4.67), and the button opens the ranking. |
| FR-156 | The page comes from `GET /media/{id}/franchise` (§7), walked live like `/series` (FR-49). When AniList can't be read for the whole franchise, the page shows what was reached with "Couldn't load the whole franchise" and Retry. |

## 4.25 Adaptation Face-off

Backlog idea 10. Shows an anime beside the manga (or novel) it is linked to, on the criteria both media types have. It is a view only: anime and manga still never anchor against each other (section 3), and nothing here changes a score.

| **ID** | **Requirement** |
| --- | --- |
| FR-157 | The franchise page (4.24) has an "Adaptation face-off" section with one card per ADAPTATION or SOURCE edge between a chain entry and a title of the other media type (AniList uses ADAPTATION, and sometimes SOURCE, from both sides, so the edge's direction isn't read). The anime is always on the left. The same walk supplies these edges: adaptations are never part of the chain or the ranking. |
| FR-158 | When both titles have real criteria (not FR-82 copies), the card compares Story, Characters and Enjoyment, and their average ("Shared avg"); Animation, Art and Audio stay out. The higher score in each row is highlighted. The verdict is "The anime wins by X" or "The manga (novel) wins by X" on the shared average, or "Too close to call" under a 0.25 gap. |
| FR-159 | Otherwise the card names what's missing on each side ("Not in your library", "Not rated yet", "Only an overall from AniList") and asks to rate both. Comparable cards come first, each group in release order. Clicking either side opens its Detail. |
| FR-160 | `GET /media/{id}/franchise` returns the adaptations with your library state and one face-off per edge (§7). |

## 4.26 Taste Leaderboard and Friend Recommendations

Backlog ideas 30 and 26. Ranks every friend by how close their taste is to yours, and merges their real favorites that you haven't seen and that suit you into one short, varied list, where a closer taste counts for more. The math lives in `src-tauri/src/circle.rs` and reads only your library and friends' stored lists (4.12): it fetches no list, and nothing it computes is written or pushed. The one thing asked of AniList is which picks belong to one series (FR-162), without the access token. It's about you and all your friends; Group consensus (4.20) stays the tool for a group you pick for one watch.

| **ID** | **Requirement** |
| --- | --- |
| FR-161 | One media type at a time (Anime/Manga toggle, never mixed), on two pages of the Social tab (FR-204): the leaderboard orders the Friends page (FR-205), and the picks are the Recommended page. **Taste leaderboard:** every visible friend whose list has been fetched, with FR-74's overlap, taste match and skew against you, ranked by taste match, then more shared titles, then name. Each row shows avatar, name, shared count, how much harsher or kinder they score than you (skew; "scores like you" under 0.05), a bar and the match; clicking it opens the comparison (FR-74) for that media type, and Back from there returns to this page. A friend under 5 shared rated titles has no match and comes after the ranked ones with their shared count; friends whose lists haven't been fetched yet or are private come last with that status. Hidden friends never appear. The match's tooltip repeats FR-74's formula. |
| FR-162 | **Recommended by friends:** titles a visible friend has Completed or Rewatching/Rereading, of that media type, that aren't in your library or are only on your Planning list, when all of these hold. **A real favorite:** they scored it 8.0 or higher and at least 1 point above their usual score (a 10 needs only half a point). Their usual score is the mean of every score on their list of that type, starting from five scores of 7 so that a short list can still have favorites. **It suits you:** the mean, over its genres, of how far your average in each genre sits from your overall average is not below zero, to one decimal. A genre average starts from three scores at your overall average, and a genre you've never rated counts as zero. **One per series:** titles AniList relates to each other, directly or through a title both are related to (sharing a character or an "other" relation doesn't count), show only the first released of those that made the cut. Relations are read without the token, 50 titles a request for the best 150, and kept in memory for a day; if AniList can't be reached within 8 seconds, titles go by their names without season, part and subtitle. **At most 5 per friend:** going down the list, a title is left out once any friend behind it already has 5, on the whole page, "Show all" included. |
| FR-163 | Each recommendation's fit = (Σ weight × score + 0.5 × your average) ÷ (Σ weight + 0.5) over its friends, plus FR-162's genre value, kept within 1.0 to 10.0. A friend's weight is their taste match squared ((match ÷ 100)², so 90% counts about twice 65%), or 0.25 (as a 50% match) when their match isn't known yet. A friend with a known match has their score read on your scale (score + skew, clamped to 1.0–10.0); otherwise their score as given. Your average is your mean overall of that media type (7.0 when you've rated none) and counts as half a vote, pulling every fit toward it, the more so the less weight is behind a title. Ordered by how many friends are behind it, then fit, then the more popular title (unknown least), then AniList id; rounded to 0.1. Shown as covers with the fit, up to 3 friends' avatars, their names ("Mika, Jonas +1"), and "On your Planning" where it applies; the first 24 show, with "Show all (N)". A title's tooltip lists each friend's own score, their usual score and their match, and clicking it opens its detail view (Back returns to the page). `GET /friends/taste?media_type=` (§7) serves the page. Friend data stays isolated as in 4.12. |

## 4.27 Export and App Logs

Backlog ideas 39 and 41. Both live in Settings (on Profile) and save a file. The desktop app opens a native save dialog from Rust and writes the file there; browser dev mode (`--serve`) downloads the same content from the routes below. No schema change and no AniList call.

| **ID** | **Requirement** |
| --- | --- |
| FR-164 | Export rankings saves every rated title as CSV or JSON, for All, Anime or Manga. Each title has its rank, AniList id, media type, title and English title, status, progress, length (episodes for anime, chapters for manga), the five criteria and the overall (two decimals at most), rewatch count, where the scores came from (`app` or `anilist`, FR-82) and when it was rated. The rows are `/rankings` sorted by overall. Ranks count within a media type, since anime and manga are never ranked against each other (FR-60): an All export lists the anime, then the manga, each from #1. Unrated titles aren't ranked, so they aren't exported. |
| FR-165 | The CSV starts with a UTF-8 byte order mark so Excel shows Japanese titles correctly, uses CRLF line ends, and quotes fields as RFC 4180 does. Text that starts with `=`, `+`, `-` or `@` gets a leading apostrophe so a spreadsheet never runs it as a formula. The JSON is `{ app, app_version, exported_at, media_type, count, rankings: [...] }`, with the criteria under `scores`. Files are named `myanimerank-<all|anime|manga>-rankings-<date>.<csv|json>`. |
| FR-166 | The backend keeps the newest 1,000 log records at Info and above in memory, and the desktop app also appends them to `myanimerank.log` in the app's log folder. That file rolls over to `myanimerank.old.log` past 1 MB, so two at most are kept. A panic is logged before the app exits, so a crash is in the file. `RUST_LOG` still controls the console as before. |
| FR-167 | App logs in Settings lists the in-memory records newest first, with level, local time, source and message, filtered to Everything or Warnings & errors, with Refresh. The log folder's path is shown under the list. |
| FR-168 | Save bug report saves `myanimerank-bug-report-<time>.zip` holding `about.txt` (app version, OS and architecture, schema version, time), `recent.log` (the in-memory records) and the log files when there are any. Nothing else: no library, no settings, no backups. |
| FR-169 | The AniList login token never reaches a log record, the log file, the console or a bug report. Every message is redacted as it's logged: the token itself once the app has received or loaded it, any JWT-shaped text, and the value after `Bearer ` or an `access_token` key all become `[redacted]`. A bug report runs the same redaction again over everything it packs, with the stored token. |
| FR-170 | `GET /export/rankings` and `GET /logs` (§7) serve the export and the log list; `GET /logs/bundle` serves the bug-report zip. `/logs` and `/logs/bundle` work signed out, since a failed login is worth a report too. |
## 4.28 Pick a Manga and "Something Short Tonight"

Backlog idea 27. Pick an anime (4.13) works for manga too, and both pickers get a "Something short tonight" filter. Everything else in FR-84 to FR-86 and FR-147 (sources, no repeats, the 4-request budget, the shared limiter, the top of the backlog) applies unchanged. No schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-171 | "Pick a manga": the Manga tab's Library header has the same button as the Anime tab, opening the same picker for manga. On Planning draws from the library's Planning manga, Not on Planning from AniList manga not in the library under any status, and "Only the top of my backlog" uses the manga backlog. The filters are FR-84's, with Format offering Manga, Novel and One Shot, no season, a Chapters range (≤30, 31–100, 100+ or custom) in place of Episodes, and "Publishing" for Releasing. The card shows chapters and volumes, and its buttons are Add to Planning, Start reading and Open details. Each media type remembers its own source and filters. `POST /pick` takes `media_type` ("anime" by default); season, episodes and runtime_max with manga, chapters with anime, or the other type's formats are 422. |
| FR-172 | A manga sequel you aren't caught up on is never offered: a title is held back by a direct PREQUEL to a manga in Manga or Novel format that isn't Completed or Rereading. One Shot prequels (often a pilot chapter), anime relations and every other relation type never block. The walk back to a next-up, the "You haven't read the prequel. Next up:" card and the "Include sequels I'm not caught up on" toggle work as FR-85. Anime keeps FR-85's rule exactly, and manga relations still never block an anime. |
| FR-173 | "Something short tonight" (off by default, remembered with the filters) sits at the top of the filters. For anime it caps the whole title's runtime, episodes × episode length, at 30 min, 1 hour, 2 hours (the default) or 3 hours. AniList can't filter on that product, so the request only asks for episodes no longer than the cap (`duration_lesser`), and each fetched page is checked by the app the same way FR-85 checks prequels: a title over the cap, or with an unknown episode count or length, is skipped. A next-up must fit too. For manga it caps the chapter count at 1, 5, 10 (the default) or 25, combined with any chapter range (the lower cap wins); manga with no chapter count yet (still publishing) don't match. The card shows an anime's total runtime ("1h 35m"). |

## 4.29 Criteria vs. Friends

Backlog idea 32. A comparison (4.12) lines up your criteria against the friend's AniList advanced scores, not only the overall: where you two agree and split by Story, Characters, Animation or Art, Audio and Enjoyment. The friend's advanced scores come with the list fetch they already make (same two requests, no token), and are stored on `friend_entry`. The math lives in `db::compare_criteria`. Nothing is written beyond the stored list, nothing is pushed, and friend data stays isolated as in 4.12.

| **ID** | **Requirement** |
| --- | --- |
| FR-174 | A friend's list fetch (FR-71) also reads their advanced scores, still in two requests without the token: the user lookup reads their list options (score format, and whether advanced scoring is on for the anime list and the manga list), and the list query reads each entry's `advancedScores`. Advanced scores always arrive in the friend's own format, whatever FR-72 asks for the overall, so they count only when that list has advanced scoring on and the format has it (POINT_100 or POINT_10_DECIMAL). Categories match this app's criteria by name, as FR-23 reads your own (Visuals or Animation is Animation for anime; Visuals or Art is Art for manga; manga's Audio and unknown categories are ignored). Each is kept exact on the 1.0–10.0 scale (POINT_100's 83 is 8.3). Unlike FR-23 it's per criterion: a category left at 0 is "not scored" and left out, and an entry with none scored has no criteria. Stored as `friend_entry.criteria`; lists fetched before this stay without criteria until their next fetch. |
| FR-175 | The comparison page has a "By category" card, between the completed lists and Genres, for the media type shown. One row per criterion in the stepper's order: how many titles both of you scored on it (yours only from ratings made here, `rating.source = 'app'`, FR-82; theirs from FR-174), both averages over those titles with a bar each (you in `--accent`, the friend in `--friend`, FR-83), a match by FR-74's formula once there are 5 (otherwise "—"; tooltip gives the formula), and the biggest gap ("Biggest gap: Title 9.5 vs 9.0", ties to the title you both scored higher, then AniList id; none when every gap is 0), which opens the title. The subtitle names the criterion you agree on most and least ("You and Mika agree most on Story (98%) and least on Audio (76%)") when at least two criteria have a match and they differ. A friend with no advanced scores in that media type gets "X doesn't use AniList's advanced scores for anime, so only overall scores can be compared"; with some, but none on a title you rated here, the card says where each side's category scores come from. |
| FR-176 | An expanded row (FR-82) shows the friend's category scores under their overall, in the stepper's order, as amber bars, each with how far yours sits from it (yours − theirs, green up, red down); a category they left blank shows "—". Without any, it says they didn't give that title category scores on AniList (and that they don't use advanced scoring, when that's so). Each shared row carries `their_criteria`. |

## 4.30 Daily Duel and Achievements

Backlog ideas 42 and 45. A daily duel is one This or That? pick a day (4.15), on the Anime and Manga tabs; answering it on consecutive days builds a streak. Achievements are badges on their own bottom-nav tab, computed from counts the library already keeps. The logic lives in `src-tauri/src/daily.rs`; nothing here calls AniList except an accepted score change, which pushes like any This or That? change (FR-93).

| **ID** | **Requirement** |
| --- | --- |
| FR-177 | **Daily duel.** Each media type gets one pair a day (the computer's local calendar day), picked by FR-87/FR-88's rules as a round of one: same genre first, then any genre, skipping pairs on the 30-day cooldown. The pair is stored when first shown and stays the same all day; an unanswered pair whose title was deleted or is no longer rated in the app is picked again. One line under the library controls of the Anime/Manga tab names the question; clicking it opens the card (FR-209), which asks "Which has the better <criterion>?" with both titles (blind: no scores), Clearly / Way margins (FR-95), About equal and Don't remember. It can be answered once a day; the answer is stored as a This or That? answer (it counts for consistency, calibration health and the cooldown) and gets the same suggested fixes (FR-91), shown on the card with Apply (FR-93, recorded as 'duel' in score history) and Keep my scores. × hides the card until the next day (localStorage). No card shows when no pair is left. |
| FR-178 | **Streak.** A day counts when at least one media type's daily duel was answered (Don't remember included). The current streak counts back from today, or from yesterday while today isn't answered yet ("Answer today to keep your N-day streak"); the best streak is the longest run ever. Answered days are kept even if their titles are deleted. |
| FR-179 | **Achievements.** Twelve badges: Rate 10 / 50 / 100 / 250 titles in the app (ratings from the stepper, source 'app'); Both shelves (10 anime and 10 manga); 50 / 250 This or That? picks answered (skips don't count, daily duels do); Dialed in (calibration health 90+ in either media type, FR-137); Queue master (25 Rank your backlog answers, skips excluded); daily duel streaks of 3, 10 and 30 days (best streak). |
| FR-180 | A badge is earned the first time its count is met (checked when the Achievements tab is opened, when it refreshes while open, and after a daily duel answer) and stays earned with that date, even if the count later drops. The Achievements tab shows the earned count, the streak, and every badge with its progress bar (earned first, then closest to done); a badge first recorded on this visit is marked NEW until you leave the tab. (Achievements were the first section of the Insights page, now Stats, until 2026-12.) A daily duel answer that earns one says so on the card. |

## 4.31 Dates and Rewatch Log

Backlog idea 36. Each title keeps when you started and finished it, synced with AniList's own started and completed dates the same way status is, and each rewatch (or reread) gets a dated entry in a rewatch log on this computer. The log sits with Rewatch Re-rate (4.23): every rewatch shows what its re-rate did. Schema version 5.

| **ID** | **Requirement** |
| --- | --- |
| FR-181 | A title stores a start date and a finish date (`media.started_at`, `media.completed_at`), each "YYYY-MM-DD", or "YYYY-MM" / "YYYY" when only part of it is known, set here (FR-184) or on AniList. A start and a finish are compared only as far as both are known, so 2024 and 2024-03-09 go together either way round. A rating that came from AniList counts in Year in Review and the wrap in the year of the finish date; with only a year, in that year but in no month. Setting the status to Watching/Reading (a status change or adding a title) stamps today, in this computer's time zone, as the start date, and Completed (set by hand or by FR-53 auto-complete) stamps today as the finish date. A title added as Completed gets no finish date, as it was most likely finished some other day. Progress above 0 while Watching/Reading also stamps the start date. A date is only stamped when the title has none, so later status changes never move one. Finishing a rewatch leaves the title's finish date alone; the rewatch log dates it. The status and progress responses carry both dates. |
| FR-182 | The dates sync with AniList's `startedAt` / `completedAt` (FuzzyDate) as part of the list entry: Pull reads them with every entry and applies them under FR-23's rules, the same as status (one-sided changes apply, both-sides changes are a conflict whose dialog shows the dates when they differ), and a local change pushes through the guarded push (FR-24, FR-58). AniList fills in the day of the save where a new entry has no date, so a new entry is sent with empty dates, and a date of that day that AniList fills in all the same is cleared with a second save. The entry is read again right before that, so a date someone set there meanwhile stays. A push sends only the dates that differ from AniList's copy, so it never rewrites a date nobody changed; a cleared date is sent as an empty FuzzyDate. Libraries from before this feature have no dates: until a title's dates have been compared once (`media.dates_synced`), a date here can only be one stamped (FR-181) or set without knowing AniList's, so on that first comparison (Pull or the push lookup) AniList's dates win: a date AniList has replaces the one here, and one AniList lacks keeps it. A date this app never had is never sent as cleared, and one stamped before that comparison (say, after the launch Pull failed offline) never overwrites a real AniList date. |
| FR-183 | The rewatch log keeps the start and finish date of each rewatch, numbered like the rewatch count (#1 is the first time through again). Switching to Rewatching/Rereading opens the next one, started today; finishing it (FR-53) dates its finish today. A rewatch counted on AniList, or raised by hand, is listed without dates. Lowering the rewatch count, or leaving Rewatching before finishing, drops the dates past it. AniList has no rewatch dates, so the log is local only and never pushed; it is in backups like everything else. |
| FR-184 | Detail's Tags & details tab shows a Dates card (library titles only), and the finish (or start) date on the first tab links to it: Started and Finished date pickers for the title, then the rewatch log, newest first, each rewatch with its own Started and Finished pickers ("Now" on the one under way, whose finish fills in when it ends). "I only remember the month or year" under a pair turns both, also one that is a whole date already (it may only be the day the title was marked as completed), into a month, which can stay empty, and a year from 1900 to this one; "Pick the exact dates" turns them back. Switching saves nothing: a whole date stays as it is, and is shown beside its name, until its month or year is changed, or "Save as Dec 2026" below it drops the day. The finish of a rewatch still under way can't be set, so only its start switches. A month waits for its year, and an emptied year removes the date. A date known only in part, from here or from AniList, opens that way. A start after the finish is refused with "The start date can't be after the finish date." Each rewatch says what its re-rate did, from score history: "Re-rated 7.5 → 8.0", "Re-rated, still 8.0", "First rated 8.0", "Kept my scores" (FR-150), or "Not re-rated yet" while it is due. |
| FR-185 | `PUT /media/{id}/dates`, `GET /media/{id}/rewatches` and `PUT /media/{id}/rewatches` (§7) serve them. |

## 4.32 Anime Wrap

Built on Year in Review (backlog idea 13) and Group Consensus (4.20). A full-screen, tap-through recap of one year, plus a shareable summary image, in the app's own look: Overpass and Overpass Mono, the theme's colors (4.45), big numerals, ruled grids and mono labels. Only the No.1 card takes its accent from that title's cover. Mockups: the "Anime Wrap design directions" canvas, row A (the clean and modern direction). The logic lives in `src-tauri/src/wrap.rs`; nothing here writes anything or calls AniList, except fetching the No.1's cover image for the share image (FR-190).

| **ID** | **Requirement** |
| --- | --- |
| FR-186 | **Launch and format.** Year in Review gets a "Play your <year> wrap" button for the year it shows, when anything was rated that year; the page itself stays as the detailed view. The wrap covers the window under the titlebar. Each card is a 1280 x 720 layout scaled to fit (letterboxed in the card's background), with a segmented progress bar that counts only the cards that show, a "01 / 07" counter and a close button. Next and ← buttons, a click on the right two thirds (forward) or left third (back), the arrow keys, Space and Page Up/Down move between cards; Escape closes it. Cards cross-fade and numbers count up; under reduced motion neither happens. |
| FR-187 | **Cards and skip rules.** Same year rule as Year in Review: titles whose rating was last saved that year in this app (source 'app'). In order: Your year in numbers (titles, anime, episodes, about how many hours and days, manga, chapters); Your No.1 (the top anime, or the top manga in a manga-only year, with cover, overall vs AniList's average, its criteria, the rest of the top 5 and that media type's average); Watched most vs loved most (the genre with the most titles against the highest average among genres with 3+ titles, and the top 5 genres by count with your average for each); Hottest take (the biggest gap with AniList, either way, of 1.0 or more, as two bars and the gap, with your lowest criterion on it, or your highest when you scored above the crowd, plus the biggest gap of 1.0 or more the other way); Your year month by month (ratings per month with the busiest highlighted, the busiest AniList season, ratings per month on average over the months gone by, your favorite criterion, and the quietest months when there are three or fewer); Your manga year; Your friend group; Your anime personality; then the share image. Numbers, Your No.1 and the share image always show; the others only when they have something to say: Genres needs a genre with 3+ titles, Hottest take a gap of 1.0 or more, Months ratings in 3+ months, Manga 5+ manga (and an anime-led wrap), Friend group a Group Consensus group (FR-189), Personality 5+ ratings with real criteria and a criterion that moves with the rest (FR-116). A year with nothing rated has no wrap. |
| FR-188 | **Your manga year and your anime personality.** The manga card: manga rated and chapters, the No.1 manga (score, best criterion, AniList average) and the next two, your manga average against your anime average ("kinder" or "tougher on the page"), your favorite manga criterion against anime's, and your top manga genre. The personality card names FR-116's strongest criterion over the year's ratings: Story, "The Story Seeker"; Characters, "The Character Devotee"; Animation/Art, "The Visual Purist"; Audio, "The Sound Chaser"; Enjoyment, "The Vibe Chaser"; with each criterion's correlation as a bar and the year's biggest riser from score history. |
| FR-189 | **Your friend group** (anime only). Uses the Group Consensus group the page last picked (kept on this computer), stored lists only; friends no longer visible are left out, and with none left, or nothing shared at all, the card is skipped. All-time data with highlights from the year: the group's No.1 among the anime you rated that year (FR-133's order and score) with each member's score; the title that split the group most (FR-134), preferring one you rated that year, on a 1 to 10 line; your role, by your average gap to the rest of the group over titles you and at least one other scored ("The harsh critic" at -0.05 or lower, "The softie" at +0.05 or higher, else "Right in the middle", and whether that's the lowest or highest in the group); group harmony with the most and least in-sync pairs (FR-134); shows you all watched that year and shared all time (on every member's list with any status but Planning); and the first watch-together pick (FR-135). Never on the share image. |
| FR-190 | **Share image.** The last card previews a 1080 x 1920 PNG drawn on a canvas at twice a 540 x 960 layout: whose year it is and the personality (or "<year>, rated."), the No.1 with cover and score, the rest of the top 5, the hottest take, the biggest riser, the genre with the most titles, and titles rated, hours watched and the year's average. Missing parts are left out. The No.1's cover comes through `GET /wrap/cover`, which fetches AniList's own image hosts only (HTTPS, `anilist.co` or a subdomain, no port or credentials, an image of at most 5 MB) and returns it as a data URL, so the canvas can be exported; the cover's most colorful tone, adjusted to 4.5:1 or better against the card (FR-238), is the No.1 card's accent. Without the cover, a gradient and the title's initials stand in and the accent is the theme's. Save image opens a save dialog for `MyAnimeRank-wrap-<year>.png` (the `save_share_image` command; browser dev mode downloads it). |

## 4.33 Guess the Community Score

Backlog idea 43. A mini-game: see a title, guess its AniList average, get points for being close. The backend (`src-tauri/src/guess.rs`, `GET /guess/round`) only picks the titles; guesses are never stored in the library or sent to AniList.

| **ID** | **Requirement** |
| --- | --- |
| FR-192 | **The game.** A "Guess the score" button in the Discover header starts a round of 10 titles of the media type Discover is on, one at a time: cover, title, year, format, length and genres, and a slider from 1.0 to 10.0 in 0.1 steps that starts at 7.0 (drag, the −/+ buttons, or the arrow keys, Shift for 0.5; Enter locks in). Locking in shows the average beside the guess, both on one line, the points, and your own score if you have one. The round ends with the total, how far off you were on average, and every title with its guess. A title can be opened once it's been revealed, and Back returns to the round. Leaving the screen any other way ends the round. |
| FR-193 | **Where titles come from.** "My list" (the default) draws from every library title of that media type with a stored average, whatever its status. "Not on my list" draws from a random page of 50 among AniList's 1,000 most popular titles that have an average (no adult titles or music videos), leaving out what's in the library, with one more page if that isn't enough for a round. The switch is fixed once the first guess is locked in. The last 100 titles asked per media type and source are remembered on this computer and come back only when a round can't be filled without them. A round is shorter than 10 when there aren't enough titles. |
| FR-194 | **Which average counts.** `media.avg_score` dates from the last Pull (FR-23), so a "My list" round asks AniList for the current averages of its titles, in one request. The stored values are left as they are. If AniList can't be reached the stored ones are used, and the page says so. |
| FR-195 | **Points.** 100 for the exact average, 10 fewer for every 0.1 off, 0 from 1.0 away; compared in tenths. The best total per media type and source is kept on this computer (localStorage), and only a full round of 10 can set it. |

## 4.34 Seasonal Tracker

Backlog idea 15. Ranks the current anime season's shows week by week and charts how each one moved. It reads score history (4.16), so nothing new is stored and there is no schema change; it never calls AniList. The logic lives in `src-tauri/src/season.rs`.

| **ID** | **Requirement** |
| --- | --- |
| FR-196 | **Shows and weeks.** A season is AniList's quarter (Winter is January to March), the one Discover's Current Season shelf shows, split into 13 weeks of 7 days counted from its first day in the computer's time zone; week 13 takes the days left over. The shows are library anime of a weekly format (TV, TV Short, ONA) whose AniList season is that one, with any status; an unrated Planning title is left out. A show running into the next season stays in the one it started in. |
| FR-197 | **Ranking.** A show's place in a week comes from the last overall it had when that week ended, AniList-only scores (FR-82) included; one scored before the season counts from week 1. The newest column always uses today's scores: the week under way, or "Now" once the season is over. Equal scores keep the order the shows had the week before, so a tie moves nobody. |
| FR-198 | **Page.** "This season" on the Anime tab, and "Your ranking" on Discover's Current Season shelf, open it. A line per show, one row per place, ends level with that show's row in the ranking beside it: place, places gained or lost since the week before (or NEW), title, status, episodes, score and its change. Picking a week shows the ranking and the chart as of then; pointing at a show fades the others, and a dot tells its week, place and score. The current top 8 have colors, the rest are gray. A season picker goes back to earlier seasons with shows you rated or started. Shows not scored yet are listed below with a Rate button. With one column of scores there is no chart, and the page says why. |
| FR-199 | **Weekly check-in.** "Score this week" walks the current season's shows you're watching, plus any started but unscored, through the rating stepper, best first. As in Rate all (FR-191), a scored title opens on its scores, finishing it unchanged writes and pushes nothing, and Skip never saves. The end returns to the season page. |

## 4.35 Tray Mini-player

Backlog idea 33. A system tray icon with a small window that lists what you're watching and reading, to add an episode or chapter without opening the app. Desktop only; the logic is `src-tauri/src/tray.rs`, the window's page `frontend/mini.html` (also served at `/mini.html` under `--serve`). No schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-200 | **Icon.** The tray icon is there as long as the app runs. A left click opens the mini-player next to it, inside the screen's work area, or closes it when it's open; a right click has Mini-player, Open MyAnimeRank and Quit. Linux sends no clicks, so there any click opens that menu. A Linux system without the tray library runs without an icon. |
| FR-201 | **Mini-player.** A 340 x 460 window that stays on top and goes away on a click elsewhere or Escape. Watching (with Rewatching) and Reading (with Rereading) tabs, last touched first; each row has the cover, count, progress bar, -1 and +1. Edits use `PUT /media/{id}/progress`, so FR-53's completion, the dates (FR-181) and the saved push queue (FR-26) apply as in the app; fast clicks on a title are saved one at a time, newest count last. The last episode or chapter leaves the row in place as Finished, with Rate it (Open when it's rated), which opens the title in the app. A failed save, a conflict (FR-58) and a push AniList refused show on the row. Signed out, it asks you to log in. |
| FR-202 | **Closing to the tray.** "Keep running in the tray when closed" in Settings, off by default. Off, closing the window quits the app (FR-327); on, it hides the window and the tray icon stays. Kept in `settings.json` in the app's config folder. Without a tray icon the switch isn't shown and closing quits. Launching the app again brings up the running one; a copy started with `MYANIMERANK_DB` may run beside it. |
| FR-203 | **Staying current.** Each window hears about the other's edits and refreshes. A main window that has been in the tray for 15 minutes or more starts over, as a launch does (Pull, update check, daily backup when due), when it or the mini-player is next opened. |
| FR-327 | **Quitting.** The window's X, Alt+F4, closing from the taskbar and Quit in the tray menu all wait until every window's edits are saved. If that takes over 3 seconds, or an edit couldn't be saved, the app asks: "Close anyway" or "Keep open". A page that doesn't answer can't stop the question, and closing again while it's up closes the app. Hiding the widget takes it off the screen at once, and its page goes when its last clicks are saved; when it alone kept the app running, that quits the same way. The logic is `src-tauri/src/quit.rs`. |

## 4.36 Social Tab and Simpler Profile

Profile had become a second home for everything social, with its friend rows, seven solid buttons and two screens of scrolling. Profile is now only about you, and everything about other people is on one tab. Nothing was removed. UI only: no endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-204 | **Social tab.** Replaces Feed in the bottom bar. One header with six pages: Activity (4.8), Friends (FR-205), Recommended (FR-162, FR-163), Watch together (4.56), Group ranking (4.20) and Duels & recs (4.57, 4.58). The first visit opens Activity, later ones the page last open, until the app closes. Friends and Recommended share the Anime/Manga toggle. Comparisons, profiles and titles opened from Social keep it highlighted, and Back returns to the page they were opened from. |
| FR-205 | **Friends page.** Rows run closest taste first (FR-161), then friends with too few shared titles, then the rest. A row is one click to the comparison; a private friend with no stored list opens their AniList profile instead, and the row says so when that can't be opened. "Add friend" opens the username field. "Manage" shows the friend sync, the everyone or mutual setting (FR-79) and the Hidden list, and gives each row View profile, Refresh and Hide or Remove (FR-70). With no friends yet, the username field and the sync are shown without a click. Your AniList following and follower counts are at the top. |
| FR-206 | **Profile.** Banner and avatar, name, one line of totals (FR-42), a Settings button (FR-43), two preview cards and the Favorites shelf (FR-40). The Stats card shows your strongest criterion (FR-116), your average and your score distribution for the media type you've rated more of, and opens Stats. The "<year> in Review" card shows how many titles you rated this year, your top pick and up to three covers, and opens Year in Review. |

## 4.37 Anime and Manga Tab Header

The first title started 417 pixels down a 760-pixel window, below ten controls, five of them icons without a label. It now starts at 263, and every button has a name. UI only: no endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-207 | **Rank menu.** One button holds every way to rate and rank, each with a line saying what it does: Rate N unrated (FR-68), This or That? (FR-94), Rank your backlog (FR-143) and Rate all (FR-191). An entry shows only when it applies, and with none the button is left out. The button shows how many titles are unrated, or a dot when none are and This or That? has new ratings to check. |
| FR-208 | **Header and Filter.** The first row has the tab's name, This season (Anime only, FR-198), Rank and Pick an anime or manga (FR-84, FR-171), the only solid button. The second has the search field, Filter, Sort, Select (FR-252) and Add. Filter lists genres and years side by side and stays open while you choose; the button then names what's set, and Clear filters resets both. Both rows sit on one grid, so each top button has the same edges as the one below it: This season, Rank and Pick an anime over Sort, Select and Add; on Manga, Rank over Select and Pick a manga over Add. Only one menu is open at a time; a click elsewhere or Escape closes it. When a search or filter matches nothing, the page says so with a button to clear it; an empty library offers Add. |
| FR-209 | **Daily duel line.** The daily duel is one line with its question, the streak, Answer, and × to hide it until tomorrow. A click opens the pair in place (FR-177), and Close folds it again. Answering leaves it open for the result; folded, it then offers Show result until the app closes. |

## 4.38 Shared Style

Each page had been styled on its own: 36 text sizes, seven page widths, headings in several styles, and a faint grey with a contrast of about 2.2 to 1. Every page now draws from one small set. UI only: no feature, endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-210 | **Text sizes.** Six sizes, 12, 14, 16, 20, 24 and 32 pixels, plus 48 for large score readouts, set once as `--fs-*` variables. Nothing but the initials inside small avatars is under 12. The Year in Review wrap (4.32) keeps its own poster sizes. |
| FR-211 | **Readable grey.** `--t4`, the faintest text, is #868e9c and `--t3` is #a3abb8, so grey text has a contrast of at least 4.5 to 1 on every surface. The tray mini-player uses the same grey. |
| FR-212 | **Pages, headings and buttons.** Two page widths, 1000 and 1180 pixels, with the same margins; the short cards inside the rating flow stay narrower. Page headings are 24 pixels and section headings 16, both bold, and labels are plain small text instead of spaced capitals. Solid blue is kept for a page's main button: switches such as Anime/Manga, Track/Dial and the calibration scope mark the current choice with a lighter grey. |

## 4.39 Title Page

The title page ran 3.5 screens: your own category scores started about a screen down, below Relations, the synopsis was near the bottom, and the community score appeared twice. The synopsis and your scores now show without scrolling, and the rest is one click away in tabs. UI only: no endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-213 | **Top of the page.** Cover, title, native title and genres, then the synopsis cut to two lines with "More" (offered only when there is more), then status, progress and one solid "Your score" button that opens the rating, with your rank and repeat count beside them. Franchise, Rate Series, Favorite and More (remove from library) are labeled buttons at the top right. While a re-rate is due (FR-150), the banner's Re-rate is the solid button instead. The status, progress and More menus close on a click elsewhere or Escape, and only one is open at a time. A progress number typed but not saved yet is saved by a click elsewhere and dropped by Escape. |
| FR-214 | **Tabs.** Your rating ("Overview" for a title not in the library), Relations, Characters, Similar titles, and Tags & details. Opening a title starts on the first tab; coming Back from a person or a friend comparison returns to the tab you left. Covers wrap onto rows instead of scrolling sideways. A tab with nothing in it says so. |
| FR-215 | **Your rating tab.** On the left, one slim bar per category (its description is the tooltip), friends' scores (FR-78), the predicted score (FR-129, FR-131) and the Score history link (FR-98). On the right, a short list: format and length, release, studio, the community score with your gap to it, AniList rank, and the date you finished or started it. |
| FR-216 | **Tags & details tab.** The Dates card (FR-184), tags, and the series info, now including AniList members and favourites. |

## 4.40 Stats Tabs

Stats was one page of twelve sections, most of them drawn twice, for anime and for manga, and several of them only saying there wasn't enough data. It now shows one media type at a time in three short tabs. No schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-217 | **One media type at a time.** An Anime/Manga switch at the end of the tab row sets the whole page. It opens on Taste and on the type you've rated more of. Community divergence (FR-62) and predicted score accuracy (FR-131), which mixed both types, are now split: `GET /insights` adds `by_type` to each. |
| FR-218 | (Taste was extended in 4.52, which also adds the Taste map tab.) **Taste:** genres (FR-60, the 8 you rate highest, then "Show all"), taste profile (FR-116) with your highest-scored category (FR-61), studios (FR-117, anime only) and tags (FR-118). **Scoring:** score distribution (FR-63), you and the community (FR-62), bias trends (FR-120) and predicted score (FR-131). **Habits:** calibration health (FR-138), This or That? consistency (FR-94) and drops (FR-119). |
| FR-219 | **Nothing half-empty.** A section without enough data isn't drawn. One note at the bottom of the tab names it and says what it needs, such as "Tags (rate at least three titles with the same tag)". Most above and Most below list only titles that really are above or below the community. AniList has no release year for manga, so their bias trends show only "Are you getting harsher?". |

## 4.41 Friend Comparison Tabs

The comparison put everything on one page: the summary, disagreements, both "completed" lists, categories, genres and the full table. It is now three tabs. UI only: no endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-220 | **Tabs.** Overview: overlap, taste match and skew (FR-74), disagreements and agreements (FR-75), and what each of you has completed that the other hasn't (FR-77). Categories and genres: the category comparison and the genre comparison (FR-78). All titles: the full table (FR-76). |
| FR-221 | **Moving around.** The Anime/Manga toggle sits at the end of the tab row and keeps the tab; Refresh stays beside the friend's name. A comparison opens on Overview. Back from a title returns to the tab, sort and scroll position you left. The tabs stay on screen while a comparison loads, fails, or has nothing to show. |

## 4.42 Settings Groups

Settings (called "Account & Sync" until 2026-12) was a stack of same-looking buttons that started with Disconnect. It is now three short groups. UI only: no endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-222 | **Groups.** (Theme, FR-235, sits after Sync since 4.45.) Sync: the connected account with Pull from AniList (FR-23), and, when there are any, conflicts (FR-58) and ratings that differ from AniList, each with Review. Your data: Backups & restore (FR-104) and Export rankings. App: the tray switch (FR-202), the version with its update check (FR-100), and App logs. Disconnect AniList (FR-27) is last, on its own. |
| FR-223 | **Rows.** Each row has a name, a short note on what it does where that isn't obvious, and its control at the end. Rows that only the desktop app supports are left out in browser dev mode. A window too short for the panel scrolls it. |

## 4.43 Sequel Radar and Airing Calendar

Backlog ideas 28 and 29. Two tabs on the season page (4.34) next to its ranking: when the shows you're watching air next, and which sequels to titles you rated are coming. AniList is only asked while the app is open: there is no background service and no OS notification. The logic lives in `src-tauri/src/upcoming.rs`; the last answers are stored, so both tabs open at once and offline.

| **ID** | **Requirement** |
| --- | --- |
| FR-224 | **Season page tabs.** Ranking (FR-196 to FR-199), Airing next, Sequels and Stalled (4.63). "This season" on the Anime tab opens the tab last used in this session, "Your ranking" on Discover always the ranking. The season picker and "Score this week" belong to Ranking. |
| FR-225 | **Airing next.** Every Watching or Rewatching anime with episodes left to air, grouped by day in the computer's time zone, soonest first: the next episode's number, its time and how long until then, and for a Watching show how many aired episodes you haven't watched. Shows AniList has no date for come last under "No date yet". |
| FR-226 | **Sequel radar.** The direct SEQUEL relations, same media type and not music videos, of every rated anime and manga that are announced, airing or on a break. A sequel leaves the list once it's in the library with any status but Planning, when AniList cancels it, or when none of the titles it follows is rated any more; one that finishes stays as "Out now". Three groups: Out now, Coming up (by date) and Announced, no date yet. Each row names the rated title it follows (the best rated of several) and your score, opens the title, and has "+ Planning" and a hide button; hidden ones can be shown and brought back. |
| FR-227 | **News.** A sequel that turned up since the title it follows was last checked is "New", and one that has started since is "Now out". Until seen, news is one line on the Anime or Manga tab and a dot on the Sequels tab; opening the tab or dismissing the line clears it. What a title's first check finds is listed without being news. A sequel that is already out, airing or on a break counts as news only if it came out since the last check; otherwise AniList added the link late, and it's listed quietly. One already in Planning is only news when it starts. |
| FR-228 | **Checks.** The page asks at launch after the Pull, every 30 minutes, and when a tab is opened; the backend sends a request only for what is due. Air dates: after 6 hours, for a show just started, or once an episode has aired (then at most every 10 minutes), 50 shows a request, at normal priority (FR-86). Sequels: each rated title once a day, 50 titles a request, at background priority. A failed check keeps what was stored, says so on the tab with "Try again", and goes on where it stopped. A failed check of air dates is tried again by itself after 1, 2, 4 and then every 5 minutes; while a wait AniList asked for is running (FR-86), nothing is sent. |

## 4.44 Notes

Backlog idea 35. One note per title, kept with the title's AniList list entry (`MediaList.notes`), so it's the same note on AniList's site and in other AniList apps.

| **ID** | **Requirement** |
| --- | --- |
| FR-230 | **Writing.** The title page's "Your rating" tab has a Notes box for every title in the library. What's typed is a draft until "Save note"; Cancel goes back to the saved note. A draft survives moving around the app, not closing it. A note is plain text, at most 6,000 characters (AniList's limit; an emoji counts as 9, see FR-233), with a counter for the last 500. |
| FR-231 | **Who can read it.** AniList shows a list entry's notes to anyone who can see the list, signed in or not. The line under the box always says so. |
| FR-232 | **Sync, and never losing a note.** Pull and every push's lookup read AniList's note and compare both sides with the note they last agreed on (`media.notes_synced`), not with updatedAt. Only AniList's changed (or was cleared): it's taken here. Only this app's changed: the push sends it. Both changed: neither is touched, the title is a conflict (FR-23, FR-58), and the conflict dialog shows both notes. Until the first comparison, a note on one side only is kept, and two different ones are a conflict, so notes already on AniList come in before anything is sent. A push includes the note only when it changed here. "Keep this app's" replaces only the AniList note the user was shown; if AniList's changed again, the title stays a conflict. Saving over a note that a sync changed while it was being written is refused (409) and the page shows both. |
| FR-233 | **Emoji.** AniList's text fields store emoji as "??", so they're sent as character references (`&#x1f525;`), as notes on AniList already hold them, and turned back into emoji when read. What AniList says it stored is what the next comparison uses, so a note it altered never replaces the one written here. |
| FR-234 | **Another AniList account.** The library remembers which account it last synced with, also after logging out (`sync_account`). Signing back in to it changes nothing: sync times and edits waiting to be sent are kept. Signing in to a different one (or when the last one isn't known) forgets everything known about the old list: sync times, list entry ids, agreed notes and criteria, open conflicts, refused pushes. Every title is then compared as if for the first time: identical ones are in sync, and any difference (status, progress, dates, score, note) is a conflict, so neither list is overwritten unseen. The conflict dialog shows the score, dates and note when they differ. Edits still waiting for the old account are never sent to the new one; they stay in the library, and going back to the old account shows them as conflicts to settle. |

## 4.45 Themes

Backlog idea 40. Six looks for the whole app, replacing the earlier rule that it has one. No endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-235 | **Picking one.** Settings has a Theme group with a tile per theme, each in its own colors: Midnight (the original look, and the default), Twilight (violet), Sakura (plum and pink), Lantern (brown and gold), Daylight (light) and Manga page (ink on paper). A click changes everything at once, without redrawing the page. The choice is kept on this computer and is there before anything is drawn at the next launch; one this version doesn't know shows as Midnight. |
| FR-236 | **One list of colors.** Every color comes by name from `frontend/themes.css`, which the app and the tray mini-player both load, so no screen, pop-up, menu, warning or chart can keep a look of its own. What stays the same everywhere: cover art, the initials that stand in for a missing cover, and the close button's red. `tests/themes.rs` fails when a page writes a color itself or a theme lacks one. |
| FR-237 | **Meaning and contrast.** In every theme your side is the accent, a friend's side (FR-83) a color that stands apart from it, green is higher and red lower. Text is 4.5:1 or better on every surface, "Favorited" on its own tint included, and the season chart's eight hues (FR-197) 3:1 or better; the light themes have darker ones. Where the accent is close to the text color (Manga page), color never says it alone: the chosen entry in a menu or filter and the best Overall in Franchise are also bolder, and in Guess the score your guess is a ring and AniList's average a dot. |
| FR-238 | **Wrap and share image.** Both follow the theme (FR-186, FR-190), read when the wrap opens. The No.1's accent still comes from its cover, lightened on a dark theme and darkened on a light one until it reads. |
| FR-239 | **Windows.** The page tells the backend its theme at launch and on a change (`set_theme`): the main window and the mini-player get the page's color behind them, kept in `settings.json`, so neither flashes another color while loading, and an open mini-player changes along. |

## 4.46 Keyboard Access

Every button, card, menu, dialog and the tray mini-player can be reached and used without a mouse. UI only: no endpoint or schema change. One observer in `frontend/index.html` ("keyboard") looks after everything with a `data-act`, so a new control needs nothing of its own.

| **ID** | **Requirement** |
| --- | --- |
| FR-240 | **Reach and press.** Tab and Shift+Tab stop at every control on screen, Enter or Space presses it, and a control that is only a picture has a name for screen readers. The tab bar comes before the page in Tab order, though it's drawn below it. The arrows go through a list, a menu or a row of tabs, except in This or That?, Guess the score and Rank your backlog, where they answer. What is hidden, such as a closed menu, is skipped. |
| FR-241 | **Focus outline.** 2px in the theme's accent, 3:1 or better in all six themes, from the first Tab until the next click; clicking never draws it. Where the outline would be cut off, it's drawn just inside the control. |
| FR-242 | **Keeping your place.** A redraw, such as when a save finishes or a score changes in the mini-player, leaves the focus on the same control and what is being typed there as it is. Going Back with the keyboard returns to the row you left from. When the control is gone, Tab goes on from the top of the page. |
| FR-243 | **Menus and dialogs.** Escape, or tabbing out, closes a menu; Escape closes a dialog, the same as clicking beside it. An open dialog takes the focus and keeps it (the window's own buttons aside), and closing it gives the focus back to what opened it. |
| FR-244 | **Reordering.** Where a title can be dragged (4.18), Alt+Up and Alt+Down move it, Enter drops it and shows the suggested changes, and Escape puts it back. |
| FR-245 | **Next stays put.** The rating page's calibration list always takes the room its longest version needs, so changing a score never moves Previous and Next. |
| FR-246 | **Typing a date.** A typed start or finish date (4.31) is saved when you leave the field or press Enter, never key by key, and Escape puts the old one back. A half-typed date is dropped, not saved. A date goes away only when every part of it is erased. One picked from the calendar is saved at once. A date that can't be saved, such as a start after the finish, stays in its field with a message and goes out again with the next change to that pair, so both dates can be moved in either order. "Put it back" wins over a save that is still being tried again. If you've left the page by then, a bar says so and leads back. |

## 4.47 Command Palette

Ctrl+K (Cmd+K on a Mac) opens a search box over any page, to jump to any title or action (backlog idea 34). UI only: no endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-247 | **Open and close.** Works from every page once you're logged in, over an open dialog too, except one that is busy, such as a restore. Escape, Ctrl+K again or a click beside it closes it, and the focus goes back where it was. What was being typed counts as left, so it's saved or dropped as usual. The wrap closes for it. |
| FR-248 | **Titles.** Finds the titles in your library by English, romaji or native name, whatever the capitals, accents, punctuation or word order, best match first. Each shows its type, year, status and score. The first 50 are listed, with a count of the rest. The last row searches AniList for what was typed. "×" counts as an x. Back returns to the page or title you were on, or, out of a rating, to where that rating began. |
| FR-249 | **Pages and actions.** Before anything is typed it lists them all: what the open title can do (rate, +1, status, favorite, franchise), every page, the Rank menu and Pick for both types, Pull, the dialogs in Settings, and the themes. Each does what its button does, so a rewatch that would reset progress still asks first. Deleting a title and disconnecting AniList don't ask today, so they aren't offered. |
| FR-250 | **Keys.** The arrows choose, Enter opens. The page beneath gets none of the keys. A redraw keeps the text and the chosen row. |
| FR-251 | **Typing while the title changes.** A date or progress number being typed belongs to its own title: when another title opens in its place, such as one that was slow to load, it's saved on the title it was typed for (a half-typed date is dropped, FR-246). A page that was slow to open doesn't open any more once you've gone elsewhere, and neither does a series to rate or a title being added. |

## 4.48 Bulk Edit

One status for many titles at once, from the Anime or Manga tab (backlog idea 37). Status only. Two new endpoints, no schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-252 | **Selecting.** "Select" on the Anime and Manga tabs turns the rows into tick boxes: a click ticks a title instead of opening it, and +1 and dragging wait until it's over. Each status has "Select all", which takes only what the search and the filter list. A bar that stays in view says how many are selected, and how many of those aren't listed now, and has the statuses. Cancel or going to another tab ends the selection. |
| FR-253 | **Asking first.** Choosing a status changes nothing yet. A dialog says how many titles will change, lists each with the status it has now, and says whose progress is reset, which get today's date, which have the status already and stay as they are, and about how long AniList takes. |
| FR-254 | **What it does.** Each title gets what the same change on its own page does: progress stays, except that Rewatching and Rereading set it to 0 (FR-56); a missing start or finish date is stamped and a rewatch opens in the log (FR-181); no rating is asked for. All the titles change here or none does. |
| FR-255 | **Sending.** All of them are on the saved push queue (FR-26) before the answer comes, and go to AniList one after another in the background (FR-86), about 9 a minute, each checked for a change made there right before its own save (FR-58). If AniList can't be reached, says to slow down or no longer accepts the sign-in, the rest wait for the retries. |
| FR-256 | **What didn't change.** A line on both tabs follows it: how many are done, and by name every title AniList refused (with its reason), that also changed there (with Review), or that hasn't gone out yet. It stays in view over the list, so it shows wherever the change was made. When AniList no longer accepts the sign-in, it says that the rest wait for a new login and offers one. It goes away once those are settled. The line isn't kept over a restart; the queue, the conflicts and the "AniList refused" marks are. |
| FR-257 | **Keyboard.** The rows are check boxes: the arrows move, Space or Enter ticks. The command palette (4.47) starts a selection, and sets the selected titles from anywhere in the list, asking first as the bar does. After Change, the focus is on the line that follows it. |

## 4.49 Theme Maker

Backlog idea 88. Themes with colors you choose yourself, next to the six (4.45). No endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-258 | **Making one.** "Make your own theme" under Settings' themes, or in the command palette (4.47), opens a dialog with a name, the theme to start from, ten colors (page, cards, text, you, friends, higher, lower, warnings, streaks, favorites) and a small preview that follows every change. A color is picked in the system's color window or typed as a code. Colors left alone come from the starting theme and follow the page color; a light page on a dark theme takes Daylight's, and a dark page on a light one Midnight's. Each picked color has a Reset. |
| FR-259 | **Always readable.** Whatever is picked, the contrast FR-237 asks for holds: a color that couldn't be read is lightened on a dark page or darkened on a light one just enough, a page or card color too close to mid-grey is moved away from it, and the row says which color is shown instead. The picked one is kept. The dialog also says when you and your friends, or higher and lower, look almost the same, but doesn't stop you. |
| FR-260 | **Keeping them.** "Save and use" switches to it. Yours are tiles after the six, each with an edit button; deleting one asks first, and if it was in use the theme it started from takes over. Cancel, Escape and a click beside the dialog ask before dropping colors you changed. They are kept on this computer, like the choice of theme (FR-235), and aren't part of a library backup. |
| FR-261 | **Everywhere a theme goes.** The wrap and its share image, the windows' background, the mini-player, the desktop widget (4.51) and the first paint at launch all follow a theme of yours as they do the six (FR-238, FR-239). `frontend/themes.js`, loaded by every page right after `themes.css`, works out all of a theme's colors from the ones picked, again at each launch. |

## 4.50 Home

A page of sections to put in your own order, and the one the app opens on (backlog idea 89). UI only: no endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-262 | **Where.** Home is the first tab of the bottom bar, and the app opens on it. A title or page opened from it leads back to it. The actions under "Rate and rank" run as from that tab's Rank menu (FR-207) and end on that tab. |
| FR-263 | **Sections.** Continue watching and reading (with +1; titles keep their places while you count; anime and manga are never in one row: an Anime/Manga switch beside the heading picks which is shown, this computer remembers it, and with only one of the two in progress that one shows without the switch), Watch today (today's part of the weekly planner, FR-345), Airing this week (up to 5 episodes within 7 days, FR-225's dates), Stalled shows (FR-362), Daily duel (both media types, FR-209), On this day (FR-392), Next in your backlog (the top 5 Planning titles of each type, ranked ones first, with Pick for me), Your smart lists (FR-313), Rate and rank, Sequels to what you rated (3, news first), Your top titles (5 of each type), and Your stats and year (Profile's two previews). A section with nothing to show is left out. One that appears or goes away later, when its data comes in, doesn't move what you're looking at; at the top of the page it moves the rest down. |
| FR-264 | **Customize.** The page itself, edited in place: every section is drawn as it really looks, with your own titles, in a frame with its up and down buttons and Hide. What's in a section can't be clicked meanwhile, so a section can be dragged from anywhere on it. A hidden section is one line in its place, with Show; so is one with nothing to show now. A section moved with the buttons stays where it was on screen while the page moves around it, and dragging near the top or bottom edge scrolls. A bar with Done stays in sight while scrolling. Each change is saved at once, on this computer. "Reset" (to the original layout) shows once something was changed. All of it works from the keyboard, and the command palette (4.47) has Home and Customize Home. |
| FR-265 | **Adding sections.** Each section is one entry in `HOME_SECTIONS` (frontend/index.html), in the original order. In a layout already saved, a new section comes right after the section before it in that order, and one that no longer exists is ignored. |

## 4.51 Desktop Widget

A small window that stays on the desktop with the next episode to air and what you're watching (backlog idea 90). Desktop only; the window is `src-tauri/src/widget.rs`, its page the mini-player's (`mini.html?widget`, also under `--serve`). No endpoint or schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-266 | **What it shows.** On top, the next episode to air of the shows you're watching: cover, title, episode number, a countdown that ticks, and the day and time in your time zone. Under it everything Watching or Rewatching, as in the mini-player (FR-201): count, bar, -1 and +1, saved the same way. Beside a Watching show's count is how many episodes are out that you haven't watched, or else how long until the next. A title opens in the app. Air dates are the calendar's (FR-225, FR-228); the widget asks for a check when one is due, at most every 10 minutes, and says so when AniList couldn't be reached. |
| FR-267 | **On the desktop.** 340 x 430, without a taskbar button, beneath every other window. On Windows it comes up when the desktop is shown (Win+D or a click on the wallpaper) and goes back beneath when another window gets the focus. The pin keeps it on top of everything instead. It's dragged by its title bar and comes back where you left it, inside the screen; at first, and when that screen is gone, it's in the main screen's top right corner. A move by the system isn't remembered unless the title bar has been held since the widget was opened. |
| FR-268 | **On and off.** Off by default. "Desktop widget" in Settings and in the tray menu, the command palette, and the widget's own close button. It comes back when the app starts. While it's on, closing the main window hides it and the app keeps running, whatever FR-202's setting; hiding the widget then quits the app, unless that setting keeps it in the tray. Kept in `settings.json`. |
| FR-269 | **Staying current.** It hears about edits in the other windows, and they about its own, and changes theme with them. A main window that has been closed behind it for 6 hours starts over (FR-203), so changes made on AniList still come in. |

## 4.52 Detailed Taste Profile and Taste Map

The Taste tab said which category moves your scores and listed averages. It now says what you're drawn to and why, and every row opens to the titles behind it. A new Stats tab, Taste map, groups your titles by similarity (backlog idea 78). Both read only stored data: one new endpoint, one new field on `GET /insights`, no schema change and no AniList call. The math is in `src-tauri/src/taste.rs`.

| **ID** | **Requirement** |
| --- | --- |
| FR-270 | **Profile.** One card across the top of the Taste tab, headed by your strongest category (FR-116). Beside the category bars it says: up to 3 genres or tags you're drawn to and 3 you aren't, with how far each is from your average (4+ rated titles; ordered after pulling each average towards yours as if by 3 more titles, and left out under 0.2; a label on every rated title is skipped); the two genres you score best together (3+ titles with both, at least 0.2 above the titles with only one of them); your kindest and strictest category; the range 8 in 10 of your scores fall in; and how far you agree with AniList on what's good, from the correlation of your scores with its averages (0.6 and up mostly, 0.3 and up partly). The last two need 10 titles. A line without enough data is left out. |
| FR-271 | **Formats and lengths.** Your average per format (TV, Movie and so on) and per length (anime: 1, 2 to 13, 14 to 26, 27 to 60, 61 or more episodes; manga: 1 to 20, 21 to 60, 61 to 150, 151 or more chapters) against your overall average, for those with 2+ rated titles, and only when there are two to compare. |
| FR-272 | **Rows that open.** A category, genre, format, length, studio or tag opens in place, one at a time, to its titles: all of them up to 8, else the 5 highest and 3 lowest. It also shows how those titles do in each category against your usual (3+ titles rated here). A title opens its page, and Back finds the row open and the page scrolled as it was. |
| FR-273 | **Taste map: groups.** Every title of one media type except planned ones, grouped by the predicted score's similarity (FR-127: genres 50%, tags 35%, studios 15%), taken both ways round and averaged. Ward's clustering makes about √n ÷ 1.6 groups, from 2 to 12. A group is named after the two genres or tags that set it apart most, and no two share a name. It needs 8 titles; a title with neither genres nor tags on AniList is counted in a line under the map. The same library always gives the same map. |
| FR-274 | **Taste map: drawing.** Each group is a circle of dots, one per title, with its name, size and average against yours. Similar groups are near each other, and the titles most typical of a group are in its middle. A dot is brighter the higher you scored it, in five steps, and hollow without a score. Pointing at it shows the title and your score. |
| FR-275 | **Taste map: a group.** Picking a group shows below the map what its titles share, with the share that has each, and their covers, best first (14, then "Show all"). Your best-scored group with 3+ scores is picked at first. Clicking a dot picks its group, or opens the title if that group is picked already. Groups are buttons for the keyboard; the dots repeat what the covers below offer. |
| FR-276 | **Command palette.** "Taste map" opens it (4.47). |
| FR-277 | **Back to Stats.** Stats loads again when an edit on a title opened from it made it stale; before, it stayed on "Loading stats…". |

## 4.53 Recent Changes and Undo

A list of what you changed on your titles, each entry with Undo (backlog idea 68). Score history (4.16) still has a title's scores on its own page; this covers every kind of change, and many titles at once. The log and the undo are in `src-tauri/src/edits.rs`. New tables `edit`, `edit_title` and `rating_cleared` (schema version 13).

| **ID** | **Requirement** |
| --- | --- |
| FR-290 | **What's listed.** Every change you make to a title in the library: status, progress, times rewatched, start and finish dates, notes, rewatch dates and scores, from any page, the mini-player and the widget too. One action is one entry, however many titles it changed: a bulk edit (4.48), This or That, a reorder. Starting a rewatch and the progress it resets are one entry. Entries are kept 90 days. So is "Use AniList's" on a sync conflict, with what it replaced here, as one entry; undoing it sends that to AniList, as "Keep this app's" would have: on a title without a score here, AniList's scores stay there. Not listed: what a Pull or a check brings in, "Keep this app's", answered questions about criteria, and adding or deleting a title. |
| FR-291 | **The page.** "Recent changes", opened from Profile or the command palette (4.47), lists them newest first, 50 at a time: cover, title, what it changed ("Watching → Paused", "Episode 3 → 4"), when, and Undo. An entry with several titles says how many and opens to all of them, each with its own Undo. |
| FR-292 | **Undo and Redo.** Undo puts back everything the entry changed on the title, such as the finish date that came with Completed. The entry stays, marked Undone, with Redo. An undo isn't an entry of its own. A score put back keeps the date it was given, so it stays in that year's review, and a re-rate that was due after a rewatch (FR-150) is due again. |
| FR-293 | **Never over something newer.** A title is only undone while everything the entry changed is still as the entry left it. The same holds for what would be lost along with it, such as dates typed for a rewatch when the change that counted it is undone. Otherwise it's left alone and the page says why: a later change has to be undone first (also when it set the same value again), an earlier one has to be redone first, it's something else now (changed on AniList, for one), or a question about whose scores to keep, yours or AniList's, is open. Undoing a bulk edit does the titles it can and says how many it left. |
| FR-294 | **AniList.** An undo is an edit made now: it's on the saved push queue (FR-26) before the answer comes, goes to AniList in the background, and is checked for a change made there first (FR-58). A Pull or a check meanwhile leaves the titles still waiting alone, so it can't bring the undone values back. |
| FR-295 | **Taking back a first score.** The title is unrated again and its score history is empty, but for scores from before "Use AniList's" took them away (FR-23). It isn't offered when the history has scores from AniList. AniList gets score 0, and 0 in the categories this app fills in, so the next Pull doesn't bring the scores back. |
| FR-296 | **After a bulk edit.** The line that follows a bulk edit (FR-256) has Undo for it, and then follows the undo the same way. The line is on Recent changes too. |
| FR-297 | **Backups and accounts.** The log is part of the library, so restoring a backup brings back the log it had. An entry belongs to the AniList account the library was in step with when it was made, which is the last one signed in if nobody was. Under another account it's neither listed nor undone or redone, so one person's old values never reach another's list; signing in to its own account again brings it back, except on titles the other account changed since. The score history's Undo and Restore (FR-99) keep to the account's own scores in the same way. Scores from before version 13 count as the account's the library last synced with. |

## 4.54 Library Cleanup

Backlog idea 69. One page per media type for what your library is missing: scores, progress and dates. It reads only the library and saves through the same endpoints as a title's own page. "Check scores" (FR-380 to FR-383) is the exception: it has an endpoint (`POST /sync/scores`) and a table (`score_check`, schema version 19) of its own.

| **ID** | **Requirement** |
| --- | --- |
| FR-298 | **Where.** "Clean up your anime" (or manga) in that tab's Rank menu (FR-207), Home's "Rate and rank" and the command palette (4.47), with how many titles are missing what. It isn't there when nothing is. The page has three tabs, Scores, Progress and Dates, each with its count, and opens on the first that has something. "Check scores" comes before them while there are any (FR-380). |
| FR-299 | **Nothing by itself.** The page never fills in or suggests a value, and no button fills in more than one title ("Use AniList's for all", FR-381, picks between two scores that are already there). A title changes only by what you type or press in its row, saved and sent to AniList like the same edit on its own page (FR-24, FR-326). |
| FR-300 | **Scores.** The titles "Rate N unrated" walks through (FR-68). "Rate all N" starts that same queue, which leads back here, and Rate on a row rates one title. Titles with only an overall from AniList count as scored; Rate all (FR-191) puts those first. |
| FR-301 | **Progress.** Completed titles counted short of their total, or at 0 when AniList has no total, and paused or dropped titles at 0. Each has a number to type; a completed one also has "Watched all 12" ("Read all 40"). A title you're watching at 0 isn't listed: it may not have begun. The status never changes from here. |
| FR-302 | **Dates.** A start date for everything but Planning, and a finish date for what you finished, rewatches included. A date AniList has only in part, such as a year, isn't missing. Titles with one of the two come first; those with neither are under "No dates", which says that this is normal for titles finished before you kept track or added as already completed (FR-332). The fields and their messages are the title page's, a month or year alone included (FR-184). |
| FR-303 | **Leave out.** Progress has "Leave out" on each title, and Dates has "I don't remember"; "No dates" has it for all of them at once. Those titles are no longer listed or counted, and nothing about them changes, here or on AniList; "Show the N left out" (on Dates, "Show the N you don't remember") brings them back, one or all. Kept on this computer, per AniList account, and not part of a library backup. |
| FR-304 | **Rows stay put.** A row that has everything stays where it is with a check, so a typing mistake can still be put right, until the tab is opened again. |
| FR-305 | **Long lists.** 50 titles at a time, most recently updated first. A title opens its page, and Back finds the list scrolled as it was. |
| FR-380 | **Check scores.** Titles whose overall came in wrong: until FR-25 kept AniList's own overall, a Pull (or "Use AniList's") worked it out from the categories, so a 9 over categories of 4 came in as 4. Every Pull, and a check that reads the whole lists (4.60), finds them: nothing changed on either side since they last synced, the same criteria on both, an overall here that is exactly their mean, and another one on AniList, where the score here was last set by AniList and not by you. A difference of 0.1 is rounding. A title with a push waiting or refused, or an open conflict, is looked at again once that's over. |
| FR-381 | **Picking.** Each row has both scores as buttons, "This app 4.0" and "AniList 9.0", and "Use AniList's for all N" answers every one in that media type. AniList's goes here next to the criteria, dated as the old one was, so it's neither a new rating nor a rise in Year in Review. This app's stays and is sent to AniList. If AniList has another score by then than the one shown, the title is left alone and the page says so. Saving a new rating, or the same one again, settles it too, as does changing the score on AniList. |
| FR-382 | **Until it's picked,** AniList keeps its own: any other edit of the title sends AniList's overall along, not the one in question, and a Pull that brings in another change leaves the score here as it is. |
| FR-383 | **Undo.** On the row, and in Recent changes (4.53), where one press of "for all" is one change. It goes back to before the answer: the score here, AniList's there, and the title on the list. |

## 4.55 Smart Lists

Lists that fill themselves (backlog idea 63): a name and rules, such as "unrated, under 13 episodes", and the list always shows the titles in your library that match. Lists filled by hand (idea 17) are not part of this. They stay in the app: nothing about them goes to AniList.

| **ID** | **Requirement** |
| --- | --- |
| FR-306 | **Where.** "Smart lists" in the header of the Anime and Manga tabs (4.37). Anime and manga each have their own lists, never mixed. The page shows each list with its rules in words, its first covers and how many titles match; Back leads to where it was opened from. |
| FR-307 | **Rules.** Status, format (any of those picked), genres and tags (all those it must have, none it must not), your score (any, unrated, or rated, from and to), episodes or chapters of the whole title, year, and AniList's average. All the rules set must hold, and both ends of a range count. A title whose value isn't known, such as an airing show's episodes, doesn't match a range on it. "Unrated" includes Planning unless a status is picked. |
| FR-308 | **Editor.** The count and the matching titles (first 30) follow each change. Saving needs at least one rule, and no range that starts higher than it ends. The name is optional, up to 60 characters; without one the rules in words are the name. A half-made list is still there after a look at another tab, until the app closes or another list is opened. |
| FR-309 | **Always current.** Only the rules are stored. The titles are worked out from the library whenever the page is drawn, so a rating, +1, status change, Pull or check (4.60) moves titles in and out at once. |
| FR-310 | **A list.** Rows as on the tab, with status and +1, in the list's own order: title, your score, AniList average, shortest or newest first. "Rate N unrated" goes through its unrated titles, except Planning ones, and leads back to the list. |
| FR-311 | **Ideas.** Five ready-made sets of rules for each media type, "Unrated, under 13 episodes" first (for manga, under 50 chapters). Picking one opens it in the editor. One already saved isn't offered. |
| FR-312 | **Deleting.** Asks first, and removes only the list, never a title. |
| FR-313 | **Elsewhere.** Home has a "Your smart lists" section (FR-263) with each list and its count, up to 5 per media type, left out while there are none. The command palette (4.47) opens every list and makes a new one. Lists are part of backups (4.17). |

## 4.56 Watch Together

The titles on your Planning list that are on a friend's Planning list too (backlog idea 85), so there's something ready the next time you watch or read with someone. The math is in `src-tauri/src/together.rs`. It reads only your library and friends' stored lists (4.12): no list is fetched for it, and nothing it computes is stored or pushed. One new endpoint, no schema change.

| **ID** | **Requirement** |
| --- | --- |
| FR-314 | **Page.** "Watch together" is a page of the Social tab (FR-204), between Recommended and Group ranking, one media type at a time. It lists every title on your Planning list that at least one visible friend has on theirs. A title either of you has started, finished, paused or dropped isn't on it. Most friends first, then AniList's average score (unknown last), then the more popular title, then AniList id. |
| FR-315 | **Titles.** Covers with AniList's average, up to 3 friends' avatars, their names ("Aiko, Ben +1"), the format, and the number of episodes or chapters when known. The tooltip names every friend. The first 24 show, with "Show all (N)". A click opens the title; Back returns to the page with the same friends picked, without a title you've started meanwhile. |
| FR-316 | **Picking friends.** Each friend with something in common has a chip with how many titles that is, most first, then by name. Picking friends leaves only the titles all of them plan. The pick lasts until the app closes, and a picked friend with nothing in common in the other media type doesn't count there. A friend whose list turned private counts by the stored copy (FR-73); hidden friends don't. While friends' lists are still being fetched (FR-80), the page says how many and follows along. |
| FR-317 | **Beside Group ranking.** The section there that was called Watch together is now "New to all of you" (FR-135). That one suggests what nobody in a group has seen, planned or not, by how well it should suit the group; this page only lists what you both already chose. |

## 4.57 Friend Duel

You and a friend answer the same This or That questions and see where you agree (backlog idea 86). The app has no server and AniList doesn't share these answers, so a duel travels as a code inside a message: you copy it into any chat, and your friend pastes it into their app. Nothing is posted on AniList. Schema version 12.

| **ID** | **Requirement** |
| --- | --- |
| FR-318 | **Starting one.** From "Duels & recs" on the Social tab (FR-204) or a friend's comparison page. Up to 10 This or That pairs (FR-87) of one media type, among titles you've rated here and your friend has finished or scored, same genre first; pairs from earlier duels with them aren't asked again. The answers and keys are This or That's (FR-89, FR-95). Pairs you skip are left out. Then there's a message to copy, which stays available until the answers come. |
| FR-319 | **Answering one.** Your friend gets the same pairs in the same order, also for titles they don't have. Your picks are hidden until they've answered all of them, and their first answers stand. They see the result right away, and get a message to send back. |
| FR-320 | **The code.** `MAR-1-` and letters and digits only, so chat apps don't format it; a duel of 10 pairs takes under 140 characters. It holds the sender's AniList name, AniList ids and the picks. The whole message can be pasted. What's pasted is checked before use (length, checksum, every value), and text from it is shown as plain text. A cut or changed code, a code from a newer version of the app, and your own code each say so. The name in a code can't be proven: anyone could write any name. |
| FR-321 | **Comparing.** "You agreed on 3 of 5", then each pair with both picks. Picking the same side is agreeing, whatever the margin; a pair either of you skipped isn't counted. The same duel can go to several friends, each with a result of their own. A duel never changes a score, This or That's history or a badge. |

## 4.58 Recommend to a Friend

Send a title to a friend with a note (backlog idea 87), as a code like a friend duel's (FR-320).

| **ID** | **Requirement** |
| --- | --- |
| FR-322 | **Recommending.** "Recommend" on a title's page, or the command palette (4.47) with a title open. It works for titles outside your library too. |
| FR-323 | **The note.** Optional, up to 280 characters. It's inside the code; the message around it names only the title. Your private notes (4.44) are never used. |
| FR-324 | **Getting one.** Pasted in the same box as a duel, it's listed under "Recommended to you" with the title, who sent it and the note as plain text. The same title from the same friend again replaces the note. |
| FR-325 | **Your list stays yours.** Opening a recommendation adds nothing. "Add to Planning" does, and a title you already have shows its status instead. Remove takes the recommendation off the page only. |

## 4.59 Add Many Titles

For someone who arrives without an AniList history, or with a long list somewhere else: put many titles in at once instead of one at a time. An AniList account is still needed (FR-47); it can be a new, empty one.

| **ID** | **Requirement** |
| --- | --- |
| FR-328 | **The page.** "Add many at once", for anime or manga, opened from Search, an empty Home, an empty library tab or the command palette (4.47). Two tabs, "Tick titles" and "Paste a list", fill one selection. Anime and manga each keep their own until it's added or the app closes. |
| FR-329 | **Tick titles.** AniList's most popular titles as covers, 50 more with each "Show more", and a search in the same place, with the closest titles when nothing matches (FR-1). Ticks stay while you search or change tabs. Titles you already have say so and can't be ticked. |
| FR-330 | **Paste a list.** One title a line (or one line with commas), with or without numbers and bullets. Each name shows the title it was matched to. A certain match is ticked. One worth a look, such as a name two titles share, is listed first and left unticked, with other titles to swap in. A name that isn't found can be searched for by hand. |
| FR-331 | **Matching.** Names are looked for among the most popular titles first (up to 500, kept 24 hours), then the rest are searched one request each, through the shared limiter (FR-86). AniList finds nothing when one word is wrong or misses its apostrophe. The name is then compared with the popular titles, and if none is very near, each half of it is searched (two requests more at most). What's most like it is offered to check, never ticked, and those searches leave adult titles out. It can be unrelated when the name isn't a title, and a misspelled remake ("hunter x huntr") offers only one of the versions. For the certain ones, titles of the same name are looked for among what AniList relates to them, 50 in one request, so a remake (Hunter x Hunter, Fruits Basket, Berserk) is left for you to choose. If AniList doesn't answer that, the matches stay but aren't ticked, and the page says so. A lookup that fails can be tried again without starting over. |
| FR-332 | **Adding.** One status for the whole selection, Completed by default, and up to 500 titles at a time. All are added or none. Completed sets progress to the last episode or chapter; no start or finish date is made up, here or by AniList (FR-182). A title already in the library is left as it is. If another AniList account signs in while titles are being added, none are. |
| FR-333 | **AniList.** Titles are in the library right away and saved to AniList in the background through the saved queue, about 6 a minute, also after a restart. An entry AniList already has is never overwritten (FR-24). |
| FR-334 | **Rating.** After adding, "Rate them now" goes through the new titles one by one (not offered for Planning). |

## 4.60 Changes Made Elsewhere

An episode logged on AniList by something else, such as a browser extension, shows up in the app without a Pull. It works with any extension or app that updates AniList.

| **ID** | **Requirement** |
| --- | --- |
| FR-335 | **Checking.** While the app runs it asks AniList what changed every 5 minutes, and when you come back to its window or open the mini-player (at most every 30 seconds; a sooner return is checked when those are over). A check is one request for the 25 entries changed last, at normal priority (FR-86). Only those changed since the last Pull or check are applied, under FR-23's rules, and only their titles are redrawn, so a search, an open page or a half-done rating stays. In a half-done rating, criteria you haven't moved take a new AniList score. A title whose own edit is still on its way is left to that push, which compares both sides itself (FR-58); a Pull waits up to 3 seconds for a push that's running, then leaves the title to it too. What AniList answered before a save of yours went through is never applied to that title; the next look reads it afresh. A title with an open conflict waits for your answer. If all 25 are new, or no Pull has got through yet, both lists are read whole. A failed check is only logged. A check makes a "before Pull" backup only when there's none from the last 20 hours, so checks don't push out the older ones (FR-103), and it doesn't bring back what a restored backup undid; the next Pull does. |
| FR-336 | **Rate it.** When a Pull or a check finds a title newly Completed on AniList, a bar at the bottom offers "Rate it", "Re-rate" after a rewatch, or "Rate them" for several. It stays, also after a restart, until they're rated or it's hidden. Titles brought in by a first Pull don't count, nor does one at its last episode that AniList still has as Watching. |

## 4.61 Weekly Planner

What to watch in the next seven days, fitted to the time you have (backlog idea 71). Anime only: manga has no length to plan with. Its only AniList request is the one that checks a title you add (FR-344), and there is no schema change; `airing_unchecked` in GET /upcoming and POST /upcoming/airing/{anilist_id} are new.

| **ID** | **Requirement** |
| --- | --- |
| FR-340 | **Your week.** A page with today and the six days after it, each with its episodes, their length, and when one airs that day. It opens from Watch today on Home and from the command palette (4.47). Each weekday has its own time, from none to 8 hours (1 hour on weekdays and 2 on weekends until changed). |
| FR-341 | **What goes in.** Everything Watching or Rewatching, from the next episode on, and only episodes that are out or come out that week (FR-225's dates). The newest episode of a show you're up to date with comes first, on the day it airs or the next day with time for it. After that shows take turns, an episode at a time, whichever has waited longest first, also within a day. An episode longer than any day's time gets a day to itself. Without a known length it counts as what's usual for its format, shown as "about". |
| FR-342 | **What's out isn't always known.** A show that airs but has no next date is listed under "Not planned". One AniList hasn't been asked about yet, as when it can't be reached, is under "Not checked yet" and isn't planned until it answers; a failed check is tried again within minutes (FR-228). While nothing else is planned, the page and Home say that AniList is being asked, or hasn't answered. |
| FR-343 | **Keeping up.** +1 ticks off today's episode, here and on AniList, and nothing takes its place until tomorrow. A show finished today stays ticked. The next day, what was planned but not watched comes first, and what was watched goes to the back. |
| FR-344 | **Your say.** "Leave out" keeps a show out of the plan without changing its status, until "Put back". While a day has time left, up to 5 Planning titles that should have finished airing (counting an episode a week from the season's start) are offered, in the order you ranked them. Adding one asks AniList first: if it isn't all out, it says so and isn't added. An added one stays in Planning until its first +1, which moves it to Watching. |
| FR-345 | **Watch today.** A Home section with today's episodes (up to 5) and +1. With nothing today it names what's next, and with nothing all week it's left out, unless that's because no day has any time or AniList hasn't said what's out. |
| FR-346 | **Storage.** The times, what's left out or added, and where the day began are kept on this computer, for each account, by AniList id. The plan itself isn't stored. |

## 4.62 Time Left

How long an anime takes to finish, in watching time. Anime only: AniList has no reading times. UI only: no endpoint, schema change or extra AniList request. `timeLeft(it)` and `epMinutes(it)` in `frontend/index.html` do the counting, for anything else that needs it.

| **ID** | **Requirement** |
| --- | --- |
| FR-350 | **What it is.** The episodes from your progress to the end, times AniList's episode length. It follows every +1 at once, and a rewatch counts from its own start. Completed titles and ones at their last episode have none. |
| FR-351 | **Where it shows.** On a title's page as "Time left", or "Time to watch" when it isn't started, in your library or not (a movie's length is beside its format already). In each row of the Anime tab, on Home's Continue watching cards, and added up beside Watching, Rewatching, Paused and Planning for the titles listed there. |
| FR-352 | **Airing shows.** For one you're watching or rewatching, its page also says how much of it is out now that you haven't seen, or that you're caught up, and when the last episode airs: AniList's date when that is the next one, else "around" the day it would be with one episode a week. In rows and cards this is in the tooltip. The dates are the calendar's (FR-225); starting a show on its page looks them up at once. |
| FR-353 | **Not known.** Without an episode length it counts 24 minutes an episode (a movie 100, a TV short 5, a music video 4) and says "about". Without an episode count there's no time left; an airing show you're watching then says what is out now, and any other says nothing. A status's total leaves such titles out, and its tooltip says how many. |
| FR-354 | **Sorting.** "Time left" in the Anime tab's Sort puts the shortest first in every status, and titles without one last. Manga, which shares the choice of sort, stays by score meanwhile. |

## 4.63 Stalled Shows

The shows you started and dropped off, so you can go on with them or let them go. Anime only: for a manga still coming out, AniList doesn't say how many chapters there are to read. Unlike library cleanup (4.54) nothing is missing from these titles, and unlike a smart list (4.55) it goes by when you last watched and what has aired. The logic lives in `src-tauri/src/stalled.rs`.

| **ID** | **Requirement** |
| --- | --- |
| FR-360 | **What counts.** A Watching or Rewatching anime with an episode out that you haven't watched, whose progress and status haven't changed for 3 weeks. Paused and Dropped titles are never listed: you decided about those. Scoring a show or writing a note doesn't count as watching it. |
| FR-361 | **Waiting isn't stalling.** A show you're up to date with is never listed, however long the wait for its next episode. The 3 weeks start when the first episode you haven't seen came out, if that's later than your last one, so a last episode that came late gets its own 3 weeks. AniList gives the next episode's date and a finished show's last day; episodes before that are taken to be a week apart. When the next one is over a week off, the episodes before it are out, but not since when: the last of them counts as just out, and a show you left 6 weeks ago is listed either way. On a break without a date AniList doesn't say how many episodes are out, so such a show isn't listed. |
| FR-362 | **Where.** A "Stalled shows" section on Home (FR-263), up to 5, after Airing this week and left out when empty, and all of them in a Stalled tab on the season page (FR-224), also in the command palette (4.47). The ones you left last come first. Each row has how far you got, how many episodes are left (or out, for one still airing) and how long it's been, and opens the title. |
| FR-363 | **Deciding.** "Still watching" leaves the show out for 3 more weeks; it's only kept here and AniList isn't told. Pause and Drop change its status here and on AniList (FR-24), as a bulk edit of one title does. Each has Undo, and the show is then back on the list. |
| FR-364 | **When you last watched.** Kept per title from every change of progress or status, made here or on AniList (then with AniList's time). For a library from before this, it starts as the last change of any kind, so a title edited lately can take up to 3 weeks to show up. Undoing a change puts the earlier time back. Air dates are checked as in FR-228; no extra requests. |

## 4.66 On This Day

What you started and finished on today's date in past years, anime and manga alike. It only reads what's stored: no schema change and no AniList request. The logic lives in `src-tauri/src/past.rs`.

| **ID** | **Requirement** |
| --- | --- |
| FR-390 | **What counts.** The start and finish dates on a title's page (4.31) and those in its rewatch log, from years before this one. A title started and finished on the same day is one line, "Watched" or "Read". A finish date on a dropped title says "Dropped". Scores given on that day aren't listed, and Recent changes (4.53) can't add anything: it goes back 90 days. |
| FR-391 | **Dates without a day.** One known only to the month or the year belongs to no day and is never listed. In a year without a February 29, what happened on one is shown on the 28th, with its real date. |
| FR-392 | **On Home.** An "On this day" section (FR-263) after Daily duel, with up to 3 titles, how many years ago, and your score now. They come from as many different years as possible, so a day on which a whole list was filled in doesn't hide the rest; under them is how many more there are. On a day with nothing it's left out. It changes at midnight. |
| FR-393 | **The page.** "See all" and the command palette (4.47) open every title of that day by year, the latest first; within a year what you finished comes first, then by score. The arrows go to the nearest other days that have something, round the end of the year, and "Today" comes back. A day with nothing names the next that has something. |

## 4.67 Watch Order

A series in order, and which season, movie or special to watch next. For manga the same is called "Reading order". It builds on the franchise walk (FR-44, FR-69) and is a tab on the franchise page (4.24). AniList has no watch order, so it is worked out, and the page says so. Nothing is stored and there is no schema change. The logic lives in `src-tauri/src/watch_order.rs`.

| **ID** | **Requirement** |
| --- | --- |
| FR-395 | **The order.** Release date, as Rate Series has it (FR-44). The chain is numbered. A prequel goes before its sequel when their dates don't tell them apart: at most 31 days between them, or not known to the day (Gintama's The Semi-Final came out a week after The Final). Side stories sit among it, by date, as "Optional". Recaps (also ones in the chain that AniList calls a summary), spin-offs, other versions and the main series of a spin-off are listed apart, under "Around the series". Chain entries AniList links as alternatives name each other as "Another version of". Music videos are left out, and adult titles too unless they're yours or the page was opened from one. Each row has the format, the date as far as AniList knows it, and your status, "Not out yet" or "Cancelled". |
| FR-396 | **A film or OVA beside a series.** AniList links these only to their parent. When nothing in a title's own chain is a TV show, TV short, ONA, manga or novel, the order is its parent's, with this title in it. If the parent doesn't list it, it keeps its own. The Ranked tab stays as in FR-153. |
| FR-397 | **What's next.** At the top, from your list. Something in the chain you're watching comes first (the latest one). Otherwise it's the earliest chain entry that is out and isn't Completed or Rewatching ("Start with" when none is). If you finished a later one, it says so. An OVA, special or one-shot is offered in its place, but not before you've started and not once you're past it, unless the series has nothing else. A dropped entry is where you stopped, and is named as that; one you went on past is skipped. With only unreleased ones left it names the first and its date; with none, you're all caught up, with how many optional ones are left. Numbered ones that are out and that you dropped or went past are named as not finished, in both cases. It never says you've seen the whole series, only that nothing numbered is next. A paused one is named as paused, with how far you got. Cancelled entries are never next. |
| FR-398 | **Two versions of one part.** Seeing either version counts (Mugen Train as a film or a season), unless something that follows needs the other: an entry whose only prequels are ones you haven't seen. An unseen version of what's next is named beside it. Known limits, from how AniList links titles: Haruhi's 2006 season counts as having seen the 2009 one, which has new episodes, and a sequel linked only to another version isn't listed (Steins;Gate 0). |
| FR-399 | **Where.** "Watch order" beside Series on a title's page, in the library or not, when AniList links it to another title of its media type, and in the command palette (4.47). "Franchise" opens the same page on Ranked. A row opens its title, and Back returns, reloaded. "Add to Planning" adds the next one when it isn't in the library. If AniList couldn't be read for the whole series, the page shows what was reached with Retry (FR-156) and names no next. |

# 5. Data Model

SQLite, six tables. One row per title regardless of media type — this is the structural fix. Sync adds one small auth table; it does not touch the media/rating split. Friend Comparison (4.12) adds three tables of its own (`friend`, `friend_entry`, `friend_sync`) that nothing else reads; they are added with CREATE TABLE IF NOT EXISTS, so an existing library.db gains them on open with no change to its other tables.

A `friend` table from before FR-79 (one without `source`) is migrated on open, in one transaction, without changing any existing value: `fetched_at` is renamed to `added_at` (a schema-only change, no row is rewritten); `source` (default 'manual'), a new nullable `fetched_at`, `private_at` and `hidden` (default 0) are added; and the new `fetched_at` is filled from `added_at`. So every existing friend stays a manual friend with its stored list and its fetch time. A `friend` table without `retry_at` just gains that column (NULL). `friend_entry`, `media`, `rating` and `anilist_auth` are not touched by that migration.

FR-77 and FR-82 add four columns the same way (ALTER TABLE ADD COLUMN, no existing value changed): `media.popularity` and `friend_entry.popularity` (NULL until the next Pull or that friend's next list fetch, both of which already request it), `friend_entry.progress` (NULL until that friend's next fetch), and `rating.source` (below), whose existing rows are classified once by the rule given there.

## media

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | INTEGER PK | Local id |
| anilist_id | INTEGER UNIQUE | AniList's id — the only external id stored |
| media_type | TEXT | 'anime' \| 'manga', set once at import, NOT NULL |
| title / title_native / title_english | TEXT | Display + native + English title |
| cover_url | TEXT | Cached cover image URL |
| genres | TEXT (JSON) | List of genre strings |
| tags | TEXT (JSON) | List of tag strings (more granular than genres, e.g. "Kingdom Management") — stored the same way as genres |
| producers | TEXT (JSON) | List of producer/studio strings — stored the same way as genres |
| runtime_minutes | INTEGER | Average minutes per episode (anime only); NULL for manga |
| year / season / format | INTEGER / TEXT / TEXT | From AniList |
| episodes | INTEGER | Anime only; NULL for manga |
| chapters / volumes | INTEGER | Manga only; NULL for anime |
| synopsis | TEXT | |
| avg_score | REAL | AniList community average, normalized to /10; refreshed by each Pull (FR-23) |
| status | TEXT | watching\|completed\|paused\|dropped\|planning\|rewatching (reading/rereading for manga), NOT NULL, default 'planning' |
| progress | INTEGER | Current episode/chapter, default 0. Independent of episodes/chapters (the series totals). |
| repeat_count | INTEGER | Number of completed rewatches/rereads, default 0. Mirrors AniList's own repeat field; displayed on entries/detail when > 0, matching AniList's own display. |
| anilist_list_entry_id | INTEGER | NULL until first synced. AniList's own id for this title's entry on your list — required to push updates instead of creating duplicates. |
| last_synced_at | TEXT | ISO timestamp of this entry's last successful sync, on this machine's clock. Compared against local updated_at to tell whether the entry changed here since (FR-23, FR-58). |
| remote_synced_at | TEXT | AniList's updatedAt for the entry as of that sync, on AniList's clock. Compared against AniList's current updatedAt to tell whether it changed there since (FR-58); NULL until the next push or Pull, falling back to last_synced_at. |
| pending_conflict | INTEGER | 0/1, default 0. Set to 1 when an automatic push (FR-58) detects AniList changed independently and skips pushing; cleared by sync/resolve. |
| started_at / completed_at | TEXT | FR-181: when you started and finished the title, "YYYY-MM-DD" (or AniList's partial "YYYY-MM" / "YYYY"); NULL for none. Synced with AniList's startedAt/completedAt (FR-182) |
| notes | TEXT | FR-230: your note, plain text; empty for none. Synced with AniList's `notes` (FR-232) |
| notes_synced | TEXT | The note this app and AniList last agreed on; NULL until they've been compared (FR-232) |
| notes_conflict | TEXT | AniList's note while a note changed on both sides waits for the user; else NULL |
| active_at | TEXT | FR-364: when progress or status last changed, here or on AniList |
| kept_at | TEXT | FR-363: when you last pressed "Still watching"; NULL = never |
| dates_synced | INTEGER | 0/1, default 0. 1 once the dates have been compared with AniList's (FR-182); until then a NULL date means unknown, not none |
| popularity | INTEGER | AniList popularity (members with the title on their list), used only to break ties in FR-77. Written when a title is added (`POST /media`, from the same AniList lookup that sets `media_type`, never from the client) or imported by Pull, and refreshed by every Pull for titles already in the library; an AniList answer without it leaves the stored value. NULL for titles added before this column until their next Pull. |

*Deliberately NOT stored on media: relations, this title's cast, community recommendations, favourites, trending, and all-time rankings (popularity is the one exception, kept only as FR-77's tie-break; the detail view's Members count is still fetched live). These are volatile — they change independently of anything the user does — so storing them would just be another staleness surface. They're fetched live via GET /media/{id}/community (Section 7) each time a detail view opens, the same live-pass-through pattern already used for Characters/Staff (FR-38).*

## rating

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| media_id | INTEGER PK/FK | References media.id, one rating per title |
| story / characters / enjoyment | REAL | 1.0–10.0 (0.5 steps), always required |
| animation | REAL | 1.0–10.0 (0.5 steps); UI labels this "Art" when media_type='manga' |
| audio | REAL | 1.0–10.0 (0.5 steps) for anime; always 0.0 for manga, never NULL |
| overall | REAL | Computed server-side from the active criteria set |
| updated_at | TEXT | ISO timestamp |
| source | TEXT | 'app' (rated in this app's stepper) or 'anilist' (seeded by Pull from AniList's overall score, FR-23, which sets every criterion to that one value). NOT NULL, default 'app', CHECK. Rating a title in the app sets 'app'; a Pull that only updates overall leaves it as it was. Drives FR-82's "Rated on AniList only". |

*`rating.source` was added by migration. Existing rows were classified once, by rule: a rating whose active criteria are all equal (story = characters = animation = enjoyment, and = audio for anime) is 'anilist', because that is exactly how Pull seeds them; every other rating is 'app'. A NULL animation (the nullable-column defect) never counts as equal, so such a row is 'app'. Known miss: a title you rated in the app with every criterion the same is classified 'anilist' and shows "Rated on AniList only" with "Rate it now" until you rate it again.*

*A media row can exist with no rating row at all (Planning/early Watching, per FR-21) — rating is created only once the user actually scores a title.*

## anilist_auth

Single row (id=1). Holds the local OAuth session — never synced anywhere, never exposed outside this app. There is no client_secret: the implicit grant (FR-22) needs only the public client_id, which is built into the app.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| access_token | TEXT | AniList OAuth token, stored locally only |
| token_expires_at | TEXT | ISO timestamp — AniList tokens are valid ~1 year with no refresh token, so this is checked at launch, not per-request |
| anilist_user_id | INTEGER | The connected account's AniList id |
| anilist_username | TEXT | Displayed in the app so it's clear which account is connected |
| score_format | TEXT | Set to POINT_10_DECIMAL on the AniList account itself (FR-25/FR-28), so push needs no conversion; re-verified on every sync. |

## friend

One row per friend (FR-70, FR-79). A local record only; nothing here changes an AniList follow.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| anilist_user_id | INTEGER PK | AniList's user id. Usernames can change; ids don't. |
| name | TEXT | AniList username, NOT NULL, refreshed on every fetch and sync |
| avatar_url | TEXT | |
| added_at | TEXT | ISO timestamp the friend was added, NOT NULL. For friends from before FR-79, their last fetch time at the migration. |
| source | TEXT | 'anilist' (friend sync, FR-79) or 'manual' (added by username), NOT NULL, default 'manual', CHECK |
| fetched_at | TEXT | ISO timestamp of the last successful fetch of their lists (FR-71); NULL = not fetched yet |
| private_at | TEXT | When AniList last said their list is private (FR-73); NULL = not known to be private. Cleared by a successful fetch. |
| hidden | INTEGER | 1 = a friend from AniList you removed (FR-70): not listed, compared, fetched or shown on detail pages, only under Hidden. NOT NULL, default 0 |
| retry_at | TEXT | The queue leaves them alone until then after a fetch failed for a reason other than reaching AniList (FR-80); NULL = no wait. Cleared by a successful fetch. |

## friend_sync

Single row (id=1): the friends setting and the last friend sync (FR-79).

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | INTEGER PK | Always 1 |
| mutual_only | INTEGER | 0 = everyone you follow (default), 1 = only mutual follows. NOT NULL |
| synced_at | TEXT | ISO timestamp of the last successful friend sync; NULL = never |

## friend_entry

A friend's public list as of `friend.fetched_at` (FR-71). Replaced wholesale on each fetch; deleted with the friend (`ON DELETE CASCADE`).

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| friend_id | INTEGER | References friend.anilist_user_id, ON DELETE CASCADE, NOT NULL |
| anilist_id | INTEGER | The title's AniList id, the match key against media.anilist_id (FR-74). PK is (friend_id, anilist_id). |
| media_type | TEXT | 'anime' \| 'manga', from AniList's own MediaType, NOT NULL, same CHECK as media |
| status | TEXT | Their status in this app's FR-17 vocabulary (mapped like Pull), NOT NULL |
| score | REAL | 1.0–10.0 after FR-72 normalization; NULL when they haven't scored it |
| title / title_english / cover_url | TEXT | For display in the comparison, since most of their titles aren't in your library |
| genres | TEXT (JSON) | List of genre strings, for FR-78 |
| progress | INTEGER | Their episode/chapter progress, shown in FR-82; NULL for lists fetched before this column |
| popularity | INTEGER | The title's AniList popularity, FR-77's tie-break; NULL for lists fetched before this column |
| criteria | TEXT (JSON) | FR-174: their advanced scores under this app's criterion keys (`{"story": 8.5, "enjoyment": 9.0}`, only the ones they scored), 1.0–10.0; NULL when they gave none, don't use advanced scoring, or for lists fetched before this column (added by ALTER TABLE, schema version 5) |

## comparison

One row per answer in a This or That? round (FR-90). Created on open if missing (CREATE TABLE IF NOT EXISTS), so older databases need no migration.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | INTEGER PK | Autoincrement; answer order |
| media_type | TEXT | 'anime' \| 'manga', NOT NULL, same CHECK as media |
| criterion | TEXT | One of that media type's criteria (manga's Art is `animation`), NOT NULL |
| a_id / b_id | INTEGER | The two titles as asked; References media.id, ON DELETE CASCADE, NOT NULL |
| result | TEXT | 'a' \| 'b' (that one is better), 'tie' (about equal) or 'skip', NOT NULL, CHECK |
| margin | TEXT | FR-95: 'slightly' \| 'clearly' \| 'way' for an 'a' or 'b' result, NULL otherwise (and on answers from before margins, read as 'slightly'), CHECK. Added on open to an older table. |
| a_score / b_score | REAL | Both titles' scores on the criterion when the round ended, NOT NULL |
| created_at | TEXT | ISO timestamp; the cooldown (FR-88) reads it |

## rerate_kept

"Keep my scores" for a title (FR-150), at the rewatch count it was chosen for. Created on open if missing; schema version 6. A deleted title takes its row with it (ON DELETE CASCADE).

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| media_id | INTEGER PK | FK media(id) |
| repeat_count | INTEGER | The rewatch count it was kept at, NOT NULL; never lowered by a later keep |
| kept_at | TEXT | ISO timestamp, NOT NULL |

`media.push_rejected` (TEXT, NULL; added on open, schema version 6): AniList's reason for refusing the title's last push outright (FR-26), cleared by the next push that goes through.

## backlog_comparison

One row per answer in a Rank your backlog round (FR-145). Created on open if missing (CREATE TABLE IF NOT EXISTS); schema version 4.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | INTEGER PK | Autoincrement; answer order, which the Elo replay follows |
| media_type | TEXT | 'anime' \| 'manga', NOT NULL, same CHECK as media |
| a_id / b_id | INTEGER | The two titles as asked; References media.id, ON DELETE CASCADE (delete_media also deletes the rows), NOT NULL |
| result | TEXT | 'a' \| 'b' (you'd rather start that one), 'tie' (either is fine) or 'skip', NOT NULL, CHECK |
| created_at | TEXT | ISO timestamp; the 14-day cooldown (FR-144) reads it |

## rating_history

FR-96/FR-97. One snapshot per recorded change, oldest first by id. Created on open if missing, and every rating without history gets a baseline then, so older databases need no migration.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | INTEGER PK | Autoincrement; snapshot order |
| media_id | INTEGER | References media.id, ON DELETE CASCADE (delete_media also deletes the rows), NOT NULL |
| story / characters / animation / audio / enjoyment / overall | REAL | The whole rating at that moment, as in `rating` (animation may be NULL on legacy rows) |
| source | TEXT | The rating's source at that moment: 'app' \| 'anilist' |
| cause | TEXT | 'baseline' \| 'rating' \| 'duel' \| 'pull' \| 'conflict' \| 'undo' (FR-96) |
| repeat_count | INTEGER | media.repeat_count at that moment; an increase from the snapshot before means "after rewatch" |
| restored_from | INTEGER | For 'undo': the snapshot it went back to; NULL otherwise |
| changed_at | TEXT | ISO timestamp (UTC); a baseline carries the rating's own updated_at. Indexed for date windows |
| account | INTEGER | The AniList user the library was in step with (FR-297), NULL when none was known. Added on open if missing, schema version 13 |

## prediction

FR-130. One row per title, written once, never rewritten. Created on open if missing (CREATE TABLE IF NOT EXISTS); the schema version moved to 2 with it, so an existing library is backed up once first.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| media_id | INTEGER PK | References media.id, ON DELETE CASCADE (delete_media also deletes the row) |
| predicted | REAL | The guess, 1.0–10.0 |
| confidence | TEXT | 'low' \| 'medium' \| 'high' |
| basis | TEXT | The signals at that moment, as JSON (the same shape as GET /media/{id}/prediction's signals) |
| made_at | TEXT | ISO timestamp (UTC); the first rating_history snapshot at or after it is the score it is judged against |

## daily_duel

FR-177/FR-178. One row per day and media type. Created on open if missing; schema version 7.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| day | TEXT | Local calendar day, YYYY-MM-DD; PK with media_type |
| media_type | TEXT | 'anime' \| 'manga', CHECK |
| criterion / a_id / b_id | TEXT / INTEGER | The pair as shown. No foreign keys, so a deleted title never takes an answered day with it |
| result | TEXT | NULL until answered, then 'a' \| 'b' \| 'tie' \| 'skip' (the answer itself is also a `comparison` row) |
| answered_at | TEXT | ISO timestamp (UTC) |

## achievement

FR-180. One row per earned badge. Created on open if missing; schema version 7.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | TEXT PK | Badge id (`daily::BADGES`) |
| unlocked_at | TEXT | ISO timestamp (UTC) of the first time it was met |

## rewatch

FR-183. The rewatch log: one row per rewatch that has a date. Created on open if missing.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| media_id | INTEGER | References media.id, ON DELETE CASCADE (delete_media also deletes the rows), NOT NULL |
| number | INTEGER | 1 for the first rewatch, like repeat_count; PK with media_id |
| started_at / finished_at | TEXT | "YYYY-MM-DD"; NULL when not known |

## airing, sequel, sequel_link, sequel_check

FR-225 to FR-228. Created on open if missing; schema version 10. All keyed by AniList id, with no foreign keys, so deleting a title and adding it back doesn't make an old sequel news again. Times are Unix seconds.

| **Table** | **Fields** |
| --- | --- |
| airing | anilist_id (PK), status, episode and airing_at (the next episode; NULL without a date), checked_at, ended_on (the day a finished show ended, or less when only part is known; added in schema version 18) |
| sequel | anilist_id (PK), media_type, title, title_english, cover_url, format, status (AniList's), start_date ("YYYY-MM-DD", or less when only part is known), episode, airing_at, news ('announced', 'released' or NULL), dismissed |
| sequel_link | source_id (the rated title), sequel_id; PK both |
| sequel_check | source_id (PK), checked_at |

## friend_duel

FR-318 to FR-321. One row per duel and friend. Created on open if missing; schema version 12. Separate from `comparison`: these answers never reach a score.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | INTEGER PK | |
| duel_id | TEXT | 12 hex digits, the same in both apps; UNIQUE with mine and friend_name |
| mine | INTEGER | 1 when you started it |
| friend_name | TEXT | The AniList name, case ignored; not a reference to `friend`, as a code can come from anyone |
| media_type | TEXT | 'anime' \| 'manga', CHECK |
| questions | TEXT (JSON) | The pairs, with what it takes to show titles you don't have |
| my_picks / their_picks | TEXT (JSON) | In the order of `questions`; NULL until known |
| created_at / answered_at | TEXT | ISO timestamps (UTC); answered_at is NULL until both sides are in |

## recommendation

FR-324. Recommendations you received. Created on open if missing; schema version 12.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | INTEGER PK | |
| friend_name / anilist_id | TEXT / INTEGER | UNIQUE together; the name ignores case |
| media_type | TEXT | 'anime' \| 'manga', CHECK |
| title | TEXT (JSON) | What it takes to show the title without AniList |
| note | TEXT | Up to 280 characters, '' without one |
| received_at | TEXT | ISO timestamp (UTC) |

## edit, edit_title and rating_cleared

FR-290 to FR-295. Created on open if missing; schema version 13. Entries older than 90 days are dropped.

| **Table** | **Columns** |
| --- | --- |
| edit | id (PK, in the order they were made), account (the AniList user it was made under, NULL when none was known), action ('status', 'progress', 'repeat', 'dates', 'notes', 'rewatch', 'rating', 'duel', 'reorder', 'restore', 'conflict', 'score_check'), created_at |
| edit_title | edit_id, media_id (both ON DELETE CASCADE), before and after (JSON, only the fields the edit changed), undone, active_before (the title's `active_at` before it, FR-364; added in schema version 18) |
| rating_cleared | media_id (PK), cleared_at: scores taken back here that AniList may still have; gone once it has let go of them or the title is rated again |

## score_check

FR-380 to FR-383. media_id (PK, ON DELETE CASCADE), here (the overall in this app, the mean of its criteria), anilist (AniList's own). Created on open if missing; schema version 19. A row goes with any new rating, with the answer, and with another AniList account.

## smart_list

FR-306 to FR-313. Created on open if missing; schema version 14.

| **Field** | **Type** | **Notes** |
| --- | --- | --- |
| id | INTEGER PK | Lists show in this order |
| media_type | TEXT | 'anime' \| 'manga', CHECK; never changes |
| name | TEXT | Up to 60 characters; '' shows the rules in words |
| rules | TEXT (JSON) | `Rules` (section 7, GET /smart-lists). The matching titles are never stored |

## Schema version

`PRAGMA user_version` records the schema (`db::SCHEMA_VERSION`, currently 19: version 2 added `prediction`, 3 `push_queue`, 4 `backlog_comparison`, 5 `friend_entry.criteria`, 6 `media.push_rejected` and `rerate_kept`, 7 `daily_duel` and `achievement`, 8 the dates and rewatch log: `media.started_at`, `completed_at`, `dates_synced` and `rewatch`, 10 the sequel radar and airing calendar's tables, 11 the notes: `media.notes`, `notes_synced`, `notes_conflict`, and `sync_account`, 12 `friend_duel` and `recommendation`, 13 `edit`, `edit_title`, `rating_cleared` and `rating_history.account`, 14 `smart_list`, 15 `criteria_conflict.overall`, 18 `media.active_at` and `kept_at`, `airing.ended_on` and `edit_title.active_before`, 19 `score_check`). Every migration must bump it. Opening an existing library whose version is lower takes a `migration` backup (FR-102) before any migration runs; libraries from before versioning read 0, so they are backed up once on the first launch of a build with backups. A fresh library is created at the current version with no backup.

# 6. Technical Architecture

| **Layer** | **Choice** | **Notes** |
| --- | --- | --- |
| Backend | Rust (axum router, `src-tauri/src/api.rs`) | All routes; `src-tauri/src/anilist.rs` is the only caller of the AniList API |
| Database | SQLite (rusqlite, `src-tauri/src/db.rs`) | Single local file (`library.db`) in the OS app-data folder, or `MYANIMERANK_DB`; zero-config |
| Metadata source | AniList GraphQL only | `graphql.anilist.co` — search + by-id lookups |
| Frontend | Single-file vanilla HTML/JS (`frontend/index.html`) | Same page in the desktop window and in a browser under `--serve` |
| Desktop shell | Tauri 2 | Frameless native window with a custom titlebar (WebView2 / WebKit / WebKitGTK), plus a tray icon and mini-player (4.35) |
| Hosting | In-process, no server | The page reaches the router through one Tauri command, so no port is open; `cargo run -- --serve <port>` binds it to localhost for browser development |
| Auth | AniList OAuth, Implicit Grant | Fixed dedicated local port for the callback only (`src-tauri/src/oauth.rs`); built-in public client_id, no client_secret — per FR-22 |

# 7. API Contract (for frontend integration)

This is the contract the separately-built frontend integrates against. Every response shape below is final for v2 — design the frontend's data layer to these shapes directly.

## GET /search?q=&type=anime|manga

```
Response: { "results": [ {
  anilist_id, media_type, title, title_native, title_english, cover_url,
  genres: [string], tags: [string], producers: [string], year, season, format,
  episodes, chapters, volumes, runtime_minutes, synopsis, avg_score
} ], "q": string }
```

GET /search/near?q=&type= answers the same way with up to 6 titles most like a search that found nothing, the nearest first, adult ones left out. It takes up to three AniList requests, and one more a day for the most popular titles.

## POST /media

```
Body: MediaImport (search result shape + status: one of the FR-17 values, default 'planning')
Response: { "id": number }   // local media.id
```

## PUT /media/{id}/status

```
Body: { "status": string }  // one of the FR-17 values for that media_type
Response: { "status": string, "started_at": string|null, "completed_at": string|null }  // FR-181
```

## PUT /library/status

```
Body: { "ids": [number], "status": string }  // bulk edit (4.48). 422, and nothing changes, unless the status is valid for every title
Response: { "changed": [ { "id": number, "status": string, "progress": number, "updated_at": string, "started_at": string|null, "completed_at": string|null } ], "edit": number|null }  // edit: for its Undo (4.53)
// Titles that are gone or have the status already are left out. Rewatching and Rereading set progress to 0. The changed ones are queued and pushed in the background.
```

## PUT /media/{id}/progress

```
Body: { "progress": number }
Response: { "progress": number, "started_at": string|null, "completed_at": string|null }  // FR-181
```

## PUT /media/{id}/repeat

```
Body: { "repeat_count": number }
Response: { "repeat_count": number }
// FR-51; round-trips with Pull/Push same as status and progress.
```

## PUT /media/{id}/dates

```
Body: { "started_at": string|null, "completed_at": string|null }  // "YYYY-MM-DD" (or "YYYY-MM" / "YYYY"); null or "" for none
Response: { "started_at", "completed_at", "changed": bool }
// FR-181/FR-182. 422 for a bad date or a start after the finish. A change pushes like a status change.
```

## PUT /media/{id}/notes

```
Body: { "notes": string, "expected": string }  // expected: the note the page showed when writing began
Response: { "notes": string, "changed": bool }
// FR-230/FR-232. 409 when the note is no longer `expected`; 422 over 6,000 characters. A change pushes like a status change.
```

## GET /media/{id}/rewatches and PUT /media/{id}/rewatches

```
GET response: { items: [ { number, started_at, finished_at, in_progress, overall_before, overall_after } ] }  // newest first
PUT body: { "number": number, "started_at": string|null, "finished_at": string|null }
PUT response: the saved item
// FR-183/FR-184. overall_before: the newest score-history overall before that rewatch; overall_after: the newest
// re-rate at its count. 404 for a rewatch that isn't listed. Local only: nothing is pushed.
```

## PUT /media/{id}/rating

```
Body: { story, characters, animation, audio, enjoyment }  // all 5 always sent, 0.5 steps
Response: { "overall": number, "media_type": "anime"|"manga" }
// Backend computes overall from media_type. Manga must send audio: 0.0 (422 otherwise, FR-6); anime audio follows the 1.0–10.0 / 0.5-step rule.
// Creates the rating row if one doesn't exist yet (see FR-21).
```

## GET /media/{id}

```
Response: { ...media fields (including tags, producers, title_english, runtime_minutes), status, progress, rating: {...} | null }
```

## GET /media/by-anilist/{anilist_id}

```
Same shape as GET /media/{id}, but keyed by anilist_id for titles reached via Discover that aren't imported yet (FR-52) — no local id exists for them.
Response: { in_library: false, ...AniList fields } | { in_library: true, ...media fields, id, status, progress, rating }.
```

## GET /media/{id}/community

```
Response: { relations: [ { anilist_id, type, title, title_english, cover_url, format, year, month, day, media_type } ], characters: [ { name, role } ], recommended: [ { anilist_id, title, cover_url, thumbs } ], popularity, favourites, trending, rank_rated, rank_popular }
// Live-fetched from AniList on every detail view open; never persisted (FR-49). Rate Series's button (FR-44) shows from these relations: a PREQUEL or SEQUEL whose media_type matches the title's.
```

## GET /media/{id}/series

```
Response: { entries: [ { anilist_id, media_id: number|null, media_type, title, title_english, cover_url, format, airing_status: string|null, is_adult, start_date: { year, month, day }, in_library, score: number|null } ], side_anilist_ids: [number], partial: boolean, error: string|null }
// The title's franchise (FR-44, FR-69), the same from every entry in it. Walked live over PREQUEL and SEQUEL edges in both directions, following every candidate, same media_type only; never persisted (FR-49). entries are sorted by start date (FR-44). side_anilist_ids are the same-media_type titles one PARENT, SIDE_STORY, ALTERNATIVE, SPIN_OFF or SUMMARY edge from any entry, in the library or not.
// A failed AniList request still answers 200: partial: true, error says why, and entries are what was reached before it. The server keeps nothing between calls, so asking again walks the whole series again. 404 if {id} isn't a library title.
```

## GET /media/{id}/franchise

```
Response: { media_type, anilist_id, entries: [ entry & { part: "main"|"side", rank: number|null } ], adaptations: [ entry ], faceoffs: [ { anime_anilist_id, manga_anilist_id, criteria: [ { criterion, anime, manga, diff } ]|null, anime_shared: number|null, manga_shared: number|null, winner: "anime"|"manga"|"draw"|null } ], watch_order: { next: { kind: "start"|"next"|"continue"|"waiting"|"dropped"|"done", anilist_id: number|null, later_seen: boolean, left: [number] }|null, entries: [ entry & { role: "main"|"optional"|"recap"|"spin_off"|"other_version"|"main_series", versions: [number] } ] }, partial: boolean, error: string|null }
// entry = { anilist_id, media_id: number|null, media_type, title, title_english, cover_url, format, airing_status: string|null, is_adult, start_date: { year, month, day }, in_library, status: string|null, rating: { story, characters, animation, audio, enjoyment, overall, source }|null }
// Ideas 16 and 10 (FR-153 to FR-160). The same live walk as /series (FR-49), never persisted; partial and error as there. entries: the chain and its side entries, same media_type, ranked by overall (ties in release order, chain before side), then the unrated ones. adaptations: the other media type's titles one ADAPTATION or SOURCE edge from a chain entry, in release order. faceoffs: one per such edge, anime first; criteria are Story, Characters, Enjoyment, and null unless both have app-rated criteria. winner is "draw" under a 0.25 gap in the shared average. 404 if {id} isn't a library title.
// watch_order (FR-395 to FR-398): entries in release order; versions are the other chain entries AniList links as alternatives. next is null when partial; its left is the numbered entries you dropped or went past, filled for waiting and done. For a film or OVA beside a series it is that series' (a second walk, only then), and partial covers both walks.
```

## GET /media/by-anilist/{anilist_id}/franchise?media_type=

```
Response: as GET /media/{id}/franchise, for a title that may not be in the library (FR-399). 400 if media_type isn't anime or manga.
```

## DELETE /media/{id}

```
Response: { "deleted": true } | 502 if remote delete fails (local row untouched)
// FR-59: pushes to AniList first if anilist_list_entry_id exists; local delete only happens on that success. Never-synced entries (no anilist_list_entry_id) skip straight to local delete.
```

## GET /library?media_type=&status=&sort=

```
Response: { "results": [ { ...media fields, status, progress, rating: {...} | null } ], "count": number }
// status=all (or omitted) returns everything; otherwise one of the FR-17 values.
```

## GET /auth/anilist/login

```
Opens AniList's OAuth authorize page in the system browser; redirects locally on approval.
```

## GET /auth/anilist/callback?code=

```
Exchanges the code for a token, fetches viewer id/username/scoreFormat, stores in anilist_auth.
Response: { "connected": true, "username": string }
```

## GET /auth/status

```
Response: { "connected": boolean, "username": string | null, "token_expires_at": string | null }
```

## POST /auth/logout

```
Response: { "connected": false }   // clears anilist_auth only; library data untouched
```

## POST /sync/pull

```
Fetches the connected account's full AniList anime + manga lists.
Response: { "imported": number, "updated": number, "finished": number[], "conflicts": [ { media_id, title, local: {status,progress,updated_at}, remote: {status,progress,updatedAt} } ] }
// finished = media ids that weren't Completed here and now are (FR-336).
// conflicts = entries where BOTH sides changed since last_synced_at (FR-23); frontend prompts per-entry, then calls POST /sync/resolve for each choice.
// Afterwards runs a friend sync (FR-79); its failure is logged and doesn't change this response.
```

## POST /sync/check

```
Brings in what changed on AniList since the last Pull or check (FR-335), usually for one request.
204 when nothing changed here, else:
Response: { "changed": number[], "finished": number[], "conflicts": [...], "criteria_conflicts": [...] }
// changed, finished = media ids. The conflicts are the new ones, in sync/pull's shape; criteria_conflicts lists all of them.
```

## POST /sync/resolve/{media_id}

```
Body: { "winner": "local"|"remote" }
Response: { "status": string, "progress": number }
// Applies the user's per-entry conflict choice from FR-23 and updates last_synced_at.
// "remote": AniList's entry as it is, empty fields included, logged as an edit (action 'conflict') that /edits/{id}/undo takes back.
```

## GET /sync/pending-conflicts

```
Response: { "conflicts": [ { media_id, title, local: {status,progress,updated_at,started_at,completed_at,notes,score}, remote: {status,progress,updatedAt,started_at,completed_at,notes,score} } ] }
// Same shape as sync/pull's conflicts array (FR-58) — entries where an automatic push was skipped due to detected divergence. POST /sync/resolve/{media_id} resolves these identically to Pull-surfaced conflicts.
```

## POST /sync/scores

```
Body: { "titles": [ { id, anilist } ], "winner": "local" | "anilist" }
Response: { "changed": number[], "pushed": number[], "edit": number | null }
// FR-381. anilist is AniList's overall as it was shown: a title where it's another one by now, or that isn't asked about, is left out of changed. edit is the answer's entry in the undo history. A title's score_check ({ here, anilist } or null) is part of GET /library and GET /media/{id}.
```

## POST /sync/push/{media_id}

```
Pushes current status/progress/overall for one entry to AniList.
Response: { "synced_at": string }
// Called automatically per FR-24/FR-25/FR-28; exposed here for manual retry after a failure.
```

## GET /sync/unsent

```
Response: { "waiting": [number], "refused": [ { "id": number, "reason": string } ], "conflicts": [number], "sign_in_refused": boolean }
// Every title AniList doesn't have as it is here, by media id, each listed once (4.48). sign_in_refused: AniList didn't accept the sign-in at the last push. Reads only the library, never AniList.
```

## GET /rankings?media_type=&genre=&year=&sort=&q=

```
Response: { "results": [ { ...media fields, rating: {...} } ], "count": number }
// q filters results by title match; applied client-side or server-side, same effect either way.
```

## GET /media/{id}/anchors?criterion=story&scope=genre|all&value=

```
Response: { "anchors": [ { id, title, title_english, cover_url, score, cross_genre?: true } ], fallback?: number }
// Always same media_type as {id}, sorted desc by criterion. scope=genre (default) filters to shared genre; scope=all removes the genre filter entirely, driven by the pill switch in FR-8.
// Optional &value= (1.0 to 10.0, else 400): with scope=genre, the FR-139 cross-genre fallback tops up a thin genre with marked other-genre titles near value (FR-140); fallback is how many were added.
```

## GET /media/{id}/prediction and GET /media/by-anilist/{anilist_id}/prediction

```
Response: {
  prediction: { predicted, confidence: "low"|"medium"|"high", your_average,
                signals: [ { kind: "similar"|"community"|"friends"|"baseline", estimate, share,
                             // similar: count, titles: [ { media_id, anilist_id, title, title_english, cover_url, overall, similarity } ] (top 3)
                             // community: community, offset, calibrated_on
                             // friends: friends: [ { anilist_user_id, name, avatar_url, score, taste_match, adjusted } ]
                           } ] } | null,
  reason: "too_few_rated" | null,
  kept: { predicted, confidence, signals, made_at, outcome: { first_score, current_score, diff } | null } | null,
  min_rated: 5, media_type
}
// FR-127 to FR-131. prediction is null once the title is scored. The by-anilist form serves titles outside the library
// by looking them up on AniList (404 when AniList has no such id); kept is always null for those.
```

## GET /insights

```
Response: {
  by_genre: [ { genre, media_type, avg_overall, count } ],
  top_criterion: { anime: { criterion, avg_score } | null, manga: { criterion, avg_score } | null },
  community_divergence: { avg_divergence, most_above: [ { media_id, title, your_score, avg_score, delta } ], most_below: [ ... ], by_type: { anime: { avg_divergence, most_above, most_below }, manga: { ... } } },
  distribution: { anime: [ { bucket, count } ], manga: [ { bucket, count } ] },
  duel_consistency: { anime: { agreed, total }, manga: { agreed, total } },
  calibration_health: { anime: { score: number | null, label: string | null, reason: "not_enough_data" | null,
                                  agreement: { agreed, total, share: number | null, min_picks },
                                  drift: { rated, rescored, moved, avg_change: number | null, stability: number | null, min_rescored,
                                           biggest: [ { media_id, title, title_english, cover_url, first, current, delta } ] } }, manga: { ... } },
  taste_profile: { anime: { count, top: string | null, criteria: [ { criterion, correlation: number | null, avg_score } ] }, manga: { ... } },
  taste_detail: { anime: { baseline: number | null, count, likes: [ { label, kind: "genre"|"tag", count, avg_overall, delta } ], dislikes: [ ... ],
                           mix: { genres: [ a, b ], count, avg_overall, apart: [ only_a, only_b ] } | null, range: { low, high } | null, crowd: number | null,
                           formats: [ { label, avg_overall, count, delta } ], lengths: [ { label, avg_overall, count, delta, from, to: number | null } ] }, manga: { ... } },
  studio_affinity: { baseline: number | null, count, rows: [ { studio, avg_overall, count, delta } ] },
  tag_insights: { anime: { baseline, count, rows: [ { tag, avg_overall, count, delta } ] }, manga: { ... } },
  drop_analysis: { anime: { dropped, finished, drop_rate: number | null, median_progress: number | null, median_percent: number | null,
                            buckets: [ { label, count } ], genres: [ { genre, dropped, finished, drop_rate } ] }, manga: { ... } },
  prediction_accuracy: { count, mean_error, within_half, within_one, bias, titles: [ { media_id, anilist_id, media_type, title, title_english, cover_url, predicted, actual, diff } ], by_type: { anime: { the same fields }, manga: { ... } } },
  bias_trends: { anime: { by_decade: [ { decade, avg_overall, count } ], release_slope_per_decade: number | null, release_count,
                          by_quarter: [ { period: "2026 Q3", avg_overall, count } ], time_slope_per_year: number | null, time_count }, manga: { ... } }
}
// prediction_accuracy is FR-131 (titles: the 10 biggest misses; the numbers are null when count is 0).
// taste_detail is FR-270 and FR-271.
// taste_profile through bias_trends are FR-116 to FR-120. top is null under 5 real ratings; rows are sorted by delta, highest first.
// calibration_health is FR-137/FR-138: score 0 to 100 blends agreement (5+ picks) and stability (3+ re-scored titles).
// duel_consistency is FR-94: answered This or That? picks (skips excluded) that agreed with the scores at the time.
// FR-60 through FR-63. Computed from local rating data (community_divergence uses the avg_score stored by the last Pull, no live AniList call needed).
```

## GET /discover?section=&media_type=

```
section: trending | current_season | upcoming_season | top_ranked | top_ranked_movies | popular
Response: { "results": [ { ...media fields, local_status: string | null } ], "count": number }
// local_status is set only if the title is already in the local library (FR-33). Cached server-side 10 minutes per section+media_type (FR-50); fetched at normal priority (FR-86).
```

## GET /feed?type=&page=

```
type: your | following | global
Response: { "activities": [ { username, verb, title, anilist_id, progress_range, occurred_at } ], "has_more": boolean }
// Pass-through to AniList's Activity API, cached server-side 60s per type+page (FR-50); nothing here is persisted beyond that cache (FR-36). Fetched at normal priority (FR-86).
```

## GET /characters/search?q=

```
Response: { "results": [ { anilist_id, name, image_url } ] }
```

## GET /characters/{anilist_id}

```
Response: { anilist_id, name, image_url, bio, favorites_count, voice_actors: [ { name, language, image_url } ], appearances: [ { anilist_id, title, cover_url } ] }
// Live-fetched, never persisted (FR-38).
```

## GET /staff/{anilist_id}

```
Response: { anilist_id, name, image_url, bio, favorites_count, characters_voiced: [...], works: [...] }
```

## POST /favorites/toggle

```
Body: { "type": "anime"|"manga"|"character"|"staff"|"studio", "anilist_id": number }
Response: { "favorited": boolean }
// Calls AniList's own favorite toggle on the connected account. Requires FR-22; no local state (FR-39).
```

## GET /favorites

```
Response: { "anime": [...], "manga": [...], "characters": [...], "staff": [...], "studios": [...] }
// Live from AniList's viewer favourites; powers Profile's favorite shelves (FR-40) and heart-icon state. Only non-empty arrays are surfaced on Profile per FR-40.
```

## GET /profile/stats

```
Response: { "total_anime": number, "total_manga": number, "days_watched": number, "chapters_read": number, "followers": number, "following": number, "avatar_url": string | null, "banner_url": string | null }
// No connected flag needed — this endpoint is only ever reachable while logged in, per FR-47.
```

## GET /studios/search?q=

```
Response: { "results": [ { anilist_id, name } ] }
// Live AniList lookup, nothing persisted (FR-65).
```

## GET /studios/{anilist_id}

```
Response: { anilist_id, name, is_animation_studio: boolean, favorites_count, works: [ { anilist_id, title, title_english, cover_url, year } ] }
// Live-fetched, never persisted (FR-65).
```

## GET /users/search?q=

```
Response: { "results": [ { anilist_id, name, avatar_url } ] }
// Live AniList lookup, nothing persisted (FR-66).
```

## GET /users/{anilist_id}

```
Response: { anilist_id, name, avatar_url, banner_url, about, site_url, created_at, anime_count, anime_mean_score, anime_episodes_watched, manga_count, manga_mean_score, manga_chapters_read, favorites: { anime, manga, characters, staff, studios } }
// Public profile data only, read-only, never persisted (FR-66/FR-67). favorites uses the same shape as GET /favorites.
```

## GET /friends

```
Response: { "friends": [ Friend ], "hidden": [ { anilist_user_id, name, avatar_url } ], "synced_at": string | null, "mutual_only": boolean }
Friend = { anilist_user_id, name, avatar_url, source: "anilist" | "manual",
           list_status: "pending" | "fetching" | "fetched" | "private", fetched_at: string | null,
           anime_count, manga_count }
// FR-70/FR-79. Local only, no AniList call. Hidden friends are only in `hidden`, by name. Counts are entries on their stored list, any status.
// list_status: "fetching" while a fetch of theirs runs, else "private" when private_at is set (FR-73), else "fetched" when fetched_at is set, else "pending".
```

## POST /friends

```
Body: { "username": string }
Response: Friend
// FR-70/FR-71: looks the user up on AniList, fetches both lists without the token, stores them as a manual friend. Adding someone who's already a friend (from AniList, hidden, or manual) makes them a visible manual friend and refreshes them.
// 400 if it's your own account; 404 "No AniList user named X"; 403 "X's list is private on AniList" (FR-73); 502 if AniList can't be reached. A new friend is stored on none of these failures.
```

## POST /friends/sync

```
Response: same as GET /friends
// FR-79: reads your following list, then adds, updates and removes friends from AniList. Fetches no lists. Without the token, except that mutual_only reads your own following list with it (isFollower), falling back to your followers list without it.
// 502 if AniList can't be reached part-way; nothing changes.
```

## PUT /friends/settings

```
Body: { "mutual_only": boolean }
Response: { "mutual_only": boolean }
// FR-79. Local only; the frontend runs POST /friends/sync right after, so the list follows the new setting.
```

## POST /friends/{anilist_user_id}/unhide

```
Response: same as GET /friends, plus "unhidden": boolean
// FR-70: un-hides, then runs a friend sync: unhidden is true if they're back (you still follow them), false if the sync removed the record. 404 if they aren't hidden. If AniList can't be reached, they stay unhidden (true).
```

## POST /friends/{anilist_user_id}/refresh

```
Response: Friend
// FR-71: refetches both lists and replaces the stored ones, even for a friend marked private. 404 if not a friend (or hidden), or 404 "No AniList user named X" if AniList no longer has them (say, the account was deleted); on that 404, 403 or 502 the previously stored list is kept (FR-73), and a 403 marks them private.
```

## DELETE /friends/{anilist_user_id}

```
Response: { "deleted": true, "hidden": boolean }   // 404 if not a friend (or already hidden)
// FR-70. Local only, nothing changes on AniList. A manual friend is removed with (ON DELETE CASCADE) their stored entries; a friend from AniList is hidden (hidden: true), and their stored entries are deleted.
```

## GET /friends/{anilist_user_id}/compare?media_type=anime|manga

```
Response: {
  friend: Friend, media_type,
  overlap: number, taste_match: number | null, skew: number | null, rarely_disagree: boolean,
  disagreements: [ Shared ], agreements: [ Shared ], shared: [ Shared ],
  they_completed: [ { anilist_id, media_type, title, title_english, cover_url, their_score, your_status: string | null } ],
  you_completed: [ { anilist_id, media_id, media_type, title, title_english, cover_url, your_score, their_status: string | null } ],
  genres: [ { genre, your_avg: number | null, your_count, their_avg: number | null, their_count } ],
  criteria: CriteriaComparison
}
Shared = { anilist_id, media_id, media_type, title, title_english, cover_url, your_score, their_score, delta,
           rated_in_app: boolean, your_criteria: Criteria | null, their_criteria: Partial<Criteria> | null, their_status: string, their_progress: number | null }
Criteria = { story, characters, animation, audio, enjoyment }   // anime; manga has no audio, and animation is Art
// delta = your_score − their_score. FR-82: your_criteria is null when rated_in_app is false (rating.source = 'anilist').
// FR-174/FR-176: their_criteria holds only the categories they scored on AniList; null when none.
CriteriaComparison = { friend_scores_criteria: boolean, closest: key | null, furthest: key | null,
             rows: [ { key, shared, your_avg, their_avg, skew, match: number | null,
                       biggest: { anilist_id, media_id, title, title_english, cover_url, yours, theirs, delta } | null } ] }
// FR-175, one row per criterion of the media type in the stepper's order. Averages and skew (yours − theirs) are null when shared is 0; match needs 5.
// rarely_disagree (FR-75): overlap > 0 and every shared title's gap is at most 0.5.
// disagreements: the 5 largest gaps whatever their size; agreements: up to 5 of the rest, smallest gap first.
// they_completed / you_completed: every qualifying title, ordered by that score, then popularity, then anilist_id (FR-77); the frontend shows the first 10.
// FR-72–FR-78, computed from the stored lists. FR-81: first fetches the friend's lists (two requests) if they've never been fetched or are older than 24 hours, unless the friend is marked private; if that fetch fails, the stored copy is used.
// 404 if not a friend (or hidden); 403 "X's list is private on AniList" for a private friend with no stored list; when the FR-81 fetch fails and nothing is stored, its error: 404 "No AniList user named X" if AniList no longer has them, 502 if AniList can't be reached. taste_match is null when overlap < 5; skew is null when overlap is 0.
// shared is ordered by your_score descending; the frontend re-sorts it (FR-76). genres is ordered by your_count + their_count descending.
```

## GET /friends/group?ids=42,43&media_type=anime|manga

```
Response: {
  media_type, min_raters: number,
  members: [ { anilist_user_id: number | null, name, avatar_url, is_you: boolean, fetched_at, rated: number } ],   // you first ("You", id null), then friends in the order of ids
  ranking: [ Row & { scores: [ number | null ], raters, mean, spread, consensus } ],   // scores in members order
  divisive: [ same as ranking ],
  harmony: { score: number | null, pairs: [ { a, b, shared, match: number | null } ], closest: Pair | null, furthest: Pair | null },
  watch_together: [ Row & { fit, base, lean, supporters: number, planned_by: [ name ] } ]
}
Row = { anilist_id, media_id: number | null, media_type, title, title_english, cover_url }
Pair = { a, b, match }
// PRD 4.20 (FR-132 to FR-136). ids: 1 to 8 friend ids, comma-separated; repeats count once. 400 outside 1 to 8 or for a bad media_type, 422 for a non-integer id, 404 if one isn't a (visible) friend.
// FR-81 per friend, all fetches at once: 403 "X's list is private on AniList" for a private friend with nothing stored, or that fetch's error.
// media_id is set when the title is in your library. Everything is rounded to one decimal; sorting uses the unrounded values.
```

## GET /taste-map?media_type=anime|manga

```
Response: {
  count, min_titles: 8, unplaced, baseline: number | null,   // unplaced: titles with neither genres nor tags
  width: 1000, height, dot,                                  // the space the positions are in, and a dot's diameter
  groups: [ { id, name, count, rated, avg_overall: number | null, delta: number | null,
              shared: [ { label, share } ],                  // up to 6, what sets the group apart first
              x, y, radius, titles: [ { media_id, x, y } ] } ]
}
// FR-273 to FR-275. groups is empty under min_titles, largest group first; a group's titles start at its middle.
// Each group's name has 60 above its circle, at least 190 wide. 422 for another media_type.
```

## GET /season?season=FALL&year=2026

```
Response: {
  season: "WINTER" | "SPRING" | "SUMMER" | "FALL", year, current: boolean, week: number | null, weeks: 13,
  columns: [ { week, from, to } ],   // the weeks so far; a finished season has all 13, then { week: null, from: null, to: null } for now
  ranking: [ Show + { score, points: [ { rank, score } | null ] } ],   // best first as of the last column; one point per column, null while unscored
  unrated: [ Show ], seasons: [ { season, year } ]   // newest first, the current one always included
}
Show = { media_id, anilist_id, title, title_english, cover_url, format, status, progress, episodes }
// PRD 4.34 (FR-196 to FR-198). Without parameters, the current season. 422 for one parameter without the other, an unknown season, a bad year or a season that hasn't started.
```

## GET /on-this-day?day=12-17

```
Response: { today: "2026-12-17", day: "12-17", prev, next: "MM-DD" | null,   // the nearest other days with something
  items: [ { media_id, date: "2023-12-17", started, finished: boolean, rewatch: int } ] }   // rewatch: 0 for the first time through
// PRD 4.66. Without `day`, today on this computer. Stored data only. 422 when `day` isn't a day.
```

## GET /upcoming

```
Response: {
  airing: [ { media_id, anilist_id, title, title_english, cover_url, status, progress, episodes, next_episode, airing_at } ],   // airing_at: Unix seconds; both null without a date
  sequels: [ { anilist_id, media_type, title, title_english, cover_url, format, airing_status, start_date, next_episode, airing_at,
               news: "announced" | "released" | null, hidden, in_planning, source: { title, title_english, score } } ],
  airing_unchecked: [anilist_id],   // being watched, but AniList wasn't asked about them yet
  stalled: [ { media_id, anilist_id, title, title_english, cover_url, status, progress, episodes, left, finished: boolean, active_at } ],  // PRD 4.63; active_at in Unix seconds
  airing_due, sequels_due: boolean
}
// PRD 4.43. Stored data only. Every route below answers with the same body.
```

## POST /upcoming/airing, POST /upcoming/sequels

```
// FR-228: asks AniList for what's due, if anything. Sequels does one request (50 titles) a call; call again while sequels_due. 502 when AniList can't be reached.
```

## POST /upcoming/airing/{anilist_id}

```
{"airing_status": "FINISHED"}   // AniList's status, null if it doesn't have the title
// FR-344: asks AniList about one title, whatever its status in the library, and stores the answer. 502 when AniList can't be reached.
```

## POST /upcoming/seen

```
Request: { anilist_ids: [int] }   // clears those sequels' news
```

## PUT /upcoming/stalled/{media_id}

```
Request: { kept: boolean }   // FR-363: "Still watching", or its Undo. 404 unless it's an anime you're watching. Never calls AniList.
```

## PUT /upcoming/sequels/{anilist_id}

```
Request: { hidden: boolean }   // 404 when it isn't a stored sequel
```

## GET /wrap?year=2026&group=42,43

```
Response: { year, total, cards: [ "numbers"|"top"|"genres"|"hottake"|"months"|"manga"|"group"|"personality"|"share" ],
  numbers: { titles, anime, episodes, hours, days, manga, chapters, avg_overall },
  top: { media_type, no1: Entry & { criteria: [ { criterion, score } ], best_criterion }, rest: [ Entry ], year_avg },
  genres: { most: Genre, loved: Genre & { above_avg }, same, rows: [ Genre ], loved_listed, year_avg } | null,
  hottake: { take: Entry & { lowest_criterion, highest_criterion }, other_way: Entry | null } | null,
  months: { by_month: [12], busiest: { month, name, count, share }, season: { name, count }, monthly_avg,
            favorite_criterion, quietest: { months: [ name ], count } | null } | null,
  manga: { count, chapters, no1, next: [ Entry ], avg_overall, anime_avg, favorite_criterion, anime_favorite_criterion, top_genre: Genre } | null,
  group: { members, names, no1: GroupRow | null, split: GroupRow | null, split_in_year, role: { kind: "critic"|"softie"|"middle", gap, lowest, highest } | null,
           harmony, shared_in_year, shared_all_time, watch_together: Row | null } | null,
  personality: { media_type, criterion, name, blurb, criteria: [ { criterion, correlation, avg_score } ], riser } | null,
  share: { personality, media_type, no1, rest, hottake, riser, top_genre, titles, hours, avg_overall } }
Entry = Year in Review's title entry { media_id, anilist_id, media_type, title, title_english, cover_url, your_score, avg_score, delta }
Genre = { genre, count, avg_overall }; GroupRow and Row as GET /friends/group
// PRD 4.32 (FR-186 to FR-189). year defaults to this year (422 if not an integer or out of range). group: the Group Consensus
// group's friend ids (up to 8 used; ids that aren't visible friends are dropped; 422 for a non-integer). cards lists only the cards
// that show, in order; a card left out is null. Nothing rated that year: { year, total: 0, cards: [] }. Stored data only.
```

## GET /wrap/cover?url=https://s4.anilist.co/...

```
Response: { data_url: "data:image/...;base64,..." }
// FR-190. 400 unless the URL is https on anilist.co or a subdomain, with no port or credentials; 422 without url.
// The response must be an image/* of at most 5 MB, else the fetch's error passes through.
```

## GET /friends/taste?media_type=anime|manga&recs=true

```
Response: {
  media_type, min_overlap: 5, your_rated: number, your_average: number | null,
  leaderboard: [ Friend & { rank } ],          // closest taste first
  below_threshold: [ Friend ],                 // fetched, under 5 shared rated titles: taste_match null
  not_fetched: number,                         // visible friends whose list was never fetched
  recs: null |                                 // null without recs=true
        [ { anilist_id, media_id: number | null, media_type, title, title_english, cover_url, fit, planned: boolean,
            recommenders: [ { anilist_user_id, name, avatar_url, score, usual, taste_match: number | null } ] } ]
}
Friend = { anilist_user_id, name, avatar_url, fetched_at, overlap, taste_match: number | null, skew: number | null, rated }
// PRD 4.26 (FR-161 to FR-163). Stored lists only: never fetches a friend's list. With recs=true it reads the picks' relations from AniList (no token, up to 3 requests, cached for a day). Hidden friends never count.
// 400 for a bad media_type, 422 without one. media_id is set when the title is on your Planning list. recommenders: highest weight first.
```

## GET /friends/together?media_type=anime|manga

```
Response: {
  media_type, planned: number,                 // titles on your Planning list
  not_fetched: number,                         // visible friends whose list was never fetched, private ones aside
  friends: [ { anilist_user_id, name, avatar_url, fetched_at, shared: number } ],   // only those with a title in common, most first
  titles: [ { anilist_id, media_id, media_type, title, title_english, cover_url, format, episodes, chapters,
              avg_score: number | null, friends: [ anilist_user_id ] } ]            // in the order of friends above
}
// PRD 4.56 (FR-314 to FR-316). Stored lists only: never calls AniList. 400 for a bad media_type, 422 without one.
```

## GET /friends/{anilist_user_id}/duel-round?media_type=anime|manga

```
Response: { friend: { name, anilist_user_id, avatar_url }, media_type, shared: number, pairs: [ { criterion, a: Title, b: Title } ] }
// PRD 4.57 (FR-318). Up to 10 pairs; `shared` is how many titles they could come from. Fetches the friend's list first when it's missing or stale, as FR-81.
// 404 for an unknown friend, 400 for a bad media_type, 422 without one.
```

## GET /friend-codes

```
Response: { duels: [ Duel ], recommendations: [ Title & { id, friend_name, friend, media_type, note, received_at } ] }   // newest first
Duel = { id, state: "to_answer" | "waiting" | "done", mine: boolean, friend: { name, anilist_user_id: number | null, avatar_url }, media_type,
         pairs: [ { criterion, a: Title, b: Title, mine: Pick | null, theirs: Pick | null, same: boolean | null } ],
         agreed: number, total: number, created_at, answered_at, message: string | null }
// PRD 4.57, 4.58. Never calls AniList. `theirs` is null while state is "to_answer" (FR-319). `message` is what to send: your duel while waiting, your answers to a friend's.
```

## POST /friend-codes/open

```
Request:  { "text": string }   // the whole message, up to 20,000 bytes
Response: { kind: "duel" | "answers", duel: Duel } | { kind: "recommendation", recommendation }
// FR-320, FR-324. Titles you don't have are read from AniList. Changes no score and no title. Opening the same code twice keeps one row.
// 422: no code, a damaged one, one from a newer version, or answers that don't fit. 409: your own code. 404: the duel or a title is gone.
```

## POST /friend-duels, POST /friend-duels/{id}/answers and DELETE /friend-duels/{id}

```
POST /friend-duels               { friend_id, media_type, answers: [ { a, b, criterion, result: "a"|"b"|"tie"|"skip", margin? } ] }   // a, b: AniList ids; 1 to 25
POST /friend-duels/{id}/answers  { answers: [ { result, margin? } ] }                                                               // one per pair, in order
Response: Duel; DELETE: { "deleted": true }
// FR-318, FR-319. 422 for bad answers or when every pair was skipped, 409 when already answered or your own duel, 404 for an unknown one.
```

## POST /recommendations and DELETE /recommendations/{id}

```
POST:   { "anilist_id": number, "note"?: string }  ->  { "message": string }   // only makes the message: stores and posts nothing
DELETE: { "deleted": true }
// FR-322 to FR-325. 422 for a note over 280 characters, 404 for an unknown title or recommendation.
```

## GET /catalog/popular, POST /catalog/match and POST /library/add

```
GET  /catalog/popular?media_type=&page=   ->  { results: [ Title ], has_more: boolean }            // most popular first, 50 a page, page 1 to 100, cached 24 h
POST /catalog/match  { media_type, names: [string], search: boolean }
     ->  { results: [ { name, match: Title | null, sure: boolean, unchecked: boolean, others: [ Title ] } ] }          // in the order asked
     // search false: up to 500 names, among the most popular titles only. search true: one name, searched on AniList.
     // unchecked: it would be sure, but AniList didn't say whether another title has its name.
POST /library/add    { media_type, ids: [anilist_id], status }
     ->  { added: [ full media rows ], missing: [anilist_id] }                                     // missing: AniList doesn't have them
// PRD 4.59. 422 for more than 500, an unknown status, or rewatching/rereading. 502 when AniList can't be reached, 409 when another account signed in meanwhile: nothing was added.
```

## GET /edits, GET /edits/{id} and POST /edits/{id}/undo or /redo

```
GET  /edits?before=     ->  { edits: [ Edit ], has_more: boolean }     // newest first, 50 a page, older than the edit `before`
GET  /edits/{id}        ->  Edit                                       // with all its titles; 404 when it's gone
POST /edits/{id}/undo   { media_ids?: [number] }                       // only these of its titles, or all
     ->  { changed: [id], pushed: [id], skipped: [ { media_id, why } ], edit: Edit }          // /redo is the same
Edit:  { id, action, created_at, count, undone, can_undo, can_redo,    // numbers of titles
         titles: [ { media_id, anilist_id, media_type, title, title_english, cover_url, before, after, undone, blocked } ] }   // the first 3 in the list
// PRD 4.53. blocked and why: "later" | "earlier" | "changed" | "asked" (FR-293), blocked null when it can be undone (or redone).
```

## GET /media/by-anilist/{anilist_id}/friend-scores

```
Response: { "scores": [ { anilist_user_id, name, avatar_url, status, score } ] }
// FR-78: friends who have scored this title, highest score first, from the stored lists only (so friends whose lists aren't fetched yet, and hidden friends, never appear). Works for titles not in the library too.
## GET /pick/options

```
Response: { "genres": [string], "tags": [ { name, category, is_spoiler, is_adult } ] }
// FR-84. AniList's genre and tag lists, fetched together and cached in memory for 24 hours (its own cache, separate from FR-50's).
```

## POST /pick

```
Body: {
  media_type: "anime" | "manga",   // optional, default "anime"; "manga" is Pick a manga (FR-171)
  source: "planning" | "not_planning",
  roll: number,                    // the client's Math.random(), 0 <= roll < 1
  exclude: [anilist_id],           // titles already shown for this source + filters (FR-84)
  size: { lo, hi, shown },         // optional: the previous response's size for this source + filters
  backlog_top: boolean,            // optional, source "planning" only (else 422): the 10 best-ranked Planning anime (FR-147)
  filters: {                       // every field optional
    genres_in, genres_not_in, tags_in, tags_not_in: [string],
    popularity_min, popularity_max: number,      // AniList members, inclusive
    score_min: number,                           // 1.0-10.0, inclusive
    formats: ["TV"|"TV_SHORT"|"MOVIE"|"OVA"|"ONA"|"SPECIAL"],   // manga: ["MANGA"|"NOVEL"|"ONE_SHOT"]
    year_min, year_max: number, season: "WINTER"|"SPRING"|"SUMMER"|"FALL",
    episodes_min, episodes_max: number,          // inclusive; anime only
    chapters_min, chapters_max: number,          // inclusive; manga only (FR-171, FR-173)
    runtime_max: number,                         // anime only: whole-title minutes, episodes x length (FR-173)
    statuses: ["FINISHED"|"RELEASING"|"NOT_YET_RELEASED"],
    include_adult: boolean,                      // default false
    include_unwatched_sequels: boolean           // default false: skip the FR-85 prequel check
  }
}
Response: {
  "result": { ...search result fields, popularity, airing_status, start_year,
              tags_ranked: [ { name, rank, is_spoiler, is_adult } ] } | null,
  "next_up_for": { anilist_id, title, title_english } | null,   // FR-85: result is this sequel's next-up
  "blocked": boolean,      // no result, and the matches tried were sequels you're not caught up on
  "requests": number       // AniList requests this pick sent, 429 retries included: at most 4 (FR-84)
  "wait_ms": number,       // how long until the next pick could start (0 = now): the shared limiter's answer (FR-86)
  "pool": number,          // matches left, at most 5000; a lower bound unless pool_exact
  "pool_exact": boolean,
  "exhausted": boolean,    // result is null only because of `exclude`: clear it and start over
  "size": { lo, hi, shown } | null   // more than 50 matches: the pool holds lo to hi titles
}
// FR-84, and manga with media_type "manga" (FR-171). 422 on invalid input. An On Planning pick with no Planning titles left makes no AniList call.
// 429 { "detail": string, "wait_ms": number } (with a Retry-After header, in seconds) when the shared limiter (FR-86)
// couldn't send this pick's 4 requests now: nothing was sent; try again after wait_ms.
// AniList's pageInfo.total isn't a count, so a pool bigger than one page is measured with probe requests;
// sending `size` back on the next reroll (same source and filters) skips that, making a reroll one AniList request.
```

## GET /duel/round?media_type=anime|manga&scope=genre|all&size=

```
Response: { "media_type": string, "scope": string, "eligible": number,
  "pairs": [ { "criterion": string,
    "a": { id, title, title_english, cover_url, year, format, genres },
    "b": { ...same } } ] }
// FR-87/FR-88. No scores: the duel is blind. eligible = titles rated in the app of this media type.
// 400 on a bad media_type or scope; 422 when size isn't 1-30 (default 10). Never calls AniList.
```

## POST /duel/answers

```
Body: { "media_type": "anime"|"manga",
  "answers": [ { a_id, b_id, criterion, result: "a"|"b"|"tie"|"skip",
    margin?: "slightly"|"clearly"|"way" } ] }   // 1-30 answers; margin (FR-95) only with "a"/"b", default "slightly"
Response: { "agreed": number, "total": number,
  "suggestions": [ { media_id, criterion, from, to, overall_from, overall_to,
    title: { ...as in a round },
    reasons: [ { other_id, other_score, your_pick: "this"|"other"|"equal",
      margin: "slightly"|"clearly"|"way"|null, other: { ...title } } ] } ] }
// FR-90/FR-91. Stores every answer, then returns the suggested moves; writes no score.
// overall_to assumes every suggestion for that title is accepted.
// 422 on an unknown result, margin or criterion (manga has no audio), a margin with "tie"/"skip", a title compared with itself,
// or a title not rated in the app / not of this media_type; nothing is stored then.
```

## POST /duel/apply

```
Body: { "changes": [ { media_id, criterion, from, to } ] }    // to: 1.0-10.0 in 0.5 steps
Response: { "applied": [ { media_id, rating: { ...as in GET /media/{id} }, pushed: boolean } ],
  "skipped": [ { media_id, reason } ] }
// FR-92/FR-93. Per title, all or nothing: skipped (with a reason) when the title is gone, its rating came from AniList,
// any change's `from` no longer matches (compared in tenths), a `to` is off the 0.5 grid, or the rating wouldn't validate.
// One skipped title never fails the others. pushed = the overall changed or the title's criteria are on AniList, so a background push was queued.
```

## GET /daily?media_type=anime|manga

```
Response: { media_type, day: "YYYY-MM-DD", eligible, pair: { criterion, a: {...}, b: {...} } | null,
  answered: boolean, result: "a"|"b"|"tie"|"skip"|null, streak: { current, best, today_done } }
// FR-177. Picks and stores today's pair on first call (titles as in /duel/round, no scores). pair is null when none is left.
```

## POST /daily/answer

```
Body: { media_type, result: "a"|"b"|"tie"|"skip", margin?: "slightly"|"clearly"|"way" }
Response: { suggestions: [...as in POST /duel/answers], agreed, total, streak: {...}, unlocked: [ badge ] }
// FR-177/FR-178. 409 when today's pair wasn't loaded yet or is already answered; 422 as in /duel/answers.
// Apply suggestions with POST /duel/apply.
```

## GET /achievements

```
Response: { badges: [ { id, name, description, target, progress, unlocked, unlocked_at } ], unlocked, total,
  new: [ id ], streak: { current, best, today_done } }
// FR-179/FR-180. Records newly met badges (listed in new).
```

## GET /guess/round?media_type=anime|manga&source=library|catalog&roll=&exclude=1,2

```
Response: { media_type, source, eligible, live: boolean, titles: [ { anilist_id, title, title_english, cover_url, year, format,
  genres, episodes, chapters, avg_score, your_score } ] }
// FR-193/FR-194. Up to 10 titles. roll (0 <= x < 1, required) makes every random choice; exclude is up to 200 AniList ids to avoid.
// live is false when AniList couldn't be reached and avg_score is the stored average. A catalog round that can't reach AniList is an error.
```

## POST /reorder/suggest

```
Body: { "media_type": "anime"|"manga", "sort": "overall"|criterion (default "overall"),
  "order": [ media_id, ... ],     // every rated title in the list, top first, after the drop (2 to 5000, no repeats)
  "moved_id": media_id }
Response: { "sort": "overall"|criterion, "suggestions": [ { media_id, role: "moved"|"raised"|"lowered",
    changes: [ { criterion, from, to } ], value_from, value_to, overall_from, overall_to,
    above: { id, title, ... } | null, above_value, below: { ... } | null, below_value, title: { ... } } ] }
// FR-122/FR-123. Writes nothing. suggestions is [] when the title already sits there.
// 422: unknown sort for the media type (manga has no audio), an id that isn't a rated title of that type, moved_id not in order,
// the moved title rated only on AniList, or no plan fits on 1.0-10.0 without moving an AniList-only rating (detail says which).
```

## GET /backlog?media_type=anime|manga

```
Response: { "media_type": string, "planning": number,
  "ranked": [ { rank, title: { id, title, title_english, cover_url, year, format, genres }, elo, wins, losses, ties } ],
  "unranked": [ { id, title, title_english, cover_url, year, format, genres } ] }
// FR-146. ranked is best first; unranked in the order the titles were added. 400 on a bad media_type.
```

## DELETE /backlog?media_type=anime|manga

```
Response: GET /backlog's, plus "cleared": number (answers deleted). FR-148.
```

## GET /backlog/round?media_type=anime|manga&size=

```
Response: { "media_type": string, "planning": number, "pairs": [ { a: {...title}, b: {...title} } ] }
// FR-143/FR-144. size 1-30 (default 10), else 422. Empty pairs when fewer than 2 titles or every pair is resting.
```

## POST /backlog/answers

```
Body: { media_type, answers: [ { a_id, b_id, result: "a"|"b"|"tie"|"skip" } ] }   // 1 to 30 answers
Response: GET /backlog's, each ranked row also carrying "was": its rank before this round, or null
// FR-145. 422 when a title isn't on that media type's Planning list, a title faces itself, or a result is unknown;
// nothing is stored then.
```

## POST /reorder/apply

```
Same body, checks and response as POST /duel/apply; each applied title is recorded in score history as `reorder` (FR-124).
```

## GET /media/{id}/rating/history

```
Response: { "history": [ { id, story, characters, animation, audio, enjoyment, overall, source, cause, repeat_count,
    restored_from, changed_at, first: boolean, changes: [ { criterion, from, to } ], after_rewatch: boolean } ] }
// FR-98. Newest first. changes: what moved since the snapshot before, in criteria order with "overall" last
// (manga never lists audio); empty for the first snapshot. 404 when the title isn't in the library; [] when never rated.
```

## POST /media/{id}/rating/undo

```
Response: { "rating": { ...as in GET /media/{id} }, "changed": boolean }
// FR-99. Back to the snapshot before the newest one; pushes when changed. 409 when there is nothing before it.
```

## POST /media/{id}/rating/restore

```
Body: { "history_id": number }
Response: { "rating": { ... }, "changed": boolean }
// FR-99. changed=false (nothing written) when the rating already has those values. 409 when the snapshot isn't this title's.
```

## GET /history/changes?from=&to=&media_type=anime|manga

```
Response: { "changes": [ { media_id, title, title_english, media_type, cover_url,
    before: number|null, after: number, delta: number|null, changes: number, first_changed_at, last_changed_at } ] }
// FR-100. Window is [from, to), compared as UTC ISO text, so bare dates work (from=2026-01-01&to=2027-01-01).
// Baseline snapshots never count as changes. before/delta are null for a title first rated inside the window.
// 422 without from or to; 400 on another media_type.

## GET /rerate

```
Response: { "items": [ { id, repeat_count, rated_repeat_count } ] }
// FR-149/FR-152: rated titles whose rewatch count (repeat_count) is above the count stored with their newest
// score history snapshot (rated_repeat_count), not counting titles being rewatched or reread right now.
// Most recently updated first. A title whose "Keep my scores" is saved at its current count (or higher) is left out.
```

## POST /rerate/{id}/keep

```
Request: {} or { "repeat_count": number }   // optional; defaults to the title's current count. 422 if negative.
Response: { "id": number, "kept_repeat_count": number }
// FR-150: saves "Keep my scores" with the library. 404 when there is no such title.
```

## GET /smart-lists

```
Response: { lists: [ { id, media_type, name, rules: Rules } ] }
Rules = { statuses: string[], rated: boolean | null, score_min, score_max, length_min, length_max, formats: string[],
          genres: string[], not_genres: string[], tags: string[], not_tags: string[], year_min, year_max,
          average_min, average_max, sort: "" | "title" | "score" | "average" | "length" | "year" }   // numbers or null
// PRD 4.55. The page works out the titles. None of these endpoints calls AniList or touches a title.
```

## POST /smart-lists, PUT /smart-lists/{id}

```
Request:  { media_type, name?, rules }   // a rule left out is not set
Response: the list
// 422: no rule set, a long name, an unknown status or sort, a range that starts higher than it ends, or a score range on unrated titles. 404: no such list of that media type.
```

## DELETE /smart-lists/{id}

```
Response: { "deleted": true }   // 404 when it's gone already
```

## GET /backups

```
Response: { "folder": string | null,      // null for an in-memory library (tests): no backups
            "keep_per_kind": 10,
            "backups": [ { "name": string, "kind": "manual"|"daily"|"pull"|"update"|"migration"|"restore",
                           "created_at": ISO, "bytes": number, "titles": number|null, "rated": number|null } ] }  // newest first
// FR-104. titles/rated are null when a file can't be read.
```

## POST /backups

```
Response: same as GET /backups, after a new "manual" backup.   // 409 for an in-memory library
```

## POST /backups/{name}/restore

```
Response: same as GET /backups (now including the "restore" backup of the replaced library).
// FR-105. 404 for any name that isn't one of the folder's backups; 500 (library unchanged) for a file that isn't a readable library.
```

## GET /export/rankings?format=csv|json&media_type=anime|manga

```
Response: the file itself (Content-Type text/csv; charset=utf-8 or application/json, Content-Disposition attachment
          with the FR-165 file name). format defaults to csv; media_type left out (or "all") exports both.
// FR-164/FR-165. 400 for any other format or media_type.
```

## GET /logs?level=info|warn|error&limit=

```
Response: { "entries": [ { "at": ISO (UTC, ms), "level": "ERROR"|"WARN"|"INFO", "target": string, "message": string } ],  // oldest first
            "capacity": 1000,
            "folder": string | null }   // the log file's folder; null when no file is written (browser dev mode, tests)
// FR-166/FR-167. level is the least severe level listed (default info); limit 1 to 1000 (default 1000). Works signed out.
```

## GET /logs/bundle

```
Response: the FR-168 zip (application/zip, attachment). Works signed out. Never holds the token (FR-169).
```

## GET /debug/rate-limit

```
Response: {
  "budget": 27, "window_seconds": 60,
  "used": number,            // requests counted in the last 60 s (including any AniList reported that the limiter hadn't counted)
  "remaining": number,       // budget - used
  "queued":    { "interactive": number, "normal": number, "background": number },
  "in_flight": { "interactive": number, "normal": number, "background": number },
  "paused_ms": number,       // left of a 429 pause for everything (0 = none)
  "background_paused_ms": number,  // left of the background pause after a 429 (0 = none)
  "anilist_remaining": number | null,   // the last X-RateLimit-Remaining seen
  "sent": number             // requests sent since the app started
}
// FR-86, for testing. Read-only, behind the login gate like everything else.
```

# 8. Frontend Design Brief (handoff for Claude Design)

The existing app has an established dark visual identity — keep it, don't redesign from scratch. Carry these tokens forward:

- Typeface: Overpass (display/body) + Overpass Mono (data/labels).
- Palette: six themes since 4.45, all in `frontend/themes.css`. The default, Midnight: near-black background (#0c0d10 / #060709), surfaces in #131419–#1e212a, single blue accent (#34a8f0 family), muted text scale (#eef1f6 → #868e9c, FR-211), text sizes from the `--fs-*` set (FR-210). Friend Comparison adds one more: `--friend`, a soft amber (#f2a65a, with `--friend-dim` for gradients), used only for the friend's side (FR-83).
- Frameless custom titlebar (minimize/maximize/close), since this runs inside a Tauri window, not a browser chrome.

**Bottom nav is seven tabs: Home, Anime, Manga, Discover, Social, Achievements, Profile. Search (AniList catalog, for import) and Rankings (anchored-score sort) are NOT separate tabs — they live inside the Anime/Manga tabs as described below. None of these seven tabs is reachable until login (FR-47) — the Login/Connect screen is what a fresh launch actually shows first. On a page reached from a tab (a title's detail view, a user, character, staff or studio page, Stats, the rating stepper) the tab you came from stays highlighted; a friend comparison, and any page opened from it, highlights Social, where Friends lives. Back restores the tab that was highlighted on the page you return to.**

**Screens to design:**

- **Login / Connect (FR-47)** — the app's actual entry point. AniList branding, a single "Connect AniList" action that opens the OAuth flow in-window (FR-22), no way to reach any tab behind it. Shown on every fresh launch until login completes, and again immediately after logout (FR-48).

- **Home tab** (4.50) — the page the app opens on: a stack of sections, and Customize to move and hide them.

- **Anime tab / Manga tab** — each is that media type's Library: collapsible accordion sections by status (FR-18, FR-30), with a Rank menu (FR-207), Filter and Sort buttons (by title/progress/score/updated/criterion — this is where the anchored-overall Rankings sort lives, FR-13) and a search-within-tab field (FR-31) at the top. Completed splits into format sub-sections (FR-29). Each entry shows progress ("12 / 24 eps") with a quick +1 control, and a score badge only if rated.
- **Discover tab** — horizontal shelves per FR-32: Currently Trending, Current/Upcoming Season, Top Ranked, Top Ranked Movies, Popular — scoped to whichever of Anime/Manga is active. This is also where AniList-catalog Search lives (a search icon opens it, per FR-1/FR-2) — separate from the search-within-tab field on Anime/Manga.
- **Social tab (FR-204)** — one header over six pages: Activity, Friends, Recommended, Watch together (4.56), Group ranking, Duels & recs (4.57, 4.58). Activity: Yours/Following/Global picker (FR-34), activity list with cover thumbnails and relative timestamps (FR-35), tap-through to detail.
- **Rating stepper** — must visibly differ by media type: 5 steps with "Animation" + "Audio" for anime, 4 steps with "Art" and no Audio step for manga. Score control snaps to 0.5 steps. Anchors panel beside each step, headed "Your calibration — how you scored [Criterion] on similar anime/manga. Place this title against them," with a genre/all pill switch (FR-8). Opened from a title's score pill, not a separate tab. Rate Series mode (FR-44–46) chains this across a title's prequel/sequel entries, with a season-level back control distinct from the per-criterion back.
- **Profile tab** — avatar and banner (the banner across the top with the avatar overlapping its bottom edge; no banner area when the account has none), one line of totals (FR-42), Stats and Year in Review preview cards (FR-206), one Favorites section with All and a category switch (FR-40), and a Settings button (FR-43, 4.42).
- **Detail view (anime/manga)** — cover, title, genres, two lines of synopsis, then status, progress and score, with five tabs below: Your rating, Relations, Characters, Similar titles, Tags & details (4.39). Two states: in-library shows the status/progress/score buttons; not-yet-imported (reached via Discover, FR-52) shows "Add to your library as" with a status picker instead.
- **Character / Staff detail** — cover, favorite heart, member-favorites count, bio, voice-actors-by-language (characters) or filmography (staff), appearances (FR-38).
- **Catalog Search categories (FR-64)** — a category picker on the Search screen: Anime, Manga, Characters, Staff, Studios, Users.
- **Studio detail (FR-65)** — name, studio type, member-favorites count, favorite heart, list of works.
- **User profile (FR-66)** — avatar, banner, about, stats block, favorite shelves. Read-only (FR-67), plus a "Compare lists" button (FR-70).
- **Friends (FR-70, FR-79, FR-205)** — a page of the Social tab: one clickable row per friend, closest taste first, with avatar, name, shared count, skew, match bar and percent; Add friend opens the username field; Manage shows "Sync from AniList" with last-synced time, the everyone / mutual-only setting with a tooltip, the collapsed "Hidden (N)" list with Unhide, and per row the source, list status, View profile, Refresh and Remove (a friend you added) or Hide (a friend from AniList).
- **Friend comparison (FR-74–FR-83)** — Anime/Manga toggle; overlap, taste match (with a tooltip explaining it) and skew; biggest disagreements and strongest agreements side by side; a sortable shared-titles table; rows in both cards and the table expand in place to your criteria and the friend's status (FR-82); "They've completed, you haven't" and "You've completed, they haven't" as top-10 grids with Show all; side-by-side genre averages. You in `--accent`, the friend in `--friend` (FR-83). The detail view shows friends' scores for that title.
- **Stats** — an Anime/Manga switch and four tabs: Taste, Taste map, Scoring and Habits (4.40, 4.52).
- **Pick an anime (FR-84)** — a modal opened from the Anime tab's header: On Planning / Not on Planning toggle, filters, and one result card with Reroll, Add to Planning, Start Watching and Open details.

*Design deliverable: a single-file HTML/React mockup (or component set) using the API contract in Section 7 as the data shape, so wiring it to the real backend afterward is a drop-in, not a rewrite.*

# 9. Build Milestones

| **Phase** | **Deliverable** |
| --- | --- |
| M1 | Frontend design pass in Claude Design against Section 8, using mock data shaped per Section 7. |
| M2 | Backend skeleton + SQLite schema (Section 5); /search and /media working against AniList only. |
| M3 | Rating endpoints with server-side media-type-aware overall computation; anchors endpoint with media_type + genre filtering; status/progress endpoints (4.5). |
| M4 | AniList OAuth login, Pull, and automatic push sync (4.6). |
| M5 | Discover, Feed, and Characters/Staff/Favorites endpoints (4.7–4.9) — all live pass-throughs to AniList, no schema changes needed. |
| M6 | Wire the designed frontend (Anime/Manga tabs, Discover, Feed, Rating stepper, Profile, Account/Sync) to the real backend, replacing mock data with live API calls. |
| M7 | Accordion polish, format sub-splits, search/sort within tabs, detail view, delete, persistence polish. |
| M8 (optional) | Insights dashboard. |
| M9 | Studios & Users (4.11): /studios/search, /studios/{id}, /users/search, /users/{id}, and the Studios/Users categories in catalog Search — live pass-throughs to AniList, no schema changes. |
| M10 | Friend Comparison (4.12): `friend` / `friend_entry` / `friend_sync` tables (additive, CREATE TABLE IF NOT EXISTS, plus the additive `friend` migration in §5), /friends endpoints, friends synced from your AniList following (FR-79), the background list queue (FR-80), the comparison view, and friends' scores on the detail view. |
| M11 | Pick an anime (4.13): /pick/options, /pick, and the picker modal on the Anime tab — live AniList filtering, no schema changes; FR-85's prequel check reads relations live and the library's statuses. |
| M12 | This or That? re-ranking (4.15), shipped 2026-12-09 (PR #2; margins, FR-95, PR #3): the additive `comparison` table, /duel/round, /duel/answers, /duel/apply, the duel and review screens from the Anime/Manga tabs, and the Insights consistency card. |
| M13 | Advanced scores and Rate Series (shipped 2026-12-09): criteria push to AniList as advanced scores and pull back (FR-25, FR-28), with the additive `criteria_conflict` / `criteria_synced` tables and /sync/criteria-conflicts; Rate Series walks the whole franchise from GET /media/{id}/series (FR-44, FR-69). |
| M14 | Local backup and restore (4.17, FR-101 to FR-105), PR #8, 2026-12-15: automatic backups before Pull, app update and schema migration, plus daily and manual, with Restore in Settings; `PRAGMA user_version` schema versioning. |
| M15 | Insights batch (FR-116 to FR-120, backlog ideas 19 to 23): taste profile, studio affinity, tag-level insights, drop analysis and bias trends on the Insights page; new fields on GET /insights, no schema changes. |
| M16 | Drag to reorder (4.18, FR-121 to FR-124; backlog idea 1): drag a title in the Anime/Manga tabs sorted by score or a criterion, review the suggested score changes, apply through This or That's apply. /reorder/suggest and /reorder/apply, history cause `reorder`, no schema changes. |
| M17 | Predicted score (4.19, FR-127 to FR-131, backlog idea 24): the Detail card, the kept guess and how close it got, and the Insights accuracy card; the additive `prediction` table (schema version 2) and GET /media/{id}/prediction. |
| M18 | Calibration health and cross-genre anchors (4.21, FR-137 to FR-140, backlog ideas 11 and 12): the Insights card, the stepper's marked other-genre anchors, and `value` on the anchors route; no schema change. |
| M19 | Rank your backlog (4.22, FR-143 to FR-148, backlog idea 25): This or That over the Planning list, the backlog page and ranks on Planning rows, and Pick an anime's "Only the top of my backlog"; the additive `backlog_comparison` table (schema version 4) and the /backlog routes. |
| M20 | Rewatch re-rate (4.23, FR-149 to FR-152, backlog idea 5): the dialog when a rewatch finishes, the Detail banner, the stepper's before-rewatch marks, and GET /rerate; no schema change. |
| M21 | Franchise view and adaptation face-off (4.24 and 4.25, FR-153 to FR-160, backlog ideas 16 and 10): the franchise page from Detail, ranking the chain and side entries together, and the anime-beside-manga cards on Story, Characters and Enjoyment; GET /media/{id}/franchise, no schema change. |
| M22 | Taste leaderboard and friend recommendations (4.26, FR-161 to FR-163, backlog ideas 30 and 26): the "Taste & recs" page and GET /friends/taste; no schema change. |
| M23 | Export and app logs (4.27, FR-164 to FR-170, backlog ideas 39 and 41): CSV and JSON rankings export, the App logs view and the token-free bug-report zip in Settings; GET /export/rankings, GET /logs and GET /logs/bundle; no schema change. |
| M24 | Pick a manga and "Something short tonight" (4.28, FR-171 to FR-173, backlog idea 27): the manga picker with its own prequel rule and the short-tonight filter on both pickers.
| M25 | Criteria vs. friends (4.29, FR-174 to FR-176, backlog idea 32): friends' advanced scores read with their list, the comparison's "By category" card and both sides' criteria in an expanded row; the additive `friend_entry.criteria` column (schema version 5). |
| M26 | Daily duel and achievements (4.30, FR-177 to FR-180, backlog ideas 42 and 45): one This or That pair a day per media type, the streak, and the badges; the `daily_duel` and `achievement` tables (schema version 7).
| M27 | Dates and rewatch log (4.31, FR-181 to FR-185, backlog idea 36): start and finish dates synced with AniList, a dated rewatch log, and the Detail Dates card (schema version 8).
| M28 | Anime wrap (4.32, FR-186 to FR-190): the full-screen, tap-through recap launched from Year in Review, the friend group card from the Group Consensus group and the 1080 x 1920 share image; GET /wrap, GET /wrap/cover and the save_share_image command; no schema change. |
| M29 | Guess the community score (4.33, FR-192 to FR-195, backlog idea 43): the mini-game opened from Discover, on your own titles or popular ones you don't have; GET /guess/round, no schema change. |
| M30 | Seasonal tracker (4.34, FR-196 to FR-199, backlog idea 15): the season page with its weekly ranking and movement chart, and the weekly check-in through the stepper; GET /season, no schema change. |
| M31 | Tray mini-player (4.35, FR-200 to FR-203, backlog idea 33): the tray icon, the +1 window and closing to the tray; no schema change. |
| M32 | Social tab and simpler Profile (4.36, FR-204 to FR-206): Feed, friends, recommendations and Group Consensus on one tab, and a one-screen Profile; UI only. |
| M33 | Anime and Manga tab header (4.37, FR-207 to FR-209): the Rank menu, one Filter button, the one-line daily duel, and no empty sections; UI only. |
| M34 | Shared style (4.38, FR-210 to FR-212): six text sizes, readable grey, two page widths, one heading style and one solid button per page; UI only. |
| M35 | Fixes from Erik's first try of the new pages: favorites together under All (FR-40), a stricter and more varied Recommended page (FR-162, FR-163), and lined-up header buttons (FR-208); no schema change. |
| M36 | Title page (4.39, FR-213 to FR-216): synopsis and your scores first, and everything else in five tabs; UI only. |
| M37 | Stats tabs (4.40, FR-217 to FR-219): Taste, Scoring and Habits, one media type at a time; `by_type` on GET /insights, no schema change. |
| M38 | Friend comparison tabs (4.41, FR-220 and FR-221): Overview, Categories and genres, All titles; UI only. |
| M39 | Settings groups (4.42, FR-222 and FR-223): Sync, Your data and App, with Disconnect last; UI only. |
| M40 | Sequel radar and airing calendar (4.43, FR-224 to FR-228, backlog ideas 28 and 29): the season page's Airing next and Sequels tabs and the sequel news line; the additive `airing`, `sequel`, `sequel_link` and `sequel_check` tables (schema version 10). |
| M41 | Notes (4.44, FR-230 to FR-234, backlog idea 35): a note per title, synced with AniList's list-entry notes, and a clean start when another account signs in; PUT /media/{id}/notes, schema version 11. |
| M42 | Themes (4.45, FR-235 to FR-239, backlog idea 40): six themes over every screen, the wrap and its share image, and the mini-player, from one list of colors; no endpoint or schema change. |
| M43 | Keyboard access (4.46, FR-240 to FR-246): every control and the mini-player from the keyboard, a focus outline in every theme, and a rating page whose Next button stays put; no endpoint or schema change. |
| M44 | Command palette (4.47, FR-247 to FR-251, backlog idea 34): Ctrl+K to jump to any title, page or action; no endpoint or schema change. |
| M45 | Bulk edit (4.48, FR-252 to FR-257, backlog idea 37): one status for many titles from the Anime and Manga tabs; PUT /library/status and GET /sync/unsent, no schema change. |
| M46 | Theme maker (4.49, FR-258 to FR-261, backlog idea 88): themes with your own colors, kept readable; no endpoint or schema change. |
| M47 | Home (4.50, FR-262 to FR-265, backlog idea 89): a first tab of sections to move and hide, and the page the app opens on; UI only. |
| M48 | Desktop widget (4.51, FR-266 to FR-269, backlog idea 90): the next episode and what you're watching in a small window on the desktop; no endpoint or schema change. |
| M49 | Detailed taste profile and taste map (4.52, FR-270 to FR-277, backlog idea 78): a fuller Taste tab whose rows open to their titles, and your titles grouped by similarity; GET /taste-map and `taste_detail` on GET /insights, no schema change. |
| M50 | Recent changes and undo (4.53, FR-290 to FR-297, backlog idea 68): a list of what you changed with Undo and Redo for each, a whole bulk edit included, here and on AniList; GET /edits, GET /edits/{id}, POST /edits/{id}/undo and /redo, the `edit`, `edit_title` and `rating_cleared` tables (schema version 13). |
| M51 | Library cleanup (4.54, FR-298 to FR-305, backlog idea 69): one page for missing scores, progress and dates, reached from the Rank menu; UI only. |
| M52 | Smart lists (4.55, FR-306 to FR-313, backlog idea 63): lists that fill themselves by rules; GET and POST /smart-lists, PUT and DELETE /smart-lists/{id}, the `smart_list` table (schema version 14). |
| M53 | Watch together (4.56, FR-314 to FR-317, backlog idea 85): a Social page of the titles on both your Planning list and a friend's; GET /friends/together, no schema change. |
| M54 | Friend duel (4.57, FR-318 to FR-321, backlog idea 86): the same This or That pairs answered by two friends, passed between their apps as a code in a message; the `friend_duel` table (schema version 12). |
| M55 | Recommend to a friend (4.58, FR-322 to FR-325, backlog idea 87): a title and a note as a code, listed for the friend and added only when they choose; the `recommendation` table (schema version 12). |
| M56 | Add many titles (4.59, FR-328 to FR-334): tick covers or paste a list, and add them together with one status; GET /catalog/popular, POST /catalog/match and POST /library/add, no schema change. |
| M57 | Changes made elsewhere (4.60, FR-335 and FR-336): AniList is checked every few minutes and on coming back to the app, and finished shows offer a rating; POST /sync/check, no schema change. |
| M58 | Weekly planner (4.61, FR-340 to FR-346, backlog idea 71): the next seven days of watching, fitted to your time, and Watch today on Home; `airing_unchecked` on GET /upcoming and POST /upcoming/airing/{anilist_id}, no schema change. |
| M59 | Time left (4.62, FR-350 to FR-354): how long an anime takes to finish, on its page, in the Anime tab with a sort, and on Home; UI only. |
| M60 | Stalled shows (4.63, FR-360 to FR-364): shows you dropped off, on Home and the season page, with Still watching, Pause and Drop; PUT /upcoming/stalled/{media_id}, `stalled` on GET /upcoming, four added columns (schema version 18). |
| M63 | On this day (4.66, FR-390 to FR-393): what you started and finished on this date in past years, on Home and its own page; GET /on-this-day, no schema change. |
| M64 | Watch order (4.67, FR-395 to FR-399): a series in release order and what to watch or read next, as a tab on the franchise page; `watch_order` on GET /media/{id}/franchise and GET /media/by-anilist/{anilist_id}/franchise, no schema change. |

# 10. Appendix: Reference App Feature Set (MyAniList)

You asked for MyAniList (a third-party AniList client) to be used as a reference for "all the ways this app should be usable." Mapping its feature list against this PRD below — partly so Library (4.5) has a clear reference point, and partly to be explicit about what's staying out of v2 scope, since it was exactly this kind of quiet scope growth (adding capabilities without updating the data model) that caused the original manga sync bug.

| **MyAniList Feature** | **Status** | **Notes** |
| --- | --- | --- |
| Track anime/manga lists | In scope — v2 | This is Library (4.5): status + progress tracking, now kept in sync with your real AniList.co list via 4.6. |
| Log into AniList.co and sync your real lists | In scope — v2 | This is now Section 4.6 (AniList Account Sync) — OAuth login, Pull on demand, automatic push of status/progress/overall. |
| Discover/search series, characters, voice actors | In scope — v2 | Series browsing is Discover (4.7); catalog search stays the import Search flow. Character/staff search and detail is now 4.9. |
| Follow friends, see their lists/favorites | In scope — v2 | Activity is on the Social tab (4.8) — live pass-through to AniList's Activity API, scoped to the connected account's own follow graph. Comparing your list against a friend's public list is 4.12. Following/unfollowing stays out of scope (FR-67). |
| Mark series/characters/VAs as favorites | In scope — v2 | Section 4.9 — favoriting is a live toggle on the real AniList account, not local state. |
| Custom app theme / list style / icon | Partly — 4.45, 4.49 | Six built-in themes, and your own. List styles and icons stay out of scope. |
| Live broadcast/episode-airing notifications | Partly — 4.43 | Air dates and sequel news show inside the app, checked while it's open. OS-level notifications and checking while it's closed stay out of scope. |

*If any "Non-goal" row above is actually wanted for v2, say so explicitly and it goes into the data model and API contract before frontend work starts on it — that's the discipline this rebuild is meant to enforce.*

# 11. Open Questions

- Export to MAL XML: resolved — dropped entirely, not reshaped into an AniList-id-based export. AniList sync now does the real syncing job; the v1-era MAL export was never carried into this rebuild's codebase.
- FR-26 vs FR-47 boundary: resolved — AniList access tokens are valid for a full year with no refresh token, so a stored token doesn't expire from being offline; FR-47's gate only re-triggers on an actual logout (FR-48), never from a network gap alone, however long. The only remaining edge case: what happens on the rare occasion a year-old token finally does expire while the app is offline — confirm the app should surface a clear re-login prompt rather than a generic error.
