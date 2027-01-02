export * as Mcp from "./index.js"

import type { ConfigIdentity } from "@opencode/schema/config/identity"
import { Mcp } from "@opencode/schema/mcp"
import { McpEvent } from "@opencode/schema/mcp-event"
import { ephemeral } from "@opencode/schema/event"
import type { Session } from "@opencode/schema/session"
import type { Transport } from "@modelcontextprotocol/client"
import { createHash } from "node:crypto"
import { isDeepStrictEqual } from "node:util"
import {
  Cause,
  Clock,
  Context,
  Duration,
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
} from "effect"
import { FetchHttpClient } from "effect/http"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { httpFetch } from "@opencode/util/effect/app-node-platform"
import { Credential } from "../credential.js"
import { Bus } from "../bus.js"
import { Environment } from "../environment/index.js"
import { Flag } from "../flag.js"
import { Form } from "../form.js"
import { Identity } from "../identity.js"
import { Integration } from "../integration.js"
import { KV } from "../kv.js"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import { Location } from "../location.js"
import { Hash } from "@opencode/util/hash"
import { isRecord } from "@opencode/util/record"
import { waitForAbort } from "@opencode/util/process"
import { State } from "../state.js"
import type { McpClient } from "./client.js"
import { EventStreamRejectedError, EventStreamTerminatedError, reopen } from "./event-stream.js"
import { canonicalJson } from "../util/canonical-json.js"
import { McpConnection } from "./connection.js"
import { McpError } from "./errors.js"
import { McpLifecycle } from "./lifecycle.js"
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
export const AppCallResult = Mcp.AppCallResult
export type AppCallResult = Mcp.AppCallResult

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

type ServerEntry = {
  readonly config: Mcp.ServerConfig
  readonly target: Result.Result<McpTarget.Target, McpError.InvalidConfigError>
  phase: McpLifecycle.Phase
  readonly startup: Latch.Latch
  readonly connection: McpConnection.Connection
  // A lazy Location (issue #37844) creates this entry and its saved tools at boot but starts no
  // connection; the first real use starts it and clears this. An eager Location never sets it.
  lazy?: boolean
  // The connection's tool list tagged for this server, rebuilt only when the connection lists again.
  tagged?: { readonly source: ReadonlyArray<McpClient.Tool>; readonly tools: ReadonlyArray<Tool> }
  // Set when a remote server is registered as an OAuth integration; the credential lives in the global store, under
  // the identity's own integration for a server that uses one (see credentialsOf).
  integrationID?: Integration.ID
  // The identity whose token this server is sent instead of its own OAuth.
  readonly identity?: string
  // That identity's definition when the server's sign-in was registered, to register it again when it changes.
  definition?: ConfigIdentity.Info
  // The credential that authenticated this connection (null for anonymous, undefined before first selection).
  credentialID?: string | null
  registration?: State.Registration
  // Set once the server connects: a remote server's 404 or 410 after that is a restart that forgot the session, not a
  // server that's gone.
  connected?: true
}

// Where a server's credentials live: its identity's for a server that uses one, otherwise its own integration's.
const credentialsOf = (entry: ServerEntry) =>
  entry.identity ? Identity.integrationID(entry.identity) : entry.integrationID

// Only a remote server whose config parsed can sign in.
const remoteTarget = (entry: ServerEntry) =>
  Result.isSuccess(entry.target) && entry.target.success.type === "remote" ? entry.target.success : undefined

// Every phase change goes through here. The phase changes before a latch opens, which can resume a waiter at once.
// Returns whether retained tools changed, so callers can publish ToolsChanged when tools appear or vanish.
const advance = (entry: ServerEntry, transition: McpLifecycle.Transition) => {
  const previous = entry.phase
  const updated = McpLifecycle.next(previous, transition)
  entry.phase = updated
  if (updated !== previous) McpLifecycle.settle(previous)
  const hadRetained = McpLifecycle.retained(previous) !== undefined
  const hasRetained = McpLifecycle.retained(updated) !== undefined
  if (
    (hadRetained && !hasRetained) ||
    transition._tag === "Disabled" ||
    ((transition._tag === "Reset" || transition._tag === "Retain") && transition.retained === undefined)
  )
    entry.tagged = undefined
  return hadRetained !== hasRetained
}

const status = (entry: ServerEntry): Status =>
  entry.phase._tag === "Idle" && entry.connection.client ? { status: "connected" } : McpLifecycle.offline(entry.phase)

// A client-hosted MCP server attached over a connection the client opened. Internal: never listed,
// never reconciled against config, and removed entirely once its scope or connection closes.
// Connections attached under one name stack; the most recent live one serves the name's tools.
type AttachedEntry = {
  readonly scope: Scope.Closeable
  readonly client: McpClient.Connection
  tools: ReadonlyArray<Tool>
  skills: ReadonlyArray<McpClient.Skill>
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
  reopen: Schema.optional(Schema.DurationFromString),
  /**
   * Starts every configured server when the Location boots, as it did before issue #37844, instead of
   * waiting for the server's first real use. Overrides `OPENCODE_MCP_EAGER`; default false (lazy).
   */
  eager: Schema.optional(Schema.Boolean),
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
  wake?: Effect.Effect<void>,
  reopenSchedule: Schedule.Schedule<Duration.Duration> = reopen,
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
      let step = yield* Schedule.toStep(reopenSchedule)
      while (true) {
        let activated = false
        const exit = yield* Stream.unwrap(
          open.pipe(
            Effect.map((events) =>
              events.stream({ name: input.name, arguments: input.arguments, cursor: position.cursor }),
            ),
          ),
        ).pipe(
          Stream.tap((message) => {
            if (message.type === "error")
              return Effect.logWarning("mcp event stream error", {
                server,
                name: input.name,
                code: message.error.code,
              })
            // A cursor is kept and sent back on every reopen, so a server can't make it arbitrarily large.
            if ((message.cursor?.length ?? 0) > MAX_CURSOR)
              return Effect.fail(
                new EventsUnavailableError({ server, message: "The MCP server sent an oversized event cursor." }),
              )
            if (message.type === "heartbeat") return move({ ...position, cursor: message.cursor })
            if (message.type === "active") {
              activated = true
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
          Stream.concat(Stream.fail(new Error(`MCP server ${server} closed the event stream`))),
          Stream.runDrain,
          Effect.exit,
        )
        if (Exit.isSuccess(exit)) return
        if (Cause.hasInterruptsOnly(exit.cause)) return yield* Effect.failCause(exit.cause)
        const error = Cause.squash(exit.cause)
        if (!(error instanceof Error) || isEnded(error)) return yield* Effect.failCause(exit.cause)
        yield* Queue.offer(queue, { type: "pending" })
        // Only a confirmed open resets the backoff delay, not a failed attempt.
        if (activated) step = yield* Schedule.toStep(reopenSchedule)
        const now = yield* Clock.currentTimeMillis
        const [, delay] = yield* step(now, undefined).pipe(Effect.orDie)
        const sleep = Effect.sleep(delay)
        yield* wake ? Effect.raceFirst(sleep, wake) : sleep
      }
    }),
  )

export const layer = (options?: Options) =>
  Layer.effect(
    Service,
    Effect.gen(function* () {
      const location = yield* Location.Service
      const reopenSchedule =
        options?.reopen === undefined
          ? undefined
          : Schedule.min([Schedule.exponential(options.reopen), Schedule.spaced("30 seconds")]).pipe(Schedule.jittered)
      // Lazy by default (issue #37844): a host boots one Location per workspace, so eagerly starting each
      // Location's full stdio server set exhausts threads before the first answer. `eager` (or
      // `OPENCODE_MCP_EAGER`) restores the boot-time start for a Location that wants it.
      const eager = resolveEager(options?.eager, process.env.OPENCODE_MCP_EAGER)
      const environment = yield* Environment.Service
      const apps = yield* Flag.enabled("mcp_apps")
      const bus = yield* Bus.Service
      const forms = yield* Form.Service
      const integration = yield* Integration.Service
      const credentials = yield* Credential.Service
      const identities = yield* Identity.Service
      const fetch = yield* FetchHttpClient.Fetch
      const pool = yield* McpPool.Service
      const kv = yield* KV.Service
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
      fork(pool.maintenance)

      const entries = new Map<ServerName, ServerEntry>()
      const attached = new Map<ServerName, AttachedEntry[]>()
      // Bounds how many MCP servers one Location starts at once (issue #37844): a workspace with many
      // servers, or a host booting many Locations, must not spawn every stdio server in one burst.
      const starts = Semaphore.makeUnsafe(BOOT_CONCURRENCY)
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
                Effect.gen(function* () {
                  const entry = entries.get(name)
                  if (!entry || McpLifecycle.disabled(entry.phase))
                    return yield* new EventsUnavailableError({
                      server: name,
                      message: "The MCP server was removed or disabled.",
                    })
                  yield* ensureReady(name, entry)
                  const client = entry.connection.client
                  if (!client) return yield* Effect.fail(new Error(`MCP server ${name} is not connected`))
                  const events = client.events
                  if (!events)
                    return yield* new EventsUnavailableError({
                      server: name,
                      message: "The MCP server offers no events.",
                    })
                  return events
                }),
                // Wake waiting subscriptions as soon as the server connects instead of sleeping out the backoff timer.
                bus.subscribe(McpEvent.StatusChanged).pipe(
                  Stream.filter(
                    (event) => event.data.server === name && entries.get(name)?.connection.client !== undefined,
                  ),
                  Stream.runHead,
                  Effect.asVoid,
                ),
                reopenSchedule,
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
        const identity = entry.identity ? yield* identities.get(entry.identity) : undefined
        entry.definition = identity
        const target = remoteTarget(entry)
        if (!target) return
        // A server that uses an identity signs in only through it: an `oidc` identity's shared sign-in, or none for a
        // command identity, which needs no sign-in.
        if (entry.identity && identity?.type !== "oidc") return
        if (!entry.identity && target.config.oauth === false) return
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
            editor.method.update(
              entry.identity && identity?.type === "oidc"
                ? Identity.signIn({ integrationID, id: entry.identity, identity, fetch })
                : {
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
                  },
            )
          })
          .pipe(Scope.provide(scope))
      })
      // Retained tools and skills appear and vanish together.
      const retainedChanged = (name: ServerName) =>
        bus
          .publish(McpEvent.ToolsChanged, { server: name })
          .pipe(Effect.andThen(bus.publish(SkillsChanged, { server: name })))

      const requireServer = Effect.fnUntraced(function* (name: ServerName) {
        const entry = entries.get(name)
        if (!entry) return yield* new NotFoundError({ server: name })
        return entry
      })
      const ensureReady = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        if (McpLifecycle.retry(entry.phase)) yield* transition(revive(entry).pipe(locks.withLock(name)))
        else if (McpLifecycle.needsAuth(entry.phase))
          yield* transition(reauthenticate(name, entry).pipe(locks.withLock(name)))
      })

      // A lazy Location (issue #37844) creates a server's entry and its saved tools at boot but starts no
      // connection. Its first real use calls this to start it, forked into the layer so a caller dropping
      // its request does not cancel the connect, and serialized by the server lock. The startup window is
      // re-anchored now, so `awaitStartup` on this step waits for a server with nothing retained (a window
      // anchored at boot would already have lapsed). Idempotent once started.
      const beginStart = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        if (!entry.lazy) return
        entry.lazy = false
        const attempt = McpLifecycle.starting(entry.phase)
        // An explicit connect()/disconnect() (or a credential switch) moved the entry: it owns the start now.
        if (!attempt) return
        entry.phase = { ...attempt, started: yield* Clock.currentTimeMillis }
        fork(entry.connection.start.pipe(starts.withPermits(1), locks.withLock(name)))
      })

      const connected = Effect.fnUntraced(function* (name: ServerName) {
        const entry = yield* requireServer(name)
        yield* beginStart(name, entry)
        yield* entry.startup.await
        yield* ensureReady(name, entry)
        return { entry, client: entry.connection.client }
      })

      // The credential one start connects with: the integration's latest, or none. Read it once per start and
      // pass the result along, so anything keyed on it and the provider it builds agree on the account. If another
      // process switched accounts, drop the previous account's retained tools at the source.
      const selectCredential = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry, clear = true) {
        const owner = credentialsOf(entry)
        if (entry.config.type !== "remote" || !owner) return undefined
        const rows = yield* credentials.list(owner)
        const credential = rows.at(-1)
        const selected = credential?.id ?? null
        const previous = entry.credentialID
        entry.credentialID = selected
        if (clear && previous !== undefined && selected !== previous && advance(entry, { _tag: "Retain" }))
          yield* retainedChanged(name)
        return credential
      })

      const connectProvider = Effect.fnUntraced(function* (
        name: ServerName,
        entry: ServerEntry,
        credential: Credential.Info | undefined,
      ) {
        const target = remoteTarget(entry)
        if (!target || (!entry.integrationID && !entry.identity)) return undefined
        const { McpOAuth } = yield* Effect.promise(() => import("./oauth.js"))
        if (entry.identity)
          return yield* McpOAuth.identityProvider({ server: name, identity: entry.identity, identities })
        return yield* McpOAuth.connectProvider({ server: name, target, credential }).pipe(
          Effect.provideService(Credential.Service, credentials),
          Effect.provideService(FetchHttpClient.Fetch, fetch),
        )
      })

      // Reconnect only when a request needs the server. The caller holds the server lock, so concurrent requests
      // share one attempt; a failed attempt leaves its backoff in place for the others to observe.
      const revive = Effect.fnUntraced(function* (entry: ServerEntry) {
        const scheduled = McpLifecycle.retry(entry.phase)
        if (!scheduled || entry.connection.client) return
        if ((yield* Clock.currentTimeMillis) < scheduled.retryAt) return
        yield* entry.connection.start
      })

      // Credential events reach only this process, so a server waiting for sign-in also checks for an account another
      // process selected. Runs under the server lock.
      const reauthenticate = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        if (entries.get(name) !== entry || !McpLifecycle.needsAuth(entry.phase)) return
        const previous = entry.credentialID
        if (((yield* selectCredential(name, entry))?.id ?? null) === previous) return
        yield* switchCredential(name, entry)
      })

      const resolveCwd = async (directory: string, cwd: string | undefined) => {
        if (!cwd) return directory
        const { McpStdio } = await import("./stdio.js")
        return McpStdio.resolveCwd(directory, cwd)
      }

      const savedKeys = Effect.fnUntraced(function* (entry: ServerEntry, credentialID?: string) {
        const key = (cwd?: string) =>
          McpResilience.savedKey({
            workspaceID: location.workspaceID,
            config: entry.config,
            credential: credentialID,
            cwd,
          })
        if (entry.config.type !== "local") return [key()]
        const configuredCwd = entry.config.cwd
        const cwd = yield* Effect.promise(() => resolveCwd(location.directory, configuredCwd))
        return [key(cwd), key()]
      })

      // A server that uses an identity keeps no listing across restarts: another account (or none) could load it.
      const readSaved = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        if (entry.config.disabled || entry.identity) return undefined
        const credential = yield* selectCredential(name, entry, false)
        for (const key of yield* savedKeys(entry, credential?.id)) {
          const saved = Option.getOrUndefined(McpResilience.decodeSaved(yield* kv.get(key)))
          if (!saved) continue
          // Saved skills are checked with the SDK's skill schema, so the SDK loads only when there are some to use.
          if (saved.skills.length === 0) return { tools: saved.tools, instructions: saved.instructions, skills: [] }
          const { McpClient } = yield* Effect.promise(() => import("./client.js"))
          return { tools: saved.tools, instructions: saved.instructions, skills: McpClient.decodeSkills(saved.skills) }
        }
        return undefined
      })

      const load = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        const saved = yield* readSaved(name, entry)
        if (saved && advance(entry, { _tag: "Retain", retained: saved })) yield* retainedChanged(name)
      })

      // Capture the listing and its credential identity before writing, so a later reconnect cannot save one
      // connection's tools under another connection's key.
      const save = Effect.fnUntraced(function* (entry: ServerEntry) {
        const tools = entry.connection.tools
        if (!tools || entry.identity) return
        const value = McpResilience.encodeSaved({
          updated: yield* Clock.currentTimeMillis,
          tools,
          instructions: entry.connection.client?.instructions,
          skills: entry.connection.skills ?? McpLifecycle.retained(entry.phase)?.skills ?? [],
        })
        const keys = yield* savedKeys(entry, entry.credentialID ?? undefined)
        // Connection callbacks are ordered. Awaiting both writes keeps a later skills/tools change from overtaking them.
        yield* Effect.forEach(keys, (key) => kv.set(key, value), { discard: true })
      })

      // Captures the last listed tools, instructions and skills for retention across a drop or restart.
      // A shared connection may already have emptied its catalogs, so fall back to the last tagged list too.
      const snapshotOf = (
        entry: ServerEntry,
        snapshot?: McpConnection.Snapshot,
      ): McpResilience.Retained | undefined => {
        const kept = McpLifecycle.retained(entry.phase)
        const tools = snapshot ? snapshot.tools : (entry.connection.tools ?? kept?.tools ?? entry.tagged?.source)
        const instructions = snapshot
          ? snapshot.instructions
          : (entry.connection.client?.instructions ?? kept?.instructions)
        const skills = (snapshot ? snapshot.skills : entry.connection.skills) ?? kept?.skills ?? []
        return tools ? { tools, instructions, skills } : undefined
      }

      const fail = (
        failure: McpConnection.Failure,
        retained?: McpResilience.Retained,
        retry?: McpResilience.Retry,
      ): McpLifecycle.Transition =>
        failure.status === "needs_auth"
          ? { _tag: "NeedsAuth", error: failure.error, retained }
          : { _tag: "Failed", error: failure.error, retained, retry }

      const restart = Effect.fnUntraced(function* (entry: ServerEntry) {
        // An explicit connect() owns the start from here on, so a lazy first use must not start it again.
        entry.lazy = false
        advance(entry, { _tag: "Reset", retained: snapshotOf(entry) })
        yield* entry.connection.stop
        yield* entry.connection.reconnect
      })

      // Runs under the server lock. Another account's tools never carry over, even when the new start ends in
      // needs_auth; swap directly to a listing saved for the new credential (or none) in one step.
      const switchCredential = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        entry.lazy = false
        yield* entry.connection.stop
        const previous = McpLifecycle.retained(entry.phase)
        const saved = yield* readSaved(name, entry)
        advance(entry, { _tag: "Reset", retained: saved })
        if (previous !== undefined || saved !== undefined) yield* retainedChanged(name)
        yield* entry.connection.start
      })

      // A connection that ended on its own keeps its last tools unless it needs auth.
      const drop = Effect.fnUntraced(function* (
        name: ServerName,
        entry: ServerEntry,
        failure: McpConnection.Failure,
        snapshot?: McpConnection.Snapshot,
      ) {
        const toolsChanged = advance(entry, fail(failure, snapshotOf(entry, snapshot), { failures: 0, retryAt: 0 }))
        yield* entry.connection.stop
        yield* Effect.logWarning("mcp connection dropped", { server: name, error: failure.error })
        if (toolsChanged) yield* retainedChanged(name)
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

      // The identity a server signs in with: the one it names.
      const identityOf = (config: Mcp.ServerConfig | undefined) =>
        config?.type === "remote" && config.identity ? config.identity : undefined

      const makeEntry = (name: ServerName, config: Mcp.ServerConfig, started: number): ServerEntry => {
        const identity = identityOf(config)
        // Remote servers share unless they opt out. Local servers run on this Location's execution plane, so
        // only Locations on the host share them, and only when they opt in. A server that uses an identity is never
        // shared: the same identity name can stand for another account elsewhere.
        const pooled =
          identity === undefined &&
          config.protocol !== "legacy" &&
          (config.type === "remote" ? config.pool !== false : config.pool === true && environment.local === true)
        const base: Omit<McpConnection.Input, "endpointLoads" | "shared" | "spec"> = {
          authProvider: Effect.suspend(() =>
            selectCredential(name, entry).pipe(
              Effect.flatMap((credential) => connectProvider(name, entry, credential)),
            ),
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
                started: yield* Clock.currentTimeMillis,
                settled: Latch.makeUnsafe(),
              })
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
            }),
            connected: Effect.gen(function* () {
              // Only skills the connection has yet to list still show the retained ones, until it lists them.
              const kept = McpLifecycle.retained(entry.phase)
              entry.connected = true
              advance(entry, {
                _tag: "Reset",
                retained: kept && !entry.connection.skills ? { tools: [], skills: kept.skills } : undefined,
              })
              yield* save(entry)
              yield* Effect.logInfo("mcp connected", { server: name, tools: entry.connection.tools?.length })
              // Announce every list a consumer may read, since each reads them only on these events. A
              // connection another Location already holds has loaded its prompts, and no later change
              // would tell this one; prompts still loading read empty now and announce themselves later.
              for (const kind of McpConnection.KINDS) yield* bus.publish(changes[kind], { server: name })
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
            }),
            failed: (failure, refusal) =>
              Effect.gen(function* () {
                const previous = McpLifecycle.retry(entry.phase)
                const now = yield* Clock.currentTimeMillis
                // A server that isn't there (a local command that doesn't exist, a URL that answers 404 or 410) is
                // gone: it isn't retried, and its saved tools go with it. Once a remote server has connected, a 404 is
                // a restart: the new instance doesn't know the session, so it is retried and keeps its tools. A first
                // start that a remote server answered and refused would fail the same way again, as would one that
                // needs auth or has an invalid config; a local process that exited, or a server that couldn't be reached
                // for now, may come back.
                const gone = refusal === "missing" && !(entry.connected && remoteTarget(entry))
                const kept = gone ? undefined : McpLifecycle.retained(entry.phase)
                const nextRetry = gone
                  ? undefined
                  : kept
                    ? McpResilience.nextRetry(previous, now)
                    : failure.status === "failed" &&
                        Result.isSuccess(entry.target) &&
                        !(refusal === "answered" && entry.target.success.type === "remote")
                      ? McpResilience.nextColdStartRetry(previous, now)
                      : undefined
                if (gone)
                  yield* Effect.forEach(yield* savedKeys(entry, entry.credentialID ?? undefined), kv.remove, {
                    discard: true,
                  })
                const toolsChanged = advance(entry, fail(failure, kept, nextRetry))
                if (kept) yield* Effect.logWarning("mcp reconnect failed", { server: name, error: failure.error })
                else yield* Effect.logWarning("mcp connect failed", { server: name, status: failure })
                if (toolsChanged) yield* retainedChanged(name)
                yield* bus.publish(McpEvent.StatusChanged, { server: name })
              }),
            // An attempt interrupted before it reported an outcome stays pending, but no longer holds anyone up.
            settled: Effect.suspend(() => {
              advance(entry, { _tag: "Settled" })
              return entry.startup.open
            }),
            closed: (failure, snapshot) => drop(name, entry, failure, snapshot),
            // The connection performs the recovery itself, which is important when a pool owns that connection.
            expired: Effect.gen(function* () {
              advance(entry, {
                _tag: "Failed",
                error: "MCP session expired",
                retained: snapshotOf(entry),
                retry: { failures: 0, retryAt: 0 },
              })
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
            }),
            changed: (kind) =>
              Effect.gen(function* () {
                if (kind === "skills" && entry.connection.skills && McpLifecycle.retained(entry.phase))
                  advance(entry, { _tag: "Retain" })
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
                    const credential = yield* selectCredential(name, entry)
                    return {
                      key: McpPool.key({ ...spec, config: spec.target.config, credential: credential?.id }),
                      authProvider: connectProvider(name, entry, credential),
                    }
                  }
                  // Resolved exactly as the spawn resolves it, `~` included, so the key matches where the server runs.
                  const configuredCwd = spec.target.config.cwd
                  const cwd = yield* Effect.promise(() => resolveCwd(spec.directory, configuredCwd))
                  return {
                    key: McpPool.key({
                      ...spec,
                      config: spec.target.config,
                      cwd,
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
          identity,
          phase: { _tag: "Starting", started, settled: Latch.makeUnsafe() },
          startup: Latch.makeUnsafe(),
          connection: Result.isFailure(target)
            ? McpConnection.invalid(base.events, target.failure)
            : connection({
                name,
                target: target.success,
                directory: location.directory,
                clientInfo: options?.clientInfo,
                skills: true,
                apps,
              }),
        }
        return entry
      }

      // MCP.tools() runs every step and the tool registry compares tools by identity, so tag the
      // connection's list once per listing instead of on every read.
      const serverTools = (name: ServerName, entry: ServerEntry) => {
        const source = entry.connection.tools ?? McpLifecycle.retained(entry.phase)?.tools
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
        const toolsChanged = advance(entry, { _tag: "Reset" })
        yield* entry.connection.stop
        if (toolsChanged) yield* retainedChanged(name)
        if (entry.registration) yield* entry.registration.dispose
      })

      // An identity's definition isn't part of the server's config. When it changes, the sign-in the server offers is
      // registered again. A connection reads the identity's token as it goes, so it stays up; only a server waiting for
      // sign-in tries again, as the changed identity may now give it a token.
      const reregister = Effect.fnUntraced(function* (name: ServerName, entry: ServerEntry) {
        const previous = entry.integrationID
        if (entry.registration) yield* entry.registration.dispose
        entry.registration = undefined
        entry.integrationID = undefined
        yield* register(name, entry)
        if (McpLifecycle.needsAuth(entry.phase)) return yield* restart(entry)
        if (entry.integrationID !== previous) yield* bus.publish(McpEvent.StatusChanged, { server: name })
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
          yield* bus.publish(McpEvent.ToolsChanged, { server: name })
          if (entry.client.skills) yield* bus.publish(SkillsChanged, { server: name })
          return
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
        const previousSkills = next.skills
        if (next.client.skills)
          yield* next.client.skills.list().pipe(
            Effect.timeout(FALLBACK_LIST_TIMEOUT),
            Effect.map((skills) => {
              next.skills = skills
            }),
            Effect.ignore,
          )
        if (!isDeepStrictEqual(entry.skills, next.skills) || !isDeepStrictEqual(previousSkills, next.skills))
          yield* bus.publish(SkillsChanged, { server: name })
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
          skills: true,
        }).pipe(
          Effect.tap((connection) =>
            Effect.sync(() =>
              connection.onClose(() => {
                closed = true
              }),
            ),
          ),
          Effect.flatMap((connection) =>
            Effect.gen(function* () {
              const tools = yield* connection.tools()
              const skills: ReadonlyArray<McpClient.Skill> = connection.skills
                ? yield* connection.skills.list().pipe(
                    // A failed list keeps the client attached without skills, matching configured connections.
                    Effect.catch((error) =>
                      Effect.logWarning("mcp skills list failed", { server: name, error: error.message }).pipe(
                        Effect.as([]),
                      ),
                    ),
                  )
                : []
              return { connection, tools, skills }
            }),
          ),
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
          const previous = attached.get(name)?.at(-1)
          const entry: AttachedEntry = {
            scope,
            client: result.connection,
            tools: toAttachedTools(name, result.tools),
            skills: result.skills,
          }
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
          const skills = result.connection.skills
          if (skills) {
            const refreshSkills = skills.list().pipe(
              Effect.timeout(FALLBACK_LIST_TIMEOUT),
              Effect.flatMap((listed) => {
                if (isDeepStrictEqual(entry.skills, listed)) return Effect.void
                entry.skills = listed
                return bus.publish(SkillsChanged, { server: name })
              }),
              Effect.catch((error) =>
                Effect.logWarning("mcp skills list failed", { server: name, error: error.message }),
              ),
            )
            // MCP Skills announces a changed skill list as a resource list change.
            result.connection.onResourcesChanged(() =>
              locked(Effect.suspend(() => (attached.get(name)?.at(-1) === entry ? refreshSkills : Effect.void))),
            )
          }
          yield* Effect.logInfo("mcp client attached", { server: name, tools: entry.tools.length })
          yield* bus.publish(McpEvent.ToolsChanged, { server: name })
          if (!isDeepStrictEqual(previous?.skills ?? [], entry.skills))
            yield* bus.publish(SkillsChanged, { server: name })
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
          yield* Effect.forEach(entries, ([name, entry]) => register(name, entry), {
            concurrency: BOOT_CONCURRENCY,
            discard: true,
          })
          // Saved tools are available before any connection starts, so the first step need not wait for them.
          yield* Effect.forEach(entries, ([name, entry]) => load(name, entry), {
            concurrency: BOOT_CONCURRENCY,
            discard: true,
          })

          // Connections (issue #37844). A lazy Location (the default) creates every entry and its saved
          // tools above but starts no connection: a host boots one Location per workspace, so eagerly
          // starting each Location's stdio servers exhausts threads. A server starts on its first real use
          // (`awaitStartup`/`connected`), so the active Location still connects on its first turn. `eager`
          // restores the old boot-time start. Initial connections stay asynchronous so one slow server does
          // not block Location startup, and are bounded by `starts` so a Location with many servers does
          // not fan its spawns out without limit.
          for (const [name, entry] of entries) {
            if (entry.config.disabled) {
              advance(entry, { _tag: "Disabled" })
              entry.startup.openUnsafe()
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
              continue
            }
            if (!eager) {
              entry.lazy = true
              continue
            }
            fork(
              Effect.gen(function* () {
                // connect() or disconnect() may have settled the server while this startup waited to run.
                if (!McpLifecycle.starting(entry.phase)) return yield* entry.startup.open
                yield* entry.connection.start
              }).pipe(starts.withPermits(1), locks.withLock(name)),
            )
          }
          return
        }

        for (const [name, entry] of entries) {
          const updated = servers.get(name)
          if (isDeepStrictEqual(entry.config, updated)) {
            if (entry.identity && !isDeepStrictEqual(entry.definition, yield* identities.get(entry.identity)))
              yield* reregister(name, entry).pipe(locks.withLock(name))
            continue
          }
          yield* (updated ? replaceServer(name, updated) : removeServer(name, entry)).pipe(locks.withLock(name))
        }
        for (const [name, updated] of servers) {
          if (!entries.has(name)) yield* replaceServer(name, updated).pipe(locks.withLock(name))
        }
      })

      // Bring a server online (or back to needs_auth) when its integration's credential changes, so an
      // OAuth login takes effect without a restart. Only fires for the integrations we registered.
      // Every server that uses one identity follows its sign-in.
      const reconnect = (integrationID: Integration.ID) =>
        Effect.forEach(
          Array.from(entries).flatMap(([name, entry]) => (credentialsOf(entry) === integrationID ? [name] : [])),
          (name) =>
            Effect.gen(function* () {
              // add() or remove() may have replaced or deleted the entry while we waited for the lock.
              const entry = entries.get(name)
              if (!entry || credentialsOf(entry) !== integrationID) return
              if (McpLifecycle.disabled(entry.phase)) return
              yield* switchCredential(name, entry)
            }).pipe(locks.withLock(name)),
          { discard: true },
        )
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
              // An explicit disconnect() stays disconnected: a later first use must not start it again.
              entry.lazy = false
              yield* entry.connection.stop
              const toolsChanged = advance(entry, { _tag: "Disabled" })
              if (toolsChanged) yield* retainedChanged(name)
              yield* bus.publish(McpEvent.StatusChanged, { server: name })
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
          const compare = (a: Tool, b: Tool) => a.server.localeCompare(b.server) || a.name.localeCompare(b.name)
          const configured = Array.from(entries).flatMap(([name, entry]) => serverTools(name, entry))
          if (attached.size === 0) return configured.sort(compare)
          const clients = Array.from(attached.values()).flatMap((stack) => stack.at(-1)?.tools ?? [])
          if (clients.length === 0) return configured.sort(compare)
          // Match callTool: an attached client's tool shadows a configured server's tool of the same name.
          const shadowed = new Set(clients.map((tool) => `${tool.server}\0${tool.name}`))
          return [...configured.filter((tool) => !shadowed.has(`${tool.server}\0${tool.name}`)), ...clients].sort(
            compare,
          )
        }),
        awaitStartup: Effect.fn("MCP.awaitStartup")(function* () {
          const now = yield* Clock.currentTimeMillis
          // Servers without retained tools have nothing a call could revive, so a due cold-start retry runs here.
          // A lazy Location also starts its not-yet-used servers here (issue #37844): the step that uses the
          // Location connects them, while a Location that is only opened to list a workspace does not.
          for (const [name, entry] of entries) {
            if (entry.lazy) {
              if (!entry.config.disabled) yield* beginStart(name, entry)
              continue
            }
            const retry = McpLifecycle.retry(entry.phase)
            if (!McpLifecycle.retained(entry.phase) && retry && now >= retry.retryAt)
              fork(revive(entry).pipe(locks.withLock(name)))
          }
          yield* Effect.all(
            Array.from(entries.values()).flatMap((entry) => {
              const attempt = McpLifecycle.starting(entry.phase)
              // Background retries never hold a step; only a first start or a manual reconnect does.
              if (!attempt || attempt.retained || attempt.retry) return []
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
          // A lost reply is final: the call had been sent and may have run, so it is not sent again.
          const failed = (owner: string) =>
            Effect.mapError((error: Error) =>
              error instanceof ToolCallError
                ? error
                : new ToolCallError({
                    server,
                    tool: input.name,
                    message:
                      error instanceof McpError.ReplyLostError
                        ? `MCP tool "${input.name}" on ${owner} "${server}" lost its reply before it finished. It may already have run, and OpenCode did not repeat it. Check before calling it again.`
                        : `MCP tool "${input.name}" on ${owner} "${server}" failed: ${error.message}`,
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
              message: McpLifecycle.unavailable(server, target.entry.phase),
            })
          // A call our own reconnect cut off had been sent and may have run, so it fails here instead of being sent again.
          const once = (connection: McpClient.Connection) =>
            call(connection).pipe(
              Effect.mapError((error) =>
                error instanceof McpError.RequestInterruptedError
                  ? new ToolCallError({
                      server,
                      tool: input.name,
                      message: `MCP tool "${input.name}" on server "${server}" was interrupted when the connection was replaced. It may already have run, and OpenCode did not repeat it. Check before calling it again.`,
                    })
                  : error,
              ),
            )
          return yield* target.entry.connection.recovering(target.client, once).pipe(failed("server"))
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
              const instructions =
                entry.connection.client?.instructions ?? McpLifecycle.retained(entry.phase)?.instructions
              if (!instructions) return []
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
            // MCP Apps keep a view's CSP and permissions in its `_meta`.
            contents: result.contents.map((part) => {
              const meta = isRecord(part._meta) ? { _meta: part._meta } : {}
              return "text" in part
                ? { type: "text", uri: part.uri, text: part.text, mimeType: part.mimeType, ...meta }
                : { type: "blob", uri: part.uri, blob: part.blob, mimeType: part.mimeType, ...meta }
            }),
          })
        }),
        skills: Effect.fn("MCP.skills")(function* () {
          const configured = Array.from(entries).flatMap(([server, entry]) =>
            (entry.connection.skills ?? McpLifecycle.retained(entry.phase)?.skills ?? []).map(
              (skill): Skill => ({ server, entry: skill }),
            ),
          )
          if (attached.size === 0) return configured
          const clients = Array.from(attached).flatMap(([server, stack]) =>
            (stack.at(-1)?.skills ?? []).map((skill): Skill => ({ server, entry: skill })),
          )
          if (clients.length === 0) return configured
          // Match getSkill/readSkill: an attached client's skill shadows a configured server's skill of the same URI.
          const shadowed = new Set(clients.map((skill) => `${skill.server}\0${skill.entry.uri}`))
          return [...configured.filter((skill) => !shadowed.has(`${skill.server}\0${skill.entry.uri}`)), ...clients]
        }),
        getSkill: Effect.fn("MCP.getSkill")(function* (input) {
          const name = ServerName.make(input.server)
          const client = attached.get(name)?.at(-1)
          if (client && (client.skills.some((skill) => skill.uri === input.uri) || !entries.has(name)))
            return yield* client.client.skills
              ? client.client.skills.get(input.uri)
              : Effect.fail(new Error(`MCP server "${name}" does not offer skills`))
          const target = yield* connected(name)
          if (!target.client) return yield* Effect.fail(new Error(McpLifecycle.unavailable(name, target.entry.phase)))
          return yield* target.entry.connection.recovering(target.client, (connection) =>
            connection.skills
              ? connection.skills.get(input.uri)
              : Effect.fail(new Error(`MCP server "${name}" does not offer skills`)),
          )
        }),
        readSkill: Effect.fn("MCP.readSkill")(function* (input) {
          const name = ServerName.make(input.server)
          const client = attached.get(name)?.at(-1)
          if (client && (client.skills.some((skill) => skill.uri === input.entry.uri) || !entries.has(name)))
            return yield* client.client.skills
              ? client.client.skills.read(input.entry, input.ref)
              : Effect.fail(new Error(`MCP server "${name}" does not offer skills`))
          const target = yield* connected(name)
          if (!target.client) return yield* Effect.fail(new Error(McpLifecycle.unavailable(name, target.entry.phase)))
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
      Identity.node,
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

/**
 * How many MCP servers one Location starts at once (issue #37844). A Location with many servers, or a
 * host booting many Locations, must not spawn every stdio server in one burst and exhaust threads.
 */
const BOOT_CONCURRENCY = 4

/** `1`, `true`, `on`, `yes` and `eager` switch a Location back to starting servers at boot. */
const EAGER_ON = new Set(["1", "true", "on", "yes", "eager"])

/**
 * Resolves whether a Location starts every MCP server at boot (issue #37844). An explicit option wins
 * over `OPENCODE_MCP_EAGER`; the default is lazy, so only a Location that opts in starts eagerly.
 */
function resolveEager(override: boolean | undefined, raw: string | undefined): boolean {
  if (override !== undefined) return override
  const value = raw?.trim().toLowerCase()
  return value !== undefined && EAGER_ON.has(value)
}
