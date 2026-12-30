import { expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Instance } from "@opencode/core/instance"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-services"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginSupervisor } from "@opencode/core/plugin/supervisor"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionTable } from "@opencode/core/session/sql"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Deferred, Duration, Effect, Exit, Fiber, Layer } from "effect"
import { tempGlobalLayer } from "./fixture/global"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import { offlineModels } from "./fixture/models"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const instances = Layer.effect(
  LocationServiceMap.Service,
  Effect.gen(function* () {
    const map = yield* makeLocationServiceMap(
      (target: Location.Ref) =>
        Instance.layer(target, {
          discovery: false,
          replacements: bindings,
        }),
      { idleTimeToLive: Duration.infinity },
    )
    const bindings: LayerNode.Replacements = [
      Global.node.replace(tempGlobalLayer),
      offlineModels,
      PluginSupervisor.node.replace(Layer.empty),
      LocationServiceMap.node.replace(Layer.succeed(LocationServiceMap.Service, map)),
      Instance.node.replace(
        Layer.succeed(Instance.Service, {
          provide: (session) => Effect.provide(map.get(session.location)),
        }),
      ),
    ]
    return map
  }),
)

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, LocationServiceMap.node]), [
    Global.node.replace(tempGlobalLayer),
    offlineModels,
    LocationServiceMap.node.replace(instances),
  ]),
)

const shellInput = (sessionID: Session.ID, command: string, id: string): Permission.AssertInput => ({
  id: Permission.ID.create(id),
  sessionID,
  action: "shell",
  resources: [command],
})

const seedSession = (sessionID: Session.ID) =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    const location = yield* Location.Service
    yield* db
      .insert(ProjectTable)
      .values({ id: location.project.id, worktree: location.project.directory, sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionTable)
      .values({
        id: sessionID,
        project_id: location.project.id,
        slug: sessionID,
        directory: location.directory,
        title: sessionID,
        version: "test",
        agent: Agent.ID.make("build"),
      })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
  })

const agentBase: Plugin.Generation = {
  id: "agent-base",
  revision: "1",
  effect: (ctx) =>
    ctx.agent
      .transform((editor) => {
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.permissions = [{ action: "*", resource: "*", effect: "allow" }]
        })
      })
      .pipe(Effect.asVoid),
}

const makeGuard = (revision: string, entered: Deferred.Deferred<void>, release: Deferred.Deferred<void>) =>
  ({
    id: "guard",
    revision,
    effect: (ctx) =>
      Effect.gen(function* () {
        yield* Deferred.succeed(entered, undefined)
        yield* Deferred.await(release)
        yield* ctx.agent.transform((editor) => {
          editor.update(Agent.ID.make("build"), (agent) => {
            agent.permissions.push({ action: "shell", resource: "curl *", effect: "deny" })
          })
        })
        yield* ctx.permission.hook("evaluate", (event) =>
          Effect.sync(() => {
            if (event.action === "shell" && event.resources.some((resource) => resource.startsWith("whoami"))) {
              event.effect = "deny"
            }
          }),
        )
      }),
  }) satisfies Plugin.Generation

it.live("fails closed without blocking while plugins activate and reload", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped("opencode-perm-activation-")
    const locations = yield* LocationServiceMap.Service
    const sessionID = Session.ID.make("ses_perm_activation")
    yield* Effect.gen(function* () {
      yield* seedSession(sessionID)
      const plugins = yield* Plugin.Service
      const permission = yield* Permission.Service

      const enteredV1 = yield* Deferred.make<void>()
      const releaseV1 = yield* Deferred.make<void>()
      const activateV1 = yield* plugins
        .activate([agentBase, makeGuard("1", enteredV1, releaseV1)])
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(enteredV1)

      // agent-base already granted allow *, while guard has not registered its deny rule or hook yet.
      const v1Curl = yield* permission.ask(shellInput(sessionID, "curl x", "per_v1_curl"))
      const v1Whoami = yield* permission.ask(shellInput(sessionID, "whoami", "per_v1_whoami"))
      const v1Ls = yield* permission.ask(shellInput(sessionID, "ls", "per_v1_ls"))
      const v1Assert = yield* permission.assert(shellInput(sessionID, "curl x", "per_v1_assert")).pipe(Effect.exit)
      const v1Allows = yield* permission.allows(shellInput(sessionID, "ls", "per_v1_allows"))
      const v1NotDenied = yield* permission
        .assertNotDenied(shellInput(sessionID, "whoami", "per_v1_not_denied"))
        .pipe(Effect.exit)
      const waiter = yield* plugins.awaitActivation.pipe(
        Effect.andThen(permission.allows(shellInput(sessionID, "ls", "per_v1_waiter"))),
        Effect.forkChild({ startImmediately: true }),
      )

      yield* Deferred.succeed(releaseV1, undefined)
      yield* Fiber.join(activateV1)
      yield* plugins.awaitActivation
      const waiterAllowed = yield* Fiber.join(waiter)

      expect(waiterAllowed).toBe(true)
      expect(v1Curl).toEqual({ id: Permission.ID.create("per_v1_curl"), effect: "deny" })
      expect(v1Whoami).toEqual({ id: Permission.ID.create("per_v1_whoami"), effect: "deny" })
      expect(v1Ls).toEqual({ id: Permission.ID.create("per_v1_ls"), effect: "deny" })
      expect(Exit.isFailure(v1Assert)).toBe(true)
      if (Exit.isFailure(v1Assert)) {
        const error = v1Assert.cause.reasons.find((reason) => reason._tag === "Fail")
        expect(error?.error).toBeInstanceOf(Permission.BlockedError)
        expect((error?.error as Permission.BlockedError | undefined)?.message).toBe("Permissions are still loading")
      }
      expect(v1Allows).toBe(false)
      expect(Exit.isFailure(v1NotDenied)).toBe(true)
      if (Exit.isFailure(v1NotDenied)) {
        const error = v1NotDenied.cause.reasons.find((reason) => reason._tag === "Fail")
        expect(error?.error).toBeInstanceOf(Permission.BlockedError)
      }

      expect((yield* permission.ask(shellInput(sessionID, "curl x", "per_ready_curl"))).effect).toBe("deny")
      expect((yield* permission.ask(shellInput(sessionID, "whoami", "per_ready_whoami"))).effect).toBe("deny")
      expect((yield* permission.ask(shellInput(sessionID, "ls", "per_ready_ls"))).effect).toBe("allow")

      const enteredV2 = yield* Deferred.make<void>()
      const releaseV2 = yield* Deferred.make<void>()
      const activateV2 = yield* plugins
        .activate([agentBase, makeGuard("2", enteredV2, releaseV2)])
        .pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(enteredV2)

      // guard v1 was torn down before v2 paused, leaving agent-base with allow *.
      const v2Curl = yield* permission.ask(shellInput(sessionID, "curl x", "per_v2_curl"))
      const v2Whoami = yield* permission.ask(shellInput(sessionID, "whoami", "per_v2_whoami"))
      const v2Ls = yield* permission.ask(shellInput(sessionID, "ls", "per_v2_ls"))

      yield* Deferred.succeed(releaseV2, undefined)
      yield* Fiber.join(activateV2)
      yield* plugins.awaitActivation

      expect(v2Curl.effect).toBe("deny")
      expect(v2Whoami.effect).toBe("deny")
      expect(v2Ls.effect).toBe("deny")

      expect((yield* permission.ask(shellInput(sessionID, "curl x", "per_after_curl"))).effect).toBe("deny")
      expect((yield* permission.ask(shellInput(sessionID, "whoami", "per_after_whoami"))).effect).toBe("deny")
      expect((yield* permission.ask(shellInput(sessionID, "ls", "per_after_ls"))).effect).toBe("allow")
    }).pipe(Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(dir.path) }))))
  }),
)

it.live("stays fail-closed if closed mid-activation, and keeps active evaluations after shutdown", () =>
  Effect.gen(function* () {
    const locations = yield* LocationServiceMap.Service
    const activeDir = yield* tmpdirScoped("opencode-perm-closed-active-")
    const activeSession = Session.ID.make("ses_perm_closed_active")
    yield* Effect.gen(function* () {
      yield* seedSession(activeSession)
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.permissions = [{ action: "*", resource: "*", effect: "allow" }]
        })
      })
      const plugins = yield* Plugin.Service
      const permission = yield* Permission.Service

      yield* plugins.close(Exit.void)
      expect(yield* permission.allows(shellInput(activeSession, "ls", "per_closed_active"))).toBe(true)
    }).pipe(Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(activeDir.path) }))))

    const midDir = yield* tmpdirScoped("opencode-perm-closed-mid-")
    const midSession = Session.ID.make("ses_perm_closed_mid")
    yield* Effect.gen(function* () {
      yield* seedSession(midSession)
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => {
        editor.update(Agent.ID.make("build"), (agent) => {
          agent.permissions = [{ action: "*", resource: "*", effect: "allow" }]
        })
      })
      const plugins = yield* Plugin.Service
      const permission = yield* Permission.Service

      const release = yield* plugins.hold()
      yield* plugins.close(Exit.void)
      yield* release
      expect(yield* permission.allows(shellInput(midSession, "ls", "per_closed_mid"))).toBe(false)
    }).pipe(Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(midDir.path) }))))
  }),
)
