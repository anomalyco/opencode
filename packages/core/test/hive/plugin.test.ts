import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Permission } from "@opencode/core/permission"
import { Effect, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { boot, eventually, swarm } from "./support"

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
})
