export * as FreeUsage from "./free-usage.js"

import { NonNegativeInt } from "@opencode/schema/schema"
import { UsageLimits } from "@opencode/schema/usage-limits"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Clock, Context, Effect, Layer, Option, Schema, Semaphore } from "effect"
import { KV } from "./kv.js"

const KEY = "usage:free"
const DAY_MS = 86_400_000

const Stored = Schema.Struct({
  day: Schema.String,
  used: NonNegativeInt,
})
const decodeStored = Schema.decodeUnknownOption(Stored)

export type Model = {
  readonly providerID: string
  readonly cost: ReadonlyArray<{ readonly input: number }>
}

/** Whether a request spends the free tier: an OpenCode-hosted model listed at no input cost. */
export function isFree(model: Model) {
  return model.providerID === "opencode" && model.cost.length > 0 && model.cost.every((cost) => cost.input === 0)
}

export interface Interface {
  /** Free-tier messages counted so far this UTC day and when the count resets. */
  readonly today: () => Effect.Effect<UsageLimits.Free>
  /** Counts one completed message on `model`, ignoring paid models. */
  readonly record: (model: Model) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/FreeUsage") {}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const kv = yield* KV.Service
    const updates = yield* Semaphore.make(1)

    const read = Effect.fnUntraced(function* () {
      const value = yield* kv.get(KEY)
      return value === undefined ? undefined : Option.getOrUndefined(decodeStored(value))
    })

    const today = Effect.fn("FreeUsage.today")(function* () {
      const now = yield* Clock.currentTimeMillis
      const stored = yield* read()
      const day = dayOf(now)
      return {
        used: stored?.day === day ? stored.used : 0,
        resetsAt: nextDay(now),
      }
    })

    const record = Effect.fn("FreeUsage.record")(function* (model: Model) {
      if (!isFree(model)) return
      yield* updates.withPermit(
        Effect.gen(function* () {
          const now = yield* Clock.currentTimeMillis
          const day = dayOf(now)
          const stored = yield* read()
          const used = stored?.day === day ? stored.used : 0
          yield* kv.set(KEY, { day, used: used + 1 })
        }),
      )
    })

    return Service.of({ today, record })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [KV.node] })

function dayOf(at: number) {
  return new Date(at).toISOString().slice(0, 10)
}

function nextDay(at: number) {
  return Math.floor(at / DAY_MS) * DAY_MS + DAY_MS
}
