import { describe, expect } from "bun:test"
import { Database } from "@opencode/core/database/database"
import { FreeUsage } from "@opencode/core/free-usage"
import { KV } from "@opencode/core/kv"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect } from "effect"
import { TestClock } from "effect/testing"
import { testEffect } from "./lib/effect"

const it = testEffect(LayerNode.compile(LayerNode.group([FreeUsage.node, KV.node, Database.node])))

const free = { providerID: "opencode", cost: [{ input: 0 }] }
const paid = { providerID: "opencode", cost: [{ input: 1 }] }

describe("FreeUsage", () => {
  it.effect("counts completed free-model messages for the current UTC day", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(Date.parse("2026-11-24T12:00:00Z"))
      const usage = yield* FreeUsage.Service

      expect(yield* usage.today()).toEqual({
        used: 0,
        resetsAt: Date.parse("2026-11-25T00:00:00Z"),
      })

      yield* usage.record(free)
      yield* usage.record(free)
      yield* usage.record(paid)
      yield* usage.record({ providerID: "anthropic", cost: [{ input: 0 }] })
      yield* usage.record({ providerID: "opencode", cost: [] })

      expect(yield* usage.today()).toEqual({
        used: 2,
        resetsAt: Date.parse("2026-11-25T00:00:00Z"),
      })
    }),
  )

  it.effect("starts over at UTC midnight", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(Date.parse("2026-11-24T23:59:59Z"))
      const usage = yield* FreeUsage.Service
      yield* usage.record(free)

      yield* TestClock.setTime(Date.parse("2026-11-25T00:00:00Z"))
      expect(yield* usage.today()).toEqual({
        used: 0,
        resetsAt: Date.parse("2026-11-26T00:00:00Z"),
      })

      yield* usage.record(free)
      expect(yield* usage.today()).toEqual({
        used: 1,
        resetsAt: Date.parse("2026-11-26T00:00:00Z"),
      })
    }),
  )

  it.effect("counts concurrent records without losing writes", () =>
    Effect.gen(function* () {
      yield* TestClock.setTime(Date.parse("2026-11-24T12:00:00Z"))
      const usage = yield* FreeUsage.Service
      yield* Effect.forEach(Array.from({ length: 8 }), () => usage.record(free), { concurrency: "unbounded" })

      expect((yield* usage.today()).used).toBe(8)
    }),
  )
})
