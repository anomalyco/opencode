import { describe, expect } from "bun:test"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { Deferred, Effect, Layer, Stream } from "effect"
import { testEffect } from "../lib/effect"
import { boot, eventually, invalidRequest, swarm, toolCalls } from "./support"

const it = testEffect(Layer.empty)

const lead = "claude-opus-5"

/** A lead that dispatches `count` workers once, then idles; workers block on `gate` and record how many overlap. */
const script = (input: { swarm: string; count: number; gate: Deferred.Deferred<void> | undefined }) => {
  const state = { running: 0, max: 0, started: [] as string[], finished: 0, leadCalls: 0 }
  const responder: TestLLM.Responder = (request) => {
    if (request.model.id === lead) {
      state.leadCalls++
      if (state.leadCalls > 1) return TestLLM.text("waiting", "lead-wait")
      return toolCalls(
        ...Array.from({ length: input.count }, (_, index) => ({
          id: `call-${index + 1}`,
          name: "subagent",
          input: { agent: `hive/${input.swarm}/worker`, description: `task ${index + 1}`, prompt: `task ${index + 1}` },
        })),
      )
    }
    const task = /task \d/u.exec(JSON.stringify(request.messages))?.[0] ?? "unknown"
    return Stream.unwrap(
      Effect.gen(function* () {
        state.started.push(task)
        state.running++
        state.max = Math.max(state.max, state.running)
        yield* input.gate ? Deferred.await(input.gate) : Effect.void
        // Task 1 fails with an error that cannot be retried.
        if (task === "task 1" && input.gate === undefined) return Stream.fail(invalidRequest())
        return Stream.fromIterable(TestLLM.text(`${task} done`, "worker"))
      }).pipe(
        Effect.ensuring(
          Effect.sync(() => {
            state.running--
            state.finished++
          }),
        ),
      ),
    )
  }
  return { state, responder }
}

describe("HiveQueue", () => {
  it.live("never runs more than maxParallel hive children of one root session", () =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<void>()
      const { state, responder } = script({ swarm: "q", count: 4, gate })
      const h = yield* boot({ swarms: [swarm("q", 2)], active: "q", responder })
      const orchestrator = yield* eventually(h.agents.get(Agent.ID.make("hive/q/lead")))
      const parent = yield* h.sessions.create({ location: h.location, agent: orchestrator.id, model: orchestrator.model })
      yield* h.sessions.prompt({ sessionID: parent.id, text: "go" })

      yield* eventually(Effect.sync(() => (state.started.length >= 2 ? true : undefined)))
      // Give a third child every chance to start; the queue must hold it.
      yield* Effect.promise(() => Bun.sleep(100))
      expect(state.started).toHaveLength(2)

      yield* Deferred.succeed(gate, undefined)
      yield* eventually(Effect.sync(() => (state.finished === 4 ? true : undefined)))
      expect(state.max).toBe(2)
      expect(state.started.toSorted()).toEqual(["task 1", "task 2", "task 3", "task 4"])
    }),
  )

  it.live("releases the permit when a child fails", () =>
    Effect.gen(function* () {
      const { state, responder } = script({ swarm: "q", count: 3, gate: undefined })
      const h = yield* boot({ swarms: [swarm("q", 1)], active: "q", responder })
      const orchestrator = yield* eventually(h.agents.get(Agent.ID.make("hive/q/lead")))
      const parent = yield* h.sessions.create({ location: h.location, agent: orchestrator.id, model: orchestrator.model })
      yield* h.sessions.prompt({ sessionID: parent.id, text: "go" })

      // The failing child asks for a reroute; cancelling lets it fail with its own error.
      const request = yield* eventually(h.hive.pending().pipe(Effect.map((pending) => pending[0])))
      yield* h.hive.rerouteReply(request.id, { scope: "agent" })

      yield* eventually(Effect.sync(() => (state.finished === 3 ? true : undefined)))
      expect(state.max).toBe(1)
      expect(state.started).toHaveLength(3)
    }),
  )
})
