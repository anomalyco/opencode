import { MessageTooLargeError, ndJsonStream } from "@agentclientprotocol/sdk"
import { OpenCode } from "@opencode/client/effect"
import { Service } from "@opencode/client/effect/service"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { Effect, Option } from "effect"
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http"
import { Writable } from "node:stream"
import { ACP } from "../../acp/agent"
import { Commands, Standalone as StandaloneFlag } from "../commands"
import { Runtime } from "../../framework/runtime"
import { ServerConnection } from "../../services/server-connection"
import { Standalone } from "../../services/standalone"

export default Runtime.handler(
  Commands.commands.acp,
  Effect.fn("cli.acp")(function* (input) {
    if (input.login) {
      const login = yield* Effect.promise(() => import("./auth/login"))
      return yield* login.default({
        target: Option.none(),
        method: Option.none(),
        answer: [],
      })
    }
    process.env.OPENCODE_CLIENT = "acp"
    // The background service is shared by ACP clients (and the TUI), so editor-hosted sessions do not each
    // spawn a private server with its own database connection. A version mismatch fails instead of silently
    // replacing a service that other clients are using; --standalone keeps the previous private-server behavior.
    const standaloneFlag = yield* Effect.serviceOption(StandaloneFlag)
    const standalone = Option.getOrElse(standaloneFlag, () => false)
    const standaloneEndpoint = standalone ? yield* Standalone.start() : undefined
    const resolved = standaloneEndpoint
      ? { endpoint: standaloneEndpoint }
      : yield* ServerConnection.resolve({ mismatch: "error" })
    const endpoint = resolved.endpoint
    const client = yield* OpenCode.make({ baseUrl: endpoint.url }).pipe(
      Effect.provideServiceEffect(
        HttpClient.HttpClient,
        HttpClient.HttpClient.pipe(
          Effect.map(HttpClient.mapRequest(HttpClientRequest.setHeaders(Service.headers(endpoint) ?? {}))),
        ),
      ),
      Effect.provide(FetchHttpClient.layer),
    )
    const connection = yield* ACP.connect(client, ndJsonStream(Writable.toWeb(process.stdout), Bun.stdin.stream()))
    const exited: Effect.Effect<string> = standaloneEndpoint
      ? standaloneEndpoint.exited.pipe(
          Effect.match({
            onSuccess: (code) => `code ${code}`,
            onFailure: (error) =>
              error.cause instanceof CrossSpawnSpawner.KilledBySignal ? `signal ${error.cause.signal}` : error.message,
          }),
          Effect.map((reason) => `server exited unexpectedly (${reason})`),
        )
      : Effect.never
    const failure = yield* Effect.raceFirst(
      Effect.promise(() => connection.closed).pipe(
        Effect.map(() =>
          connection.signal.reason instanceof MessageTooLargeError
            ? `incoming message exceeded the ${connection.signal.reason.maxMessageBytes / 1024 / 1024} MiB limit`
            : undefined,
        ),
      ),
      exited,
    )
    // Exit directly: closing the scope would wait on the server's graceful shutdown, and its lease pipe ends it anyway.
    yield* Effect.sync(() => {
      if (failure) process.stderr.write(`opencode acp: ${failure}\n`)
      process.exit(failure ? 1 : 0)
    })
  }),
)
