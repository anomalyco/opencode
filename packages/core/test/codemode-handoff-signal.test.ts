import { describe, expect } from "bun:test"
import { Duration, Effect } from "effect"
import { ServerHandoff } from "@opencode/core/codemode/handoff-signal"
import { it } from "./lib/effect"

describe("ServerHandoff", () => {
  it.effect("is active from begin until it expires or is cleared", () =>
    Effect.gen(function* () {
      let now = 1_000
      const handoff = yield* ServerHandoff.make({ ttl: Duration.seconds(10), now: () => now })
      expect(handoff.active()).toBe(false)

      handoff.begin()
      expect(handoff.active()).toBe(true)
      now += 9_999
      expect(handoff.active()).toBe(true)
      now += 1
      expect(handoff.active()).toBe(false)

      handoff.begin()
      handoff.clear()
      expect(handoff.active()).toBe(false)
      // Clearing and beginning again starts a fresh lifetime.
      handoff.begin()
      now += 9_999
      expect(handoff.active()).toBe(true)
    }),
  )
})
