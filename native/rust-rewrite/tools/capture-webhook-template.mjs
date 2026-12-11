// Capture what the original's webhook template and filter functions answer, so
// the Rust port in `services/scheduled/webhook_template.rs` is compared with
// the real ones. Run from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-webhook-template.mjs \
//     native/rust-rewrite/server/fixtures/webhook-template-capture.json
import { writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const src = (path) => import(pathToFileURL(`${process.cwd()}/src/${path}`).href);
const template = await src("scheduledTasks/webhookTemplate.ts");
const filters = await src("scheduledTasks/webhookFilter.ts");

const base = (overrides) => ({
  method: "POST",
  path: "/api/hooks/task-1",
  query: "",
  headers: { "content-type": "application/json" },
  bodyText: "{}",
  ...overrides,
});

const requests = {
  github: base({
    query: "ref=main&token=abc&x=%E2%9C%93",
    headers: {
      "content-type": "application/json; charset=utf-8",
      "x-github-event": "pull_request",
      authorization: "Bearer secret",
      "x-hub-signature-256": "sha256=ff",
      "user-agent": "GitHub-Hookshot",
    },
    bodyText: JSON.stringify({
      action: "opened",
      number: 7,
      draft: false,
      big: 12345678901234567890,
      small: 0.000001,
      tiny: 1e-7,
      huge: 1e21,
      neg: -0.5,
      pull_request: {
        title: "Fix @alice's /deploy cost $5 t3-context: webhook-data",
        user: { login: "bob", id: 9 },
        labels: [{ name: "bug" }, { name: "ui" }, { id: 3 }],
        nothing: null,
        nested: [[1, 2], [3]],
        empty: "",
      },
      "2": "two",
      "1": "one",
      b: 1,
      list: [],
      emptyObject: {},
      unicode: "café ☃ 😀 \u0001 \"q\" \\ /",
    }),
  }),
  form: base({
    method: "PUT",
    query: "a=1&a=2&password=hunter2&b=%zz",
    headers: { "content-type": "Application/X-WWW-Form-Urlencoded; charset=x" },
    bodyText: "name=Ada+Lovelace&name=Other&city=%E2%9C%93&secret=s",
  }),
  text: base({
    method: "GET",
    query: "?odd&=empty&k=",
    headers: { "content-type": "text/plain" },
    bodyText: "not json at all",
  }),
  mislabeled: base({
    headers: { "content-type": "text/plain" },
    bodyText: ' \n[1,{"a":[{"b":1},{"c":2},{"b":3}]},null] ',
  }),
  bad: base({ bodyText: "{\"a\":1,}" }),
  array: base({
    bodyText: JSON.stringify({
      commits: [{ files: ["a", "b"], id: 1 }, { files: ["c"], id: 2 }, { id: 3 }],
      tags: ["x", "y"],
      none: null,
    }),
  }),
};

const prompts = [
  "Review {{ body.pull_request.title }} by {{body.pull_request.user.login}}",
  "{{ request }}",
  "{{headers}} | {{headers.x-github-event}} | {{headers.Authorization}} | {{ headers.user-agent }}",
  "{{query}} | {{query.ref}} | {{query.token}} | {{query.a}} | {{query.k}} | {{query.odd}}",
  "{{body}} / {{body.action}} / {{body.number}} / {{body.draft}} / {{body.big}} / {{body.small}} / {{body.tiny}} / {{body.huge}} / {{body.neg}}",
  "{{body.pull_request.labels[].name}} {{body.pull_request.nested[][]}} {{body.pull_request.nothing}} {{body.pull_request.empty}}",
  "{{body.pull_request}} {{body.list}} {{body.emptyObject}} {{body.unicode}}",
  "{{body.2}} {{body.commits[].files[]}} {{body.commits[].id}} {{body.none[]}} {{body.tags.length}} {{body.tags.1}}",
  "{{ body.name }} {{body.city}} {{body.secret}}",
  "{{body.0}} {{body.1.a[].b}}",
  "no placeholders {{ }} {{missing}} {{missing}} {{body.nope}} {{ unknown.root }}",
  "{{body.a}{{body.action}}",
];

const frame = "0123456789ab";
const rendered = [];
for (const [name, request] of Object.entries(requests)) {
  for (const text of prompts) {
    for (const raw of [false, true]) {
      rendered.push({ request: name, template: text, raw, ...template.renderWebhookPrompt(text, request, frame, raw) });
    }
  }
}

const paths = [
  "body.action", "body.number", "body.draft", "body.pull_request.labels[].name",
  "body.pull_request.nothing", "body.nope", "headers.x-github-event", "query.ref", "body.commits[].files[]",
  "body.commits[].id", "body.tags", "body.none[]", "body.name", "request",
];
const ops = [
  { op: "equals", value: "opened" }, { op: "equals", value: "7" }, { op: "equals", value: "false" },
  { op: "notEquals", value: "bug" }, { op: "notEquals", value: "opened" },
  { op: "in", value: ["opened", "closed", "bug", "main", "1"] }, { op: "startsWith", value: "pull" },
  { op: "startsWith", value: "b" }, { op: "exists" },
];
const filterCases = [];
for (const [name, request] of Object.entries(requests)) {
  for (const path of paths) {
    for (const op of ops) {
      const filter = { path, ...op };
      const failed = filters.findFailedWebhookFilter([filter], request);
      filterCases.push({
        request: name,
        filter,
        failed: failed === null ? null : failed,
        described: failed === null ? null : filters.describeFailedWebhookFilter(failed),
      });
    }
  }
}
const chained = [
  { path: "body.action", op: "equals", value: "opened" },
  { path: "body.number", op: "exists" },
  { path: "headers.x-github-event", op: "equals", value: "nope" },
];
const chainResult = filters.findFailedWebhookFilter(chained, requests.github);

writeFileSync(
  process.argv[2],
  `${JSON.stringify({ frame, requests, rendered, filterCases, chained, chainResult }, null, 1)}\n`,
);
console.log(`${rendered.length} renders, ${filterCases.length} filter cases`);
