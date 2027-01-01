// A stand-in for AniList: the same GraphQL API over the made-up catalog, with
// one account to write to. The app under test is pointed at it, so no test ever
// reaches the real AniList. Each test has its own, and can change its lists
// the way someone on the website would.

const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { buildSchema, graphql, GraphQLError } = require('graphql');
const C = require('./catalog');

const schema = buildSchema(fs.readFileSync(path.join(__dirname, 'anilist.graphql'), 'utf8'));
schema.getType('ActivityUnion').resolveType = () => 'ListActivity';

const TOKEN = 'fake-token';
const NO_DATE = { year: null, month: null, day: null };
// AniList answers a missing title or user with a 404 for the whole request.
const fail = (message, status) => { throw new GraphQLError(message, { extensions: { status } }); };
const found = (x) => x ?? fail('Not Found.', 404);

class FakeAniList {
  constructor() {
    this.media = new Map(C.MEDIA.map((m) => [m.id, m]));
    this.favourites = { anime: [1001], manga: [], characters: [3001], staff: [], studios: [5001] };
    this.scoreFormat = 'POINT_10_DECIMAL';
    /** Every change the app saved to the account, in order. */
    this.saved = [];
    /** Requests the real AniList would have refused as malformed. */
    this.malformed = [];
    this.requests = [];
    /** Set to a message to refuse every save, as AniList does with a 400. */
    this.refuseSaves = null;
    /** True answers every request with a 500. */
    this.down = false;
    // Lists were last touched long ago, a day apart.
    this.clock = Math.floor(Date.now() / 1000) - 400 * 86400;
    this.entries = new Map();
    for (const [id, status, progress, scores] of C.ENTRIES) {
      this.clock += 86400;
      const seen = { year: C.YEAR - 1, month: (id % 12) + 1, day: 10 };
      this.entries.set(id, {
        id: 700000 + id, mediaId: id, status, progress, repeat: 0, notes: null, updatedAt: this.clock,
        advanced: Array.isArray(scores) ? scores : this.categories(id).map(() => 0),
        score: Array.isArray(scores) ? mean(scores) : scores ?? 0,
        startedAt: status === 'PLANNING' ? NO_DATE : { ...seen, day: 1 },
        completedAt: status === 'COMPLETED' ? seen : NO_DATE,
      });
    }
  }

  async start() {
    this.server = http.createServer((req, res) => this.answer(req, res));
    // Node hangs up on a connection left idle for 5 seconds, often just as the app
    // sends its next request on it. That one fails, and is only retried 30 seconds on.
    this.server.keepAliveTimeout = 0;
    await new Promise((ok) => this.server.listen(0, '127.0.0.1', ok));
    this.url = `http://127.0.0.1:${this.server.address().port}`;
  }

  async stop() {
    this.server.closeAllConnections();
    await new Promise((ok) => this.server.close(ok));
  }

  /** The account's list entry for a title, or undefined. */
  entry(id) {
    return this.entries.get(id);
  }

  /** Changes the entry on the website: { progress, status, notes, score, advanced }. */
  edit(id, changes) {
    Object.assign(this.entries.get(id), changes, { updatedAt: this.now() });
  }

  // Never the same second twice, so a change right after a save still reads
  // as a later one: AniList's updatedAt counts whole seconds.
  now() {
    this.clock = Math.max(Math.floor(Date.now() / 1000), this.clock + 1);
    return this.clock;
  }

  categories(id) {
    return this.media.get(id).type === 'MANGA' ? C.MANGA_CATEGORIES : C.ANIME_CATEGORIES;
  }

  async answer(req, res) {
    let body = '';
    for await (const chunk of req) body += chunk;
    const { query, variables } = JSON.parse(body);
    this.requests.push(`${query.replace(/\s+/g, ' ').slice(0, 160)} ${JSON.stringify(variables ?? {})}`);
    const send = (status, value) => {
      res.writeHead(status, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(value));
    };
    if (this.down || this.refuses?.test(query)) return send(500, { data: null, errors: [{ message: 'Internal Server Error', status: 500 }] });
    const signedIn = req.headers.authorization === `Bearer ${TOKEN}`;
    const out = await graphql({ schema, source: query, variableValues: variables, rootValue: this.root(signedIn) });
    const [error] = out.errors ?? [];
    if (!error) return send(200, out);
    const status = error.extensions.status;
    if (!status) this.malformed.push(`${error.message}\n  in ${this.requests.at(-1)}`);
    send(status ?? 400, { data: null, errors: [{ message: error.message, status: status ?? 400 }] });
  }

  root(signedIn) {
    const me = () => (signedIn ? this.user(C.ME) : fail('Invalid token', 401));
    const user = ({ id, name }) => [C.ME, ...C.FRIENDS].find((u) => (id ? u.id === id : u.name.toLowerCase() === name?.toLowerCase()));
    return {
      Page: (args) => this.page(args),
      Media: ({ id }) => this.mediaNode(found(this.media.get(id))),
      Viewer: me,
      User: (args) => this.user(found(user(args))),
      MediaList: ({ mediaId }) => (me(), this.entryNode(found(this.entries.get(mediaId)))),
      MediaListCollection: ({ userId, userName, type }) => this.list(found(user({ id: userId, name: userName })), type),
      Character: ({ id }) => this.character(found(C.CHARACTERS.find((c) => c.id === id))),
      Staff: ({ id }) => this.staff(found(C.STAFF.find((s) => s.id === id))),
      Studio: ({ id }) => this.studio(found(C.STUDIOS.find((s) => s.id === id))),
      GenreCollection: () => [...new Set(C.MEDIA.flatMap((m) => m.genres))].sort(),
      MediaTagCollection: () => [{ name: 'Ensemble Cast', category: 'Cast', isGeneralSpoiler: false, isAdult: false }],
      SaveMediaListEntry: (args) => (me(), this.save(args)),
      DeleteMediaListEntry: ({ id }) => {
        me();
        const entry = found([...this.entries.values()].find((e) => e.id === id));
        return { deleted: this.entries.delete(entry.mediaId) };
      },
      UpdateUser: ({ scoreFormat }) => {
        this.scoreFormat = scoreFormat;
        return me();
      },
      ToggleFavourite: (args) => {
        me();
        const [[arg, id]] = Object.entries(args);
        const key = { animeId: 'anime', mangaId: 'manga', characterId: 'characters', staffId: 'staff', studioId: 'studios' }[arg];
        const had = this.favourites[key];
        this.favourites[key] = had.includes(id) ? had.filter((x) => x !== id) : [...had, id];
        return this.favouriteNodes();
      },
    };
  }

  /** As if no date was ever filled in, so that none falls on the day the tests run. */
  clearDates() {
    for (const entry of this.entries.values()) Object.assign(entry, { startedAt: NO_DATE, completedAt: NO_DATE });
  }

  save({ mediaId, advancedScores, startedAt, completedAt, ...fields }) {
    if (this.refuseSaves) fail(this.refuseSaves, 400);
    this.saved.push({ mediaId, advancedScores, startedAt, completedAt, ...fields });
    found(this.media.get(mediaId));
    if (!this.entries.has(mediaId)) {
      this.entries.set(mediaId, {
        id: 700000 + mediaId, mediaId, status: 'PLANNING', progress: 0, repeat: 0, score: 0, notes: null,
        advanced: this.categories(mediaId).map(() => 0), startedAt: NO_DATE, completedAt: NO_DATE,
      });
    }
    const entry = this.entries.get(mediaId);
    Object.assign(entry, fields, { updatedAt: this.now() });
    if (advancedScores) entry.advanced = advancedScores;
    if (startedAt) entry.startedAt = { ...NO_DATE, ...startedAt };
    if (completedAt) entry.completedAt = { ...NO_DATE, ...completedAt };
    // As the real one does: finished without a word about when is today.
    else if (fields.status === 'COMPLETED' && !entry.completedAt.year) {
      const now = new Date();
      entry.completedAt = { year: now.getFullYear(), month: now.getMonth() + 1, day: now.getDate() };
    }
    return this.entryNode(entry);
  }

  page({ page = 1, perPage = 50 }) {
    const pageInfo = { hasNextPage: false, total: 0 };
    const cut = (all) => {
      pageInfo.total = all.length;
      pageInfo.hasNextPage = all.length > page * perPage;
      return all.slice((page - 1) * perPage, page * perPage);
    };
    const named = (all, search) => cut(all.filter((x) => x.name.toLowerCase().includes((search ?? '').toLowerCase())));
    const follows = () => cut(C.FRIENDS).map((f) => ({ ...this.user(f), isFollower: true }));
    return {
      // Answered last: the counts come from whichever list was asked for beside it.
      pageInfo: async () => (await null, pageInfo),
      media: (args) => cut(this.search(args)).map((m) => this.mediaNode(m)),
      characters: ({ search }) => named(C.CHARACTERS, search).map((c) => this.character(c)),
      staff: ({ search }) => named(C.STAFF, search).map((s) => this.staff(s)),
      studios: ({ search }) => named(C.STUDIOS, search).map((s) => this.studio(s)),
      mediaList: ({ userId }) => cut([...this.entries.values()].filter(() => userId === C.ME.id).sort((a, b) => b.updatedAt - a.updatedAt)).map((e) => this.entryNode(e)),
      users: ({ search }) => named([C.ME, ...C.FRIENDS], search).map((u) => this.user(u)),
      followers: follows,
      following: follows,
      activities: ({ userId }) => [[C.ME, 1010, 'watched episode', '3'], [C.FRIENDS[0], 1021, 'completed', null]]
        .filter(([who]) => !userId || who.id === userId)
        .map(([who, id, status, progress], i) => ({
          id: i + 1, status, progress, createdAt: Math.floor(Date.now() / 1000) - 3600, user: this.user(who), media: this.mediaNode(this.media.get(id)),
        })),
    };
  }

  search(a) {
    const has = (list, some) => some.some((x) => list.includes(x));
    const year = (date) => Math.floor(date / 10000);
    const keeps = {
      type: (m, v) => m.type === v,
      season: (m, v) => m.season === v,
      seasonYear: (m, v) => m.seasonYear === v,
      format: (m, v) => m.format === v,
      isAdult: (m, v) => m.isAdult === v,
      search: (m, v) => [m.title.romaji, m.title.english].some((t) => t?.toLowerCase().includes(v.toLowerCase())),
      id_in: (m, v) => v.includes(m.id),
      id_not_in: (m, v) => !v.includes(m.id),
      startDate_greater: (m, v) => m.startDate.year >= year(v),
      startDate_lesser: (m, v) => m.startDate.year <= year(v),
      format_in: (m, v) => v.includes(m.format),
      format_not_in: (m, v) => !v.includes(m.format),
      status_in: (m, v) => v.includes(m.status),
      episodes_greater: (m, v) => m.episodes > v,
      episodes_lesser: (m, v) => m.episodes < v,
      duration_lesser: (m, v) => m.duration < v,
      chapters_greater: (m, v) => m.chapters > v,
      chapters_lesser: (m, v) => m.chapters < v,
      genre_in: (m, v) => has(m.genres, v),
      genre_not_in: (m, v) => !has(m.genres, v),
      tag_in: (m, v) => has(m.tags, v),
      tag_not_in: (m, v) => !has(m.tags, v),
      averageScore_greater: (m, v) => (m.averageScore ?? 0) > v,
      popularity_greater: (m, v) => m.popularity > v,
      popularity_lesser: (m, v) => m.popularity < v,
    };
    const { sort: [sort] = ['ID'], ...filters } = a;
    const hits = [...this.media.values()].filter((m) => Object.entries(filters).every(([key, value]) => value == null || keeps[key](m, value)));
    const by = { ID: (m) => m.id, ID_DESC: (m) => -m.id, SCORE_DESC: (m) => -(m.averageScore ?? 0) }[sort] ?? ((m) => -m.popularity);
    return hits.sort((x, y) => by(x) - by(y));
  }

  mediaNode(m) {
    const lazy = (ids) => ids.map((id) => this.mediaNode(this.media.get(id)));
    return {
      ...m,
      tags: m.tags.map((name) => ({ name, category: 'Cast', rank: 80, isGeneralSpoiler: false, isMediaSpoiler: false, isAdult: false })),
      studios: { nodes: C.STUDIOS.filter((s) => m.studios.includes(s.name)) },
      nextAiringEpisode: m.nextAiring,
      rankings: [{ rank: (m.id % 1000) + 10, type: 'RATED', allTime: true }],
      relations: () => ({
        edges: m.relations.map(([relationType, id]) => ({ relationType, node: lazy([id])[0] })),
        nodes: m.relations.map(([, id]) => lazy([id])[0]),
      }),
      characters: () => ({ edges: C.CHARACTERS.filter((c) => c.media.includes(m.id)).map((c) => ({ role: 'MAIN', node: this.character(c) })) }),
      recommendations: () => ({ nodes: m.recommended.map(([id, rating]) => ({ rating, mediaRecommendation: lazy([id])[0] })) }),
    };
  }

  entryNode(e) {
    return {
      ...e,
      advancedScores: Object.fromEntries(this.categories(e.mediaId).map((name, i) => [name, e.advanced[i]])),
      media: () => this.mediaNode(this.media.get(e.mediaId)),
    };
  }

  list(owner, type) {
    let entries = [...this.entries.values()];
    if (owner !== C.ME) {
      const entry = (id, status, progress, score) => ({
        id, mediaId: id, status, progress, repeat: 0, score, updatedAt: 1, startedAt: NO_DATE, completedAt: NO_DATE,
        advanced: this.categories(id).map(() => (owner.advanced ? score : 0)),
      });
      entries = [
        ...Object.entries(owner.scores).map(([id, score]) => entry(Number(id), 'COMPLETED', 1, score)),
        ...owner.planning.map((id) => entry(id, 'PLANNING', 0, 0)),
      ];
    }
    entries = entries.filter((e) => this.media.get(e.mediaId).type === type);
    const lists = Object.values(Object.groupBy(entries, (e) => e.status));
    return { user: this.user(owner), hasNextChunk: false, lists: lists.map((l) => ({ entries: l.map((e) => this.entryNode(e)) })) };
  }

  user(u) {
    const stats = { count: 14, meanScore: 72.5, minutesWatched: 7200, episodesWatched: 300, chaptersRead: 152 };
    const own = u === C.ME;
    const list = (advancedScoring) => ({ advancedScoring, advancedScoringEnabled: own || u.advanced });
    return {
      id: u.id, name: u.name, about: `About ${u.name}`, avatar: { large: `https://covers.test/user-${u.id}.png` }, bannerImage: null,
      siteUrl: `https://anilist.test/user/${u.name}`, createdAt: 1_500_000_000,
      mediaListOptions: {
        scoreFormat: own ? this.scoreFormat : u.advanced ? 'POINT_10_DECIMAL' : 'POINT_100',
        animeList: list(C.ANIME_CATEGORIES), mangaList: list(C.MANGA_CATEGORIES),
      },
      statistics: { anime: stats, manga: stats },
      favourites: () => this.favouriteNodes(),
    };
  }

  favouriteNodes() {
    const f = this.favourites;
    const of = (all, ids, node) => ({ nodes: ids.map((id) => node(all.find((x) => x.id === id))) });
    return {
      anime: of(C.MEDIA, f.anime, (m) => this.mediaNode(m)), manga: of(C.MEDIA, f.manga, (m) => this.mediaNode(m)),
      characters: of(C.CHARACTERS, f.characters, (c) => this.character(c)), staff: of(C.STAFF, f.staff, (s) => this.staff(s)),
      studios: of(C.STUDIOS, f.studios, (s) => this.studio(s)),
    };
  }

  person(p) {
    return { ...p, name: { full: p.name }, image: { large: `https://covers.test/person-${p.id}.png` }, description: `About ${p.name}.`, favourites: 340 };
  }

  character(c) {
    return {
      ...this.person(c),
      media: () => ({ edges: c.media.map((id) => ({ node: this.mediaNode(this.media.get(id)), voiceActors: C.STAFF.filter((s) => s.voices.includes(c.id)).map((s) => this.staff(s)) })) }),
    };
  }

  staff(s) {
    return {
      ...this.person(s), gender: 'Female', dateOfBirth: { year: 1985, month: 6, day: 2 }, age: 41, yearsActive: [2005], homeTown: 'Osaka', bloodType: 'A',
      characters: () => ({ edges: s.voices.map((id) => this.voiced(C.CHARACTERS.find((c) => c.id === id))) }),
      staffMedia: () => ({ nodes: s.media.map((id) => this.mediaNode(this.media.get(id))) }),
    };
  }

  voiced(c) {
    return { role: 'MAIN', node: this.character(c), media: c.media.map((id) => this.mediaNode(this.media.get(id))) };
  }

  studio(s) {
    return { ...s, isAnimationStudio: true, favourites: 99, media: () => ({ nodes: C.MEDIA.filter((m) => m.studios.includes(s.name)).map((m) => this.mediaNode(m)) }) };
  }
}

const mean = (scores) => Math.round((scores.reduce((a, b) => a + b, 0) / scores.length) * 10) / 10;

module.exports = { FakeAniList, TOKEN };
