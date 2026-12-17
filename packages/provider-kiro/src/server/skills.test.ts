import { describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@t3tools/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as PlatformError from "effect/PlatformError";

import { discoverKiroSkills, leadingKiroSkillMention } from "./skills.ts";

describe("Kiro skills", () => {
  it.effect("lists project, user and power skills, the project's winning a shared name", () => {
    const files = new Map<string, string>([
      [
        "/workspace/project/.kiro/skills/deploy/SKILL.md",
        "---\nname: deploy\ndescription: Project deploy\n---\n",
      ],
      ["/workspace/home/.kiro/skills/deploy/SKILL.md", "---\ndescription: User deploy\n---\n"],
      [
        "/workspace/home/.kiro/skills/review/SKILL.md",
        "---\ndescription: >\n  Reviews\n  a diff\n---\n",
      ],
      ["/workspace/home/.kiro/powers/installed/pstack/skills/architect/SKILL.md", "no frontmatter"],
    ]);
    const directories = new Map<string, ReadonlyArray<string>>([
      ["/workspace/project/.kiro/skills", ["deploy"]],
      ["/workspace/home/.kiro/skills", ["deploy", "review", "not-a-skill"]],
      ["/workspace/home/.kiro/powers/installed", ["pstack"]],
      ["/workspace/home/.kiro/powers/installed/pstack/skills", ["architect"]],
    ]);
    const notFound = (path: string) =>
      PlatformError.systemError({
        _tag: "NotFound",
        module: "FileSystem",
        method: "readFileString",
        pathOrDescriptor: path,
      });
    const layer = Layer.mergeAll(
      FileSystem.layerNoop({
        readDirectory: (directory) => Effect.succeed([...(directories.get(directory) ?? [])]),
        readFileString: (filePath) => {
          const contents = files.get(filePath);
          return contents === undefined
            ? Effect.fail(notFound(filePath))
            : Effect.succeed(contents);
        },
      }),
      Path.layer,
      Layer.succeed(HostProcess.HomeDirectory, "/workspace/home"),
    );

    return Effect.gen(function* () {
      const skills = yield* discoverKiroSkills("/workspace/project", {
        HOME: "/workspace/home",
      });
      expect(skills.map(({ name, scope, description }) => [name, scope, description])).toEqual([
        ["architect", "power", undefined],
        ["deploy", "project", "Project deploy"],
        ["review", "user", "Reviews a diff\n".trimEnd()],
      ]);
    }).pipe(Effect.provide(layer));
  });

  it("reads only a leading $name as a mention", () => {
    expect(leadingKiroSkillMention("$deploy now")).toEqual({ name: "deploy", rest: " now" });
    expect(leadingKiroSkillMention("run $deploy")).toBeUndefined();
    expect(leadingKiroSkillMention("$25 please")).toBeUndefined();
  });
});
