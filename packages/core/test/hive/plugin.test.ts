import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Permission } from "@opencode/core/permission"
import { TestLLM } from "@opencode/ai/testing"
import { Model } from "@opencode/core/model"
import { Hive } from "@opencode/schema/hive"
import { Effect, Layer, Stream } from "effect"
import { testEffect } from "../lib/effect"
import { boot, eventually, swarm, toolCalls } from "./support"

const it = testEffect(Layer.empty)

const ids = (agents: ReadonlyArray<Agent.Info>): string[] =>
  agents.map((agent): string => agent.id).filter((id) => id.startsWith("hive/"))

describe("HivePlugin", () => {
  it.live("keeps only the active swarm's agents, with models from the resolved routes", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("alpha", 2), swarm("beta", 2)], active: "alpha" })
      const alpha = yield* eventually(
        h.agents.list().pipe(Effect.map((agents) => (ids(agents).length === 2 ? agents : undefined))),
        500,
        "alpha",
      )
      expect(ids(alpha).toSorted()).toEqual(["hive/alpha/lead", "hive/alpha/worker"])
      expect(alpha.find((agent) => agent.id === "hive/alpha/lead")).toMatchObject({
        mode: "primary",
        model: { providerID: "anthropic", id: "claude-opus-5" },
      })
      expect(alpha.find((agent) => agent.id === "hive/alpha/worker")).toMatchObject({
        mode: "subagent",
        model: { providerID: "anthropic", id: "claude-haiku-5" },
      })
      // The active swarm's default orchestrator is the default agent.
      expect(String((yield* h.agents.resolve())?.id)).toBe("hive/alpha/lead")

      // Pins show up as models; switching the swarm swaps the agents.
      yield* h.hive.pin("worker", "alt/rescue")
      yield* eventually(
        h.agents.get(Agent.ID.make("hive/alpha/worker")).pipe(Effect.map((agent) => (agent?.model?.id === "rescue" ? agent : undefined))),
        500,
        "pin",
      )
      yield* h.hive.selectSwarm("beta")
      const beta = yield* eventually(
        h.agents.list().pipe(Effect.map((agents) => (ids(agents).length === 2 && ids(agents).every((id) => id.startsWith("hive/beta/")) ? agents : undefined))),
        500,
        "beta",
      )
      expect(ids(beta).toSorted()).toEqual(["hive/beta/lead", "hive/beta/worker"])

      // No swarm: no hive agents and the normal default agent.
      yield* h.hive.selectSwarm(undefined)
      const none = yield* eventually(
        h.agents.list().pipe(Effect.map((agents) => (ids(agents).length === 0 ? agents : undefined))),
        500,
        "none",
      )
      expect(ids(none)).toEqual([])
      expect(String((yield* h.agents.resolve())?.id)).toBe("build")
    }),
  )

  it.live("non-hive agents cannot dispatch hive agents", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("alpha", 2)], active: "alpha" })
      yield* eventually(h.agents.list().pipe(Effect.map((agents) => (ids(agents).length === 2 ? true : undefined))))
      const build = yield* h.agents.get(Agent.ID.make("build"))
      expect(Permission.evaluate("subagent", "hive/alpha/worker", build?.permissions ?? []).effect).toBe("deny")
      const lead = yield* h.agents.get(Agent.ID.make("hive/alpha/lead"))
      expect(Permission.evaluate("subagent", "hive/alpha/worker", lead?.permissions ?? []).effect).toBe("allow")
      expect(Permission.evaluate("subagent", "general", lead?.permissions ?? []).effect).toBe("deny")
      const worker = yield* h.agents.get(Agent.ID.make("hive/alpha/worker"))
      expect(Permission.evaluate("subagent", "hive/alpha/worker", worker?.permissions ?? []).effect).toBe("deny")
    }),
  )

  it.live("the subagent tool lists only the orchestrator's own swarm, and hides hive agents from others", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("alpha", 2), swarm("beta", 2)], active: "alpha" })
      yield* eventually(h.agents.list().pipe(Effect.map((agents) => (ids(agents).length === 2 ? true : undefined))))
      const run = (agent: string) =>
        Effect.gen(function* () {
          const before = (yield* h.llm.requests()).length
          const session = yield* h.sessions.create({ location: h.location, agent: Agent.ID.make(agent) })
          yield* h.sessions.prompt({ sessionID: session.id, text: "hello" })
          yield* h.sessions.wait(session.id)
          const request = (yield* h.llm.requests())[before]
          return request?.tools.find((tool) => tool.name === "subagent")?.description ?? ""
        })
      const lead = yield* run("hive/alpha/lead")
      expect(lead).toContain("hive/alpha/worker")
      expect(lead).not.toContain("hive/beta")
      expect(lead).not.toContain("- general:")

      const build = yield* run("build")
      expect(build).toContain("- general:")
      expect(build).not.toContain("hive/")
    }),
  )

  it.live("does not wait for harness probing at startup", () =>
    Effect.gen(function* () {
      const h = yield* boot({ swarms: [swarm("alpha", 2)], harnesses: "hang" })
      // boot returned although the harness never answers; hive agents stay hidden and others stay isolated.
      expect(ids(yield* h.agents.list())).toEqual([])
      const build = yield* h.agents.get(Agent.ID.make("build"))
      expect(Permission.evaluate("subagent", "hive/alpha/worker", build?.permissions ?? []).effect).toBe("deny")
    }),
  )

  it.live("refuses to dispatch a hive agent without a route and asks the user for one", () =>
    Effect.gen(function* () {
      const unrouted = new Set<string>()
      const responder: TestLLM.Responder = (request) => {
        const messages = JSON.stringify(request.messages)
        if (messages.includes("no route for tier")) {
          unrouted.add(request.model.id)
          return TestLLM.text("noted", "lead-done")
        }
        if (request.model.id === "claude-opus-5")
          return toolCalls({
            id: "call-1",
            name: "subagent",
            input: { agent: "hive/alpha/worker", description: "task", prompt: "do it" },
          })
        return TestLLM.text("done", "worker")
      }
      // The only model is a lone one that forms no stack, so no hive agent has a route.
      const h = yield* boot({
        swarms: [swarm("alpha", 2)],
        responder,
        models: [{ providerID: "alt", id: "rescue", name: "Rescue", family: "rescue", cost: 1 }],
        state: { swarm: "alpha", stack: "Ghost", routeKind: {}, pins: {} },
      })
      const requested: Array<{ agentID: string; route: string; error: string }> = []
      yield* h.bus.subscribe(Hive.Event.RerouteRequested).pipe(
        Stream.runForEach((event) => Effect.sync(() => void requested.push(event.data))),
        Effect.forkScoped({ startImmediately: true }),
      )
      const worker = yield* eventually(h.agents.get(Agent.ID.make("hive/alpha/worker")))
      expect(worker.model).toBeUndefined()
      // The parent runs on an explicit model; the worker must not inherit it.
      const parent = yield* h.sessions.create({
        location: h.location,
        agent: Agent.ID.make("hive/alpha/lead"),
        model: Model.Ref.parse("anthropic/claude-opus-5"),
      })
      yield* h.sessions.prompt({ sessionID: parent.id, text: "go" })
      yield* h.sessions.wait(parent.id)

      expect([...unrouted]).toEqual(["claude-opus-5"])
      const children = (yield* h.llm.requests()).filter((request) => request.model.id !== "claude-opus-5")
      expect(children).toEqual([])
      const request = yield* eventually(h.hive.pending().pipe(Effect.map((pending) => pending[0])))
      expect(request).toMatchObject({ agentID: "hive/alpha/worker", route: "hive/unrouted" })
      expect(request.error).toBe("no route for tier $ — open /hive to choose a stack")
      expect(requested).toHaveLength(1)

      // Answering pins the agent, so it gets a model.
      yield* h.hive.rerouteReply(request.id, { route: "alt/rescue", scope: "agent" })
      yield* eventually(
        h.agents.get(Agent.ID.make("hive/alpha/worker")).pipe(Effect.map((agent) => (agent?.model?.id === "rescue" ? agent : undefined))),
      )
    }),
  )
})
