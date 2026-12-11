// Resolve the code-surface colours the original chat paints, as the JSON
// fixture desktop/src/app/chat/fixtures/syntax_tokens.json.
//
//   node tools/chat_syntax_tokens.mjs <t3code-original root> > desktop/src/app/chat/fixtures/syntax_tokens.json
//
// Sources: node_modules/@pierre/theme/themes/pierre-{dark,light}.json (the
// themes lib/diffRendering.ts DIFF_THEME_NAMES selects) and the light
// darkening in apps/web/src/lib/readableSyntaxTheme.ts, reproduced below.
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const root = process.argv[2];
if (!root) throw new Error("usage: chat_syntax_tokens.mjs <original root>");
const pnpm = join(root, "node_modules/.pnpm");
const pierre = readdirSync(pnpm).find((name) => name.startsWith("@pierre+theme@"));
const themes = join(pnpm, pierre, "node_modules/@pierre/theme/themes");
const load = (name) => JSON.parse(readFileSync(join(themes, `${name}.json`), "utf8"));

const MIN_CONTRAST = 4.5;
const DARKEST_SURFACE_LUMINANCE = 0.69;
const FURTHER_COLORS = new Set(["#1ca1c7", "#636363", "#1a85d4"]);
const FURTHER_MIN_CONTRAST = 6;
const lum = (c) => {
  const v = c / 255;
  return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
};
const contrast = (rgb) => {
  const [r, g, b] = rgb.map(lum);
  return (DARKEST_SURFACE_LUMINANCE + 0.05) / (0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05);
};
function readable(color) {
  const min = FURTHER_COLORS.has(color.toLowerCase()) ? FURTHER_MIN_CONTRAST : MIN_CONTRAST;
  const match = /^#([0-9a-f]{6})([0-9a-f]{2})?$/i.exec(color);
  if (!match) return color;
  let rgb = [0, 2, 4].map((s) => Number.parseInt(match[1].slice(s, s + 2), 16));
  if (contrast(rgb) >= min) return color;
  while (contrast(rgb) < min) rgb = rgb.map((c) => Math.floor(c * 0.96));
  return `#${rgb.map((c) => c.toString(16).padStart(2, "0")).join("")}${match[2] ?? ""}`;
}

const CLASSES = {
  comment: "comment",
  string: "string",
  number: "constant.numeric",
  constant: "constant",
  language_constant: "constant.language",
  keyword: "keyword",
  storage: "storage",
  function: "entity.name.function",
  type: "entity.name.type",
  variable: "variable",
  parameter: "variable.parameter",
  operator: "keyword.operator",
  punctuation: "punctuation",
  decorator: "meta.decorator",
};

function resolve(theme, adjust) {
  const out = {
    background: theme.colors["editor.background"],
    foreground: theme.colors["editor.foreground"],
  };
  for (const [name, scope] of Object.entries(CLASSES)) {
    const entry = theme.tokenColors.find((t) =>
      (Array.isArray(t.scope) ? t.scope : [t.scope]).includes(scope),
    );
    if (!entry) throw new Error(`no ${scope} in ${theme.name}`);
    out[name] = adjust(entry.settings.foreground);
  }
  return out;
}

console.log(
  JSON.stringify(
    { dark: resolve(load("pierre-dark"), (c) => c), light: resolve(load("pierre-light"), readable) },
    null,
    2,
  ),
);
