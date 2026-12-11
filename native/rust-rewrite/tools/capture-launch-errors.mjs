// Capture how the original puts `OrchestrationV2ThreadLaunchError` on the wire: the error its
// `launchThread` handler builds (`apps/server/src/ws.ts`) around a `ThreadLaunchError`, a bare
// `ThreadManagementProviderInstanceDisabledError`, and an orchestrator refusal, each encoded with
// the contracts' own codec. Run from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-launch-errors.mjs \
//     native/rust-rewrite/server/fixtures/launch-errors-capture.json
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const src = (path) => import(pathToFileURL(`${server}/src/${path}`).href);
const require = createRequire(`${server}/package.json`);
const pkg = (name) => import(pathToFileURL(require.resolve(name)).href);
const contracts = await import(
  pathToFileURL(resolve(server, "../../packages/contracts/src/index.ts")).href
);
const Schema = await pkg("effect/Schema");
const Effect = await pkg("effect/Effect");
const Exit = await pkg("effect/Exit");

const ThreadLaunch = await src("orchestration-v2/ThreadLaunchService.ts");
const ThreadManagement = await src("orchestration-v2/ThreadManagementService.ts");
const Orchestrator = await src("orchestration-v2/Orchestrator.ts");

const { OrchestrationV2ThreadLaunchError } = contracts;
const encode = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadLaunchError));
const decode = Schema.decodeUnknownSync(Schema.toCodecJson(OrchestrationV2ThreadLaunchError));

const commandId = contracts.CommandId.make("command:launch");
const projectId = contracts.ProjectId.make("project:launch");
const threadId = contracts.ThreadId.make("thread:launch");
const base = { commandId, projectId };

const launchError = (operation, cause, withThread = false) =>
  new ThreadLaunch.ThreadLaunchError({
    operation,
    commandId,
    projectId,
    ...(withThread ? { threadId } : {}),
    cause,
  });

const cases = [
  {
    label: "the project is gone",
    error: new OrchestrationV2ThreadLaunchError({
      ...base,
      message: "Failed to launch thread",
      cause: launchError("resolve-project", "Project not found."),
    }),
  },
  {
    label: "the requested thread id belongs to another thread",
    error: new OrchestrationV2ThreadLaunchError({
      ...base,
      message: "Failed to launch thread",
      cause: launchError(
        "create-thread",
        new Orchestrator.OrchestratorThreadAlreadyExistsError({ commandId, threadId }),
        true,
      ),
      threadIdTaken: true,
    }),
  },
  {
    label: "the provider instance is disabled for the project",
    error: (() => {
      const cause = new ThreadManagement.ThreadManagementProviderInstanceDisabledError({
        projectId,
        instanceId: contracts.ProviderInstanceId.make("codex"),
      });
      return new OrchestrationV2ThreadLaunchError({ ...base, message: cause.message, cause });
    })(),
  },
  {
    label: "the message is refused by the orchestrator",
    error: new OrchestrationV2ThreadLaunchError({
      ...base,
      message: "Failed to launch thread",
      cause: launchError(
        "dispatch-message",
        new Orchestrator.OrchestratorDispatchError({
          commandId,
          commandType: "message.dispatch",
          cause: "Project not found.",
        }),
        true,
      ),
    }),
  },
];

const out = cases.map(({ label, error }) => {
  const wire = encode(error);
  // The wire form must decode with the contracts' own codec.
  decode(wire);
  return { label, wire };
});
if (process.argv[2]) writeFileSync(process.argv[2], `${JSON.stringify(out, null, 2)}\n`);
else console.log(JSON.stringify(out, null, 2));
void Effect;
void Exit;
