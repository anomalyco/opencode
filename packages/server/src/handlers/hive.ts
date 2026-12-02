import { Flag } from "@opencode/core/flag"
import { HiveService } from "@opencode/core/hive/service"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { SessionStore } from "@opencode/core/session/store"
import { HiveInvalidFileError, HiveRerouteNotFoundError } from "@opencode/protocol/groups/hive"
import { Hive } from "@opencode/schema/hive"
import { Session } from "@opencode/schema/session"
import { TokenUsage } from "@opencode/schema/token-usage"
import { Effect } from "effect"
import { HttpServerRequest } from "effect/http"
import { locationErrors, requestRef, response } from "../location"

// The experimental group carries no location middleware, so each handler resolves its location the way the middleware does.
const inLocation = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  Effect.gen(function* () {
    const request = yield* HttpServerRequest.HttpServerRequest
    const locations = yield* LocationServiceMap.Service
    return yield* effect.pipe(Effect.provide(locations.get(requestRef(request))), locationErrors)
  })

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

const usage = Effect.fn("server.hive.usage")(function* (query: { readonly sessionID: Session.ID }) {
  const flags = yield* Flag.Service
  if (!(yield* flags.enabled("hive"))) return yield* response(Effect.succeed({ agents: [] }))
  const store = yield* SessionStore.Service
  const children = yield* store.list({ parentID: query.sessionID })
  const hive = children.flatMap((child) =>
    child.agent?.startsWith("hive/") ? [{ id: child.id, agent: child.agent }] : [],
  )
  const agents = yield* Effect.forEach(hive, (child) =>
    store.messages({ sessionID: child.id, type: "assistant" }).pipe(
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

/** The Hive handlers of `server.experimental`, each resolved in the request's location. */
export const makeHive = Effect.succeed({
  status: () => inLocation(status()),
  swarm: (payload: { readonly name?: Hive.Name }) => inLocation(swarm(payload)),
  stack: (payload: { readonly name: string }) => inLocation(stack(payload)),
  routeKind: (payload: { readonly stack: string; readonly kind: Hive.RouteKind }) => inLocation(routeKind(payload)),
  pin: (payload: { readonly agent: string; readonly route: Hive.Route }) => inLocation(pin(payload)),
  swarmAdd: (payload: { readonly path: string; readonly replace: boolean }) => inLocation(swarmAdd(payload)),
  stackAdd: (payload: { readonly path: string; readonly replace: boolean }) => inLocation(stackAdd(payload)),
  remove: (payload: { readonly kind: "swarm" | "stack"; readonly name: string }) => inLocation(remove(payload)),
  files: (query: { readonly directory?: string }) => inLocation(files(query)),
  reroute: (payload: { readonly id: string; readonly route?: Hive.Route; readonly scope: "agent" | "provider" }) =>
    inLocation(reroute(payload)),
  pending: () => inLocation(pending()),
  usage: (query: { readonly sessionID: Session.ID }) => inLocation(usage(query)),
})
