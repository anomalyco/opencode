import { describe, expect, test } from "bun:test"
import { DateTime, Deferred, Effect, Fiber } from "effect"
import { probeContextLimits, type UsageProbe } from "../src/plugin/provider/antigravity/index.js"
import {
  effectiveContextLimit,
  hydrateContextLimit,
  recordContextLimit,
  registerContextLimitReloader,
} from "../src/plugin/provider/antigravity/models.js"
import { SessionRunnerLLM } from "../src/session/runner/llm.js"
import { SessionMessage } from "../src/session/message.js"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { Agent } from "@opencode/schema/agent"
import { it } from "./lib/effect"

function makeUsageProbe() {
  let current: number | undefined
  let seq = 0
  let notify: (() => void) | undefined
  const probe: UsageProbe = {
    current: () => current,
    seq: () => seq,
    wait: (afterSeq, ms, signal) => {
      if (seq > afterSeq || signal.aborted) return Promise.resolve()
      return new Promise<void>((resolve) => {
        const done = () => {
          clearTimeout(timer)
          signal.removeEventListener("abort", done)
          if (notify === done) notify = undefined
          resolve()
        }
        notify = done
        signal.addEventListener("abort", done, { once: true })
        const timer = setTimeout(done, ms)
      })
    },
  }
  return {
    probe,
    emit(size: number) {
      current = size
      seq++
      notify?.()
    },
  }
}

describe("ACP discovery context-limit probing", () => {
  it.effect("keeps a live limit observed while storage hydration is outstanding", () =>
    Effect.gen(function* () {
      const model = "model-a"
      const directory = "/context-limit-hydration"
      const limits = new Map([[model, { size: 111 }]])
      const reloaded: number[] = []
      const read = yield* Deferred.make<void>()
      const stored = yield* Deferred.make<number>()
      yield* Effect.acquireRelease(
        Effect.sync(() =>
          registerContextLimitReloader(directory, limits, (_, size) => Effect.sync(() => void reloaded.push(size))),
        ),
        (unregister) => Effect.sync(unregister),
      )
      const hydration = yield* hydrateContextLimit(
        limits,
        model,
        Deferred.succeed(read, undefined).pipe(Effect.andThen(Deferred.await(stored))),
      ).pipe(Effect.forkScoped)
      yield* Deferred.await(read)
      yield* recordContextLimit(directory, model, 222)
      yield* Deferred.succeed(stored, 111)
      expect(yield* Fiber.join(hydration)).toBe(false)
      expect(yield* hydrateContextLimit(limits, model, Effect.succeed(111))).toBe(false)
      expect(limits.get(model)?.size).toBe(222)
      expect(reloaded).toEqual([222])
      expect(yield* hydrateContextLimit(limits, "model-b", Effect.succeed(333))).toBe(true)
      expect(limits.get("model-b")?.size).toBe(333)
    }),
  )

  test("times out a hanging select, closes the peer, stops further RPCs, and returns partial limits", async () => {
    const usage = makeUsageProbe()
    usage.emit(1_048_576)
    const selected: string[] = []
    let closed = 0
    const agent = {
      select: (id: string) => {
        selected.push(id)
        if (id === "model-hang") return new Promise<void>(() => {})
        return Promise.resolve()
      },
      close: async () => {
        closed++
      },
    }
    const limits = await probeContextLimits(
      agent,
      [
        { id: "a", modelID: "model-a" },
        { id: "hang", modelID: "model-hang" },
        { id: "after", modelID: "model-after" },
      ],
      usage.probe,
      new AbortController().signal,
      { initialMs: 10, modelMs: 10, timeoutMs: 40 },
    )
    expect(limits).toEqual({ a: 1_048_576 })
    expect(selected).toEqual(["model-a", "model-hang"])
    expect(closed).toBe(1)
  })

  test("propagates external cancellation, closes the peer, and stops further select RPCs", async () => {
    const usage = makeUsageProbe()
    usage.emit(1_048_576)
    const selected: string[] = []
    let closed = 0
    const controller = new AbortController()
    const agent = {
      select: (id: string) => {
        selected.push(id)
        if (id === "model-hang") {
          setTimeout(() => controller.abort(new Error("plugin stopped")), 15)
          return new Promise<void>(() => {})
        }
        return Promise.resolve()
      },
      close: async () => {
        closed++
      },
    }
    await expect(
      probeContextLimits(
        agent,
        [
          { id: "a", modelID: "model-a" },
          { id: "hang", modelID: "model-hang" },
          { id: "after", modelID: "model-after" },
        ],
        usage.probe,
        controller.signal,
        { initialMs: 10, modelMs: 10, timeoutMs: 500 },
      ),
    ).rejects.toThrow("plugin stopped")
    expect(selected).toEqual(["model-a", "model-hang"])
    expect(closed).toBe(1)
  })

  test("demonstrates best-effort attribution when a late usage_update arrives during the next model", async () => {
    // ACP usage_update carries no modelId, so a notification delayed past modelMs can be
    // attributed to the following model. Real turn usage_update values stay authoritative
    // and are stored separately so discovery probing never overwrites verified limits.
    const usage = makeUsageProbe()
    usage.emit(1_048_576)
    const agent = {
      select: async (id: string) => {
        if (id === "model-b") {
          setTimeout(() => usage.emit(1_000_000), 30)
        }
      },
      close: async () => {},
    }
    const limits = await probeContextLimits(
      agent,
      [
        { id: "a", modelID: "model-a" },
        { id: "b", modelID: "model-b" },
        { id: "c", modelID: "model-c" },
      ],
      usage.probe,
      new AbortController().signal,
      { initialMs: 10, modelMs: 15, timeoutMs: 500 },
    )
    expect(limits).toEqual({ a: 1_048_576, b: 1_048_576, c: 1_000_000 })
  })

  test("caps published Antigravity context limits to effective compaction ceilings", () => {
    expect(effectiveContextLimit("gemini-4-neon", 1_048_576)).toBe(512_000)
    expect(effectiveContextLimit("gemini-4-carbon", 1_048_576)).toBe(512_000)
    expect(effectiveContextLimit("gemini-4-hydrogen-high", 1_048_576)).toBe(512_000)
    expect(effectiveContextLimit("gemini-pro-orchestrator", 1_048_576)).toBe(512_000)
    expect(effectiveContextLimit("gemini-pro-orchestrator-neon", 1_048_576)).toBe(512_000)
    expect(effectiveContextLimit("claude-opus-5-5", 1_000_000)).toBe(840_000)
    expect(effectiveContextLimit("claude-sonnet-5-5-high", 1_000_000)).toBe(840_000)
    expect(effectiveContextLimit("gemini-4-neon", 256_000)).toBe(256_000)
    expect(effectiveContextLimit("future-model", 1_048_576)).toBe(1_048_576)
    expect(effectiveContextLimit("gemini-4-neon", 0)).toBe(0)
  })

  test("triggers ACP auto-compaction against configured model limits when smaller than usage_update.size", () => {
    const messages = [
      {
        id: SessionMessage.ID.make("msg_1"),
        type: "assistant",
        agent: Agent.ID.make("build"),
        model: { providerID: Provider.ID.make("antigravity"), id: Model.ID.make("gemini-4-neon") },
        content: [],
        time: { created: DateTime.makeUnsafe(1), completed: DateTime.makeUnsafe(2) },
        native: {
          acpBackend: "antigravity",
          acp: { contextSize: 1_048_576, contextUsed: 490_000 },
        },
      } satisfies SessionMessage.Info,
    ]
    const ceiling = (size: number) => Math.floor(size * 0.9)
    expect(SessionRunnerLLM.shouldAutoCompactAcp(messages, "antigravity", ceiling, 512_000)).toBe(true)
    expect(SessionRunnerLLM.shouldAutoCompactAcp(messages, "antigravity", ceiling, 1_048_576)).toBe(false)
    expect(SessionRunnerLLM.shouldAutoCompactAcp(messages, "antigravity", ceiling, 0)).toBe(false)
    const smallWindow = [
      {
        ...messages[0],
        native: {
          acpBackend: "antigravity",
          acp: { contextSize: 200_000, contextUsed: 190_000 },
        },
      } satisfies SessionMessage.Info,
    ]
    expect(SessionRunnerLLM.shouldAutoCompactAcp(smallWindow, "antigravity", ceiling, 1_048_576)).toBe(true)
  })
})
