// Regenerates search_ranking.json from the original scorer:
//   node gen-search-ranking.mjs /path/to/t3code/packages/shared/src/searchRanking.ts > search_ranking.json
const { scoreQueryMatch, scoreSubsequenceMatch, normalizeSearchQuery } = await import(process.argv[2]);

const values = [
  "new thread",
  "new-thread in alpha",
  "src/app/main.rs",
  "settings: keybindings",
  "Fix the parser",
  "parse errors",
  "gpt-5-codex",
  "claude opus 4",
  "toggle sidebar",
  "ünïcode título",
  "a",
  "",
];
const queries = ["new", "thr", "nt", "main", "pars", "codex", "opus", "side", "tit", "a", "xyz", "gpt5", "ke"];
const profiles = {
  palette: { exactBase: 0, prefixBase: 2, boundaryBase: 4, includesBase: 6, fuzzyBase: 100, boundaryMarkers: [" ", "-", "_", "/"] },
  paths: { exactBase: 0, prefixBase: 1, boundaryBase: 2, includesBase: 3, boundaryMarkers: ["/", "-", "_", "."] },
  ignorePosition: { exactBase: 0, prefixBase: 2, includesBase: 6, fuzzyBase: 100, ignorePosition: true },
};

const scores = [];
for (const [profile, options] of Object.entries(profiles)) {
  for (const raw of values) {
    for (const q of queries) {
      const value = normalizeSearchQuery(raw);
      scores.push({ profile, value, query: q, score: scoreQueryMatch({ value, query: q, ...options }) });
    }
  }
}
const subsequences = [];
for (const value of values.map((v) => normalizeSearchQuery(v))) {
  for (const query of queries) {
    for (const ignorePosition of [false, true]) {
      subsequences.push({ value, query, ignorePosition, score: scoreSubsequenceMatch(value, query, { ignorePosition }) });
    }
  }
}
console.log(JSON.stringify({ profiles, scores, subsequences }));
