import { Flag } from "@opencode/core/flag"
import { HiveService } from "@opencode/core/hive/service"
import { HiveInvalidFileError, HiveRerouteNotFoundError } from "@opencode/protocol/groups/hive"
import { Hive } from "@opencode/schema/hive"
import { Session } from "@opencode/core/session"
import { TokenUsage } from "@opencode/schema/token-usage"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

const invalidFile = Effect.mapError(
  (error: Hive.InvalidFile) => new HiveInvalidFileError({ path: error.path, message: error.message }),
)

const status = Effect.fn("server.hive.status")(function* () {
  const hive = yield* HiveService.Service
  return yield* response(hive.status())
})

const swarm = Effect.fn("server.hive.swarm")(function* (payload: { readonly name?: Hive.Name }) {
  const hive = yield* HiveService.Service
  return yield* response(hive.selectSwarm(payload.name).pipe(Effect.as({}), invalidFile))
})

const stack = Effect.fn("server.hive.stack")(function* (payload: { readonly name: string }) {
  const hive = yield* HiveService.Service
  return yield* response(hive.selectStack(payload.name).pipe(Effect.as({}), invalidFile))
})

const routeKind = Effect.fn("server.hive.routeKind")(function* (payload: {
  readonly stack: string
  readonly kind: Hive.RouteKind
}) {
  const hive = yield* HiveService.Service
  return yield* response(hive.setRouteKind(payload.stack, payload.kind).pipe(Effect.as({})))
})

const pin = Effect.fn("server.hive.pin")(function* (payload: { readonly agent: string; readonly route: Hive.Route }) {
  const hive = yield* HiveService.Service
  return yield* response(hive.pin(payload.agent, payload.route).pipe(Effect.as({}), invalidFile))
})

const swarmAdd = Effect.fn("server.hive.swarmAdd")(function* (payload: {
  readonly path: string
  readonly replace: boolean
}) {
  const hive = yield* HiveService.Service
  return yield* response(hive.addSwarm(payload.path, payload.replace).pipe(invalidFile))
})

const stackAdd = Effect.fn("server.hive.stackAdd")(function* (payload: {
  readonly path: string
  readonly replace: boolean
}) {
  const hive = yield* HiveService.Service
  return yield* response(hive.addStack(payload.path, payload.replace).pipe(invalidFile))
})

const remove = Effect.fn("server.hive.remove")(function* (payload: {
  readonly kind: "swarm" | "stack"
  readonly name: string
}) {
  const hive = yield* HiveService.Service
  return yield* response(hive.remove(payload.kind, payload.name).pipe(Effect.as({}), invalidFile))
})

const files = Effect.fn("server.hive.files")(function* (query: { readonly directory?: string }) {
  const hive = yield* HiveService.Service
  return yield* response(hive.files(query.directory))
})

const reroute = Effect.fn("server.hive.reroute")(function* (payload: {
  readonly id: string
  readonly route?: Hive.Route
  readonly scope: "agent" | "provider"
}) {
  const hive = yield* HiveService.Service
  const answered = yield* hive.rerouteReply(payload.id, {
    ...(payload.route === undefined ? {} : { route: payload.route }),
    scope: payload.scope,
  })
  if (!answered)
    return yield* new HiveRerouteNotFoundError({ id: payload.id, message: `Reroute request not found: ${payload.id}` })
  return yield* response(Effect.succeed({}))
})

const pending = Effect.fn("server.hive.pending")(function* () {
  const hive = yield* HiveService.Service
  return yield* response(hive.pending().pipe(Effect.map((requests) => ({ requests }))))
})

const usage = Effect.fn("server.hive.usage")(function* (
  sessions: Session.Interface,
  query: { readonly sessionID: Session.ID },
) {
  const flags = yield* Flag.Service
  if (!(yield* flags.enabled("hive"))) return yield* response(Effect.succeed({ agents: [] }))
  const children = yield* sessions.list({ parentID: query.sessionID, limit: 200 }).pipe(Effect.orDie)
  const hive = children.data.flatMap((child) =>
    child.agent?.startsWith("hive/") ? [{ id: child.id, agent: child.agent }] : [],
  )
  const agents = yield* Effect.forEach(hive, (child) =>
    sessions.messages({ sessionID: child.id, type: "assistant" }).pipe(
      Effect.orDie,
      Effect.map((messages) => {
        const assistants = messages.flatMap((message) => (message.type === "assistant" ? [message] : []))
        return {
          agentID: child.agent,
          sessionID: child.id,
          tokens: assistants.reduce(
            (sum, message) => sum + (message.tokens === undefined ? 0 : TokenUsage.total(message.tokens)),
            0,
          ),
          cost: assistants.reduce((sum, message) => sum + (message.cost ?? 0), 0),
        }
      }),
    ),
  )
  return yield* response(Effect.succeed({ agents }))
})

/** Location-scoped through the API's location middleware, like `server.flag`. */
export const HiveHandler = HttpApiBuilder.group(Api, "server.hive", (handlers) =>
  Effect.gen(function* () {
    // Sessions are an application service, not a location one, so read it once like the session handlers do.
    const sessions = yield* Session.Service
    return handlers
      .handle("hive.status", () => status())
      .handle("hive.swarm", (ctx) => swarm(ctx.payload))
      .handle("hive.stack", (ctx) => stack(ctx.payload))
      .handle("hive.routeKind", (ctx) => routeKind(ctx.payload))
      .handle("hive.pin", (ctx) => pin(ctx.payload))
      .handle("hive.swarmAdd", (ctx) => swarmAdd(ctx.payload))
      .handle("hive.stackAdd", (ctx) => stackAdd(ctx.payload))
      .handle("hive.remove", (ctx) => remove(ctx.payload))
      .handle("hive.files", (ctx) => files(ctx.query))
      .handle("hive.reroute", (ctx) => reroute(ctx.payload))
      .handle("hive.pending", () => pending())
      .handle("hive.usage", (ctx) => usage(sessions, ctx.query))
  }),
)
