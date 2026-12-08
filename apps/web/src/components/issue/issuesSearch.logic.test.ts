import { describe, expect, it } from "vite-plus/test";
import { EnvironmentId, ProjectId } from "@t3tools/contracts";

import { issueListPreferences } from "./issueListPreferences";
import { issueListTargets, issuesSearchFromUrl } from "./issuesSearch.logic";

describe("issueListPreferences", () => {
  it("preserves and bounds each issue filter without splitting graphemes", () => {
    const long = `${"a".repeat(199)}😀 rest`;
    const bounded = "a".repeat(199);
    expect(
      issueListPreferences({
        who: "all",
        status: "open",
        host: long,
        q: long,
        label: [long],
        issueType: [long],
        states: [long],
        assigneeId: long,
        assignee: long,
      }),
    ).toEqual({
      who: "all",
      status: "open",
      host: bounded,
      q: bounded,
      label: [bounded],
      issueType: [bounded],
      states: [bounded],
      assigneeId: bounded,
      assignee: bounded,
    });
  });
});

describe("issuesSearchFromUrl", () => {
  it("replaces a malformed filter instead of letting the raw value through", () => {
    // The router lays the validated keys over the raw search, so a key left out keeps its raw value.
    const raw = { label: true, order: "oldest", assignee: "   ", host: true };
    const search = { ...raw, ...issuesSearchFromUrl(raw) };
    expect(search.host).toBeUndefined();
    expect(search.label).toBeUndefined();
    expect(search.assignee).toBeUndefined();
    expect(search.order).toBeUndefined();
    expect(issuesSearchFromUrl({ label: "bug" }).label).toEqual(["bug"]);
    expect(issuesSearchFromUrl({ label: ["bug", " ui "], order: "created" })).toMatchObject({
      label: ["bug", "ui"],
      order: "created",
    });
    expect(
      issuesSearchFromUrl({
        who: "assigned-or-authored",
        issueType: [" Bug ", "Task"],
        states: ["In Review", " Done "],
        assignee: "Avery",
        assigneeId: "jira-account-id",
      }),
    ).toMatchObject({
      who: "assigned-or-authored",
      issueType: ["Bug", "Task"],
      states: ["In Review", "Done"],
      assignee: "Avery",
      assigneeId: "jira-account-id",
    });
    expect(
      issuesSearchFromUrl({ hideProjects: [["env", "web"], ["env"], "api", ["env", 3]] })
        .hideProjects,
    ).toEqual([
      ["env", "web"],
      ["env", "3"],
    ]);
  });

  it("cuts a long search before an emoji the limit would split", () => {
    expect(issuesSearchFromUrl({ q: `${"a".repeat(199)}😀 rest` }).q).toBe("a".repeat(199));
  });
});

describe("issueListTargets", () => {
  it("leaves hidden projects out and skips an environment with every project hidden", () => {
    const laptop = EnvironmentId.make("laptop");
    const vps = EnvironmentId.make("vps");
    const projects = [
      { environmentId: laptop, id: ProjectId.make("web") },
      { environmentId: laptop, id: ProjectId.make("api") },
      { environmentId: vps, id: ProjectId.make("docs") },
    ];
    const input = { state: "open" } as const;
    const hidden = [
      [laptop, ProjectId.make("api")],
      [laptop, ProjectId.make("removed")],
      [vps, ProjectId.make("docs")],
    ] as const;
    expect(issueListTargets([laptop, vps], projects, hidden, input)).toEqual([
      { environmentId: laptop, input: { state: "open", excludeProjectIds: ["api"] } },
    ]);
    // Before the project list loads, the saved choice still leaves its projects out.
    expect(issueListTargets([laptop, vps], [], hidden, input)).toEqual([
      { environmentId: laptop, input: { state: "open", excludeProjectIds: ["api", "removed"] } },
      { environmentId: vps, input: { state: "open", excludeProjectIds: ["docs"] } },
    ]);
    expect(issueListTargets([laptop, vps], projects, undefined, input)).toEqual([
      { environmentId: laptop, input },
      { environmentId: vps, input },
    ]);
  });
});
