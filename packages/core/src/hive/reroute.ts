export * as HiveReroute from "./reroute.js"

import type { Hive } from "@opencode/schema/hive"
import { Model } from "@opencode/schema/model"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Effect } from "effect"
import { HivePaths } from "./paths.js"
import { HiveService } from "./service.js"

/** A reroute is offered for plan or quota limits, errors that cannot be retried, and waits longer than a minute. */
const LONG_WAIT_MS = 60_000

export function needsReroute(event: Pick<SessionHooks["retry"], "error" | "decision">) {
  if (!event.decision.retry) return true
  if (event.decision.delay > LONG_WAIT_MS) return true
  return /limit|quota/u.test(event.error.type)
}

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
    const pin = (names: ReadonlyArray<string>, route: Hive.Route) =>
      Effect.forEach(names, (name) => hive.pin(name, route), { discard: true }).pipe(
        Effect.as(true),
        Effect.catchTag("Hive.InvalidFile", () => Effect.succeed(false)),
      )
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
          if (!(yield* pin(names, reply.route))) return
          yield* ctx.session
            .switchModel({ sessionID: event.sessionID, model: Model.Ref.parse(reply.route) })
            .pipe(Effect.orDie)
          event.decision = { retry: true, delay: 0 }
        }),
    )
  })
})
