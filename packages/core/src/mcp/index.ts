export * as Mcp from "./index.js"

import { Mcp } from "@opencode/schema/mcp"
import { McpEvent } from "@opencode/schema/mcp-event"
import { ephemeral } from "@opencode/schema/event"
import type { Session } from "@opencode/schema/session"
import type { Transport } from "@modelcontextprotocol/client"
import { createHash } from "node:crypto"
import { isDeepStrictEqual } from "node:util"
import {
  Clock,
  Context,
  Effect,
  Exit,
  Fiber,
  FiberMap,
  FiberSet,
  Latch,
  Layer,
  Option,
  Queue,
  Result,
  Schedule,
  Schema,
  Scope,
  Semaphore,
  Stream,
  Types,
  absurd,
} from "effect"
import { FetchHttpClient } from "effect/http"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { httpFetch } from "@opencode/util/effect/app-node-platform"
import { Credential } from "../credential.js"
import { Bus } from "../bus.js"
import { Environment } from "../environment/index.js"
import { Flag } from "../flag.js"
import { Form } from "../form.js"
import { Integration } from "../integration.js"
import { KV } from "../kv.js"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import { Location } from "../location.js"
import { Hash } from "@opencode/util/hash"
import { waitForAbort } from "@opencode/util/process"
import { State } from "../state.js"
import type { McpClient } from "./client.js"
import { EventStreamRejectedError, EventStreamTerminatedError, reopen } from "./event-stream.js"
import { canonicalJson } from "../util/canonical-json.js"
import { McpConnection } from "./connection.js"
import type { McpError } from "./errors.js"
import { McpPool } from "./pool.js"
import { McpResilience } from "./resilience.js"
import { McpTarget } from "./target.js"

export const ServerName = Schema.String.pipe(Schema.brand("MCP.ServerName"))
export type ServerName = typeof ServerName.Type
export const PromptsChanged = ephemeral({ type: "mcp.prompts.changed", schema: { server: Schema.String } })
/** Experimental: a server's MCP Skills list changed. */
export const SkillsChanged = ephemeral({ type: "mcp.skills.changed", schema: { server: Schema.String } })

export const Status = Mcp.Status
export type Status = Mcp.Status
export type ServerInfo = Mcp.Server

export interface ServerInstructions {
  readonly server: ServerName
  readonly instructions: string
}

/** Checked MCP tool definition tagged with the server that owns it. */
export type Tool = McpClient.Tool & { readonly server: ServerName; readonly codemode?: boolean }
export type ToolResultContent = McpClient.CallToolContent
export type ToolResult = McpClient.CallToolResult
export type Prompt = McpClient.Prompt & { readonly server: ServerName }
export type PromptResult = McpClient.GetPromptResult
/** Experimental: a skill entry a server lists through MCP Skills, a beta extension. */
export interface Skill {
  readonly server: ServerName
  readonly entry: McpClient.Skill
}

export const Resource = Mcp.Resource
export type Resource = Mcp.Resource
export const ResourceTemplate = Mcp.ResourceTemplate
export type ResourceTemplate = Mcp.ResourceTemplate
export const ResourceCatalog = Mcp.ResourceCatalog
export type ResourceCatalog = Mcp.ResourceCatalog
export const ResourceContent = Mcp.ResourceContent
export type ResourceContent = Mcp.ResourceContent

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("MCP.NotFoundError", {
  server: ServerName,
}) {
  override get message() {
    return `MCP server not found: ${this.server}`
  }
}

export class ToolCallError extends Schema.TaggedError<ToolCallError>()("MCP.ToolCallError", {
  server: ServerName,
  tool: Schema.String,
  message: Schema.String,
}) {}

type Offline = Exclude<Status, { readonly status: "connected" }>

const unavailable = (server: ServerName, entry: ServerEntry) => {
  const status = offline(entry.phase)
  if (entry.retry && status.status === "failed")
    return `MCP server "${server}" lost its connection: ${status.error}. It reconnects on the next call; try again shortly.`
  switch (status.status) {
    case "failed":
      return `MCP server "${server}" is not connected: ${status.error}. Reconnect it from /mcps.`
    case "needs_auth":
      return `MCP server "${server}" needs authentication: ${status.error}. Sign in from /mcps.`
    case "disabled":
      return `MCP server "${server}" is disabled.`
    case "pending":
      return `MCP server "${server}" is not connected.`
    default:
      return absurd<string>(status)
  }
}

// Where a server stands apart from its connection. Only the connection says whether it is connected.
type Phase =
  // An attempt is in flight: when it began, and a latch that opens once it settles.
  | Starting
  // Nothing in flight and nothing wrong: connected while the connection is live, between connections otherwise.
  | { readonly _tag: "Idle" }
  | { readonly _tag: "Disabled" }
  | { readonly _tag: "Failed"; readonly failure: McpConnection.Failure }

type Starting = { readonly _tag: "Starting"; readonly started: number; readonly settled: Latch.Latch }

type Transition =
  | { readonly _tag: "Connecting"; readonly attempt: Starting }
  // The attempt ended without anything wrong: it connected, was interrupted, or its server went away.
  | { readonly _tag: "Settled" }
  | { readonly _tag: "Disabled" }
  | { readonly _tag: "Failed"; readonly failure: McpConnection.Failure }

type ServerEntry = {
  readonly config: Mcp.ServerConfig
  readonly target: Result.Result<McpTarget.Target, McpError.InvalidConfigError>
  phase: Phase
  readonly startup: Latch.Latch
  readonly connection: McpConnection.Connection
  // The connection's tool list tagged for this server, rebuilt only when the connection lists again.
  tagged?: { readonly source: ReadonlyArray<McpClient.Tool>; readonly tools: ReadonlyArray<Tool> }
  // Last listed tools survive a dropped connection or restart; explicit disable/removal still drops them.
  retained?: McpResilience.Retained
  // On-demand reconnect state. Authentication failures leave this unset until the credential changes.
  retry?: McpResilience.Retry
  // Set when a remote server is registered as an OAuth integration; the credential lives in the global store.
  integrationID?: Integration.ID
  // The credential that authenticated this connection, not whichever account is current when a save completes.
  credentialID?: string
  registration?: State.Registration
}

// Only a remote server whose config parsed can sign in.
const remoteTarget = (entry: ServerEntry) =>
  Result.isSuccess(entry.target) && entry.target.success.type === "remote" ? entry.target.success : undefined

const next = (phase: Phase, transition: Transition): Phase => {
  switch (transition._tag) {
    case "Connecting":
      // A server still starting keeps the startup window it began with.
      return starting(phase) ?? transition.attempt
    case "Settled":
      return starting(phase) ? { _tag: "Idle" } : phase
    case "Disabled":
      return { _tag: "Disabled" }
    case "Failed":
      return { _tag: "Failed", failure: transition.failure }
    default:
      return absurd<Phase>(transition)
  }
}

// Every phase change goes through here. The phase changes before a latch opens, which can resume a waiter at once.
const advance = (entry: ServerEntry, transition: Transition) => {
  const previous = entry.phase
  entry.phase = next(previous, transition)
  if (entry.phase !== previous) settle(previous)
}

// Leaving an attempt opens its latch, so no one waits out its startup window for nothing.
const settle = (phase: Phase) => {
  switch (phase._tag) {
    case "Starting":
      phase.settled.openUnsafe()
      return
    case "Idle":
    case "Disabled":
    case "Failed":
      return
    default:
      return absurd<void>(phase)
  }
}

const starting = (phase: Phase): Starting | undefined => {
  switch (phase._tag) {
    case "Starting":
      return phase
    case "Idle":
    case "Disabled":
    case "Failed":
      return undefined
    default:
      return absurd<undefined>(phase)
  }
}

const disabled = (phase: Phase) => {
  switch (phase._tag) {
    case "Disabled":
      return true
    case "Starting":
    case "Idle":
    case "Failed":
      return false
    default:
      return absurd<boolean>(phase)
  }
}

const status = (entry: ServerEntry): Status => {
  const phase = entry.phase
  switch (phase._tag) {
    case "Idle":
      return entry.connection.client ? { status: "connected" } : offline(phase)
    case "Starting":
    case "Disabled":
    case "Failed":
      return offline(phase)
    default:
      return absurd<Status>(phase)
  }
}

const needsAuth = (entry: ServerEntry) =>
  entry.phase._tag === "Failed" && entry.phase.failure.status === "needs_auth"

// What a server reports while it has no live connection.
const offline = (phase: Phase): Offline => {
  switch (phase._tag) {
    case "Starting":
    case "Idle":
      return { status: "pending" }
    case "Disabled":
      return { status: "disabled" }
    case "Failed":
      return phase.failure
    default:
      return absurd<Offline>(phase)
  }
}

// A client-hosted MCP server attached over a connection the client opened. Internal: never listed,
// never reconciled against config, and removed entirely once its scope or connection closes.
// Connections attached under one name stack; the most recent live one serves the name's tools.
type AttachedEntry = {
  readonly scope: Scope.Closeable
  readonly client: McpClient.Connection
  tools: ReadonlyArray<Tool>
}

// How long a model call may wait for a server that is still connecting, counted from when it began.
const STARTUP_GRACE_MS = 2_000

// Bounds re-listing the tools of an attached connection that takes over the top of its stack.
const FALLBACK_LIST_TIMEOUT = "5 seconds"

// MCP elicitations are Location-scoped, not Session-scoped: the server cannot attribute them to a
// persisted session row, so their forms are owned by this opaque sentinel session identifier.
const GLOBAL_ELICITATION_SESSION_ID = "global"
const URL_ELICITATION_FIELD_KEY = "elicitation"

const changes = {
  tools: McpEvent.ToolsChanged,
  resources: McpEvent.ResourcesChanged,
  prompts: PromptsChanged,
  skills: SkillsChanged,
} satisfies Record<McpConnection.Kind, unknown>

// Event IDs a subscription remembers to skip a duplicate the server replays.
const SEEN_EVENTS = 100
const MAX_CURSOR = 4096

const isEnded = (error: Error) =>
  error instanceof EventStreamRejectedError ||
  error instanceof EventStreamTerminatedError ||
  error instanceof EventsUnavailableError

type Data = Map<ServerName, Types.DeepMutable<Mcp.ServerConfig>>

export type Editor = {
  list: () => readonly [ServerName, Types.DeepMutable<Mcp.ServerConfig>][]
  get: (server: ServerName | string) => Types.DeepMutable<Mcp.ServerConfig> | undefined
  set: (server: ServerName | string, config: Mcp.ServerConfig) => void
  update: (server: ServerName | string, update: (config: Types.DeepMutable<Mcp.ServerConfig>) => void) => void
  remove: (server: ServerName | string) => void
}

const cloneConfig = (config: Mcp.ServerConfig) => structuredClone(config) as Types.DeepMutable<Mcp.ServerConfig>

export interface Interface extends State.Transformable<Editor> {
  readonly servers: () => Effect.Effect<ServerInfo[]>
  readonly add: (server: ServerName | string, config: Mcp.ServerConfig) => Effect.Effect<void>
  readonly connect: (server: ServerName | string) => Effect.Effect<void, NotFoundError>
  readonly disconnect: (server: ServerName | string) => Effect.Effect<void, NotFoundError>
  readonly remove: (server: ServerName | string) => Effect.Effect<void, NotFoundError>
  /**
   * Attaches a client-hosted MCP server for the lifetime of the calling scope. Its tools are named after
   * `name` like any server's. Attaching a name again stacks the new connection on top: it serves the
   * name until it closes, then the most recent remaining connection takes over.
   */
  readonly attach: (name: string, transport: Transport) => Effect.Effect<void, McpClient.ConnectError, Scope.Scope>
  readonly tools: () => Effect.Effect<Tool[]>
  /**
   * Waits for servers that are still connecting, each until it settles or until its startup grace
   * window ends. Servers past their window never wait.
   */
  readonly awaitStartup: () => Effect.Effect<void>
  readonly callTool: (input: {
    readonly server: ServerName | string
    readonly name: string
    readonly args?: Record<string, unknown>
    readonly sessionID?: Session.ID
  }) => Effect.Effect<ToolResult, NotFoundError | ToolCallError>
  readonly instructions: () => Effect.Effect<ServerInstructions[]>
  readonly prompts: () => Effect.Effect<Prompt[]>
  readonly prompt: (input: {
    readonly server: ServerName | string
    readonly name: string
    readonly args?: Record<string, string>
  }) => Effect.Effect<PromptResult | undefined, NotFoundError | Error>
  readonly resourceCatalog: () => Effect.Effect<ResourceCatalog>
  readonly resources: (input: { readonly server: ServerName | string }) => Effect.Effect<ResourceCatalog, Error>
  readonly readResource: (input: {
    readonly server: ServerName | string
    readonly uri: string
  }) => Effect.Effect<ResourceContent | undefined, Error>
  /** Experimental: skills that connected servers list through MCP Skills. */
  readonly skills: () => Effect.Effect<Skill[]>
  /**
   * Experimental: reads one verified file of a skill from the server that listed it, its `SKILL.md` when `ref` is
   * omitted.
   */
  readonly readSkill: (input: {
    readonly server: ServerName | string
    readonly entry: McpClient.Skill
    readonly ref?: string
  }) => Effect.Effect<McpClient.SkillFile, NotFoundError | McpClient.SkillMismatchError | Error>
  /** Experimental: one skill of a server by its `SKILL.md` URI, listed or not (`skills/get`). No file is read. */
  readonly getSkill: (input: {
    readonly server: ServerName | string
    readonly uri: string
  }) => Effect.Effect<McpClient.Skill, NotFoundError | Error>
  /** Experimental: MCP Events of a connected server that offers them. */
  readonly events: (server: ServerName | string) => Effect.Effect<McpClient.Events | undefined, NotFoundError>
  /**
   * Experimental: follows an event type of a server from `position`, or from now. It reopens a broken stream and waits
   * for a disconnected server, skips events in `seen`, and yields each event with the position after it, a new
   * position when the cursor moves without one, and `pending` while it waits to reopen. Fails when the server
   * rejects or terminates the subscription, or is removed, disabled or offers no events.
   */
  readonly follow: (
    server: ServerName | string,
    input: {
      readonly name: string
      readonly arguments?: Schema.JsonObject
      readonly position?: EventPosition
    },
  ) => Stream.Stream<EventUpdate, Error>
  /**
   * Experimental: follows an event type of a server, publishing each event as `experimental.mcp.event` while the
   * server is connected, and resuming from the last cursor after a reconnect or a broken stream. Its status changes
   * publish `experimental.mcp.subscription.changed`. Subscribing again to the same server, name and arguments returns
   * the existing subscription. Subscriptions last as long as this service, and an ended one stays until unsubscribed.
   */
  readonly subscribe: (
    server: ServerName | string,
    input: {
      readonly name: string
      readonly arguments?: Schema.JsonObject
      /** Where to start; null starts from now, and omitted resumes an ended subscription or starts from now. */
      readonly cursor?: string | null
    },
  ) => Effect.Effect<Subscription, NotFoundError>
  /** Experimental: stops following a subscription. */
  readonly unsubscribe: (id: string) => Effect.Effect<void>
  /** Experimental: every subscription, with its status. */
  readonly subscriptions: () => Effect.Effect<ReadonlyArray<Subscription>>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/MCP") {}

/**
 * Why `subscribe` cannot follow a server's events.
 * Experimental: MCP Events is a beta extension; may change without compatibility guarantees.
 */
export class EventsUnavailableError extends Schema.TaggedError<EventsUnavailableError>()("MCP.EventsUnavailableError", {
  server: ServerName,
  message: Schema.String,
}) {}

/**
 * An event type of a server, followed onto the bus as `experimental.mcp.event`.
 * Experimental: MCP Events is a beta extension; may change without compatibility guarantees.
 */
export interface Subscription {
  /** The same for every subscribe to this server, event name and arguments, within this Location. */
  readonly id: string
  readonly server: ServerName
  readonly name: string
  readonly arguments?: Schema.JsonObject
  readonly status: Mcp.SubscriptionStatus
  /** Where it resumes from: the last cursor the server sent. */
  readonly cursor: string | null
}

/**
 * Where following an event type resumes: the last cursor, and the latest event IDs it delivered, oldest first.
 * Experimental: MCP Events is a beta extension; may change without compatibility guarantees.
 */
export interface EventPosition {
  readonly cursor: string | null
  readonly seen: ReadonlyArray<string>
}

/** What `follow` yields. Experimental: MCP Events is a beta extension; may change without compatibility guarantees. */
export type EventUpdate =
  | {
      readonly type: "event"
      readonly event: Extract<McpClient.EventMessage, { type: "event" }>
      readonly position: EventPosition
      /** Events before this one may have been missed. */
      readonly truncated?: true
    }
  | { readonly type: "position"; readonly position: EventPosition }
  | { readonly type: "pending" }

export const Options = Schema.Struct({
  clientInfo: Schema.optional(
    Schema.Struct({
      name: Schema.String,
      version: Schema.String,
    }),
  ),
})
export type Options = typeof Options.Type

/**
 * Follows an event type through the server's events `open` gives, as `Mcp.follow` does. `open` fails with
 * EventsUnavailableError when following can't go on, and with another error to retry later.
 */
export const followEvents = (
  server: ServerName,
  input: Parameters<Interface["follow"]>[1],
  open: Effect.Effect<McpClient.Events, Error>,
) =>
  Stream.callback<EventUpdate, Error>((queue) =>
    Effect.gen(function* () {
      let position = input.position ?? { cursor: null, seen: [] }
      let gap = false
      const move = (next: EventPosition) => {
        const moved = next.cursor !== position.cursor
        position = next
        return moved ? Queue.offer(queue, { type: "position", position }) : Effect.void
      }
      yield* Stream.unwrap(
        open.pipe(
          Effect.map((events) =>
            events.stream({ name: input.name, arguments: input.arguments, cursor: position.cursor }),
          ),
        ),
      ).pipe(
        Stream.tap((message) => {
          if (message.type === "error")
            return Effect.logWarning("mcp event stream error", { server, name: input.name, code: message.error.code })
          // A cursor is kept and sent back on every reopen, so a server can't make it arbitrarily large.
          if ((message.cursor?.length ?? 0) > MAX_CURSOR)
            return Effect.fail(
              new EventsUnavailableError({ server, message: "The MCP server sent an oversized event cursor." }),
            )
          if (message.type === "heartbeat") return move({ ...position, cursor: message.cursor })
          if (message.type === "active") {
            gap ||= message.cursor !== null && message.truncated
            position = { ...position, cursor: message.cursor }
            return Queue.offer(queue, { type: "position", position })
          }
          // A server replaying from an older cursor can send an event again; the last ones are remembered.
          if (position.seen.includes(message.eventId)) return move({ ...position, cursor: message.cursor })
          position = { cursor: message.cursor, seen: [...position.seen, message.eventId].slice(-SEEN_EVENTS) }
          const update = {
            type: "event" as const,
            event: message,
            position,
            ...(gap ? { truncated: true as const } : {}),
          }
          gap = false
          return Queue.offer(queue, update)
        }),
        // Stream.retry resets on output. Only a confirmed open resets the delay, not a failed attempt.
        Stream.filter((message) => message.type === "active"),
        Stream.concat(Stream.fail(new Error(`MCP server ${server} closed the event stream`))),
        Stream.tapError((error) => (isEnded(error) ? Effect.void : Queue.offer(queue, { type: "pending" }))),
        Stream.retry(
          reopen.pipe(
            Schedule.setInputType<Error>(),
            Schedule.while(({ input }) => !isEnded(input)),
          ),
        ),
        Stream.runDrain,
      )
    }),
  )

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const location = yield* Location.Service
      const environment = yield* Environment.Service
      const skills = yield* Flag.enabled("mcp_skills")
      const bus = yield* Bus.Service
      const forms = yield* Form.Service
      const integration = yield* Integration.Service
      const credentials = yield* Credential.Service
      const fetch = yield* FetchHttpClient.Fetch
      const pool = yield* McpPool.Service
      const kv = yield* KV.Service
      const resilient = yield* Flag.enabled("mcp_resilience")
      const root = yield* Effect.scope
      const fork = yield* FiberSet.makeRuntime<never, void, never>()
      // Server scopes close in parallel on shutdown, so one slow server's stop grace does not delay
      // the rest past a service restart's kill deadline and leave them orphaned.
      const servers = yield* Scope.fork(root, "parallel")
      // Connection callbacks run here. Created after `servers`, so the layer scope closes this set first
      // (finalizers run in reverse): in-flight callbacks are interrupted and later ones never start, so
      // connections closing with the Location publish nothing. Clients re-fetch on MCP events, which
      // would boot the Location straight back up.
      const callbacks = yield* FiberSet.makeRuntime<never, void, never>()
      if (resilient) fork(pool.maintenance)

      const entries = new Map<ServerName, ServerEntry>()
      const attached = new Map<ServerName, AttachedEntry[]>()
      // Serializes lifecycle operations per server. Anything taking this lock from a connection
      // callback must stay forked: lifecycle operations close scopes while holding it, firing onClose.
      const locks = KeyedMutex.makeUnsafe<ServerName>()
      // Runs a requested lifecycle operation to the end even if its caller is interrupted, such as by a
      // client dropping the HTTP request. Stopped halfway, a server stays "pending" after a cancelled
      // connect, or "connected" with no connection after a cancelled disconnect. Location shutdown
      // still interrupts it.
      const transition = <E>(effect: Effect.Effect<void, E>) =>
        Effect.forkIn(effect, root, { startImmediately: true }).pipe(Effect.flatMap(Fiber.join))
      // Attached connections lock separately so a configured server of the same name never contends.
      const attachedLocks = KeyedMutex.makeUnsafe<ServerName>()
      // Legacy era only: pending URL-mode elicitation forms, settled by notifications/elicitation/complete.
      const urlElicitations = new Map<string, Form.ID>()

      const follow: Interface["follow"] = (server, input) => {
        const name = ServerName.make(server)
        return Stream.unwrap(
          requireServer(name).pipe(
            Effect.as(
              followEvents(
                name,
                input,
                Effect.suspend(() => {
                  const entry = entries.get(name)
                  if (!entry || disabled(entry.phase))
                    return Effect.fail(
                      new EventsUnavailableError({ server: name, message: "The MCP server was removed or disabled." }),
                    )
                  const client = entry.connection.client
                  if (!client) return Effect.fail(new Error(`MCP server ${name} is not connected`))
                  const events = client.events
                  if (!events)
                    return Effect.fail(
                      new EventsUnavailableError({ server: name, message: "The MCP server offers no events." }),
                    )
                  return Effect.succeed(events)
                }),
              ),
            ),
          ),
        )
      }

      // Experimental MCP Events subscriptions, by ID. Each follows its event type while this service lives.
      type Followed = { -readonly [K in Exclude<keyof Subscription, "cursor">]: Subscription[K] } & {
        position: EventPosition
      }
      const followed = new Map<string, Followed>()
      const streams = yield* FiberMap.make<string>()
      const runStream = yield* FiberMap.runtime(streams)<never>()
      const view = (sub: Followed): Subscription => ({
        id: sub.id,
        server: sub.server,
        name: sub.name,
        arguments: sub.arguments,
        status: sub.status,
        cursor: sub.position.cursor,
      })

      const setStatus = (sub: Followed, status: Mcp.SubscriptionStatus) =>
        Effect.suspend(() => {
          if (sub.status.status === status.status) return Effect.void
          sub.status = status
          return bus.publish(McpEvent.ExperimentalSubscriptionChanged, { id: sub.id })
        })

      const publish = (sub: Followed) =>
        follow(sub.server, { name: sub.name, arguments: sub.arguments, position: sub.position }).pipe(
          Stream.runForEach((update) => {
            if (update.type === "pending") return setStatus(sub, { status: "pending" })
            // The position moves past an event only once it is published.
            const publish =
              update.type === "event"
                ? bus.publish(McpEvent.ExperimentalEvent, {
                    id: sub.id,
                    server: sub.server,
                    name: sub.name,
                    eventId: update.event.eventId,
                    timestamp: update.event.timestamp,
                    data: update.event.data,
                    cursor: update.event.cursor,
                    ...(update.truncated ? { truncated: true } : {}),
                  })
                : Effect.void
            return publish.pipe(
              Effect.andThen(
                Effect.sync(() => {
                  sub.position = update.position
                }),
              ),
              Effect.andThen(setStatus(sub, { status: "active" })),
            )
          }),
          Effect.catch((error) =>
            setStatus(
              sub,
              error instanceof EventStreamRejectedError || error instanceof EventStreamTerminatedError
                ? {
                    status: "ended",
                    reason: error instanceof EventStreamRejectedError ? "rejected" : "terminated",
                    error: { code: error.code, message: error.message },
                  }
                : { status: "ended", reason: "unavailable" },
            ),
          ),
        )

      // Register every remote server as an OAuth integration so credentials live in the global store
      // rather than in committed config. Servers that connect anonymously simply never use the method.
      const register = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        const target = remoteTarget(entry)
        if (!target || target.config.oauth === false) return
        // Key identity on name + url, not url alone: two configs for the same url under different names are
        // distinct logical servers that may hold different accounts, so they must not share a credential row.
        const suffix =
          "mcp_" +
          createHash("sha1")
            .update(name + "\u0000" + target.config.url)
            .digest("hex")
            .slice(0, 16)
        const integrationID = Integration.ID.make(suffix)
        entry.integrationID = integrationID
        const methodID = Integration.MethodID.make(suffix)
        // Each registration gets its own child scope so disposal detaches it from the root scope
        // entirely; registering directly on root would accumulate a dead finalizer per replaced or
        // removed server for the lifetime of the layer.
        const scope = yield* Scope.fork(root)
        entry.registration = { dispose: Scope.close(scope, Exit.void) }
        yield* integration
          .transform((editor) => {
            editor.update(integrationID, (ref) => {
              ref.name = name
              ref.metadata = { source: "mcp" }
            })
            editor.method.update({
              integrationID,
              method: { id: methodID, type: "oauth", label: name },
              authorize: () =>
                Effect.gen(function* () {
                  const { McpOAuth } = yield* Effect.promise(() => import("./oauth.js"))
                  return yield* McpOAuth.authorize({ name, target, integrationID, methodID }).pipe(
                    Effect.provideService(Credential.Service, credentials),
                    Effect.provideService(FetchHttpClient.Fetch, fetch),
                  )
                }),
            })
          })
          .pipe(Scope.provide(scope))
      })
      const requireServer = Effect.fnUntraced(function* (name: ServerName) {
        const entry = entries.get(name)
        if (!entry) return yield* new NotFoundError({ server: name })
        return entry
      })
      const connected = Effect.fnUntraced(function* (name: ServerName) {
        const entry = yield* requireServer(name)
        yield* entry.startup.await
        if (entry.retry) yield* transition(revive(entry).pipe(locks.withLock(name)))
        else if (needsAuth(entry)) yield* transition(reauthenticate(name, entry).pipe(locks.withLock(name)))
        return { entry, client: entry.connection.client }
      })

      // The credential one start connects with: the integration's latest, or none. Read it once per start and
      // pass the result along, so anything keyed on it and the provider it builds agree on the account.
      const selectCredential = (entry: ServerEntry) =>
        entry.config.type === "remote" && entry.integrationID
          ? credentials.list(entry.integrationID).pipe(
              Effect.map((rows) => {
                const credential = rows.at(-1)
                entry.credentialID = credential?.id
                return credential
              }),
            )
          : Effect.succeed(undefined)

      const connectProvider = Effect.fnUntraced(function* (
        name: ServerName,
        entry: ServerEntry,
        credential: Credential.Info | undefined,
      ) {
        const target = remoteTarget(entry)
        if (!target || !entry.integrationID) return undefined
        const { McpOAuth } = yield* Effect.promise(() => import("./oauth.js"))
        return yield* McpOAuth.connectProvider({ server: name, target, credential }).pipe(
          Effect.provideService(Credential.Service, credentials),
          Effect.provideService(FetchHttpClient.Fetch, fetch),
        )
      })

      // Reconnect only when a request needs the server. The caller holds the server lock, so concurrent requests
      // share one attempt; a failed attempt leaves its backoff in place for the others to observe.
      const revive = Effect.fnUntraced(function* (entry: ServerEntry) {
        if (!entry.retry || entry.connection.client) return
        if ((yield* Clock.currentTimeMillis) < entry.retry.retryAt) return
        yield* entry.connection.start
      })

      // Credential events reach only this process, so a server waiting for sign-in also checks for an account another
      // process selected. Runs under the server lock.
      const reauthenticate = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        if (entries.get(name) !== entry || !needsAuth(entry)) return
        const previous = entry.credentialID
        if ((yield* selectCredential(entry))?.id === previous) return
        yield* switchCredential(name, entry)
      })

      const savedKeys = Effect.fnUntraced(function* (entry: ServerEntry, credentialID?: string) {
        const cwd = yield* Effect.promise(async () => {
          if (entry.config.type !== "local") return undefined
          const { McpStdio } = await import("./stdio.js")
          return McpStdio.resolveCwd(location.directory, entry.config.cwd)
        })
        const key = (cwd?: string) =>
          McpResilience.SAVED_PREFIX +
          Hash.sha256(
            JSON.stringify([
              location.workspaceID,
              entry.config.type === "remote"
                ? McpPool.catalogKey({
                    config: entry.config,
                    credential: credentialID,
                    clientInfo: options?.clientInfo,
                    skills,
                  })
                : McpPool.catalogKey({
                    config: entry.config,
                    cwd,
                    clientInfo: options?.clientInfo,
                    skills,
                  }),
            ]),
          )
        return entry.config.type === "local" ? [key(cwd), key()] : [key()]
      })

      const load = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        if (entry.config.disabled || !resilient) return
        const credential = yield* selectCredential(entry)
        for (const key of yield* savedKeys(entry, credential?.id)) {
          const saved = Option.getOrUndefined(McpResilience.decodeSaved(yield* kv.get(key)))
          if (!saved) continue
          entry.retained = { tools: saved.tools, instructions: saved.instructions }
          return yield* bus.publish(McpEvent.ToolsChanged, { server: name })
        }
      })

      // Capture the listing and its credential identity before writing, so a later reconnect cannot save one
      // connection's tools under another connection's key.
      const save = Effect.fnUntraced(function* (entry: ServerEntry) {
        const tools = entry.connection.tools
        if (!tools || !resilient) return
        const value = McpResilience.encodeSaved({
          updated: yield* Clock.currentTimeMillis,
          tools,
          instructions: entry.connection.skills?.some((skill) => skill.resources !== "dynamic")
            ? undefined
            : entry.connection.client?.instructions,
        })
        const keys = yield* savedKeys(entry, entry.credentialID)
        // Connection callbacks are ordered. Awaiting both writes keeps a later skills/tools change from overtaking them.
        yield* Effect.forEach(keys, (key) => kv.set(key, value), { discard: true })
      })

      const dropRetained = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        entry.retry = undefined
        entry.tagged = undefined
        if (!entry.retained) return
        entry.retained = undefined
        yield* bus.publish(McpEvent.ToolsChanged, { server: name })
      })

      // Runs under the server lock. A shared connection may already have emptied its catalogs, so retain the last
      // tagged list as a fallback too.
      const retain = Effect.fnUntraced(function* (entry: ServerEntry, snapshot?: McpConnection.Snapshot) {
        if (!resilient) return
        const tools = snapshot
          ? snapshot.tools
          : (entry.connection.tools ?? entry.retained?.tools ?? entry.tagged?.source)
        const instructions = snapshot
          ? snapshot.instructions
          : (entry.connection.client?.instructions ?? entry.retained?.instructions)
        const skills = snapshot ? snapshot.skills : entry.connection.skills
        entry.retained = tools
          ? { tools, instructions: skills?.some((skill) => skill.resources !== "dynamic") ? undefined : instructions }
          : undefined
      })

      const restart = Effect.fnUntraced(function* (entry: ServerEntry) {
        yield* retain(entry)
        entry.retry = undefined
        yield* entry.connection.stop
        yield* entry.connection.start
      })

      // Runs under the server lock. Another account's tools never carry over, even when the new start ends in
      // needs_auth; only a listing saved for the new credential stands in until it connects.
      const switchCredential = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        yield* entry.connection.stop
        yield* dropRetained(name, entry)
        yield* load(name, entry)
        yield* entry.connection.start
      })

      // A connection that ended on its own keeps its last tools. Only an actual request may revive it.
      const drop = Effect.fnUntraced(function* (
        name: ServerName,
        entry: ServerEntry,
        failure: McpConnection.Failure,
        snapshot?: McpConnection.Snapshot,
      ) {
        yield* retain(entry, snapshot)
        entry.retry = failure.status === "failed" ? { failures: 0, retryAt: 0 } : undefined
        advance(entry, { _tag: "Failed", failure })
        yield* entry.connection.stop
        yield* Effect.logWarning("mcp connection dropped", { server: name, error: failure.error })
        yield* bus.publish(McpEvent.StatusChanged, { server: name })
      })

      const elicitation: McpClient.ElicitationHandler = {
        create: (input: {
          readonly server: string
          readonly params: McpClient.ElicitationParams
          readonly signal: AbortSignal
        }) =>
          Effect.gen(function* () {
            if (input.params.mode === "url") {
              const formID = Form.ID.create()
              // Legacy only: 2026-07-28 has no elicitationId and no completion notification, so the form
              // settles when the user confirms and the SDK retries the tool call itself.
              const elicitationID = input.params.elicitationId
              const key = elicitationID === undefined ? undefined : input.server + "\u0000" + elicitationID
              if (key) urlElicitations.set(key, formID)
              return yield* forms
                .ask({
                  id: formID,
                  sessionID: GLOBAL_ELICITATION_SESSION_ID,
                  title: `${input.server} is requesting input`,
                  metadata: {
                    kind: "mcp-elicitation",
                    server: input.server,
                    ...(elicitationID === undefined ? {} : { elicitationID }),
                    message: input.params.message,
                  },
                  fields: [{ key: URL_ELICITATION_FIELD_KEY, type: "external", url: input.params.url }],
                })
                .pipe(
                  Effect.raceFirst(waitForAbort(input.signal)),
                  Effect.ensuring(Effect.sync(() => key && urlElicitations.delete(key))),
                  Effect.map(
                    (state): McpClient.ElicitationResult => ({
                      action: state.status === "answered" ? "accept" : "cancel",
                    }),
                  ),
                )
            }
            const params = input.params
            const [field, ...fields] = Object.entries(params.requestedSchema.properties).map(([key, property]) =>
              toElicitationField(key, property, params.requestedSchema.required?.includes(key) === true),
            )
            if (!field) return { action: "accept" as const, content: {} }
            return yield* forms
              .ask({
                sessionID: GLOBAL_ELICITATION_SESSION_ID,
                title: `${input.server} is requesting input`,
                metadata: { kind: "mcp-elicitation", server: input.server, message: params.message },
                fields: [field, ...fields],
              })
              .pipe(
                Effect.raceFirst(waitForAbort(input.signal)),
                Effect.map((state): McpClient.ElicitationResult => {
                  if (state.status !== "answered") return { action: "cancel" }
                  return {
                    action: "accept",
                    content: Object.fromEntries(
                      Object.entries(state.answer).map(
                        ([key, value]): [string, NonNullable<McpClient.ElicitationResult["content"]>[string]] =>
                          typeof value === "object" ? [key, Array.from(value)] : [key, value],
                      ),
                    ),
                  }
                }),
              )
          }).pipe(
            // A shared connection runs its handlers outside this Location; forms must still belong to it.
            Effect.provideService(Location.Service, location),
          ),
        complete: (input: { readonly server: string; readonly elicitationID: string }) =>
          Effect.gen(function* () {
            const formID = urlElicitations.get(input.server + "\u0000" + input.elicitationID)
            if (!formID) return
            yield* forms.reply({ id: formID, answer: { [URL_ELICITATION_FIELD_KEY]: true } }).pipe(Effect.ignore)
          }),
      }

      const makeEntry = (name: ServerName, config: Mcp.ServerConfig, started: number): ServerEntry => {
        // Local servers run on this Location's execution plane, so only Locations on the host share them.
        const pooled =
          config.pool === true &&
          config.protocol !== "legacy" &&
          (config.type === "remote" || environment.local === true)
        const base: Omit<McpConnection.Input, "endpointLoads" | "shared" | "spec"> = {
          authProvider: Effect.suspend(() =>
            selectCredential(entry).pipe(Effect.flatMap((credential) => connectProvider(name, entry, credential))),
          ),
          elicitation,
          environment,
          fetch,
          scope: servers,
          lock: locks.withLock(name),
          callbacks,
          fork,
          events: {
            connecting: Effect.gen(function* () {
              // A server still pending from creation keeps the window that started with its entry. Announce the
              // handshake so connect() and credential reconnects don't show a stale disabled/failed status for the
              // duration of the connection attempt.
              advance(entry, {
                _tag: "Connecting",
                attempt: { _tag: "Starting", started: yield* Clock.currentTimeMillis, settled: Latch.makeUnsafe() },
              })
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
            }),
            connected: Effect.gen(function* () {
              advance(entry, { _tag: "Settled" })
              entry.retained = undefined
              entry.retry = undefined
              yield* save(entry)
              yield* Effect.logInfo("mcp connected", { server: name, tools: entry.connection.tools?.length })
              // Announce every list a consumer may read, since each reads them only on these events. A
              // connection another Location already holds has loaded its prompts, and no later change
              // would tell this one; prompts still loading read empty now and announce themselves later.
              for (const kind of McpConnection.KINDS) yield* bus.publish(changes[kind], { server: name })
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
            }),
            failed: (failure) =>
              Effect.gen(function* () {
                if (entry.retained) {
                  entry.retry =
                    failure.status === "failed"
                      ? McpResilience.nextRetry(entry.retry, yield* Clock.currentTimeMillis)
                      : undefined
                  advance(entry, { _tag: "Failed", failure })
                  yield* Effect.logWarning("mcp reconnect failed", { server: name, error: failure.error })
                  return yield* bus.publish(McpEvent.StatusChanged, { server: name })
                }
                entry.retry = undefined
                advance(entry, { _tag: "Failed", failure })
                yield* Effect.logWarning("mcp connect failed", { server: name, status: failure })
                yield* bus.publish(McpEvent.StatusChanged, { server: name })
              }),
            // An attempt interrupted before it reported an outcome stays pending, but no longer holds anyone up.
            settled: Effect.suspend(() => {
              advance(entry, { _tag: "Settled" })
              return entry.startup.open
            }),
            closed: (failure, snapshot) =>
              Effect.gen(function* () {
                if (resilient) return yield* drop(name, entry, failure, snapshot)
                entry.retry = undefined
                advance(entry, { _tag: "Failed", failure })
                yield* entry.connection.stop
                yield* bus.publish(McpEvent.StatusChanged, { server: name })
              }),
            // The connection performs the recovery itself, which is important when a pool owns that connection.
            expired: Effect.gen(function* () {
              if (!resilient) return
              yield* retain(entry)
              entry.retry = { failures: 0, retryAt: 0 }
              advance(entry, { _tag: "Failed", failure: { status: "failed", error: "MCP session expired" } })
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
            }),
            changed: (kind) =>
              Effect.gen(function* () {
                if (kind === "tools" || kind === "skills") yield* save(entry)
                yield* bus.publish(changes[kind], { server: name })
              }),
          },
        }
        const connection = (spec: McpConnection.Spec) =>
          pooled
            ? pool.connection({
                ...base,
                spec,
                select: Effect.gen(function* () {
                  if (spec.target.type === "remote") {
                    const credential = yield* selectCredential(entry)
                    return {
                      key: McpPool.key({ ...spec, config: spec.target.config, credential: credential?.id }),
                      authProvider: connectProvider(name, entry, credential),
                    }
                  }
                  // Resolved exactly as the spawn resolves it, `~` included, so the key matches where the server runs.
                  const { McpStdio } = yield* Effect.promise(() => import("./stdio.js"))
                  return {
                    key: McpPool.key({
                      ...spec,
                      config: spec.target.config,
                      cwd: McpStdio.resolveCwd(spec.directory, spec.target.config.cwd),
                    }),
                    authProvider: base.authProvider,
                  }
                }),
              })
            : McpConnection.make({ ...base, spec, endpointLoads: pool.endpointLoads })
        const target = McpTarget.parse(name, config)
        const entry: ServerEntry = {
          config,
          target,
          phase: { _tag: "Starting", started, settled: Latch.makeUnsafe() },
          startup: Latch.makeUnsafe(),
          connection: Result.isFailure(target)
            ? McpConnection.invalid(base.events, target.failure)
            : connection({
                name,
                target: target.success,
                directory: location.directory,
                clientInfo: options?.clientInfo,
                skills,
              }),
        }
        return entry
      }

      // MCP.tools() runs every step and the tool registry compares tools by identity, so tag the
      // connection's list once per listing instead of on every read.
      const serverTools = (name: ServerName, entry: ServerEntry) => {
        const source = entry.connection.tools ?? entry.retained?.tools
        if (!source) return []
        if (entry.tagged?.source !== source)
          entry.tagged = {
            source,
            tools: source.map(
              (tool): Tool => ({
                ...tool,
                server: name,
                codemode: entry.config.codemode,
              }),
            ),
          }
        return entry.tagged.tools
      }

      const toCatalog = (name: ServerName, catalog: McpConnection.Catalog) =>
        ResourceCatalog.make({
          resources: catalog.resources.map((resource) =>
            Resource.make({
              server: name,
              name: resource.name,
              uri: resource.uri,
              description: resource.description,
              mimeType: resource.mimeType,
            }),
          ),
          templates: catalog.templates.map((template) =>
            ResourceTemplate.make({
              server: name,
              name: template.name,
              uriTemplate: template.uriTemplate,
              description: template.description,
              mimeType: template.mimeType,
            }),
          ),
        })

      const disposeServer = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        advance(entry, { _tag: "Settled" })
        yield* entry.connection.stop
        yield* dropRetained(name, entry)
        if (entry.registration) yield* entry.registration.dispose
      })

      const replaceServer = Effect.fnUntraced(function* (name: ServerName, serverConfig: Mcp.ServerConfig) {
        const previous = entries.get(name)
        if (previous) yield* disposeServer(name, previous)
        const entry = makeEntry(name, serverConfig, yield* Clock.currentTimeMillis)
        entries.set(name, entry)
        yield* Effect.gen(function* () {
          yield* register(name, entry)
          yield* load(name, entry)
          if (serverConfig.disabled) {
            advance(entry, { _tag: "Disabled" })
            yield* bus.publish(McpEvent.StatusChanged, { server: name })
            return
          }
          yield* entry.connection.start
        }).pipe(
          // Settle startup even when registration fails or replacement is interrupted, so readers cannot hang.
          Effect.ensuring(
            Effect.suspend(() => {
              advance(entry, { _tag: "Settled" })
              return entry.startup.open
            }),
          ),
        )
      })

      const removeServer = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        yield* disposeServer(name, entry)
        // Credentials are keyed by name + URL and intentionally survive removal for a later re-add.
        entries.delete(name)
        yield* bus.publish(McpEvent.StatusChanged, { server: name })
      })

      const toAttachedTools = (server: ServerName, tools: ReadonlyArray<McpClient.Tool>) =>
        tools.map((tool): Tool => ({ ...tool, server }))

      const detach = Effect.fnUntraced(function* (name: ServerName, entry: AttachedEntry) {
        const stack = attached.get(name) ?? []
        if (!stack.includes(entry)) return
        const remaining = stack.filter((item) => item !== entry)
        const next = remaining.at(-1)
        if (!next) {
          attached.delete(name)
          yield* Scope.close(entry.scope, Exit.void)
          return yield* bus.publish(McpEvent.ToolsChanged, { server: name })
        }
        // Unlocked reads must never pick a closing connection, so update the stack before closing it.
        attached.set(name, remaining)
        yield* Scope.close(entry.scope, Exit.void)
        // Closing an idle connection changes nothing visible.
        if (stack.at(-1) !== entry) return
        // Idle connections ignore tool list changes, so the one taking over lists its tools again. A short
        // timeout keeps a half-open connection from holding the lock; it then keeps its stored tools.
        const previous = next.tools
        yield* next.client.tools().pipe(
          Effect.timeout(FALLBACK_LIST_TIMEOUT),
          Effect.map((tools) => {
            next.tools = toAttachedTools(name, tools)
          }),
          Effect.ignore,
        )
        // Readers may have seen the stored tools in the meantime, so compare against both.
        if (!isDeepStrictEqual(entry.tools, next.tools) || !isDeepStrictEqual(previous, next.tools))
          yield* bus.publish(McpEvent.ToolsChanged, { server: name })
      })

      // The handshake runs interruptibly and outside the lock, so a stalled client never blocks detach or
      // fallback for its name; the lock only guards adding the finished connection to the stack.
      const attach = Effect.fnUntraced(function* (name: ServerName, transport: Transport) {
        const { McpClient } = yield* Effect.promise(() => import("./client.js"))
        const scope = yield* Effect.acquireRelease(Scope.fork(root), (scope) => Scope.close(scope, Exit.void))
        // The client registers its own close only once initialized; closing the scope mid-handshake (caller
        // interruption or Location shutdown) must still close the transport right away.
        yield* Scope.addFinalizer(scope, Effect.promise(() => transport.close()).pipe(Effect.ignore))
        let closed = false
        const result = yield* McpClient.connect({
          server: name,
          target: { type: "attached", transport },
          directory: location.directory,
          elicitation,
          clientInfo: options?.clientInfo,
        }).pipe(
          Effect.tap((connection) =>
            Effect.sync(() =>
              connection.onClose(() => {
                closed = true
              }),
            ),
          ),
          Effect.flatMap((connection) => connection.tools().pipe(Effect.map((tools) => ({ connection, tools })))),
          Effect.provideService(Environment.Service, environment),
          Scope.provide(scope),
          Effect.onError(() => Scope.close(scope, Exit.void)),
          Effect.mapError((error) =>
            error instanceof McpClient.ConnectError
              ? error
              : new McpClient.ConnectError({ server: name, message: error.message }),
          ),
        )
        const register = Effect.gen(function* () {
          if (closed) {
            yield* Scope.close(scope, Exit.void)
            return yield* new McpClient.ConnectError({ server: name, message: "Connection closed" })
          }
          const entry: AttachedEntry = { scope, client: result.connection, tools: toAttachedTools(name, result.tools) }
          attached.set(name, [...(attached.get(name) ?? []), entry])
          const locked = <E>(effect: Effect.Effect<void, E>) =>
            fork(effect.pipe(attachedLocks.withLock(name), Effect.ignore))
          result.connection.onClose(() => locked(detach(name, entry)))
          // Bounded like fallback so a connection that stalls after announcing a change cannot hold the lock.
          const refresh = result.connection.tools().pipe(
            Effect.timeout(FALLBACK_LIST_TIMEOUT),
            Effect.map((tools) => {
              entry.tools = toAttachedTools(name, tools)
            }),
            Effect.andThen(bus.publish(McpEvent.ToolsChanged, { server: name })),
          )
          result.connection.onToolsChanged(() =>
            locked(Effect.suspend(() => (attached.get(name)?.at(-1) === entry ? refresh : Effect.void))),
          )
          yield* Effect.logInfo("mcp client attached", { server: name, tools: entry.tools.length })
          yield* bus.publish(McpEvent.ToolsChanged, { server: name })
          return entry
        })
        yield* Effect.acquireRelease(register.pipe(attachedLocks.withLock(name)), (entry) =>
          detach(name, entry).pipe(attachedLocks.withLock(name)),
        )
      })

      let booted = false
      const overrides = new Map<ServerName, Mcp.ServerConfig | false>()
      const reconcileLock = Semaphore.makeUnsafe(1)
      const reconcile = Effect.fnUntraced(function* () {
        const servers = state.get()
        if (!booted) {
          booted = true
          const started = yield* Clock.currentTimeMillis
          for (const [name, server] of servers) {
            entries.set(name, makeEntry(name, server, started))
          }
          yield* Effect.forEach(entries, ([name, entry]) => register(name, entry), { discard: true })
          // Saved tools are available before any connection starts, so the first step need not wait for them.
          yield* Effect.forEach(entries, ([name, entry]) => load(name, entry), {
            concurrency: "unbounded",
            discard: true,
          })

          // Initial connections stay asynchronous so one slow server does not block Location startup.
          for (const [name, entry] of entries) {
            if (entry.config.disabled) {
              advance(entry, { _tag: "Disabled" })
              entry.startup.openUnsafe()
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
              continue
            }
            fork(
              Effect.gen(function* () {
                // connect() or disconnect() may have settled the server while this startup waited to run.
                if (!starting(entry.phase)) return yield* entry.startup.open
                yield* entry.connection.start
              }).pipe(locks.withLock(name)),
            )
          }
          return
        }

        for (const [name, entry] of entries) {
          const updated = servers.get(name)
          if (isDeepStrictEqual(entry.config, updated)) continue
          yield* (updated ? replaceServer(name, updated) : removeServer(name, entry)).pipe(locks.withLock(name))
        }
        for (const [name, updated] of servers) {
          if (!entries.has(name)) yield* replaceServer(name, updated).pipe(locks.withLock(name))
        }
      })

      // Bring a server online (or back to needs_auth) when its integration's credential changes, so an
      // OAuth login takes effect without a restart. Only fires for the integrations we registered.
      const reconnect = (integrationID: Integration.ID) =>
        Effect.gen(function* () {
          const match = Array.from(entries).find(([, entry]) => entry.integrationID === integrationID)
          if (!match) return
          const name = match[0]
          yield* Effect.gen(function* () {
            // add() or remove() may have replaced or deleted the entry while we waited for the lock.
            const entry = entries.get(name)
            if (!entry || entry.integrationID !== integrationID) return
            if (disabled(entry.phase)) return
            yield* switchCredential(name, entry)
          }).pipe(locks.withLock(name))
        })
      fork(
        bus
          .subscribe(Credential.Event.Switched)
          .pipe(Stream.runForEach((event) => Effect.sync(() => fork(reconnect(event.data.integrationID))))),
      )
      // Runtime `add`/`remove` overrides seed initial state so downstream transforms (codemode defaults,
      // plugin updates, and managed policy denials) still see and govern runtime-added servers. Skipping
      // `editor.set` only for runtime-removed names keeps third-party plugin `set` semantics unchanged
      // while eliminating separate `removed` tombstones from `Data`.
      const state: State.Interface<Data, Editor> = State.create<Data, Editor>({
        name: "mcp",
        initial: () =>
          new Map(
            Array.from(overrides).flatMap(([name, config]) =>
              config === false ? [] : [[name, cloneConfig(config)] as const],
            ),
          ),
        editor: (servers) => ({
          list: () => Array.from(servers),
          get: (server) => servers.get(ServerName.make(server)),
          set: (server, serverConfig) => {
            const name = ServerName.make(server)
            if (overrides.get(name) === false) return
            servers.set(name, cloneConfig(serverConfig))
          },
          update: (server, update) => {
            const current = servers.get(ServerName.make(server))
            if (!current) return
            update(current)
          },
          remove: (server) => servers.delete(ServerName.make(server)),
        }),
        notify: () => State.reconcile(root, fork, () => reconcileLock.withPermit(reconcile())),
      })

      return Service.of({
        transform: state.transform,
        reload: state.reload,
        servers: Effect.fn("MCP.servers")(function* () {
          return Array.from(entries)
            .toSorted(([a], [b]) => a.localeCompare(b))
            .map(
              ([name, entry]): ServerInfo => ({
                name,
                status: status(entry),
                title: entry.connection.client?.title,
                integrationID: entry.integrationID,
              }),
            )
        }),
        add: Effect.fn("MCP.add")(function* (server, config) {
          const name = ServerName.make(server)
          overrides.set(name, config)
          yield* state.reload()
        }),
        connect: Effect.fn("MCP.connect")(function* (server) {
          const name = ServerName.make(server)
          yield* transition(
            Effect.gen(function* () {
              const entry = yield* requireServer(name)
              yield* restart(entry)
            }).pipe(locks.withLock(name)),
          )
        }),
        disconnect: Effect.fn("MCP.disconnect")(function* (server) {
          const name = ServerName.make(server)
          yield* transition(
            Effect.gen(function* () {
              const entry = yield* requireServer(name)
              yield* entry.connection.stop
              advance(entry, { _tag: "Disabled" })
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
              yield* dropRetained(name, entry)
            }).pipe(locks.withLock(name)),
          )
        }),
        remove: Effect.fn("MCP.remove")(function* (server) {
          const name = ServerName.make(server)
          yield* requireServer(name)
          overrides.set(name, false)
          yield* state.reload()
        }),
        attach: Effect.fn("MCP.attach")(function* (client, transport) {
          yield* attach(ServerName.make(client), transport)
        }),
        // Reads report what is connected now; servers still starting contribute once they publish a change.
        tools: Effect.fn("MCP.tools")(function* () {
          const clients = Array.from(attached.values()).flatMap((stack) => stack.at(-1)?.tools ?? [])
          // Match callTool: an attached client's tool shadows a configured server's tool of the same name.
          const shadowed = new Set(clients.map((tool) => `${tool.server}\0${tool.name}`))
          return [
            ...Array.from(entries)
              .flatMap(([name, entry]) => serverTools(name, entry))
              .filter((tool) => !shadowed.has(`${tool.server}\0${tool.name}`)),
            ...clients,
          ].toSorted((a, b) => a.server.localeCompare(b.server) || a.name.localeCompare(b.name))
        }),
        awaitStartup: Effect.fn("MCP.awaitStartup")(function* () {
          const now = yield* Clock.currentTimeMillis
          yield* Effect.all(
            Array.from(entries.values()).flatMap((entry) => {
              const attempt = starting(entry.phase)
              if (!attempt || entry.retained) return []
              const remaining = attempt.started + STARTUP_GRACE_MS - now
              return remaining > 0 ? [attempt.settled.await.pipe(Effect.raceFirst(Effect.sleep(remaining)))] : []
            }),
            { concurrency: "unbounded", discard: true },
          )
        }),
        callTool: Effect.fn("MCP.callTool")(function* (input) {
          const server = ServerName.make(input.server)
          const call = (connection: McpClient.Connection) =>
            connection.callTool({ name: input.name, args: input.args, sessionID: input.sessionID })
          const failed = (owner: string) =>
            Effect.mapError(
              (error: Error) =>
                new ToolCallError({
                  server,
                  tool: input.name,
                  message: `MCP tool "${input.name}" on ${owner} "${server}" failed: ${error.message}`,
                }),
            )
          // An attached client owns the tools it lists, even when a configured server shares its name, and
          // owns its name outright when no configured server has it.
          const client = attached.get(server)?.at(-1)
          if (client && (client.tools.some((tool) => tool.name === input.name) || !entries.has(server)))
            return yield* call(client.client).pipe(failed("client"))
          const target = yield* connected(server)
          if (!target.client)
            return yield* new ToolCallError({
              server,
              tool: input.name,
              message: unavailable(server, target.entry),
            })
          return yield* target.entry.connection.recovering(target.client, call).pipe(failed("server"))
        }),
        instructions: Effect.fn("MCP.instructions")(function* () {
          // An attached client's instructions speak for its name, as its tools do; the newest live one serves.
          const clients = Array.from(attached).flatMap(([server, stack]) => {
            const instructions = stack.at(-1)?.client.instructions
            return instructions ? [{ server, instructions }] : []
          })
          const replaced = new Set(clients.map((client) => client.server))
          return Array.from(entries)
            .flatMap(([server, entry]) => {
              const instructions = entry.connection.client?.instructions ?? entry.retained?.instructions
              // A server that offers skills says what it needs to in them. Dynamic skills aren't registered.
              if (!instructions || entry.connection.skills?.some((skill) => skill.resources !== "dynamic")) return []
              return replaced.has(server) ? [] : [{ server, instructions }]
            })
            .concat(clients)
            .toSorted((a, b) => a.server.localeCompare(b.server))
        }),
        prompts: Effect.fn("MCP.prompts")(function* () {
          return Array.from(entries)
            .flatMap(([server, entry]) =>
              (entry.connection.prompts ?? []).map((prompt): Prompt => ({ ...prompt, server })),
            )
            .toSorted((a, b) => a.server.localeCompare(b.server) || a.name.localeCompare(b.name))
        }),
        prompt: Effect.fn("MCP.prompt")(function* (input) {
          const target = yield* connected(ServerName.make(input.server))
          if (!target.client) return undefined
          return yield* target.entry.connection.recovering(target.client, (connection) =>
            connection.prompt({ name: input.name, args: input.args }),
          )
        }),
        resourceCatalog: Effect.fn("MCP.resourceCatalog")(function* () {
          const empty = ResourceCatalog.make({ resources: [], templates: [] })
          const catalogs = yield* Effect.forEach(
            Array.from(entries),
            ([name, entry]) =>
              entry.connection.client
                ? entry.connection.catalog(entry.connection.client).pipe(
                    Effect.map((catalog) => toCatalog(name, catalog)),
                    Effect.orElseSucceed(() => empty),
                  )
                : Effect.succeed(empty),
            { concurrency: "unbounded" },
          )
          return mergeCatalogs(catalogs)
        }),
        resources: Effect.fn("MCP.resources")(function* (input) {
          const name = ServerName.make(input.server)
          const target = yield* connected(name)
          if (!target.client) return ResourceCatalog.make({ resources: [], templates: [] })
          return mergeCatalogs([toCatalog(name, yield* target.entry.connection.catalog(target.client))])
        }),
        readResource: Effect.fn("MCP.readResource")(function* (input) {
          const name = ServerName.make(input.server)
          const target = yield* connected(name)
          if (!target.client) return undefined
          const result = yield* target.entry.connection.recovering(target.client, (connection) =>
            connection.readResource({ uri: input.uri }),
          )
          if (!result) return undefined
          return ResourceContent.make({
            server: name,
            uri: input.uri,
            contents: result.contents.map((part) =>
              "text" in part
                ? { type: "text", uri: part.uri, text: part.text, mimeType: part.mimeType }
                : { type: "blob", uri: part.uri, blob: part.blob, mimeType: part.mimeType },
            ),
          })
        }),
        skills: Effect.fn("MCP.skills")(function* () {
          return Array.from(entries).flatMap(([server, entry]) =>
            (entry.connection.skills ?? []).map((skill): Skill => ({ server, entry: skill })),
          )
        }),
        getSkill: Effect.fn("MCP.getSkill")(function* (input) {
          const name = ServerName.make(input.server)
          const target = yield* connected(name)
          if (!target.client) return yield* Effect.fail(new Error(unavailable(name, target.entry)))
          return yield* target.entry.connection.recovering(target.client, (connection) =>
            connection.skills
              ? connection.skills.get(input.uri)
              : Effect.fail(new Error(`MCP server "${name}" does not offer skills`)),
          )
        }),
        readSkill: Effect.fn("MCP.readSkill")(function* (input) {
          const name = ServerName.make(input.server)
          const target = yield* connected(name)
          if (!target.client) return yield* Effect.fail(new Error(unavailable(name, target.entry)))
          return yield* target.entry.connection.recovering(target.client, (connection) =>
            connection.skills
              ? connection.skills.read(input.entry, input.ref)
              : Effect.fail(new Error(`MCP server "${name}" does not offer skills`)),
          )
        }),
        events: Effect.fn("MCP.events")(function* (server) {
          return (yield* connected(ServerName.make(server))).client?.events
        }),
        follow,
        subscribe: Effect.fn("MCP.subscribe")(function* (server, input) {
          const name = ServerName.make(server)
          yield* requireServer(name)
          const id = "mcpsub_" + Hash.sha256(canonicalJson([name, input.name, input.arguments ?? {}])).slice(0, 24)
          const existing = followed.get(id)
          if (existing && existing.status.status !== "ended") return view(existing)
          const sub: Followed = {
            id,
            server: name,
            name: input.name,
            arguments: input.arguments,
            status: { status: "pending" },
            // Only a resumed subscription keeps the event IDs it delivered; one given a cursor starts over from it.
            position:
              input.cursor === undefined
                ? (existing?.position ?? { cursor: null, seen: [] })
                : { cursor: input.cursor, seen: [] },
          }
          followed.set(id, sub)
          yield* bus.publish(McpEvent.ExperimentalSubscriptionChanged, { id })
          runStream(id, publish(sub))
          return view(sub)
        }),
        unsubscribe: Effect.fn("MCP.unsubscribe")(function* (id) {
          if (!followed.delete(id)) return
          yield* FiberMap.remove(streams, id)
          yield* bus.publish(McpEvent.ExperimentalSubscriptionChanged, { id })
        }),
        subscriptions: Effect.fn("MCP.subscriptions")(function* () {
          return Array.from(followed.values(), view)
        }),
      })
    }),
  )

function mergeCatalogs(catalogs: ReadonlyArray<ResourceCatalog>) {
  return ResourceCatalog.make({
    resources: catalogs
      .flatMap((catalog) => catalog.resources)
      .toSorted(
        (a, b) => a.server.localeCompare(b.server) || a.name.localeCompare(b.name) || a.uri.localeCompare(b.uri),
      ),
    templates: catalogs
      .flatMap((catalog) => catalog.templates)
      .toSorted(
        (a, b) =>
          a.server.localeCompare(b.server) ||
          a.name.localeCompare(b.name) ||
          a.uriTemplate.localeCompare(b.uriTemplate),
      ),
  })
}

export function configured(options?: Options) {
  return makeLocationNode({
    service: Service,
    layer: layer(options),
    deps: [
      Location.node,
      Environment.node,
      Bus.node,
      Form.node,
      Integration.node,
      Credential.node,
      Flag.node,
      KV.node,
      httpFetch,
      McpPool.node,
    ],
  })
}

export const node = configured()

// Schema `optional` strips undefined-valued properties on encode, so fields can assign
// optional properties directly instead of conditionally spreading them.
function toElicitationField(key: string, property: ElicitationProperty, required: boolean): Form.Field {
  // Some servers emit machine titles like "string with format email"; prefer description/key over those.
  const machineTitle = /^(boolean|string|number|integer|array|object)(\s+with\b.*|\s+in\b.*)?$/i
  const title =
    property.title && !machineTitle.test(property.title.trim()) ? property.title : (property.description ?? key)
  const base = {
    key,
    title,
    description: property.description === title ? undefined : property.description,
    required: required || undefined,
  }
  switch (property.type) {
    case "boolean":
      return { ...base, type: "boolean", default: property.default }
    case "number":
    case "integer":
      return {
        ...base,
        type: property.type,
        minimum: property.minimum,
        maximum: property.maximum,
        default: property.default,
      }
    case "array":
      return {
        ...base,
        type: "multiselect",
        options:
          "anyOf" in property.items
            ? property.items.anyOf.map((option) => ({ value: option.const, label: option.title }))
            : property.items.enum.map((value) => ({ value, label: value })),
        custom: false,
        minItems: property.minItems,
        maxItems: property.maxItems,
        default: property.default,
      }
    case "string": {
      const options =
        "oneOf" in property
          ? property.oneOf.map((option) => ({ value: option.const, label: option.title }))
          : "enum" in property
            ? property.enum.map((value, index) => ({
                value,
                label: ("enumNames" in property ? property.enumNames?.[index] : undefined) ?? value,
              }))
            : undefined
      return {
        ...base,
        type: "string",
        format: "format" in property ? property.format : undefined,
        minLength: "minLength" in property ? property.minLength : undefined,
        maxLength: "maxLength" in property ? property.maxLength : undefined,
        default: property.default,
        options,
        custom: options ? false : undefined,
      }
    }
  }
}

type ElicitationProperty = McpClient.ElicitationFormParams["requestedSchema"]["properties"][string]
