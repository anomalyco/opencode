import { describe, expect } from "bun:test"
import os from "os"
import { posix } from "node:path"
import { Effect, Layer } from "effect"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { WorkspaceConnector } from "@opencode/core/environment/workspace-connector"
import { Workspace } from "@opencode/core/workspace"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import { Global } from "@opencode/util/global"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { InstructionBuiltIns } from "@opencode/core/instructions/builtins"
import { Instructions } from "@opencode/core/instructions/index"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionCwd } from "@opencode/core/session/cwd"
import { SessionCwdInstructions } from "@opencode/core/session/cwd-instructions"
import { InstructionState } from "@opencode/core/session/instruction-state"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionTable } from "@opencode/core/session/sql"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { location } from "./fixture/location"
import { testEffect } from "./lib/effect"
import { readInitial, readUpdate } from "./lib/instructions"

const directory = AbsolutePath.make("/project")
const temporary = os.tmpdir()
const bytes = (value: string) => new TextEncoder().encode(value)

const machine = (name: string) =>
  Environment.make(Environment.ID.make(name), Environment.makeMemoryDriver(), { path: posix })

/** A machine whose file reads fail while it is offline, to model a paired machine that drops. */
const flaky = (name: string) => {
  const memory = machine(name)
  const state = { offline: false }
  const environment: Environment.Interface = {
    ...memory,
    files: {
      ...memory.files,
      read: (path, range) =>
        state.offline
          ? Effect.fail(new Environment.Failed({ path, cause: new Error("offline") }))
          : memory.files.read(path, range),
    },
  }
  return { state, environment }
}

const at = (environment: Environment.Interface, absolute: string): SessionCwd.Resolved => ({
  absolute: AbsolutePath.make(absolute),
  environment,
})

const layer = (options?: {
  readonly claude?: boolean
  readonly project?: boolean
  readonly loc?: ReturnType<typeof location>
}) =>
  AppNodeBuilder.build(
    LayerNode.group([Database.node, Environment.node, InstructionBuiltIns.node, SessionCwdInstructions.node]),
    [
      Location.node.replace(
        Layer.succeed(Location.Service, Location.Service.of(options?.loc ?? location({ directory }))),
      ),
      Global.node.replace(Global.layerWith({ config: temporary, tmp: temporary })),
      // The machines here are in-memory environments that stay connected; an offline one fails its reads instead.
      Environments.node.replace(
        Layer.mock(Environments.Service, { availability: () => Effect.succeed({ _tag: "Ready" }) }),
      ),
      InstructionDiscovery.node.replace(
        Layer.mock(InstructionDiscovery.Service, {
          project: options?.project ?? true,
          global: true,
          claude: options?.claude ?? true,
        }),
      ),
    ],
  )

const it = testEffect(layer())
const withoutClaude = testEffect(layer({ claude: false }))
const withoutProject = testEffect(layer({ project: false }))
const nestedLocation = testEffect(
  layer({
    loc: location(
      { directory: AbsolutePath.make("/repo/packages/core") },
      { projectDirectory: AbsolutePath.make("/repo") },
    ),
  }),
)

/** What a step sees: the built-in environment block plus the working directory's instructions. */
const load = (cwd: SessionCwd.Resolved | undefined, sessionID?: SessionSchema.ID) =>
  Effect.gen(function* () {
    const builtins = yield* InstructionBuiltIns.Service
    const env = yield* Environment.Service
    const instructions = yield* SessionCwdInstructions.Service
    const environment = yield* builtins.load({ cwd: cwd && SessionCwd.describe(cwd, env.id) })
    return Instructions.combine([environment, yield* instructions.load(cwd, sessionID)])
  })

describe("SessionCwdInstructions", () => {
  it.effect("adds nothing when the session has no cwd", () =>
    Effect.gen(function* () {
      const builtins = yield* InstructionBuiltIns.Service
      const baseline = yield* readInitial(yield* builtins.load())
      const loaded = yield* readInitial(yield* load(undefined))

      expect(loaded).toEqual(baseline)
      expect(loaded.values["core/cwd-instructions"]).toBeUndefined()
      expect(loaded.text).toContain(`  Working directory: ${directory}`)
      expect(loaded.text).toContain(`  Workspace root folder: ${directory}`)
    }),
  )

  it.effect("adds nothing when the cwd is this Location's own directory", () =>
    Effect.gen(function* () {
      const local = Environment.make(Environment.localID, Environment.makeMemoryDriver(), {
        local: true,
        path: posix,
      })
      yield* local.files.mkdir(directory)
      yield* local.files.write(`${directory}/AGENTS.md`, bytes("Local rules"))

      const builtins = yield* InstructionBuiltIns.Service
      const baseline = yield* readInitial(yield* builtins.load())
      const loaded = yield* readInitial(yield* load(at(local, directory)))

      expect(loaded).toEqual(baseline)
    }),
  )

  it.effect("reports a machine cwd and loads its AGENTS.md", () =>
    Effect.gen(function* () {
      const gpu = machine("gpu")
      yield* gpu.files.mkdir("/work/app")
      yield* gpu.files.write("/work/app/AGENTS.md", bytes("Use pnpm."))

      const loaded = yield* readInitial(yield* load(at(gpu, "/work/app")))

      expect(loaded.values["core/environment"]).toBe(
        [
          "<env>",
          "  Working directory: gpu:/work/app",
          "  Machine: gpu",
          "  Commands and relative paths run on gpu, not on this server.",
          "</env>",
        ].join("\n"),
      )
      expect(loaded.text).toContain("Instructions from: gpu:/work/app/AGENTS.md\nUse pnpm.")
    }),
  )

  it.effect("prefers AGENTS.md over CLAUDE.md and falls back to CLAUDE.md alone", () =>
    Effect.gen(function* () {
      const gpu = machine("gpu")
      yield* gpu.files.mkdir("/work/app")
      yield* gpu.files.write("/work/app/AGENTS.md", bytes("Agents rules"))
      yield* gpu.files.write("/work/app/CLAUDE.md", bytes("Claude rules"))

      const both = yield* readInitial(yield* load(at(gpu, "/work/app")))
      expect(both.text).toContain("Instructions from: gpu:/work/app/AGENTS.md\nAgents rules")
      expect(both.text).not.toContain("Claude rules")

      yield* gpu.files.remove("/work/app/AGENTS.md")
      const claude = yield* readInitial(yield* load(at(gpu, "/work/app")))
      expect(claude.text).toContain("Instructions from: gpu:/work/app/CLAUDE.md\nClaude rules")
    }),
  )

  withoutClaude.effect("reads only AGENTS.md when CLAUDE.md is not configured", () => {
    const gpu = machine("gpu")
    return Effect.gen(function* () {
      yield* gpu.files.mkdir("/work/app")
      yield* gpu.files.write("/work/app/CLAUDE.md", bytes("Claude rules"))

      const loaded = yield* readInitial(yield* load(at(gpu, "/work/app")))
      expect(loaded.values["core/cwd-instructions"]).toBeUndefined()
      expect(loaded.text).not.toContain("Claude rules")
    })
  })

  it.effect("reports a local cwd that is a different directory than the Location's", () =>
    Effect.gen(function* () {
      const local = Environment.make(Environment.localID, Environment.makeMemoryDriver(), {
        local: true,
        path: posix,
      })
      yield* local.files.mkdir("/elsewhere")
      yield* local.files.write("/elsewhere/AGENTS.md", bytes("Elsewhere rules"))

      const loaded = yield* readInitial(yield* load(at(local, "/elsewhere")))

      expect(loaded.text).toContain("  Working directory: /elsewhere")
      expect(loaded.text).toContain(`  Platform: ${process.platform}`)
      expect(loaded.text).not.toContain("Workspace root folder")
      expect(loaded.text).toContain("Instructions from: /elsewhere/AGENTS.md\nElsewhere rules")
    }),
  )

  it.effect("updates the environment and instructions when the cwd moves", () =>
    Effect.gen(function* () {
      const gpu = machine("gpu")
      yield* gpu.files.mkdir("/work/app")
      yield* gpu.files.mkdir("/work/other")
      yield* gpu.files.write("/work/app/AGENTS.md", bytes("App rules"))
      yield* gpu.files.write("/work/other/AGENTS.md", bytes("Other rules"))

      const initialized = yield* readInitial(yield* load(at(gpu, "/work/app")))
      const updated = yield* readUpdate(yield* load(at(gpu, "/work/other")), initialized)

      expect(updated.changed).toBe(true)
      expect(updated.text).toContain("The environment you are running in is now:")
      expect(updated.text).toContain("  Working directory: gpu:/work/other")
      expect(updated.text).toContain("Instructions from: gpu:/work/other/AGENTS.md\nOther rules")
    }),
  )

  it.effect("removes the previous instructions when the cwd moves somewhere without one", () =>
    Effect.gen(function* () {
      const gpu = machine("gpu")
      yield* gpu.files.mkdir("/work/app")
      yield* gpu.files.mkdir("/work/other")
      yield* gpu.files.write("/work/app/AGENTS.md", bytes("App rules"))

      const initialized = yield* readInitial(yield* load(at(gpu, "/work/app")))
      const updated = yield* readUpdate(yield* load(at(gpu, "/work/other")), initialized)

      expect(updated.values["core/cwd-instructions"]).toBeUndefined()
      expect(updated.text).toContain("The previous working directory instructions no longer apply.")
    }),
  )

  it.effect("skips a missing file and an offline machine without failing the step", () =>
    Effect.gen(function* () {
      const gpu = machine("gpu")
      yield* gpu.files.mkdir("/work/app")
      const missing = yield* readInitial(yield* load(at(gpu, "/work/app")))
      expect(missing.values["core/cwd-instructions"]).toBeUndefined()

      const remote = flaky("far")
      remote.state.offline = true
      const offline = yield* readInitial(yield* load(at(remote.environment, "/work/app")))
      expect(offline.values["core/cwd-instructions"]).toBeUndefined()
      expect(offline.text).toContain("  Working directory: far:/work/app")
    }),
  )

  it.effect("keeps the same instructions through a transient machine failure after initial load", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const sessionID = SessionSchema.ID.make("ses_cwd_offline_keep")
      yield* db
        .insert(ProjectTable)
        .values({ id: Project.ID.global, worktree: directory, sandboxes: [] })
        .onConflictDoNothing()
        .run()
        .pipe(Effect.orDie)
      yield* db
        .insert(SessionTable)
        .values({ id: sessionID, project_id: Project.ID.global, directory, slug: "test", version: "test" })
        .run()
        .pipe(Effect.orDie)
      const gpu = flaky("gpu")
      yield* gpu.environment.files.mkdir("/work/app")
      yield* gpu.environment.files.write("/work/app/AGENTS.md", bytes("App rules"))

      const first = yield* load(at(gpu.environment, "/work/app"), sessionID)
      const initialized = yield* readInitial(first)
      expect(initialized.text).toContain("Instructions from: gpu:/work/app/AGENTS.md\nApp rules")
      // Persist the initialized state so subsequent transient failures preserve it via InstructionState.
      const observed = yield* InstructionState.observe(db, first, sessionID)
      yield* InstructionState.initialize(db, sessionID, {
        epochStart: 1,
        throughSeq: 1,
        initial: observed.current,
        current: observed.current,
      })

      gpu.state.offline = true
      const unchanged = yield* readUpdate(yield* load(at(gpu.environment, "/work/app"), sessionID), initialized)
      expect(unchanged).toEqual({ values: initialized.values, text: "", changed: false })
    }),
  )

  withoutProject.effect("skips cwd AGENTS.md when project discovery is disabled", () =>
    Effect.gen(function* () {
      const gpu = machine("gpu")
      yield* gpu.files.mkdir("/work/app")
      yield* gpu.files.write("/work/app/AGENTS.md", bytes("Should stay skipped"))

      const loaded = yield* readInitial(yield* load(at(gpu, "/work/app")))
      expect(loaded.values["core/cwd-instructions"]).toBeUndefined()
      expect(loaded.text).toContain("  Working directory: gpu:/work/app")
    }),
  )

  nestedLocation.effect("skips a local ancestor cwd already covered by project InstructionDiscovery", () =>
    Effect.gen(function* () {
      const local = Environment.make(Environment.localID, Environment.makeMemoryDriver(), {
        local: true,
        path: posix,
      })
      yield* local.files.mkdir("/repo")
      yield* local.files.write("/repo/AGENTS.md", bytes("Root rules"))

      const loaded = yield* readInitial(yield* load(at(local, "/repo")))
      expect(loaded.values["core/cwd-instructions"]).toBeUndefined()
      expect(loaded.text).toContain("  Working directory: /repo")
    }),
  )

  testEffect(Layer.empty).effect("degrades cleanly on a bare workerd location", () => {
    const bare = Environment.bare()
    const bareLayer = AppNodeBuilder.build(
      LayerNode.group([Database.node, Environment.node, InstructionBuiltIns.node, SessionCwdInstructions.node]),
      [
        Environment.node.replace(Layer.succeed(Environment.Service, bare)),
        Location.node.replace(
          Layer.succeed(Location.Service, Location.Service.of(location({ directory: AbsolutePath.make("/") }))),
        ),
        Global.node.replace(Global.layerWith({ config: temporary, tmp: temporary })),
        Environments.node.replace(
          Layer.mock(Environments.Service, { availability: () => Effect.succeed({ _tag: "Ready" }) }),
        ),
        InstructionDiscovery.node.replace(
          Layer.mock(InstructionDiscovery.Service, { project: true, global: true, claude: true }),
        ),
      ],
    )
    return Effect.gen(function* () {
      const loaded = yield* readInitial(yield* load(undefined))
      expect(loaded.values["core/cwd-instructions"]).toBeUndefined()
    }).pipe(Effect.provide(bareLayer))
  })

  testEffect(Layer.empty).effect(
    "boots a wrk_ workspace cold without waking it, then loads /workspace/AGENTS.md on the first step after connect",
    () => {
      const workspaceID = Workspace.ID.make("wrk_cold_then_warm")
      const calls: string[] = []
      const memory = Environment.makeMemoryDriver()
      const fakeDriver = WorkspaceDriver.make({
        create: ({ workspaceID: id }) => {
          calls.push("create")
          return Effect.succeed({ binding: { workspaceID: id } })
        },
        connect: () => {
          calls.push("connect")
          return Effect.succeed(memory)
        },
        suspendForIdle: () => Effect.void,
        destroy: () => Effect.void,
      })
      const wrkLayer = AppNodeBuilder.build(
        LayerNode.group([
          Database.node,
          Environment.node,
          Environments.node,
          InstructionBuiltIns.node,
          SessionCwdInstructions.node,
          Workspace.node,
        ]),
        [
          Location.node.replace(
            Layer.succeed(
              Location.Service,
              Location.Service.of(location({ directory: AbsolutePath.make("/workspace"), workspaceID })),
            ),
          ),
          Global.node.replace(Global.layerWith({ config: temporary, tmp: temporary })),
          InstructionDiscovery.node.replace(
            Layer.mock(InstructionDiscovery.Service, { project: true, global: true, claude: true }),
          ),
          WorkspaceConnector.node.replace(Workspace.connectorNode),
          WorkspaceDriver.node.replace(WorkspaceDriver.registryNode({ fake: fakeDriver })),
        ],
      )
      return Effect.gen(function* () {
        const workspaces = yield* Workspace.Service
        const environment = yield* Environment.Service
        yield* workspaces.create({ id: workspaceID, provider: "fake" })

        // Step 1: workspace is cold -> does not wake or provision, returns removed.
        const cold = yield* readInitial(yield* load(undefined))
        expect(cold.values["core/cwd-instructions"]).toBeUndefined()
        expect(calls).toEqual([])

        // First tool wakes the workspace and populates /workspace/AGENTS.md.
        yield* environment.files.mkdir("/workspace")
        yield* environment.files.write("/workspace/AGENTS.md", bytes("Workspace rules"))
        expect(calls).toEqual(["create", "connect"])

        // Step 2: workspace is now connected -> loads /workspace/AGENTS.md even with cwd unset.
        const warm = yield* readInitial(yield* load(undefined))
        expect(warm.text).toContain("Instructions from: /workspace/AGENTS.md\nWorkspace rules")
      }).pipe(Effect.provide(wrkLayer))
    },
  )

  testEffect(Layer.empty).effect(
    "recovers when a wrk_ workspace fails a read once, then preserves instructions across later transient failures",
    () => {
      const workspaceID = Workspace.ID.make("wrk_flaky_recover")
      const memory = Environment.workspace(workspaceID, Environment.makeMemoryDriver())
      const state = { failing: true }
      const workspaceEnv: Environment.Interface = {
        ...memory,
        files: {
          ...memory.files,
          read: (filepath, range) =>
            state.failing
              ? Effect.fail(new Environment.Failed({ path: filepath, cause: new Error("transient rpc") }))
              : memory.files.read(filepath, range),
        },
      }
      const wrkLayer = AppNodeBuilder.build(
        LayerNode.group([Database.node, Environment.node, InstructionBuiltIns.node, SessionCwdInstructions.node]),
        [
          Environment.node.replace(Layer.succeed(Environment.Service, workspaceEnv)),
          Location.node.replace(
            Layer.succeed(
              Location.Service,
              Location.Service.of(
                location(
                  { directory: AbsolutePath.make("/workspace/packages/app"), workspaceID },
                  { projectDirectory: AbsolutePath.make("/workspace") },
                ),
              ),
            ),
          ),
          Global.node.replace(Global.layerWith({ config: temporary, tmp: temporary })),
          Environments.node.replace(
            Layer.mock(Environments.Service, { availability: () => Effect.succeed({ _tag: "Ready" }) }),
          ),
          InstructionDiscovery.node.replace(
            Layer.mock(InstructionDiscovery.Service, { project: true, global: true, claude: true }),
          ),
        ],
      )
      return Effect.gen(function* () {
        const db = (yield* Database.Service).db
        const sessionID = SessionSchema.ID.make("ses_wrk_recover")
        yield* db
          .insert(ProjectTable)
          .values({ id: Project.ID.global, worktree: AbsolutePath.make("/workspace"), sandboxes: [] })
          .onConflictDoNothing()
          .run()
          .pipe(Effect.orDie)
        yield* db
          .insert(SessionTable)
          .values({
            id: sessionID,
            project_id: Project.ID.global,
            directory: AbsolutePath.make("/workspace/packages/app"),
            slug: "wrk",
            version: "test",
          })
          .run()
          .pipe(Effect.orDie)
        yield* memory.files.mkdir("/workspace/packages/app")
        yield* memory.files.write("/workspace/AGENTS.md", bytes("Recovered workspace rules"))

        // Step 1: transient RPC failure does not block initialization (returns removed).
        const failed = yield* readInitial(yield* load(undefined, sessionID))
        expect(failed.values["core/cwd-instructions"]).toBeUndefined()

        // Step 2: RPC recovers -> walks up from /workspace/packages/app to /workspace/AGENTS.md.
        state.failing = false
        const list = yield* load(undefined, sessionID)
        const recovered = yield* readInitial(list)
        expect(recovered.text).toContain("Instructions from: /workspace/AGENTS.md\nRecovered workspace rules")
        const observed = yield* InstructionState.observe(db, list, sessionID)
        yield* InstructionState.initialize(db, sessionID, {
          epochStart: 1,
          throughSeq: 1,
          initial: observed.current,
          current: observed.current,
        })

        // Step 3: transient failure after load preserves the previously loaded instructions.
        state.failing = true
        const preserved = yield* readUpdate(yield* load(undefined, sessionID), recovered)
        expect(preserved).toEqual({ values: recovered.values, text: "", changed: false })
      }).pipe(Effect.provide(wrkLayer))
    },
  )

  testEffect(Layer.empty).effect(
    "loads all ancestor AGENTS.md files up to project root on a wrk_ location when cwd is nested",
    () => {
      const workspaceID = Workspace.ID.make("wrk_multi_ancestor")
      const memory = Environment.workspace(workspaceID, Environment.makeMemoryDriver())
      const state = { failApp: false }
      const workspaceEnv: Environment.Interface = {
        ...memory,
        files: {
          ...memory.files,
          read: (filepath, range) =>
            state.failApp && filepath.startsWith("/workspace/packages/app/")
              ? Effect.fail(new Environment.Failed({ path: filepath, cause: new Error("transient") }))
              : memory.files.read(filepath, range),
        },
      }
      const wrkLayer = AppNodeBuilder.build(
        LayerNode.group([Database.node, Environment.node, InstructionBuiltIns.node, SessionCwdInstructions.node]),
        [
          Environment.node.replace(Layer.succeed(Environment.Service, workspaceEnv)),
          Location.node.replace(
            Layer.succeed(
              Location.Service,
              Location.Service.of(
                location(
                  { directory: AbsolutePath.make("/workspace/packages/app"), workspaceID },
                  { projectDirectory: AbsolutePath.make("/workspace") },
                ),
              ),
            ),
          ),
          Global.node.replace(Global.layerWith({ config: temporary, tmp: temporary })),
          Environments.node.replace(
            Layer.mock(Environments.Service, { availability: () => Effect.succeed({ _tag: "Ready" }) }),
          ),
          InstructionDiscovery.node.replace(
            Layer.mock(InstructionDiscovery.Service, { project: true, global: true, claude: true }),
          ),
        ],
      )
      return Effect.gen(function* () {
        yield* memory.files.mkdir("/workspace/packages/app")
        yield* memory.files.write("/workspace/AGENTS.md", bytes("workspace root rules"))
        yield* memory.files.write("/workspace/packages/app/AGENTS.md", bytes("workspace app rules"))

        // Both /workspace/packages/app/AGENTS.md and /workspace/AGENTS.md load in nearest-to-farthest order.
        const both = yield* readInitial(yield* load(at(workspaceEnv, "/workspace/packages/app")))
        expect(both.text).toContain(
          [
            "Instructions from: /workspace/packages/app/AGENTS.md\nworkspace app rules",
            "Instructions from: /workspace/AGENTS.md\nworkspace root rules",
          ].join("\n\n"),
        )

        // Same when cwd is unset (falls back to location.directory = /workspace/packages/app).
        const fallback = yield* readInitial(yield* load(undefined))
        expect(fallback.text).toContain(
          [
            "Instructions from: /workspace/packages/app/AGENTS.md\nworkspace app rules",
            "Instructions from: /workspace/AGENTS.md\nworkspace root rules",
          ].join("\n\n"),
        )

        // If one ancestor fails transiently on initial load, successfully read ancestors are preserved.
        state.failApp = true
        const partial = yield* readInitial(yield* load(at(workspaceEnv, "/workspace/packages/app")))
        expect(partial.text).toContain("Instructions from: /workspace/AGENTS.md\nworkspace root rules")
        expect(partial.text).not.toContain("workspace app rules")
      }).pipe(Effect.provide(wrkLayer))
    },
  )
})
