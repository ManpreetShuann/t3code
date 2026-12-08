// Test the pinned resolver and Effect client against the same authenticated
// Rust listener. A local supervisor hands off one fresh RPC ticket via stdin.
// This does not test the unmodified app's default cookie broker.
import { execFileSync } from "node:child_process";
import { readSync } from "node:fs";
import { createRequire } from "node:module";
import { isAbsolute, join } from "node:path";
import { pathToFileURL } from "node:url";

const PINNED = "02d727552763da9f5440b9c96271f8152dae2454";
const [, , source, ...extra] = process.argv;
let stage = "pinned client";
function check(ok) {
  if (!ok) throw new Error("Signed resolver smoke invariant failed.");
}

try {
  check(source && isAbsolute(source) && extra.length === 0);
  const git = (...args) => execFileSync("git", ["-C", source, ...args], {
    encoding: "utf8", timeout: 3000, stdio: ["ignore", "pipe", "ignore"],
  });
  check(git("rev-parse", "HEAD").trim() === PINNED);
  git("diff", "--quiet", "HEAD", "--", "packages/client-runtime", "packages/contracts", "packages/shared");
  const fromSource = (file) => import(pathToFileURL(join(source, file)).href);
  const require = createRequire(join(source, "packages/client-runtime/package.json"));
  const fromEffect = (module) => import(pathToFileURL(require.resolve(`effect/${module}`)).href);
  const [
    Effect, Option, Socket, model, resolverRuntime, sessionRuntime, transport,
    primary, remote, profile, credential, environmentContract,
  ] = await Promise.all([
    fromEffect("Effect"), fromEffect("Option"), fromEffect("socket/Socket"),
    fromSource("packages/client-runtime/src/connection/model.ts"),
    fromSource("packages/client-runtime/src/connection/resolver.ts"),
    fromSource("packages/client-runtime/src/rpc/session.ts"),
    fromSource("packages/client-runtime/src/rpc/http.ts"),
    fromSource("packages/client-runtime/src/platform/capabilities.ts"),
    fromSource("packages/client-runtime/src/authorization/service.ts"),
    fromSource("packages/client-runtime/src/connection/profileStore.ts"),
    fromSource("packages/client-runtime/src/connection/credentialStore.ts"),
    fromSource("packages/contracts/src/environment.ts"),
  ]);

  const capabilities = [
    environmentContract.SETTINGS_SECRET_REFERENCES_CAPABILITY,
    environmentContract.HTTP_USAGE_LIMIT_SOURCES_CAPABILITY,
  ].join(",");
  stage = "local supervisor handoff";
  const buffer = Buffer.alloc(8193);
  let length = 0;
  while (length < buffer.length) {
    const n = readSync(0, buffer, length, buffer.length - length, null);
    if (n === 0) break;
    length += n;
  }
  check(length > 0 && length < buffer.length);
  const { socketUrl, environment } = JSON.parse(buffer.toString("utf8", 0, length));
  const permitted = new URL(socketUrl);
  check(permitted.protocol === "ws:" && permitted.hostname === "127.0.0.1" &&
    permitted.port && !permitted.username && !permitted.password && !permitted.hash &&
    permitted.pathname === "/ws" && permitted.searchParams.size === 1 &&
    /^[0-9a-f]{64}$/.test(permitted.searchParams.get("wsTicket") ?? "") &&
    typeof environment?.environmentId === "string" && typeof environment.label === "string");
  const httpBaseUrl = `http://${permitted.host}`;
  const target = new model.PrimaryConnectionTarget({
    environmentId: environment.environmentId,
    label: environment.label,
    httpBaseUrl,
    wsBaseUrl: socketUrl,
  });
  const forbidden = new Proxy(Object.create(null), {
    get() { throw new Error("Unused broker must not execute."); },
  });
  let discovered = 0;
  let opened = false;
  const socketConstructor = (url, protocols) => {
    const actual = new URL(url);
    check(discovered === 1 && !opened && actual.origin === permitted.origin &&
      actual.pathname === permitted.pathname && !actual.hash && !actual.username && !actual.password &&
      actual.searchParams.size === 4 &&
      actual.searchParams.get("orchestrationProtocol") === "2" &&
      actual.searchParams.get("wsTicket") === permitted.searchParams.get("wsTicket") &&
      actual.searchParams.get("clientCapabilities") === capabilities &&
      actual.searchParams.get("frameParts") === "1");
    opened = true;
    return new WebSocket(url, { protocols, headers: { Origin: httpBaseUrl } });
  };

  stage = "original HTTP discovery and resolver";
  await Effect.runPromise(Effect.scoped(Effect.gen(function* () {
    const resolver = yield* resolverRuntime.make;
    const prepared = yield* resolver.prepare({ target, profile: Option.none(), enabled: true });
    check(discovered === 1 && prepared.httpAuthorization === null &&
      prepared.descriptor.environmentId === environment.environmentId &&
      prepared.descriptor.label === environment.label &&
      prepared.descriptor.orchestrationProtocolVersion === 2);

    stage = "original signed config readiness";
    const factory = yield* sessionRuntime.make({});
    const session = yield* factory.connect(prepared);
    yield* session.ready;
    const config = yield* session.initialConfig;
    check(opened &&
      config.environment.environmentId === environment.environmentId &&
      config.environment.label === environment.label &&
      config.environment.orchestrationProtocolVersion === 2);
  })).pipe(
    Effect.provideService(primary.PrimaryEnvironmentAuth, { bearerToken: Effect.succeed(Option.none()) }),
    Effect.provideService(remote.RemoteEnvironmentAuthorization, forbidden),
    Effect.provideService(primary.SshEnvironmentGateway, forbidden),
    Effect.provideService(credential.ConnectionCredentialStore, forbidden),
    Effect.provideService(profile.ConnectionProfileStore, forbidden),
    Effect.provideService(Socket.WebSocketConstructor, socketConstructor),
    Effect.provide(transport.layerRemoteHttpClient((input, options) => {
      const request = new Request(input, { ...options, redirect: "error" });
      const url = new URL(request.url);
      check(discovered === 0 && !opened && request.method === "GET" &&
        url.origin === httpBaseUrl && url.pathname === "/.well-known/t3/environment" &&
        !url.hash && !url.search && !url.username && !url.password &&
        !request.headers.has("authorization") && !request.headers.has("cookie"));
      discovered++;
      return fetch(request);
    })),
    Effect.timeout("8 seconds"),
  ));
  console.log("Pinned original resolver discovered the signed Rust environment and its Effect session reached ready.");
} catch {
  // Never print error objects or URLs, since they can include the RPC ticket.
  console.error(`Signed resolver smoke failed at ${stage}.`);
  process.exitCode = 1;
}
