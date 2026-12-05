import { describe, expect } from "bun:test"
import { Clock, Effect, Exit, Fiber, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { stdio, until, world } from "./harness"

const it = testEffect(Layer.empty)

const fixture = (codemode: boolean) => stdio({ era: "modern", delay: true }, { codemode })

describe("MCP reload drain", () => {
  it.live("lets calls already in flight finish before a config reload stops the connection", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({ servers: { fixture: fixture(false) } })
      yield* place.settled("fixture")
      const call = yield* place.mcp
        .callTool({ server: "fixture", name: "sleep", args: { ms: 400 } })
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.promise(() => Bun.sleep(50))
      yield* place.configure({ servers: { fixture: fixture(true) } })
      // The replacement only becomes visible once the old connection was stopped, after the drain.
      yield* until(
        "the reload",
        place.mcp.tools(),
        (tools) => tools.length > 0 && tools.every((tool) => tool.codemode === true),
      )
      const result = yield* Fiber.join(call)
      expect(result.content).toEqual([{ type: "text", text: "slept 400" }])
    }),
  )

  it.live("stops waiting for a call that outlives the drain timeout, so a reload never hangs", () =>
    Effect.gen(function* () {
      const place = yield* (yield* world).open({ servers: { fixture: fixture(false) } })
      yield* place.settled("fixture")
      const call = yield* place.mcp
        .callTool({ server: "fixture", name: "sleep", args: { ms: 10_000 } })
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Effect.promise(() => Bun.sleep(50))
      const started = yield* Clock.currentTimeMillis
      yield* place.configure({ servers: { fixture: fixture(true) } })
      yield* until(
        "the reload despite the long call",
        place.mcp.tools(),
        (tools) => tools.length > 0 && tools.every((tool) => tool.codemode === true),
      )
      const elapsed = (yield* Clock.currentTimeMillis) - started
      // It waited out the drain window, but did not wait for the ten-second call.
      expect(elapsed).toBeGreaterThanOrEqual(1_500)
      expect(elapsed).toBeLessThan(6_000)
      // The abandoned call fails clearly instead of hanging the reload.
      expect(Exit.isFailure(yield* Fiber.await(call))).toBe(true)
    }),
  )
})
