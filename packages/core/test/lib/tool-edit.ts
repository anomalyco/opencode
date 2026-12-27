import { expect } from "bun:test"
import { Context, Effect, Fiber, Layer, Queue, Stream } from "effect"
import { Automation } from "@opencode/schema/automation"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import type { Session } from "@opencode/core/session"
import { SessionTable } from "@opencode/core/session/sql"
import { Tool } from "@opencode/core/tool"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { location } from "../fixture/location"
import { noToolCalls, toolIdentity } from "./tool"

export const approvals = Effect.fnUntraced(function* (sessionID: Session.ID) {
  const directory = AbsolutePath.make("/project")
  const services = yield* Layer.build(
    AppNodeBuilder.build(LayerNode.group([Permission.node, Database.node, Agent.node, Bus.node, PluginHooks.node]), [
      Location.node.replace(Layer.succeed(Location.Service, Location.Service.of(location({ directory })))),
      Config.node.replace(Config.testLayer()),
    ]).pipe(Layer.provide(Layer.succeed(Flag.Overrides, "permission_edit"))),
  )
  const database = Context.get(services, Database.Service)
  yield* database.db
    .insert(ProjectTable)
    .values({ id: Project.ID.global, worktree: directory, sandboxes: [] })
    .onConflictDoNothing()
    .run()
    .pipe(Effect.orDie)
  yield* database.db
    .insert(SessionTable)
    .values({
      id: sessionID,
      project_id: Project.ID.global,
      slug: "test",
      directory,
      title: "test",
      version: "test",
      agent: toolIdentity.agent,
    })
    .run()
    .pipe(Effect.orDie)
  const agents = Context.get(services, Agent.Service)
  yield* agents.transform((editor) =>
    editor.update(toolIdentity.agent, (agent) => {
      agent.permissions = []
    }),
  )
  const hooks = Context.get(services, PluginHooks.Service)
  yield* hooks.register("permission", "evaluate", (event) =>
    Effect.sync(() => {
      if (event.resources.includes("denied") || JSON.stringify(event.metadata?.input) === '{"text":"denied"}')
        event.effect = "deny"
    }),
  )
  const permission = Context.get(services, Permission.Service)
  const bus = Context.get(services, Bus.Service)
  const queue = yield* Queue.unbounded<Permission.Request>()
  yield* bus.subscribe(Permission.Event.Asked).pipe(
    Stream.runForEach((event) => Queue.offer(queue, event.data)),
    Effect.forkScoped({ startImmediately: true }),
  )
  const run = Effect.fnUntraced(function* (
    tool: Tool.Info,
    input: Record<string, string>,
    answer?: Record<string, string>,
    mode: Pick<Tool.Context, "automation" | "codemode"> = {},
  ) {
    const execution = yield* tool
      .execute(input, {
        sessionID,
        ...toolIdentity,
        id: Tool.CallID.make("call-edit"),
        progress: () => Effect.void,
        tool: noToolCalls,
        ...mode,
      })
      .pipe(Effect.forkScoped)
    const request = yield* Queue.take(queue)
    if (mode.codemode || mode.automation) expect(request.experimental?.edit).toBeUndefined()
    if (answer)
      expect(request.experimental?.edit?.fields).toMatchObject(
        Object.entries(input).map(([key, value]) => ({ key, default: value })),
      )
    yield* permission.reply({ requestID: request.id, reply: "once", answer }).pipe(Effect.orDie)
    return yield* Fiber.join(execution)
  })
  return { layer: Layer.succeed(Permission.Service, permission), run }
})

export const readOnlyModes = [{ codemode: true }, { automation: { id: Automation.ID.make("aut_edit") } }] as const
