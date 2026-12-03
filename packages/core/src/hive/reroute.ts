export * as HiveReroute from "./reroute.js"

import type { Hive } from "@opencode/schema/hive"
import { Model } from "@opencode/schema/model"
import type { SessionID } from "@opencode/schema/session-id"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Effect } from "effect"
import { HivePaths } from "./paths.js"
import { HiveService } from "./service.js"

/** A reroute is offered for plan or quota limits, errors that cannot be retried, and waits longer than a minute. */
const LONG_WAIT_MS = 60_000

/** Session error types (see `session/to-session-error.ts`) that mean the plan, budget or quota is used up. */
const LIMIT_TYPES: ReadonlySet<string> = new Set([
  "provider.quota",
  "provider.budget-limit",
  "provider.model-budget-limit",
  "provider.chatgpt-limit",
  "provider.chatgpt-workspace-limit",
  "provider.free-limit",
  "provider.go-limit",
])

/** A plain `provider.rate-limit` with a short wait is not a plan limit: it retries silently. */
export function needsReroute(event: Pick<SessionHooks["retry"], "error" | "decision">) {
  if (!event.decision.retry) return true
  if (event.decision.delay > LONG_WAIT_MS) return true
  return LIMIT_TYPES.has(event.error.type)
}

/** Route shown in the dialog for an agent that has none; it matches the route pattern but names no real provider. */
export const unrouted = "hive/unrouted"

/**
 * An agent whose stack has no model for its tier: asks the user for a route in the background and returns at once, so
 * the caller can fail its dispatch. The answer pins the agent. One request per agent is open at a time.
 */
export const requestMissing = Effect.fnUntraced(function* (
  hive: HiveService.Interface,
  input: { readonly sessionID: SessionID; readonly agentID: string; readonly tier: string },
) {
  const parsed = HivePaths.parseAgentID(input.agentID)
  if (parsed === undefined) return
  const open = (yield* hive.pending()).some((request) => request.agentID === input.agentID && request.route === unrouted)
  if (open) return
  const scope = yield* Effect.scope
  yield* hive
    .rerouteRequest(
      {
        sessionID: input.sessionID,
        agentID: input.agentID,
        route: unrouted,
        error: `no route for tier ${input.tier} — open /hive to choose a stack`,
      },
      (reply) => (reply.route === undefined ? Effect.void : Effect.asVoid(pinFor(hive, [parsed.agent], reply.route))),
    )
    .pipe(Effect.forkIn(scope))
})

const pinFor = (hive: HiveService.Interface, names: ReadonlyArray<string>, route: Hive.Route) =>
  hive.pinMany(names.map((agent) => ({ agent, route }))).pipe(
    Effect.as(true),
    Effect.catchTag("Hive.InvalidFile", () => Effect.succeed(false)),
  )

const routeOf = (ref: Model.Ref) => `${ref.providerID}/${ref.id}${ref.variant === undefined ? "" : `#${ref.variant}`}`

/**
 * The `retry` hook for hive agents. Never a silent fallback: the step parks until the user answers the
 * reroute dialog. A route pins (this agent, or every active-swarm agent on the failing provider), switches the
 * session's model and retries at once; a cancel leaves the decision untouched so the step fails with its error.
 * Other sessions already running on the failing provider keep their model until they fail and ask in turn.
 */
export const hook = Effect.fnUntraced(function* (ctx: Context) {
  const hive = yield* HiveService.Service
  yield* ctx.session.hook("retry", (event) => {
    const parsed = HivePaths.parseAgentID(event.agent)
    if (parsed === undefined || !needsReroute(event)) return Effect.void
    return hive.rerouteRequest(
      { sessionID: event.sessionID, agentID: event.agent, route: routeOf(event.model), error: event.error.message },
      (reply) =>
        Effect.gen(function* () {
          if (reply.route === undefined) return
          const names =
            reply.scope === "agent"
              ? [parsed.agent]
              : (yield* hive.status()).agents
                  .filter((agent) => agent.route?.startsWith(`${event.model.providerID}/`))
                  .map((agent) => agent.name)
                  .concat(parsed.agent)
          if (!(yield* pinFor(hive, names, reply.route))) return
          yield* ctx.session
            .switchModel({ sessionID: event.sessionID, model: Model.Ref.parse(reply.route) })
            .pipe(Effect.orDie)
          event.decision = { retry: true, delay: 0 }
        }),
    )
  })
})
