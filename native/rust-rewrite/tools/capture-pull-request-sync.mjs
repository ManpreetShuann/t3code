// Capture what the original's PullRequestSyncReactor sends the orchestrator for a given set of
// threads and host answers, so `tests/pull_request_poller.rs` compares the Rust poller's
// commands against the real sweep. The reactor is built exactly as the original builds it, over
// fake services: a projection that lists the scenario's threads, a pull request service that
// answers the scenario's summaries and stacks, and an orchestrator that records each command.
// Run from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-pull-request-sync.mjs \
//     native/rust-rewrite/server/fixtures/pull-request-sync-capture.json \
//     native/rust-rewrite/server/fixtures/pull-request-sibling-urls.json
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const src = (path) => import(pathToFileURL(`${server}/src/${path}`).href);
const require = createRequire(`${server}/package.json`);
const pkg = (name) => import(pathToFileURL(require.resolve(name)).href);

const Effect = await pkg("effect/Effect");
const Layer = await pkg("effect/Layer");
const Stream = await pkg("effect/Stream");
const SecureRandom = await pkg("effect/crypto/SecureRandom");
const { sourceControlDefinitions } = await src("sourceControl/sourceControlDefinitions.ts");
const Reactor = await src("orchestration-v2/PullRequestSyncReactor.ts");
const Orchestrator = await src("orchestration-v2/Orchestrator.ts");
const ProjectionStore = await src("orchestration-v2/ProjectionStore.ts");
const PullRequestService = await src("pullRequest/PullRequestService.ts");
const GitManager = await src("git/GitManager.ts");

const PROJECT = "project-1";
const THREAD = "thread-1";
const minute = 60_000;
const now = Date.now();
const at = (ms) => new Date(ms).toISOString();

const summary = (number, overrides = {}) => ({
  provider: "github",
  projectId: PROJECT,
  repository: "o/r",
  number,
  title: "Port the engine",
  url: `https://github.com/o/r/pull/${number}`,
  state: "open",
  isDraft: false,
  headBranch: `feature/${number}`,
  baseBranch: "main",
  closedAt: null,
  mergedAt: null,
  updatedAt: at(now - 5 * minute),
  observedAt: 1,
  author: { login: "octo", name: null, avatarUrl: "https://avatars.githubusercontent.com/u/1" },
  additions: 3,
  deletions: 1,
  changedFiles: 2,
  reviewDecision: null,
  checksState: "passing",
  mergeability: "mergeable",
  ...overrides,
});

const link = (number, overrides = {}) => ({
  host: "github.com",
  repository: "o/r",
  number,
  url: `https://github.com/o/r/pull/${number}`,
  source: "manual",
  linkedAt: at(now - 60 * minute),
  snapshot: null,
  stack: null,
  ...overrides,
});

const snapshotOf = (value, overrides = {}) => {
  const { provider, projectId, repository, number, url, observedAt, ...fields } = value;
  return { ...fields, syncedAt: at(now - 2 * minute), ...overrides };
};

const thread = (links, overrides = {}) => ({
  id: THREAD,
  projectId: PROJECT,
  lineage: { relationshipToParent: null },
  settledOverride: null,
  settledAt: null,
  pullRequests: links,
  ...overrides,
});

// What the provider answers without details: the layers carry no titles.
const layers = (numbers) =>
  numbers.map((number) => ({
    number,
    headBranch: `feature/${number}`,
    state: "open",
  }));
const stackOf = (numbers) => ({
  id: "stack-1",
  number: numbers[0],
  url: `https://github.com/o/r/pull/${numbers[0]}`,
  base: "main",
  layers: layers(numbers),
});

const open12 = summary(12);
const scenarios = [
  { label: "an unsynced link", threads: [thread([link(12)])], summaries: { 12: open12 } },
  {
    label: "an unchanged answer",
    threads: [thread([link(12, { snapshot: snapshotOf(open12) })])],
    summaries: { 12: open12 },
  },
  {
    label: "a changed title",
    threads: [thread([link(12, { snapshot: snapshotOf(open12, { title: "Old title" }) })])],
    summaries: { 12: open12 },
  },
  {
    label: "github's unknown mergeability keeps the known one",
    threads: [thread([link(12, { snapshot: snapshotOf(open12) })])],
    summaries: { 12: summary(12, { mergeability: "unknown" }) },
  },
  {
    label: "unknown mergeability after an update is recorded",
    threads: [thread([link(12, { snapshot: snapshotOf(open12) })])],
    summaries: { 12: summary(12, { mergeability: "unknown", updatedAt: at(now - minute) }) },
  },
  {
    label: "the host's own address for the pull request",
    threads: [
      thread([link(12, { url: "https://github.com/o/r/pull/12/files", snapshot: snapshotOf(open12) })]),
    ],
    summaries: { 12: open12 },
  },
  {
    label: "a rotating ghe avatar token is not a change",
    threads: [
      thread([
        link(12, {
          host: "octo.ghe.com",
          url: "https://octo.ghe.com/o/r/pull/12",
          snapshot: snapshotOf(summary(12, { author: { login: "octo", name: null, avatarUrl: "https://octo.ghe.com/a.png?token=one&s=40" } })),
        }),
      ]),
    ],
    summaries: {
      12: summary(12, {
        url: "https://octo.ghe.com/o/r/pull/12",
        author: { login: "octo", name: null, avatarUrl: "https://octo.ghe.com/a.png?token=two&s=40" },
      }),
    },
    provider: "github",
  },
  {
    label: "a merged pull request",
    threads: [thread([link(12, { snapshot: snapshotOf(open12) })])],
    summaries: { 12: summary(12, { state: "merged", mergedAt: at(now - minute), updatedAt: at(now - minute) }) },
  },
  {
    label: "a closed pull request without a closing time",
    threads: [thread([link(12, { snapshot: snapshotOf(open12) })])],
    summaries: { 12: summary(12, { state: "closed", closedAt: undefined, updatedAt: at(now - minute) }) },
  },
  {
    label: "a stack links its other layers and records the stack",
    threads: [thread([link(10)])],
    summaries: { 10: summary(10) },
    stacks: { 10: stackOf([10, 11, 12]) },
  },
  {
    label: "a stack layer the thread already holds is not linked again",
    threads: [thread([link(10), link(11)])],
    summaries: { 10: summary(10), 11: summary(11) },
    stacks: { 10: stackOf([10, 11]), 11: stackOf([10, 11]) },
  },
  {
    label: "a dismissed stack layer is never linked again",
    threads: [thread([link(10), link(11, { source: "stack-dismissed" })])],
    summaries: { 10: summary(10) },
    stacks: { 10: stackOf([10, 11]) },
  },
  {
    label: "a settled thread gets snapshots without new stack links",
    threads: [thread([link(10)], { settledOverride: "settled" })],
    summaries: { 10: summary(10) },
    stacks: { 10: stackOf([10, 11]) },
    requested: [10],
  },
  {
    label: "a host with no stack records none",
    threads: [thread([link(10)])],
    summaries: { 10: summary(10, { stack: null }) },
  },
  {
    label: "two threads linking one pull request each get a sync",
    threads: [thread([link(12)]), thread([link(12)], { id: "thread-2" })],
    summaries: { 12: open12 },
  },
];

// A random source that numbers its uuids, so the command ids are the same on every run.
const dispatched = [];
const run = (scenario) => {
  let uuids = 0;
  const engine = Layer.succeed(Orchestrator.OrchestratorV2, {
    dispatch: (command) => Effect.sync(() => void dispatched.push(command)),
    streamDomainEvents: Stream.never,
  });
  const projections = Layer.succeed(ProjectionStore.ProjectionStoreV2, {
    getThreadsWithPullRequests: () => Effect.succeed(scenario.threads),
  });
  const pullRequests = Layer.succeed(PullRequestService.PullRequestService, {
    invalidate: () => Effect.void,
    summary: (ref) => Effect.succeed(scenario.summaries[ref.number]),
    stack: (ref) => Effect.succeed(scenario.stacks?.[ref.number] ?? null),
    batchesReads: () => Effect.succeed(false),
    withSharedProjectReads: (effect) => effect,
    subscribeStateChanges: Effect.succeed(Stream.never),
  });
  const git = Layer.succeed(GitManager.GitManager, {
    subscribePullRequestStateChanges: Effect.succeed(Stream.never),
  });
  const random = Layer.succeed(SecureRandom.SecureRandom, {
    uuidV4: () => Effect.sync(() => `uuid-${++uuids}`),
  });
  return Effect.gen(function* () {
    const reactor = yield* Reactor.make;
    yield* reactor.start();
    for (const number of scenario.requested ?? []) {
      yield* reactor.requestSync({ host: "github.com", repository: "o/r", number });
    }
    yield* Effect.sleep("150 millis");
    yield* reactor.drain;
  }).pipe(
    Effect.provide(Layer.mergeAll(engine, projections, pullRequests, git, random)),
    Effect.scoped,
  );
};

const results = [];
for (const scenario of scenarios) {
  dispatched.length = 0;
  const before = Date.now();
  await Effect.runPromise(run(scenario));
  results.push({
    label: scenario.label,
    now: before,
    threads: scenario.threads,
    summaries: scenario.summaries,
    stacks: scenario.stacks ?? {},
    requested: scenario.requested ?? [],
    dispatched: JSON.parse(JSON.stringify(dispatched)),
  });
}
writeFileSync(process.argv[2], `${JSON.stringify(results, null, 2)}\n`);
console.log(`captured ${results.length} scenarios`);

// `siblingChangeRequestUrl` is private to the reactor, so its two lines are repeated here over
// the same registry: another layer of the stack `url` belongs to, in its host's canonical shape.
const siblingUrls = [
  "https://github.com/o/r/pull/10",
  "https://github.com/o/r/pull/10/files?x=1#top",
  "https://github.example.com:8443/org/repo/pull/10",
  "https://octo.ghe.com/o/r/pull/10",
  "https://gitlab.com/group/sub/project/-/merge_requests/10",
  "https://bitbucket.org/o/r/pull-requests/10",
  "https://codeberg.org/o/r/pulls/10",
  "https://gitcafe.dev/o/r/pulls/10",
  "https://dev.azure.com/org/project/_git/repo/pullrequest/10",
  "https://bitbucket.example.com/projects/PRJ/repos/repo/pull-requests/10",
  "https://source.tanstack.com/o/r/pull/10",
  "https://origin.cursor.com/codebase/o/r/pull/10",
  "https://example.com/not/a/pull-request",
].flatMap((url) =>
  [11, 0, 1.5].map((number) => {
    const parsed = sourceControlDefinitions.parseChangeRequestUrl(url);
    const sibling =
      !Number.isSafeInteger(number) || number < 1 || parsed === null
        ? null
        : parsed.definition.changeRequestUrl({
            host: parsed.link.host,
            repository: parsed.link.repository,
            number,
            webUrl: parsed.link.repositoryUrl,
          });
    return { url, number, sibling };
  }),
);
writeFileSync(process.argv[3], `${JSON.stringify(siblingUrls, null, 2)}\n`);
