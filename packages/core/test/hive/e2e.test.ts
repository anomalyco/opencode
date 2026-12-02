import { describe, expect } from "bun:test"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { HiveBuiltin } from "@opencode/core/hive/builtin"
import { Deferred, Effect, Layer, Stream } from "effect"
import { testEffect } from "../lib/effect"
import { boot, eventually, toolCalls } from "./support"

const it = testEffect(Layer.empty)

const hivemind = HiveBuiltin.swarms[0]

describe("hivemind end to end", () => {
  it.live("brainstorm dispatches three scouts through a two-wide queue and receives their digests", () =>
    Effect.gen(function* () {
      // The built-in swarm with a narrower queue; built-in names are reserved, so it is a user copy.
      const copy = {
        name: "hivemind-two",
        description: hivemind.description,
        maxParallel: 2,
        orchestrators: hivemind.orchestrators,
        agents: hivemind.agents,
      }
      const gate = yield* Deferred.make<void>()
      const state = { running: 0, max: 0, started: [] as string[], leadFinal: false }
      const responder: TestLLM.Responder = (request) => {
        const messages = JSON.stringify(request.messages)
        if (request.model.id === "claude-opus-5") {
          if (!messages.includes("call-scout-1"))
            return toolCalls(
              ...[1, 2, 3].map((index) => ({
                id: `call-scout-${index}`,
                name: "subagent",
                input: {
                  agent: "hive/hivemind-two/scout",
                  description: `scout ${index}`,
                  prompt: `<scout_target n="${index}"/>`,
                },
              })),
            )
          if ([1, 2, 3].every((index) => messages.includes(`digest-${index}`))) {
            state.leadFinal = true
            return TestLLM.text("SPEC: .opencode/SPEC.md (3 builders)", "lead-final")
          }
          return TestLLM.text("waiting for scouts", "lead-wait")
        }
        const index = /scout_target n=\\"(\d)\\"/u.exec(messages)?.[1] ?? "?"
        return Stream.unwrap(
          Effect.gen(function* () {
            state.started.push(index)
            state.running++
            state.max = Math.max(state.max, state.running)
            yield* Deferred.await(gate)
            return Stream.fromIterable(
              TestLLM.text(`<scout_digest target="${index}">digest-${index}</scout_digest>`, `scout-${index}`),
            )
          }).pipe(Effect.ensuring(Effect.sync(() => void state.running--))),
        )
      }
      const h = yield* boot({ swarms: [copy], active: "hivemind-two", responder })
      const brainstorm = yield* eventually(h.agents.get(Agent.ID.make("hive/hivemind-two/brainstorm")))
      expect(String((yield* h.agents.resolve())?.id)).toBe("hive/hivemind-two/brainstorm")
      const scoutAgent = yield* h.agents.get(Agent.ID.make("hive/hivemind-two/scout"))
      expect(scoutAgent?.model).toMatchObject({ providerID: "anthropic", id: "claude-haiku-5" })

      const parent = yield* h.sessions.create({ location: h.location, agent: brainstorm.id, model: brainstorm.model })
      yield* h.sessions.prompt({ sessionID: parent.id, text: "thought dump" })

      yield* eventually(Effect.sync(() => (state.started.length >= 2 ? true : undefined)))
      yield* Effect.promise(() => Bun.sleep(100))
      expect(state.started).toHaveLength(2)
      yield* Deferred.succeed(gate, undefined)

      // The orchestrator is woken by the background results and sees every digest.
      yield* eventually(Effect.sync(() => (state.leadFinal ? true : undefined)))
      expect(state.max).toBe(2)
      expect(state.started.toSorted()).toEqual(["1", "2", "3"])
      yield* h.sessions.wait(parent.id)
      const text = (yield* h.sessions.context(parent.id))
        .flatMap((message) => (message.type === "assistant" ? message.content : []))
        .flatMap((part) => (part.type === "text" ? [part.text] : []))
      expect(text.at(-1)).toBe("SPEC: .opencode/SPEC.md (3 builders)")
    }),
  )
})
