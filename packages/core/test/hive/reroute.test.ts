import { describe, expect } from "bun:test"
import { Hive } from "@opencode/schema/hive"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { HiveReroute } from "@opencode/core/hive/reroute"
import { RerouteTimeout } from "@opencode/core/hive/service"
import { Duration, Effect, Layer, Stream } from "effect"
import { testEffect } from "../lib/effect"
import { boot, eventually, invalidRequest, swarm, toolCalls } from "./support"

const it = testEffect(Layer.empty)

const dispatchOne: TestLLM.Responder = (request) => {
  if (request.model.id === "claude-opus-5") {
    const dispatched = JSON.stringify(request.messages).includes("call-1")
    if (dispatched) return TestLLM.text("waiting", "lead-wait")
    return toolCalls({
      id: "call-1",
      name: "subagent",
      input: { agent: "hive/r/worker", description: "task", prompt: "do the task" },
    })
  }
  // The haiku route is out of quota; the rescue model answers.
  if (request.model.id === "claude-haiku-5") return Stream.fail(invalidRequest())
  return TestLLM.text("rescued", "worker")
}

const run = Effect.fnUntraced(function* () {
  const h = yield* boot({ swarms: [swarm("r", 2)], active: "r", responder: dispatchOne })
  const events: Array<{ type: string; id: string; route?: string; agentID?: string; sessionID?: string }> = []
  yield* h.bus.subscribe([Hive.Event.RerouteRequested, Hive.Event.RerouteResolved]).pipe(
    Stream.runForEach((event) =>
      Effect.sync(() => {
        events.push({ type: event.type, ...event.data })
      }),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
  const orchestrator = yield* eventually(h.agents.get(Agent.ID.make("hive/r/lead")))
  const parent = yield* h.sessions.create({ location: h.location, agent: orchestrator.id, model: orchestrator.model })
  yield* h.sessions.prompt({ sessionID: parent.id, text: "go" })
  const request = yield* eventually(h.hive.pending().pipe(Effect.map((pending) => pending[0])))
  const workerRequests = () =>
    h.llm.requests().pipe(Effect.map((requests) => requests.map((item): string => item.model.id).filter((id) => id !== "claude-opus-5")))
  return { h, events, request, workerRequests }
})

const failed = (type: string, retry: boolean, delay = 0) =>
  ({ error: { type, message: "x" }, decision: retry ? { retry: true, delay } : { retry: false } }) as Parameters<typeof HiveReroute.needsReroute>[0]

describe("HiveReroute.needsReroute", () => {
  it.live("offers a reroute only for plan or quota limits, non-retryable errors and long waits", () =>
    Effect.sync(() => {
      for (const type of [
        "provider.quota",
        "provider.budget-limit",
        "provider.model-budget-limit",
        "provider.chatgpt-limit",
        "provider.chatgpt-workspace-limit",
        "provider.free-limit",
        "provider.go-limit",
      ])
        expect(HiveReroute.needsReroute(failed(type, true, 1_000))).toBe(true)
      expect(HiveReroute.needsReroute(failed("provider.invalid-request", false))).toBe(true)
      expect(HiveReroute.needsReroute(failed("provider.rate-limit", true, 61_000))).toBe(true)
      // A plain rate limit with a short wait retries silently, and so does anything else retryable.
      expect(HiveReroute.needsReroute(failed("provider.rate-limit", true, 5_000))).toBe(false)
      expect(HiveReroute.needsReroute(failed("provider.transport", true, 1_000))).toBe(false)
    }),
  )
})

describe("Hive reroute", () => {
  it.live("a request nobody answers times out as a cancel and resolves", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("r", 2)], active: "r" })
      const resolved: string[] = []
      yield* h.bus.subscribe(Hive.Event.RerouteResolved).pipe(
        Stream.runForEach((event) => Effect.sync(() => void resolved.push(event.data.id))),
        Effect.forkScoped({ startImmediately: true }),
      )
      const replies: Array<{ route?: string; scope: string }> = []
      yield* h.hive
        .rerouteRequest(
          { sessionID: "ses_x" as never, agentID: "hive/r/worker", route: "anthropic/claude-haiku-5", error: "limit" },
          (reply) => Effect.sync(() => void replies.push(reply)),
        )
        .pipe(Effect.provideService(RerouteTimeout, Duration.millis(50)))
      expect(replies).toEqual([{ scope: "agent" }])
      yield* eventually(Effect.sync(() => (resolved.length === 1 ? true : undefined)))
      expect(yield* h.hive.pending()).toEqual([])
    }),
  )

  it.live("parks a failing hive step, then retries it on the route the user picks", () =>
    Effect.gen(function* () {
      const { h, events, request, workerRequests } = yield* run()
      expect(request).toMatchObject({ agentID: "hive/r/worker", route: "anthropic/claude-haiku-5" })
      expect(request.error).toContain("model not allowed")
      expect(events.map((event) => event.type)).toEqual(["hive.reroute.requested"])
      // Parked: no retry happens until the user answers.
      yield* Effect.promise(() => Bun.sleep(50))
      expect(yield* workerRequests()).toEqual(["claude-haiku-5"])

      expect(yield* h.hive.rerouteReply(request.id, { route: "alt/rescue", scope: "agent" })).toBe(true)
      yield* eventually(workerRequests().pipe(Effect.map((ids) => (ids.includes("rescue") ? ids : undefined))))
      expect(yield* workerRequests()).toEqual(["claude-haiku-5", "rescue"])
      expect(events.map((event) => event.type)).toEqual(["hive.reroute.requested", "hive.reroute.resolved"])
      expect(events[1]?.id).toBe(request.id)
      expect((yield* h.hive.pending())).toEqual([])

      const status = yield* h.hive.status()
      expect(status.state.pins).toEqual({ r: { worker: "alt/rescue" } })
      expect((yield* h.sessions.get(request.sessionID)).model).toMatchObject({ providerID: "alt", id: "rescue" })
      // A second answer to the same request is a no-op.
      expect(yield* h.hive.rerouteReply(request.id, { scope: "agent" })).toBe(false)
    }),
  )

  it.live("provider scope pins every agent routed through the failing provider", () =>
    Effect.gen(function* () {
      const { h, request, workerRequests } = yield* run()
      yield* h.hive.rerouteReply(request.id, { route: "alt/rescue", scope: "provider" })
      yield* eventually(workerRequests().pipe(Effect.map((ids) => (ids.includes("rescue") ? ids : undefined))))
      expect((yield* h.hive.status()).state.pins).toEqual({ r: { lead: "alt/rescue", worker: "alt/rescue" } })
    }),
  )

  it.live("a cancelled reroute leaves the step failing with its original error", () =>
    Effect.gen(function* () {
      const { h, events, request, workerRequests } = yield* run()
      yield* h.hive.rerouteReply(request.id, { scope: "agent" })
      yield* eventually(Effect.sync(() => (events.length === 2 ? true : undefined)))
      yield* Effect.promise(() => Bun.sleep(50))
      expect(yield* workerRequests()).toEqual(["claude-haiku-5"])
      expect(events[1]).toMatchObject({ type: "hive.reroute.resolved", id: request.id })
      expect((yield* h.hive.status()).state.pins).toEqual({})
    }),
  )

  it.live("an unreachable route is refused and the step keeps failing", () =>
    Effect.gen(function* () {
      const { h, events, request, workerRequests } = yield* run()
      yield* h.hive.rerouteReply(request.id, { route: "nowhere/model", scope: "agent" })
      yield* eventually(Effect.sync(() => (events.length === 2 ? true : undefined)))
      expect(yield* workerRequests()).toEqual(["claude-haiku-5"])
    }),
  )
})
