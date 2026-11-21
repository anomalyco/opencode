export * as SessionOperationLock from "./operation-lock.js"

import { Effect } from "effect"
import { KeyedMutex } from "../effect/keyed-mutex.js"
import type { SessionSchema } from "./schema.js"

// Process-global, non-reentrant: callers already inside this boundary use unlocked execution methods.
const locks = KeyedMutex.makeUnsafe<SessionSchema.ID>()

export const serialized = <A, E, R>(sessionID: SessionSchema.ID, effect: Effect.Effect<A, E, R>) =>
  locks.withLock(sessionID)(effect)
