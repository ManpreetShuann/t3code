// Read the chat markdown and code-surface measurements out of the original's
// apps/web/src/index.css, in logical pixels at the 16px root, as the fixture
// desktop/src/app/chat/fixtures/markdown_css.json.
//
//   node tools/chat_css_tokens.mjs <t3code-original root> > desktop/src/app/chat/fixtures/markdown_css.json
//
// Every entry names the selector and property it reads; a selector that is
// not found fails the script, so a restyled original is noticed.
import { readFileSync } from "node:fs";
import { join } from "node:path";

const root = process.argv[2];
if (!root) throw new Error("usage: chat_css_tokens.mjs <original root>");
const css = readFileSync(join(root, "apps/web/src/index.css"), "utf8");

function blocks(selector) {
  const needle = `\n${selector} {`;
  const found = [];
  for (let at = css.indexOf(needle); at >= 0; at = css.indexOf(needle, at + 1)) {
    const start = at + needle.length;
    found.push(css.slice(start, css.indexOf("\n}", start)));
  }
  if (found.length === 0) throw new Error(`selector not found: ${selector}`);
  return found;
}

function px(value) {
  const match = /^(-?[\d.]+)(rem|px|em)?$/.exec(value.trim());
  if (!match) throw new Error(`not a length: ${value}`);
  const n = Number(match[1]);
  return match[2] === "rem" ? n * 16 : n;
}

function declaration(selector, property) {
  for (const body of blocks(selector)) {
    const match = new RegExp(`(?:^|[;\\s])${property}:\\s*([^;]+);`).exec(body);
    if (match) return match[1].trim();
  }
  throw new Error(`${selector} has no ${property}`);
}

function pair(selector, property) {
  return declaration(selector, property)
    .split(/\s+/)
    .map(px);
}

const out = {};
out.heading_margin = declaration(":is(.chat-markdown, .composer-tiptap) h1,\n:is(.chat-markdown, .composer-tiptap) h2,\n:is(.chat-markdown, .composer-tiptap) h3,\n:is(.chat-markdown, .composer-tiptap) h4,\n:is(.chat-markdown, .composer-tiptap) h5,\n:is(.chat-markdown, .composer-tiptap) h6", "margin")
  .split(/\s+/)
  .map(px);
out.heading_weight = Number(
  declaration(":is(.chat-markdown, .composer-tiptap) h1,\n:is(.chat-markdown, .composer-tiptap) h2,\n:is(.chat-markdown, .composer-tiptap) h3,\n:is(.chat-markdown, .composer-tiptap) h4,\n:is(.chat-markdown, .composer-tiptap) h5,\n:is(.chat-markdown, .composer-tiptap) h6", "font-weight"),
);
out.heading_line_height = Number(
  declaration(":is(.chat-markdown, .composer-tiptap) h1,\n:is(.chat-markdown, .composer-tiptap) h2,\n:is(.chat-markdown, .composer-tiptap) h3,\n:is(.chat-markdown, .composer-tiptap) h4,\n:is(.chat-markdown, .composer-tiptap) h5,\n:is(.chat-markdown, .composer-tiptap) h6", "line-height"),
);
out.h1 = px(declaration(":is(.chat-markdown, .composer-tiptap) h1", "font-size"));
out.h2 = px(declaration(":is(.chat-markdown, .composer-tiptap) h2", "font-size"));
out.h3 = px(declaration(":is(.chat-markdown, .composer-tiptap) h3", "font-size"));
out.h4 = px(
  declaration(
    ":is(.chat-markdown, .composer-tiptap) h4,\n:is(.chat-markdown, .composer-tiptap) h5,\n:is(.chat-markdown, .composer-tiptap) h6",
    "font-size",
  ),
);
out.block_margin = px(
  declaration(
    ".chat-markdown p,\n.chat-markdown ul,\n.chat-markdown ol,\n.chat-markdown blockquote,\n.chat-markdown pre,\n.chat-markdown .chat-markdown-table-container,\n.composer-tiptap ul,\n.composer-tiptap ol",
    "margin",
  ).split(/\s+/)[0],
);
out.list_gutter = px(declaration(":is(.chat-markdown, .composer-tiptap) ul", "padding-inline-start"));
out.list_item_gap = px(declaration(".chat-markdown li + li", "margin-top"));
out.inline_code_radius = px(declaration(".chat-markdown :not(pre) > code", "border-radius"));
out.inline_code_padding = pair(".chat-markdown :not(pre) > code", "padding");
out.inline_code_size_em = Number(declaration(".chat-markdown :not(pre) > code", "font-size").replace("em", ""));
out.strong_weight = Number(declaration(".chat-markdown strong", "font-weight"));
out.pre_radius = px(declaration(".chat-markdown pre", "border-radius"));
out.pre_padding = pair(".chat-markdown pre", "padding");
out.quote_gutter = px(
  declaration(":is(.chat-markdown, .composer-tiptap) blockquote", "padding-inline-start"),
);
out.table_font_size = px(declaration(".chat-markdown table", "font-size"));
out.table_cell_padding = pair(".chat-markdown th,\n.chat-markdown td", "padding");
out.table_header_weight = Number(declaration(".chat-markdown thead th", "font-weight"));
out.table_cell_max_width = px(declaration(".chat-markdown :is(th, td)", "max-width"));

console.log(JSON.stringify(out, null, 2));
