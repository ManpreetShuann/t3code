// Regenerates palette_search.json from the original ranking:
//   node gen-palette-search.mjs /path/to/t3code/packages/shared/src/paletteSearch.ts > palette_search.json
const m = await import(process.argv[2]);

const termSets = [
  ["New thread"],
  ["Open settings", "preferences", "config"],
  ["Toggle sidebar", "hide", "show"],
  ["VS Code settings"],
  ["Fix the parser", "alpha", "main"],
  ["Parse errors in lexer"],
  ["GitHub integration", "pull requests", "pr"],
  ["Don't stop"],
  ["Café Tools"],
  ["JSONSchema validator"],
  ["第一章 概要"],
  ["Pull requests", "pr", "merge request"],
  ["Keybindings", "shortcuts", "hotkeys"],
  ["src/app/main.rs"],
  ["t3code desktop"],
];
const queries = [
  "new", "thr", "new thread", "nwe", "setings", "pref", "sidebar", "tog sid", "vscode", "vs code", "code's",
  "the parser", "fix parser", "pars", "parse", "githbu", "pr", "pull", "dont", "cafe", "json", "schema", "章",
  "概要", "\"new thread\"", "\"thread new\"", "\"fix the\"", "main.rs", ".rs", "t3c", "key", "short", "xyz", "a", "in", "of the",
];
const scores = [];
for (const terms of termSets) {
  for (const raw of queries) {
    const query = m.foldSearchQuery(raw);
    for (const typos of [false, true]) {
      const r = query ? m.scoreSearchTerms(query, terms, { typos }) : null;
      scores.push({ terms, query: raw, folded: query, typos, match: r });
    }
  }
}
const folds = ["  Hello   World ", "\"Quoted Phrase\"", "'single'", "ÉCOLE Ñandú", "Łódź Øre", "It’s", ""].map((q) => ({ query: q, folded: m.foldSearchQuery(q) }));

const items = termSets.map((terms) => ({ terms }));
const rankings = [];
for (const raw of ["new", "set", "pars", "pr", "githbu", "side", "in the", "code"]) {
  const query = m.foldSearchQuery(raw);
  const ranked = m.rankSearchItems(items, (item, options) => m.scoreSearchTerms(query, item.terms, options));
  rankings.push({ query: raw, order: ranked.map((r) => items.indexOf(r.item)) });
}
const paths = ["/Users/julius/code/app", "/home/me/work/repo", "/root/x", "/var/home/a/b/c", "/mnt/c/Users/a/b/c", "C:\\Users\\a\\proj", "/srv/data/x", "/"]
  .map((p) => ({ path: p, term: m.projectSearchPathTerm(p) }));
console.log(JSON.stringify({ scores, folds, items, rankings, paths }));
