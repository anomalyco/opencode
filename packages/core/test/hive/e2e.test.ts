import { describe, expect } from "bun:test"
import { TestLLM } from "@opencode/ai/testing"
import { Agent } from "@opencode/core/agent"
import { HiveBuiltin } from "@opencode/core/hive/builtin"
import { AIError, QuotaExceededError } from "@opencode/ai/effect"
import { Hive } from "@opencode/schema/hive"
import { Deferred, Effect, Layer, Stream } from "effect"
import { testEffect } from "../lib/effect"
import { boot, eventually, swarm, toolCalls } from "./support"

const it = testEffect(Layer.empty)

const hivemind = HiveBuiltin.swarms[0]

// The built-in swarm under another name; built-in names are reserved, so it is a user copy.
const copyOf = (name: string, maxParallel = 2) => ({
  name,
  description: hivemind.description,
  maxParallel,
  orchestrators: hivemind.orchestrators,
  agents: hivemind.agents,
})

const dispatchScout = (swarmName: string) =>
  toolCalls({
    id: "call-scout",
    name: "subagent",
    input: { agent: `hive/${swarmName}/scout`, description: "scout", prompt: "<scout_target/>" },
  })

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

  it.live("an orchestrator's subagent tool lists only its own swarm", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [copyOf("hivemind-a"), copyOf("hivemind-b"), swarm("plain", 2)], active: "hivemind-a" })
      const brainstorm = yield* eventually(h.agents.get(Agent.ID.make("hive/hivemind-a/brainstorm")))
      const parent = yield* h.sessions.create({ location: h.location, agent: brainstorm.id, model: brainstorm.model })
      yield* h.sessions.prompt({ sessionID: parent.id, text: "hello" })
      yield* h.sessions.wait(parent.id)
      const description = (yield* h.llm.requests())[0]?.tools.find((tool) => tool.name === "subagent")?.description ?? ""
      expect(description).toContain("hive/hivemind-a/scout")
      expect(description).toContain("hive/hivemind-a/builder")
      expect(description).not.toContain("hive/hivemind-b")
      expect(description).not.toContain("hive/plain")
      expect(description).not.toContain("- general:")
      // The other swarm's agents do not exist while this one is active.
      expect((yield* h.agents.list()).some((agent) => String(agent.id).startsWith("hive/hivemind-b/"))).toBe(false)
    }),
  )

  it.live("a pin changes the model the dispatched child runs on", () =>
    Effect.gen(function* () {
      const responder: TestLLM.Responder = (request) => {
        const messages = JSON.stringify(request.messages)
        if (request.model.id === "claude-opus-5")
          return messages.includes("call-scout") ? TestLLM.text("waiting", "lead-wait") : dispatchScout("hivemind-a")
        return TestLLM.text(`<scout_digest target="1">ran on ${request.model.id}</scout_digest>`, "scout")
      }
      const h = yield* boot({ swarms: [copyOf("hivemind-a")], active: "hivemind-a", responder })
      yield* h.hive.pin("scout", "alt/rescue")
      const brainstorm = yield* eventually(h.agents.get(Agent.ID.make("hive/hivemind-a/brainstorm")))
      const scout = yield* eventually(
        h.agents.get(Agent.ID.make("hive/hivemind-a/scout")).pipe(Effect.map((agent) => (agent?.model?.id === "rescue" ? agent : undefined))),
      )
      expect(scout.model).toMatchObject({ providerID: "alt", id: "rescue" })
      const parent = yield* h.sessions.create({ location: h.location, agent: brainstorm.id, model: brainstorm.model })
      yield* h.sessions.prompt({ sessionID: parent.id, text: "go" })
      const childModels = () =>
        h.llm.requests().pipe(Effect.map((requests) => requests.map((request): string => request.model.id).filter((id) => id !== "claude-opus-5")))
      yield* eventually(childModels().pipe(Effect.map((ids) => (ids.length > 0 ? ids : undefined))))
      expect(yield* childModels()).toEqual(["rescue"])
    }),
  )

  it.live("a quota error parks the child, and the picked route retries it on the new model", () =>
    Effect.gen(function* () {
      const responder: TestLLM.Responder = (request) => {
        const messages = JSON.stringify(request.messages)
        if (request.model.id === "claude-opus-5")
          return messages.includes("call-scout") ? TestLLM.text("waiting", "lead-wait") : dispatchScout("hivemind-a")
        if (request.model.id === "claude-haiku-5")
          return Stream.fail(new AIError({ reason: new QuotaExceededError({ message: "plan limit reached" }) }))
        return TestLLM.text(`<scout_digest target="1">ran on ${request.model.id}</scout_digest>`, "scout")
      }
      const h = yield* boot({ swarms: [copyOf("hivemind-a")], active: "hivemind-a", responder })
      const events: Array<{ type: string; id: string; route?: string; agentID?: string }> = []
      yield* h.bus.subscribe([Hive.Event.RerouteRequested, Hive.Event.RerouteResolved]).pipe(
        Stream.runForEach((event) => Effect.sync(() => void events.push({ type: event.type, ...event.data }))),
        Effect.forkScoped({ startImmediately: true }),
      )
      const brainstorm = yield* eventually(h.agents.get(Agent.ID.make("hive/hivemind-a/brainstorm")))
      const parent = yield* h.sessions.create({ location: h.location, agent: brainstorm.id, model: brainstorm.model })
      yield* h.sessions.prompt({ sessionID: parent.id, text: "go" })

      const request = yield* eventually(h.hive.pending().pipe(Effect.map((pending) => pending[0])))
      expect(request).toMatchObject({ agentID: "hive/hivemind-a/scout", route: "anthropic/claude-haiku-5" })
      expect(events.map((event) => event.type)).toEqual(["hive.reroute.requested"])

      yield* h.hive.rerouteReply(request.id, { route: "alt/rescue", scope: "agent" })
      const childModels = () =>
        h.llm.requests().pipe(Effect.map((requests) => requests.map((item): string => item.model.id).filter((id) => id !== "claude-opus-5")))
      yield* eventually(childModels().pipe(Effect.map((ids) => (ids.includes("rescue") ? ids : undefined))))
      expect(yield* childModels()).toEqual(["claude-haiku-5", "rescue"])
      expect(events.map((event) => event.type)).toEqual(["hive.reroute.requested", "hive.reroute.resolved"])
      expect((yield* h.hive.status()).state.pins).toEqual({ "hivemind-a": { scout: "alt/rescue" } })
    }),
  )
})
