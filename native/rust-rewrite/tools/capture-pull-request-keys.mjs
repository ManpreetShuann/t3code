// Capture the original's thread pull request identity over a corpus, for
// server/fixtures/pull-request-keys.json. Run from the original's apps/server:
//   node <this file> <output path>
import { writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { resolve } from "node:path";

const server = process.cwd();
const keys = await import(pathToFileURL(resolve(server, "src/sourceControl/threadPullRequests.ts")).href);
const { sourceControlDefinitions } = await import(
  pathToFileURL(resolve(server, "src/sourceControl/sourceControlDefinitions.ts")).href
);
const { canonicalizeGitCafePullRequestUrl } = await import(
  pathToFileURL(resolve(server, "../../packages/source-control-definitions/src/registry.ts")).href
);

const urls = [
  "https://github.com/T3Tools/T3Code/pull/42",
  "https://github.com/t3tools/t3code/pull/42/files?x=1#top",
  "https://github.com/t3tools/t3code/pull/0",
  "https://github.com/t3tools/t3code/pull/007",
  "https://github.com/t3tools/t3code/pull/9007199254740991",
  "https://github.com/t3tools/t3code/pull/9007199254740992",
  "https://github.com/t3tools/t3code/pulls/42",
  "https://github.example.com:8443/org/repo/pull/5",
  "https://GHE.Example.COM/Org/Repo/pull/5",
  "https://github.com/a%20(b)/c%C3%84/pull/3",
  "https://github.com/a%2/c/pull/3",
  "https://github.com/a%ZZ/c/pull/3",
  "https://github.com/a b/c/pull/3",
  "https://github.com/@owner/repo/pull/3",
  "https://github.com/t3tools/t3code/pull/42abc",
  "http://github.com/t3tools/t3code/pull/1",
  "ftp://github.com/t3tools/t3code/pull/1",
  "github.com/t3tools/t3code/pull/1",
  "not a url",
  "https://bücher.example/owner/repo/pull/7",
  "https://[::1]:8080/owner/repo/pull/7",
  "https://user:pw@github.com/owner/repo/pull/7",
  "https://gitlab.com/group/sub/project/-/merge_requests/12",
  "https://gitlab.example.com:8443/Group/Project/-/merge_requests/12/diffs",
  "https://gitlab.com/group/project/-/merge_requests/0",
  "https://git.cafe/owner/repo/pull/9",
  "https://git.cafe/Owner/Repo/pulls/9",
  "https://staging.git.cafe/owner/repo/pulls/9/files",
  "https://git.cafe/owner/repo/pulls/x",
  "https://source.tanstack.com/@tanstack/router/pull/11",
  "https://source.tanstack.com/%40TanStack/Router.private/pull/11",
  "https://source.tanstack.com/tanstack/query/pull/11",
  "https://cursor.com/codebase/Owner/Repo/pull/4",
  "https://www.cursor.com/codebase/owner/repo/pull/4/files",
  "https://cursor.com/owner/repo/pull/4",
  "https://dev.azure.com/org/project/_git/repo/pullrequest/77",
  "https://dev.azure.com/org/_git/repo/pullrequest/77",
  "https://org.visualstudio.com/DefaultCollection/project/_git/repo/pullrequest/77",
  "https://tfs.example.com:8080/tfs/Collection/Project/_git/Repo/pullrequest/77",
  "https://dev.azure.com/org/my%20project/_git/my%20repo/pullrequest/77",
  "https://codeberg.org/owner/repo/pulls/3",
  "https://gitea.example.com:3000/Owner/Repo/pulls/3",
  "https://forge.example.com/sub/path/owner/repo/pulls/3",
  "https://bitbucket.org/workspace/repo/pull-requests/8",
  "https://bitbucket.org/Workspace/Repo/pull-requests/8/overview",
  "https://bitbucket.example.com/projects/PROJ/repos/Repo/pull-requests/8/overview",
  "https://git.example.com:7990/bitbucket/users/Alice/repos/repo/pull-requests/8",
  "https://bitbucket.example.com/projects/PROJ/repos/repo/pull-requests/0",
  "https://example.com/owner/repo/pull-requests/8",
  "https://example.com/owner/repo/pull/8",
  "https://example.com/owner/repo/pulls/8",
  "https://example.com/a/b/c/pull/8",
];

const keySources = [
  { host: "github.com", repository: "T3Tools/T3Code", number: 42 },
  { host: " GitHub.com ", repository: " t3tools/t3code ", number: 42 },
  { host: "github.com", repository: "a (b)/cä", number: 3 },
  { host: "github.com", repository: "a%20(b)/c%C3%84", number: 3 },
  { host: "github.com", repository: "a%ZZ/c", number: 3 },
  { host: "gitea.example.com", repository: "owner/repo", number: 3, url: "https://gitea.example.com:3000/owner/repo/pulls/3" },
  { host: "gitea.example.com", repository: "owner/other", number: 3, url: "https://gitea.example.com:3000/owner/repo/pulls/3" },
  { host: "gitea.example.com", repository: "owner/repo", number: 4, url: "https://gitea.example.com:3000/owner/repo/pulls/3" },
  { host: "gitea.example.com", repository: "owner/repo", number: 3, authority: "gitea.example.com:4000", url: "https://gitea.example.com:3000/owner/repo/pulls/3" },
  { host: "altssh.gitlab.com", repository: "group/project", number: 1 },
  { host: "ssh.bitbucket.org", repository: "ws/repo", number: 1 },
  { host: "altssh.bitbucket.org", repository: "ws/repo/extra", number: 1 },
  { host: "ssh.dev.azure.com", repository: "v3/org/project/repo", number: 1 },
  { host: "org.visualstudio.com", repository: "DefaultCollection/project/_git/repo", number: 1 },
  { host: "org.visualstudio.com", repository: "_git/repo", number: 1 },
  { host: "dev.azure.com", repository: "org/_git/repo", number: 1 },
  { host: "dev.azure.com", repository: "org/DefaultCollection/_git/repo", number: 1 },
  { host: "source.tanstack.com", repository: "@tanstack/router.private", number: 2 },
  { host: "Source.TanStack.com", repository: "%40TanStack/Router", number: 2 },
  { host: "origin.cursor.com", repository: "Owner/Repo", number: 4, url: "https://cursor.com/codebase/owner/repo/pull/4" },
  { host: "bitbucket.example.com", repository: "proj/repo", number: 8, url: "https://bitbucket.example.com:7990/projects/PROJ/repos/repo/pull-requests/8" },
  { host: "nohost", repository: "single", number: 1 },
];

const legacy = [
  ...urls.map((url) => ({ repository: "Owner/Repo", number: 42, url })),
  { repository: " Owner/Repo ", number: 12, url: "https://gitlab.example.com:8443/Group/Project/-/merge_requests/12/diffs" },
  { repository: "org/project/_git/repo", number: 77, url: "https://dev.azure.com/org/project/_git/repo/pullrequest/77" },
  { repository: "project/_git/repo", number: 77, url: "https://org.visualstudio.com/DefaultCollection/project/_git/repo/pullrequest/77" },
  { repository: "ws/repo", number: 8, url: "https://bitbucket.org/ws/repo/pull-requests/8" },
  { repository: "tanstack/router", number: 11, url: "https://source.tanstack.com/@tanstack/router.private/pull/11" },
  { repository: "x/y", number: 1, url: "mailto:someone@example.com" },
  { repository: "x/y", number: 1, url: "file:///tmp/x" },
];

const parse = (url) => {
  const link = sourceControlDefinitions.parseChangeRequestUrl(url)?.link ?? null;
  if (link === null) return null;
  const { repositoryUrl: _, ...rest } = link;
  return rest;
};

const fixture = {
  parse: urls.map((url) => ({ url, link: parse(url) })),
  canonicalRepositoryKey: [
    ...keySources.map((s) => `${s.host.trim().toLowerCase()}/${s.repository.trim().toLowerCase()}`),
    "nohost",
    "dev.azure.com/org/defaultcollection/_git/repo",
  ].map((key) => ({ key, canonical: sourceControlDefinitions.canonicalRepositoryKey(key) })),
  normalize: keySources.map((source) => ({ source, key: keys.normalizeThreadPullRequestKey(source) })),
  legacy: legacy.map((linked) => ({ linked, key: keys.legacyThreadPullRequestKey(linked) })),
  gitcafe: urls.map((url) => ({ url, canonical: canonicalizeGitCafePullRequestUrl(url) })),
};
writeFileSync(process.argv[2], `${JSON.stringify(fixture, null, 2)}\n`);
console.log(`Captured ${Object.values(fixture).reduce((n, list) => n + list.length, 0)} pull request key cases.`);
