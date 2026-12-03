export * as HiveQueue from "./queue.js"

import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Semaphore } from "effect"
import type { SessionSchema } from "../session/schema.js"

/** Wraps one child run so it waits for a permit first and gives it back however the run ends. */
export type Gate = <A, E, R>(run: Effect.Effect<A, E, R>) => Effect.Effect<A, E, R>

export interface Interface {
  /**
   * A gate shared by every hive child of one root session. At most `size` gated runs execute at once and the
   * rest wait in FIFO order. The first caller for a root fixes its size until no run holds or awaits a permit.
   */
  readonly gate: (root: SessionSchema.ID, size: number) => Gate
}

export class Service extends Context.Service<Service, Interface>()("@opencode/HiveQueue") {}

const layer = Layer.sync(Service, () => {
  const rooms = new Map<string, { readonly semaphore: Semaphore.Semaphore; users: number }>()
  return Service.of({
    gate: (root, size) => (run) =>
      Effect.suspend(() => {
        const room = rooms.get(root) ?? { semaphore: Semaphore.makeUnsafe(size), users: 0 }
        rooms.set(root, room)
        room.users++
        return room.semaphore.withPermit(run).pipe(
          Effect.ensuring(
            Effect.sync(() => {
              room.users--
              if (room.users === 0 && rooms.get(root) === room) rooms.delete(root)
            }),
          ),
        )
      }),
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })

export { layer }
