export * as McpConnection from "./connection.js"

import type { AuthProvider } from "@modelcontextprotocol/client"
import type { Mcp } from "@opencode/schema/mcp"
import { absurd, Cause, Effect, Exit, Result, Scope, Semaphore } from "effect"
import { FetchHttpClient } from "effect/http"
import { Environment } from "../environment/index.js"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import type { McpClient } from "./client.js"
import { McpError } from "./errors.js"
import type { McpTarget } from "./target.js"

export type Failure = Extract<Mcp.Status, { readonly status: "failed" | "needs_auth" }>

/** The catalogs a server can change, in the order a teardown announces them. */
export const KINDS = ["tools", "resources", "prompts", "skills"] as const
export type Kind = (typeof KINDS)[number]

/**
 * What a connection reports to its owner. Each runs inline, in order, so the owner can keep its own
 * state and publish in step with the connection.
 */
export interface Snapshot {
  readonly tools: ReadonlyArray<McpClient.Tool> | undefined
  readonly instructions: string | undefined
  readonly skills: ReadonlyArray<McpClient.Skill> | undefined
}

export interface Events {
  /** An attempt is about to connect. */
  readonly connecting: Effect.Effect<void>
  /** The attempt connected and listed its tools. */
  readonly connected: Effect.Effect<void>
  /** `refusal` says why connecting the same way again would fail the same way (`McpError.ConnectError`). */
  readonly failed: (failure: Failure, refusal?: "answered" | "missing") => Effect.Effect<void>
  /** The attempt ended, however it ended. */
  readonly settled: Effect.Effect<void>
  /**
   * The live connection ended on its own: it closed, or the server refused its credential. Runs under the lock; the
   * owner decides how to stop.
   */
  readonly closed: (failure: Failure, snapshot?: Snapshot) => Effect.Effect<void>
  /** A request found the session expired, before the connection stops and reconnects. */
  readonly expired?: Effect.Effect<void>
  /** A catalog changed: the server said so, or the connection was torn down and every catalog emptied. */
  readonly changed: (kind: Kind) => Effect.Effect<void>
  /**
   * Shared connections only: the server negotiated an older protocol than 2026-07-28, so the attempt closed
   * right after the handshake, without listing tools. Reported instead of `connected` or `failed`.
   */
  readonly legacy?: (version: string | undefined) => Effect.Effect<void>
}

/** Everything about the server to connect to and what capabilities to negotiate with it. */
export interface Spec {
  readonly name: string
  readonly target: McpTarget.Target
  readonly directory: string
  readonly clientInfo?: { readonly name: string; readonly version: string }
  /** Lists the server's MCP Skills when it offers them. */
  readonly skills?: boolean
  /** Declares MCP Apps, so the server attaches its views to its tools. */
  readonly apps?: boolean
}

export interface Input {
  readonly spec: Spec
  /**
   * Serves several Locations: it answers no `roots/list`, since no one directory owns it, and skips the
   * per-endpoint handshake turn, since it is already the only connection for its key.
   */
  readonly shared?: boolean
  /** Read on every attempt, so a credential change applies to the next one. */
  readonly authProvider: Effect.Effect<AuthProvider | undefined>
  readonly elicitation: McpClient.ElicitationHandler
  /** A stdio server is spawned on this execution plane. */
  readonly environment: Environment.Interface
  /** A remote server is reached with this fetch. */
  readonly fetch: typeof globalThis.fetch
  /** Each attempt's scope is forked from this one. */
  readonly scope: Scope.Scope
  /** Serializes lifecycle work. Callbacks and recovery take it; `start` and `stop` expect the caller to hold it. */
  readonly lock: <A, E>(effect: Effect.Effect<A, E>) => Effect.Effect<A, E>
  /**
   * Unshared connections to one remote endpoint, from any number of Locations on the same host, take turns at
   * their handshake so the endpoint does not receive a startup burst.
   */
  readonly endpointLoads: KeyedMutex.KeyedMutex<string>
  /** Runs callbacks from the live connection. */
  readonly callbacks: (effect: Effect.Effect<void>) => unknown
  /** Runs recovery that a background request triggered. */
  readonly fork: (effect: Effect.Effect<void>) => unknown
  readonly events: Events
}

export interface Catalog {
  readonly resources: ReadonlyArray<McpClient.Resource>
  readonly templates: ReadonlyArray<McpClient.ResourceTemplate>
}

export const readCatalog = (
  client: McpClient.Connection,
  options?: { readonly refresh?: boolean },
): Effect.Effect<Catalog, Error> =>
  Effect.all(
    {
      resources: client.resources(options),
      // Some servers declare resources without implementing template listing.
      templates: client.resourceTemplates(options).pipe(Effect.orElseSucceed(() => [])),
    },
    { concurrency: "unbounded" },
  )

/** One server connection, reconnected in place, with the catalogs it listed. */
export interface Connection {
  readonly client: McpClient.Connection | undefined
  /** The server's tool list as listed. Each refresh replaces the array. */
  readonly tools: ReadonlyArray<McpClient.Tool> | undefined
  readonly prompts: ReadonlyArray<McpClient.Prompt> | undefined
  /** The server's skill entries as listed, when it offers MCP Skills. Each refresh replaces the array. */
  readonly skills: ReadonlyArray<McpClient.Skill> | undefined
  /** Connects and lists tools; a failure is reported through `failed`. */
  readonly start: Effect.Effect<void>
  /** Like `start`, and re-lists catalogs when joining an already-open shared connection. */
  readonly reconnect: Effect.Effect<void>
  readonly stop: Effect.Effect<void>
  /**
   * Runs a request against `client` and, if that request observed a session expiry or was cut off by the
   * reconnect after one, reconnects and runs it once more against the replacement. Any other failure passes through.
   */
  readonly recovering: <A, E extends Error>(
    client: McpClient.Connection,
    run: (client: McpClient.Connection) => Effect.Effect<A, E>,
  ) => Effect.Effect<A, E>
  readonly catalog: (client: McpClient.Connection) => Effect.Effect<Catalog, Error>
}

interface Connected {
  readonly _tag: "Connected"
  readonly scope: Scope.Closeable
  readonly client: McpClient.Connection
  readonly tools: ReadonlyArray<McpClient.Tool>
  readonly prompts: ReadonlyArray<McpClient.Prompt>
  readonly skills: ReadonlyArray<McpClient.Skill> | undefined
}

// A connection exists only once it is connected: until then an attempt owns its scope, so no exit leaves it open.
type State = { readonly _tag: "Idle" } | Connected

// What a handshake produced. A shared connection to a server older than 2026-07-28 stops before listing tools.
type Opened =
  | { readonly _tag: "Legacy"; readonly client: McpClient.Connection }
  | { readonly _tag: "Listed"; readonly client: McpClient.Connection; readonly tools: ReadonlyArray<McpClient.Tool> }

/** A server whose config could not be parsed: every attempt fails with the reason, and nothing ever connects. */
export const invalid = (events: Events, error: McpError.InvalidConfigError): Connection => {
  const start = events.connecting.pipe(
    Effect.andThen(events.failed({ status: "failed", error: error.message })),
    Effect.ensuring(events.settled),
  )
  return {
    client: undefined,
    tools: undefined,
    prompts: undefined,
    skills: undefined,
    start,
    reconnect: start,
    stop: Effect.void,
    recovering: (client, run) => run(client),
    catalog: readCatalog,
  }
}

export function make(input: Input): Connection & {
  /**
   * Re-lists the live connection's catalogs and announces each change. Takes the lock to commit the result.
   */
  readonly refresh: Effect.Effect<void>
} {
  let state: State = { _tag: "Idle" }
  // Order explicit reconnects with tools/list_changed without holding the lifecycle lock over reconnect I/O.
  const listings = Semaphore.makeUnsafe(1)
  // Set by an explicit refresh so the next resource listing bypasses a server-advertised SDK cache TTL.
  let staleResources = false
  const current = (): Connected | undefined => {
    switch (state._tag) {
      case "Connected":
        return state
      case "Idle":
        return undefined
      default:
        return absurd(state)
    }
  }
  // Replaces a catalog listed by `client`, unless another connection has replaced it since.
  const update = (client: McpClient.Connection, catalogs: Partial<Pick<Connected, "tools" | "prompts" | "skills">>) => {
    const live = current()
    if (live?.client === client) state = { ...live, ...catalogs }
  }

  // Runs a connection callback under the lock, dropping it if the connection is no longer the live
  // client, so late SDK callbacks cannot commit obsolete state.
  const whenLive =
    (client: McpClient.Connection) =>
    <E>(effect: Effect.Effect<void, E>, queue?: Semaphore.Semaphore) => {
      const task = Effect.suspend(() => (current()?.client === client ? effect : Effect.void)).pipe(
        input.lock,
        Effect.ignore,
      )
      input.callbacks(queue ? queue.withPermit(task) : task)
    }

  const refreshTools = (client: McpClient.Connection) =>
    client.tools().pipe(
      Effect.map((tools) => update(client, { tools })),
      Effect.andThen(input.events.changed("tools")),
    )

  const refreshPrompts = (client: McpClient.Connection) =>
    client.prompts().pipe(
      Effect.map((prompts) => update(client, { prompts })),
      Effect.andThen(input.events.changed("prompts")),
    )

  const refreshSkills = (client: McpClient.Connection) =>
    client.skills
      ? client.skills.list().pipe(
          Effect.map((skills) => update(client, { skills })),
          Effect.andThen(input.events.changed("skills")),
          // A failed refresh keeps the last list, or none yet.
          Effect.catch((error) =>
            Effect.logWarning("mcp skills list failed", { server: input.spec.name, error: error.message }),
          ),
        )
      : Effect.void

  // Re-establishes a connection whose HTTP session the server dropped, unless another path already
  // replaced it while this one waited for the lock.
  const recover = (client: McpClient.Connection) =>
    Effect.gen(function* () {
      if (current()?.client !== client) return
      yield* Effect.logInfo("mcp session expired, reconnecting", { server: input.spec.name })
      if (input.events.expired) yield* input.events.expired
      yield* stop
      yield* start
    }).pipe(input.lock)

  // A request the server refused for authorization ends the connection in needs_auth, as a refused connect does, so the
  // status says so and later calls stop refreshing a token the server will not take.
  const refused = (client: McpClient.Connection, message: string) =>
    Effect.suspend(() =>
      current()?.client === client ? input.events.closed({ status: "needs_auth", error: message }) : Effect.void,
    ).pipe(input.lock)

  const recovering = <A, E extends Error>(
    client: McpClient.Connection,
    run: (client: McpClient.Connection) => Effect.Effect<A, E>,
  ) => {
    // A retry after reconnecting runs on the new client, so a refusal there must end that one.
    const attempt = (target: McpClient.Connection) =>
      run(target).pipe(
        Effect.tapError((error) =>
          error instanceof McpError.NeedsAuthError ? refused(target, error.message) : Effect.void,
        ),
      )
    return attempt(client).pipe(
      Effect.catchIf(
        (error) => error instanceof McpError.SessionExpiredError || error instanceof McpError.RequestInterruptedError,
        (error) =>
          recover(client).pipe(
            Effect.flatMap(() => {
              const replacement = current()?.client
              return replacement ? attempt(replacement) : Effect.fail(error)
            }),
          ),
      ),
    )
  }

  const watch = (client: McpClient.Connection) => {
    const live = whenLive(client)
    client.onClose((reason) => live(input.events.closed({ status: "failed", error: reason })))
    // Background refreshes (list-changed) can observe the expiry too; they do not retry, so
    // reconnect here for them. Foreground calls reconnect through `recovering`.
    client.onSessionExpired(() => input.fork(recover(client)))
    client.onToolsChanged(() => live(refreshTools(client), listings))
    client.onPromptsChanged(() => live(refreshPrompts(client)))
    // MCP Skills announces a changed skill list as a resource list change.
    client.onResourcesChanged(() => live(input.events.changed("resources").pipe(Effect.andThen(refreshSkills(client)))))
  }

  const start: Effect.Effect<void> = Effect.suspend(() =>
    Effect.gen(function* () {
      yield* input.events.connecting
      const target = input.spec.target
      // The attempt owns its scope until a connection takes it over, and closes it on any other exit, interruption
      // included, before the outcome is reported.
      const result = yield* Effect.acquireUseRelease(
        Scope.fork(input.scope),
        (scope) =>
          Effect.gen(function* () {
            const authProvider = yield* input.authProvider
            const { McpClient } = yield* Effect.promise(() => import("./client.js"))
            // List tools as part of connect so a failure here marks the server failed rather than
            // leaving it connected with a silently empty tool list and no path to recover. A shared connection
            // decides first: it can only be shared on 2026-07-28, so an older server is never asked to list.
            const opened = yield* McpClient.connect({
              ...input.spec,
              server: input.spec.name,
              authProvider,
              elicitation: input.elicitation,
              roots: !input.shared,
              events: true,
            }).pipe(
              Effect.flatMap(
                (client): Effect.Effect<Opened, Error> =>
                  input.shared && !client.modern
                    ? Effect.succeed({ _tag: "Legacy", client })
                    : client.tools().pipe(Effect.map((tools) => ({ _tag: "Listed", client, tools }) as const)),
              ),
              Effect.provideService(Environment.Service, input.environment),
              Effect.provideService(FetchHttpClient.Fetch, input.fetch),
              Scope.provide(scope),
              (effect) =>
                target.type === "remote" && !input.shared
                  ? input.endpointLoads.withLock(target.config.url)(effect)
                  : effect,
            )
            switch (opened._tag) {
              case "Legacy":
                return opened
              case "Listed":
                state = {
                  _tag: "Connected",
                  scope,
                  client: opened.client,
                  tools: opened.tools,
                  prompts: [],
                  // Not listed yet when the server offers MCP Skills.
                  skills: opened.client.skills ? undefined : [],
                }
                // In the same step as the state, so no interruption can leave a live client unwatched.
                watch(opened.client)
                return opened
              default:
                return absurd<Opened>(opened)
            }
          }),
        (scope) => (current()?.scope === scope ? Effect.void : Scope.close(scope, Exit.void)),
      ).pipe(Effect.exit)
      if (Exit.isFailure(result)) {
        const error = Cause.squash(result.cause)
        return yield* input.events.failed(
          error instanceof McpError.NeedsAuthError
            ? { status: "needs_auth", error: error.message }
            : { status: "failed", error: error instanceof Error ? error.message : String(error) },
          error instanceof McpError.ConnectError ? error.refusal : undefined,
        )
      }
      const opened = result.value
      switch (opened._tag) {
        case "Legacy":
          return yield* input.events.legacy?.(opened.client.protocolVersion) ?? Effect.void
        case "Listed":
          yield* input.events.connected
          whenLive(opened.client)(refreshPrompts(opened.client))
          whenLive(opened.client)(refreshSkills(opened.client))
          return
        default:
          return absurd<void>(opened)
      }
    }).pipe(
      Effect.ensuring(input.events.settled),
      Effect.annotateLogs({
        server: input.spec.name,
        directory: input.spec.directory,
        connectionID: crypto.randomUUID(),
      }),
    ),
  )

  const refresh: Effect.Effect<void> = Effect.gen(function* () {
    const client = current()?.client
    if (!client) return
    const result = yield* Effect.result(client.tools())
    return yield* Effect.gen(function* () {
      if (current()?.client !== client) return
      if (Result.isSuccess(result)) {
        update(client, { tools: result.success })
        yield* input.events.changed("tools")
      } else {
        const error = result.failure
        if (error instanceof McpError.NeedsAuthError) {
          return yield* input.events.closed({ status: "needs_auth", error: error.message })
        }
        // A failed refresh keeps the last list, so other holders of a shared connection stay usable.
        yield* Effect.logWarning("mcp tools list failed", { server: input.spec.name, error: error.message })
      }
      staleResources = true
      yield* input.events.changed("resources")
      whenLive(client)(refreshPrompts(client))
      whenLive(client)(refreshSkills(client))
    }).pipe(input.lock)
  }).pipe(listings.withPermit)

  const stop = Effect.gen(function* () {
    const scope = current()?.scope
    if (!scope) return
    state = { _tag: "Idle" }
    staleResources = false
    yield* Scope.close(scope, Exit.void)
    for (const kind of KINDS) yield* input.events.changed(kind)
  })

  return {
    get client() {
      return current()?.client
    },
    get tools() {
      return current()?.tools
    },
    get prompts() {
      return current()?.prompts
    },
    get skills() {
      return current()?.skills
    },
    start,
    reconnect: start,
    stop,
    refresh,
    recovering,
    catalog: (client) => {
      const refresh = staleResources
      return recovering(client, (target) => readCatalog(target, refresh ? { refresh: true } : undefined)).pipe(
        Effect.tap(() =>
          Effect.sync(() => {
            if (refresh) staleResources = false
          }),
        ),
      )
    },
  }
}
