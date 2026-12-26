// The titles, people and lists the fake AniList knows. All made up, so nothing
// here depends on what the real AniList says today. Dates are worked out from
// the day the tests run.

const now = new Date();
const YEAR = now.getFullYear();
const SEASONS = ['WINTER', 'SPRING', 'SUMMER', 'FALL'];
const seasonAt = (offset) => {
  const i = Math.floor(now.getMonth() / 3) + offset;
  return { season: SEASONS[i % 4], seasonYear: YEAR + Math.floor(i / 4) };
};
const inHours = (h) => Math.floor(now.getTime() / 1000) + h * 3600;

// Every title and entry gets the fields AniList would send, blank unless given.
const media = (id, type, romaji, more) => ({
  id, type,
  title: { romaji, english: more.english ?? null, native: more.native ?? `原題${id}` },
  coverImage: { large: `https://covers.test/${id}.png` },
  genres: ['Drama'], tags: ['Ensemble Cast'], studios: ['Studio Kite'],
  format: type === 'ANIME' ? 'TV' : 'MANGA',
  episodes: null, chapters: null, volumes: null, duration: type === 'ANIME' ? 24 : null,
  season: null, seasonYear: null, status: 'FINISHED',
  startDate: { year: more.year ?? 2015, month: 4, day: 5 },
  averageScore: 75, popularity: 50_000 - (id % 1000) * 100, isAdult: false,
  description: `The story of ${romaji}.`,
  favourites: 1200, trending: 5, synonyms: [], nextAiring: null, relations: [], recommended: [],
  ...more,
});
const anime = (id, romaji, more) => media(id, 'ANIME', romaji, {
  episodes: 12, season: 'SPRING', seasonYear: more.year ?? 2015, ...more,
});
const manga = (id, romaji, more) => media(id, 'MANGA', romaji, { chapters: 40, volumes: 5, ...more });

const MEDIA = [
  // Rated. The scores are in ENTRIES below.
  anime(1001, 'Garasu no Minato', { english: 'Harbor of Glass', native: '硝子の港', genres: ['Drama', 'Mystery'], year: 2012, averageScore: 84,
    relations: [['SEQUEL', 1002], ['SOURCE', 2001]], recommended: [[1003, 210], [1021, 90]] }),
  anime(1002, 'Garasu no Minato II', { english: 'Harbor of Glass II', genres: ['Drama', 'Mystery'], year: 2014, averageScore: 80,
    relations: [['PREQUEL', 1001], ['SEQUEL', 1020]] }),
  anime(1003, 'Clockwork Orchard', { genres: ['Drama', 'Fantasy'], year: 2016, averageScore: 71 }),
  anime(1004, 'Salt and Thunder', { genres: ['Action', 'Fantasy'], year: 2018, averageScore: 78, studios: ['Studio Heron'] }),
  anime(1005, 'Moth Parade', { genres: ['Action', 'Comedy'], year: 2019, averageScore: 66, studios: ['Studio Heron'] }),
  anime(1006, 'Last Train to Hoshimi', { genres: ['Drama', 'Romance'], year: 2017, averageScore: 88, format: 'MOVIE', episodes: 1, duration: 110 }),
  anime(1007, 'Two Left Shoes', { genres: ['Comedy', 'Romance'], year: 2020, averageScore: 69 }),
  // Finished, but nothing scored.
  anime(1008, 'Quiet Signal', { genres: ['Drama', 'Mystery'], year: 2021, averageScore: 77 }),
  // Only an overall on AniList, no advanced scores.
  anime(1009, 'Ink and Ember', { genres: ['Action', 'Fantasy'], year: 2013, averageScore: 74 }),
  // Airing now, and one episode from the end.
  anime(1010, 'Paper Comets', { genres: ['Drama', 'Fantasy'], ...seasonAt(0), year: YEAR, status: 'RELEASING', nextAiring: { episode: 6, airingAt: inHours(30) } }),
  anime(1011, 'Nine Lives of Mio', { genres: ['Comedy', 'Drama'], year: 2022, averageScore: 73 }),
  // Planning, for the backlog.
  anime(1012, 'Winter Cartographers', { genres: ['Drama', 'Fantasy'], year: 2011 }),
  anime(1013, 'The Umbrella Court', { genres: ['Mystery'], year: 2010 }),
  anime(1014, 'Rooftop Astronomers', { genres: ['Comedy'], year: 2009 }),
  anime(1015, 'Dust Mote Opera', { genres: ['Action'], year: 2008 }),
  // On nobody's list here: a sequel on its way, and titles to find.
  anime(1020, 'Garasu no Minato III', { english: 'Harbor of Glass III', genres: ['Drama', 'Mystery'], ...seasonAt(1), year: YEAR + 1,
    status: 'NOT_YET_RELEASED', averageScore: null, episodes: null, startDate: { year: YEAR + 1, month: null, day: null }, relations: [['PREQUEL', 1002]] }),
  anime(1021, 'Lantern Keepers', { genres: ['Drama', 'Fantasy'], year: 2023, averageScore: 82 }),
  anime(1022, 'Lantern Keepers: The Movie', { genres: ['Drama'], year: 2024, averageScore: 81, format: 'MOVIE', episodes: 1 }),
  anime(1023, 'Tin Whale', { genres: ['Action'], ...seasonAt(0), year: YEAR, status: 'RELEASING' }),
  anime(1024, 'Marigold Protocol', { genres: ['Mystery'], ...seasonAt(1), year: YEAR + 1, status: 'NOT_YET_RELEASED', averageScore: null }),

  manga(2001, 'Garasu no Minato', { english: 'Harbor of Glass', genres: ['Drama', 'Mystery'], averageScore: 86, relations: [['ADAPTATION', 1001]] }),
  manga(2002, 'Bone China', { genres: ['Drama', 'Horror'], averageScore: 79 }),
  manga(2003, 'Kites Over Kanda', { genres: ['Drama', 'Romance'], averageScore: 72 }),
  manga(2004, 'Seven Bells', { genres: ['Action', 'Drama'], averageScore: 75 }),
  manga(2005, 'The Long Corridor', { genres: ['Horror', 'Mystery'], averageScore: 81, chapters: 100 }),
  manga(2006, 'Cinder Alphabet', { genres: ['Fantasy'] }),
  manga(2007, 'Pale Orchard', { genres: ['Drama'] }),
  manga(2008, 'Undertow', { genres: ['Horror'], averageScore: 83 }),
];

const ANIME_CATEGORIES = ['Story', 'Characters', 'Animation', 'Audio', 'Enjoyment'];
const MANGA_CATEGORIES = ['Story', 'Characters', 'Art', 'Enjoyment'];

// [title, status, progress, a score per category]. Steps of 0.5 whose mean has
// one decimal, so nothing hangs on how a mean is rounded.
const ENTRIES = [
  [1001, 'COMPLETED', 12, [9.5, 9, 8.5, 9, 9.5]],
  [1002, 'COMPLETED', 12, [8, 9, 8.5, 8.5, 8]],
  [1003, 'COMPLETED', 12, [7.5, 7, 8, 7, 7.5]],
  [1004, 'COMPLETED', 12, [7, 7.5, 9, 8.5, 8]],
  [1005, 'COMPLETED', 12, [5, 6, 6.5, 6, 5.5]],
  [1006, 'COMPLETED', 1, [9, 8.5, 9.5, 9, 9]],
  [1007, 'DROPPED', 4, [4.5, 5.5, 6, 5, 4]],
  [1008, 'COMPLETED', 12, null],
  [1009, 'COMPLETED', 12, 7],
  [1010, 'CURRENT', 3, null],
  [1011, 'CURRENT', 11, null],
  [1012, 'PLANNING', 0, null],
  [1013, 'PLANNING', 0, null],
  [1014, 'PLANNING', 0, null],
  [1015, 'PLANNING', 0, null],
  [2001, 'COMPLETED', 40, [9, 9, 8.5, 9.5]],
  [2002, 'COMPLETED', 40, [8, 7, 9, 8]],
  [2003, 'COMPLETED', 40, [6.5, 7, 6, 6.5]],
  [2004, 'CURRENT', 12, [7, 7.5, 7, 6.5]],
  [2005, 'CURRENT', 60, null],
  [2006, 'PLANNING', 0, null],
  [2007, 'PLANNING', 0, null],
];

const ME = { id: 9001, name: 'Tester' };
const FRIENDS = [
  { id: 9002, name: 'Aiko', advanced: true, scores: { 1001: 9, 1002: 8.5, 1003: 7, 1004: 8, 1005: 6.5, 1006: 9.5, 1021: 9.5, 1022: 6, 2001: 9, 2008: 9 }, planning: [1012, 1014, 2006] },
  { id: 9003, name: 'Ben', advanced: false, scores: { 1001: 6, 1002: 5, 1003: 9, 1004: 6, 1005: 9.5, 1006: 5, 1007: 9 }, planning: [1012, 1013] },
];

const CHARACTERS = [{ id: 3001, name: 'Nagi Asakura', media: [1001, 1002] }];
const STAFF = [{ id: 4001, name: 'Rin Okabe', languageV2: 'Japanese', voices: [3001], media: [1003] }];
const STUDIOS = [{ id: 5001, name: 'Studio Kite' }, { id: 5002, name: 'Studio Heron' }];

module.exports = { MEDIA, ENTRIES, ANIME_CATEGORIES, MANGA_CATEGORIES, ME, FRIENDS, CHARACTERS, STAFF, STUDIOS, YEAR };
