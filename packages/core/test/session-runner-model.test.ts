import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Money } from "@opencode/schema/money"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { location } from "./fixture/location"
import { testEffect } from "./lib/effect"

const providerID = Provider.ID.make("fake")
const info = (id: string) => Model.Info.default(providerID, Model.ID.make(id))
const first = info("first")
const second = info("second")
const planned = info("planned")
// The server default, which moves to the model of whichever top-level Session was used last.
let serverDefault = first

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionStore.node,
      Agent.node,
      PluginHooks.node,
      SessionRunnerModel.node,
    ]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      Location.node.replace(
        Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make("/project") }))),
      ),
      ModelResolver.node.replace(
        Layer.mock(ModelResolver.Service, { fallback: () => Effect.sync(() => serverDefault) }),
      ),
    ],
  ),
)

describe("SessionRunnerModel.select", () => {
  it.effect("keeps a Session without a model on the model it ran, unless its agent has one", () =>
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const bus = yield* Bus.Service
      const agents = yield* Agent.Service
      const store = yield* SessionStore.Service
      const models = yield* SessionRunnerModel.Service
      const sessionID = Session.ID.make("ses_runner_model")
      yield* db
        .insert(ProjectTable)
        .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionTable)
        .values({ id: sessionID, project_id: Project.ID.global, slug: "s", directory: "/project", version: "test" })
        .run()
        .pipe(Effect.orDie)
      yield* agents.transform((editor) => {
        editor.update(Agent.defaultID, (agent) => {
          agent.mode = "primary"
        })
        editor.update(Agent.ID.make("planner"), (agent) => {
          agent.model = Model.Ref.make({ providerID, id: planned.id })
        })
      })
      const available = () => Effect.succeed([first, second, planned])
      const select = (agent?: string) =>
        store.get(sessionID).pipe(
          Effect.flatMap((session) =>
            models.select({ ...session!, ...(agent ? { agent: Agent.ID.make(agent) } : {}) }, available),
          ),
          Effect.map((selected) => selected.info.id),
        )

      // Records one completed step, the way the runner does, so history shows the model it ran on.
      const step = Effect.fn(function* (model: Model.Info, agent: string) {
        const assistantMessageID = SessionMessage.ID.create()
        yield* bus.publish(SessionEvent.Step.Started, {
          sessionID,
          assistantMessageID,
          agent: Agent.ID.make(agent),
          model: Model.Ref.make({ providerID, id: model.id }),
          started: 0,
        })
        yield* bus.publish(SessionEvent.Step.Ended, {
          sessionID,
          assistantMessageID,
          finish: "stop",
          cost: Money.USD.zero,
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        })
      })

      serverDefault = first
      expect(yield* select()).toBe(first.id)
      yield* step(first, "build")

      // Another top-level Session's model becomes the default; this one stays on the model it ran.
      serverDefault = second
      expect(yield* select()).toBe(first.id)
      expect((yield* store.get(sessionID))?.model).toBeUndefined()
      // An agent with its own model still wins over that, as it did before the default followed recent use.
      expect(yield* select("planner")).toBe(planned.id)
      // Switching back to an agent without a model keeps the model the last step ran on, not the default.
      yield* step(planned, "planner")
      expect(yield* select("build")).toBe(planned.id)
    }),
  )
})
