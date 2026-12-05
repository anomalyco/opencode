export * as SubagentSlots from "./subagent-slots.js"

import { Effect, Semaphore } from "effect"
import type { SessionSchema } from "./schema.js"

/**
 * Caps how many children of one parent Session run at once (`experimental.subagent_concurrency`).
 * Slots belong to the parent rather than to one global pool: a child holding its parent's slot may
 * wait on its own children, which take the child's slots, so a chain of waits never runs out of slots.
 * Waiters take slots in arrival order, and an interrupted waiter leaves the queue without taking one.
 */
export const make = () => {
  const parents = new Map<SessionSchema.ID, { readonly semaphore: Semaphore.Semaphore; users: number }>()
  return <A, E, R>(parentID: SessionSchema.ID, limit: number, effect: Effect.Effect<A, E, R>) =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const slots = parents.get(parentID) ?? { semaphore: Semaphore.makeUnsafe(limit), users: 0 }
        parents.set(parentID, slots)
        slots.users++
        return slots
      }),
      // The limit is read from config on every run, so a changed setting applies to the next child.
      (slots) => slots.semaphore.resize(limit).pipe(Effect.andThen(slots.semaphore.withPermit(effect))),
      (slots) =>
        Effect.sync(() => {
          slots.users--
          if (slots.users === 0) parents.delete(parentID)
        }),
    )
}
