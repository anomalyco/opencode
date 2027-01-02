export * as SessionAffinity from "./affinity.js"

import { Effect } from "effect"
import type { SessionSchema } from "./schema.js"

type Lineage = Pick<SessionSchema.Info, "id" | "parentID" | "fork">

// TODO: Should the `model.request` hook expose affinity so plugins stop deriving it from `ctx.session.get`?
/** The Session ID that groups model requests for provider cache routing: children share the parent's, forks the fork source's. */
export const get = (session: Lineage) => session.parentID ?? session.fork?.sessionID ?? session.id

/** Walks `fork.sessionID` to the root session for prompt-cache routing; leaves root and subagent sessions unchanged. */
export const cacheKey = (
  session: Lineage,
  load: (sessionID: SessionSchema.ID) => Effect.Effect<Lineage | undefined>,
): Effect.Effect<SessionSchema.ID> => {
  if (session.parentID !== undefined || session.fork === undefined) return Effect.succeed(get(session))
  const first = session.fork.sessionID
  return Effect.gen(function* () {
    const seen = new Set<SessionSchema.ID>([session.id])
    let current = session.id
    let nextID = first
    while (!seen.has(nextID)) {
      const ancestor = yield* load(nextID)
      if (ancestor === undefined) return nextID
      if (ancestor.parentID !== undefined) return ancestor.parentID
      if (ancestor.fork === undefined) return ancestor.id
      seen.add(nextID)
      current = nextID
      nextID = ancestor.fork.sessionID
    }
    return current
  })
}
