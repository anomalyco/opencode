import { describe, expect, test } from "bun:test"
import path from "path"
import { Effect, Fiber, Layer, Sink, Stream } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { Agent } from "@opencode/core/agent"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Database } from "@opencode/core/database/database"
import { Environments } from "@opencode/core/environments"
import { Environment, makeMemoryDriver } from "@opencode/core/environment/index"
import { WorkspaceConnector } from "@opencode/core/environment/workspace-connector"
import { EnvironmentPath } from "@opencode/core/environment/path"
import { FileAccess } from "@opencode/core/file-access"
import { Flag } from "@opencode/core/flag"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Location } from "@opencode/core/location"
import { Machines } from "@opencode/core/machine/machines"
import { Permission } from "@opencode/core/permission"
import { PermissionPolicy } from "@opencode/core/permission/policy"
import { PermissionSaved } from "@opencode/core/permission/saved"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Project } from "@opencode/core/project"
import { ToolSearch } from "@opencode/core/tool/search"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionCwd } from "@opencode/core/session/cwd"
import { SessionCwdInstructions } from "@opencode/core/session/cwd-instructions"
import { InstructionState } from "@opencode/core/session/instruction-state"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionTable } from "@opencode/core/session/sql"
import { Shell } from "@opencode/core/shell"
import { ShellPermissions } from "@opencode/core/shell/permissions"
import { toSessionError } from "@opencode/core/session/to-session-error"
import { Workspace } from "@opencode/core/workspace"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import { SessionMessage } from "@opencode/schema/session-message"
import { Tool } from "@opencode/schema/tool"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { location } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { eventually } from "./lib/eventually"
import { readInitial } from "./lib/instructions"

const bytes = (value: string) => new TextEncoder().encode(value)
const text = (value: Uint8Array) => new TextDecoder().decode(value)

describe("EnvironmentPath", () => {
  const cases: ReadonlyArray<readonly [string, { environment: string; path: string } | undefined]> = [
    ["local:/tmp/out.txt", { environment: "local", path: "/tmp/out.txt" }],
    ["local:~/notes.md", { environment: "local", path: "~/notes.md" }],
    ["wrk_01JXYZ:/workspace/app.ts", { environment: "wrk_01JXYZ", path: "/workspace/app.ts" }],
    ["wrk_:/x", undefined],
    ["local:relative", undefined],
  ]

  for (const [input, expected] of cases) {
    test(`parse ${JSON.stringify(input)}`, () => {
      const parsed = EnvironmentPath.parse(input)
      expect(parsed && { environment: `${parsed.environment}`, path: parsed.path }).toEqual(expected)
    })
  }

  test("local() escapes environment-shaped paths", () => {
    expect(EnvironmentPath.local("local:/tmp")).toBe("./local:/tmp")
    expect(EnvironmentPath.local("wrk_1:/app")).toBe("./wrk_1:/app")
    expect(EnvironmentPath.local("gpu:/work")).toBe("./gpu:/work")
    expect(EnvironmentPath.local("src/index.ts")).toBe("src/index.ts")
  })
})

const makeSandboxDriver = (
  calls: string[],
  target: Environment.Driver = makeMemoryDriver(),
  options?: Environment.Driver["options"],
) =>
  WorkspaceDriver.make({
    ...(options !== undefined ? { options } : {}),
    create: ({ workspaceID }) => {
      calls.push("create")
      return Effect.succeed({ binding: { workspaceID } })
    },
    connect: () => {
      calls.push("connect")
      return Effect.succeed(target)
    },
    suspendForIdle: () => Effect.void,
    destroy: () => Effect.void,
  })

const buildLayer = (options: {
  readonly directory: AbsolutePath
  readonly dataDirectory?: string
  readonly workspaceID?: Workspace.ID
  readonly driver: WorkspaceDriver.Interface
  readonly drivers?: Readonly<Record<string, WorkspaceDriver.Interface>>
  readonly machinesFlag?: boolean
  readonly denyExternal?: boolean
  readonly environment?: Environment.Interface
  readonly keepWarm?: number
}) =>
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Environment.node,
      Environments.node,
      FileAccess.node,
      Machines.node,
      Permission.node,
      PermissionSaved.node,
      SessionCwdInstructions.node,
      Shell.node,
      Workspace.node,
    ]),
    [
      ...(options.environment
        ? [Environment.node.replace(Layer.succeed(Environment.Service, options.environment))]
        : []),
      ...(options.keepWarm !== undefined
        ? [Workspace.node.replace(Workspace.configured({ keepWarm: options.keepWarm, pollInterval: null }))]
        : []),
      Location.node.replace(
        Layer.succeed(
          Location.Service,
          Location.Service.of(location({ directory: options.directory, workspaceID: options.workspaceID })),
        ),
      ),
      Global.node.replace(
        Global.layerWith({
          config: options.dataDirectory ?? options.directory,
          data: options.dataDirectory ?? options.directory,
          tmp: options.dataDirectory ?? options.directory,
        }),
      ),
      PersistentPty.node.replace(disabledPersistentPtyLayer),
      Flag.node.replace(Flag.testLayer([], { overrides: options.machinesFlag === false ? "-devices" : "devices" })),
      InstructionDiscovery.node.replace(
        Layer.mock(InstructionDiscovery.Service, { project: true, global: true, claude: true }),
      ),
      ...(options.denyExternal
        ? [
            Permission.node.replace(
              Layer.mock(Permission.Service, {
                allows: () => Effect.succeed(false),
                assert: (input) =>
                  Effect.fail(
                    new Permission.BlockedError({
                      permission: input.action,
                      resources: [...input.resources],
                      rules: [],
                    }),
                  ),
              }),
            ),
          ]
        : []),
      WorkspaceConnector.node.replace(Workspace.connectorNode),
      WorkspaceDriver.node.replace(WorkspaceDriver.registryNode({ fake: options.driver, ...options.drivers })),
    ],
  )

const it = testEffect(Layer.empty)

const invocation = (sessionID: SessionSchema.ID, tag: string) => ({
  sessionID,
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make(`msg_${tag}`),
  id: Tool.CallID.make(`call_${tag}`),
})

const seedSession = (directory: string, id: SessionSchema.ID, permission: Permission.Ruleset) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make(directory), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* db
      .insert(SessionTable)
      .values({ id, project_id: Project.ID.global, directory, slug: id, version: "test", permission })
      .run()
      .pipe(Effect.orDie)
  })

describe("Environments", () => {
  it.live("resolves local to the server host and fails loudly for removed machines", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const layer = buildLayer({ directory: AbsolutePath.make(tmp.path), driver: makeSandboxDriver([]) })

      yield* Effect.gen(function* () {
        const environments = yield* Environments.Service
        const local = yield* environments.get(Environment.localID)
        expect(local.id).toBe(Environment.localID)
        expect(local.local).toBe(true)

        const removedID = Environment.ID.make("ghost")
        const removed = yield* environments.get(removedID)
        const removedRead = yield* removed.files.read("/x").pipe(Effect.flip)
        expect(removedRead).toBeInstanceOf(Environment.Failed)
        expect(removedRead.cause).toBeInstanceOf(Machines.NotFound)
        expect(yield* environments.lookup(removedID).pipe(Effect.flip)).toBeInstanceOf(Machines.NotFound)
        expect(toSessionError(new Tool.Error({ message: "Read failed", error: removedRead }))).toMatchObject({
          type: "tool.execution",
          message: 'No machine named "ghost".',
        })
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("fails lookup immediately for missing workspaces without provisioning", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const layer = buildLayer({ directory: AbsolutePath.make(tmp.path), driver: makeSandboxDriver(calls) })

      yield* Effect.gen(function* () {
        const environments = yield* Environments.Service
        const missingErr = yield* environments.lookup(Environment.ID.make("wrk_missing")).pipe(Effect.flip)
        expect(missingErr).toBeInstanceOf(Workspace.NotFound)
        expect(
          toSessionError(
            new Tool.Error({
              message: "Read failed",
              error: new Environment.Failed({ path: "/workspace", cause: missingErr }),
            }),
          ),
        ).toMatchObject({
          type: "tool.execution",
          message: 'No workspace named "wrk_missing".',
        })
        expect(calls).toEqual([])
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("keeps a lazy workspace cold until first file operation and never widens cold approval rules", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const layer = buildLayer({ directory: AbsolutePath.make(tmp.path), driver: makeSandboxDriver(calls) })

      yield* Effect.gen(function* () {
        const environments = yield* Environments.Service
        const workspaces = yield* Workspace.Service
        const access = yield* FileAccess.Service

        const wrkID = yield* workspaces.create({ provider: "fake" })
        const wrkEnvID = Environment.ID.make(wrkID)
        expect(yield* environments.availability(wrkEnvID)).toEqual({ _tag: "Cold" })
        const sandbox = yield* environments.get(wrkEnvID)
        expect(calls).toEqual([])

        // Unknown-kind cold resolution narrows to the exact path and omits save so "always" never persists a dead rule.
        const coldUnknown = yield* access.resolve({ path: `${wrkID}:/workspace` })
        expect(coldUnknown.externalDirectory).toEqual({
          action: "external_directory",
          directory: AbsolutePath.make("/workspace"),
          resource: `${wrkID}:/workspace`,
        })
        expect(FileAccess.externalDirectoryRequest([coldUnknown])?.save).toBeUndefined()
        expect(calls).toEqual([])

        // Explicit file kind uses the file's directory glob without waking the sandbox.
        const target = yield* access.resolve({ path: `${wrkID}:/workspace/hello.txt`, kind: "file" })
        expect(target.environment.id).toBe(wrkEnvID)
        expect(target.resource).toBe(`${wrkID}:/workspace/hello.txt`)
        expect(target.externalDirectory).toMatchObject({
          action: "external_directory",
          resource: `${wrkID}:/workspace/*`,
        })
        expect(calls).toEqual([])

        // First file write wakes and provisions the sandbox.
        yield* target.environment.files.mkdir("/workspace")
        yield* target.environment.files.write("/workspace/hello.txt", bytes("from sandbox"))
        expect(calls).toEqual(["create", "connect"])
        expect(yield* environments.availability(wrkEnvID)).toEqual({ _tag: "Ready" })
        expect(text((yield* sandbox.files.read("/workspace/hello.txt")).bytes)).toBe("from sandbox")

        // Once warm, unknown-kind resolution detects directories cleanly.
        const warmDir = yield* access.resolve({ path: `${wrkID}:/workspace` })
        expect(warmDir.externalDirectory).toMatchObject({
          action: "external_directory",
          resource: `${wrkID}:/workspace/*`,
        })
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("routes explicit local:/ paths back to the host from a foreign cwd and refuses non-rooted prefixes", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const layer = buildLayer({ directory: AbsolutePath.make(tmp.path), driver: makeSandboxDriver([]) })

      yield* Effect.gen(function* () {
        const environments = yield* Environments.Service
        const workspaces = yield* Workspace.Service
        const access = yield* FileAccess.Service
        const wrkID = yield* workspaces.create({ provider: "fake" })
        const sandbox = yield* environments.get(Environment.ID.make(wrkID))

        const localTarget = yield* access.resolve({ path: `local:${tmp.path}/spill.txt`, kind: "file" }).pipe(
          Effect.provideService(Environment.CurrentWorkingDirectory, {
            absolute: AbsolutePath.make("/workspace"),
            environment: sandbox,
          }),
        )
        expect(localTarget.environment.id).toBe(Environment.localID)
        expect(`${localTarget.absolute}`).toBe(path.join(tmp.path, "spill.txt"))

        for (const bad of [`${wrkID}:~/notes`, `${wrkID}:relative`, "local:relative"]) {
          const err = yield* access.locate(bad).pipe(Effect.flip)
          expect(err.cause).toBeInstanceOf(EnvironmentPath.NotAbsolute)
        }
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("does not wake a cold sandbox Location when resolving or denying external paths", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const wrkID = Workspace.ID.make("wrk_cold_location")
      const layer = buildLayer({
        directory: AbsolutePath.make("/workspace/app"),
        dataDirectory: tmp.path,
        workspaceID: wrkID,
        driver: makeSandboxDriver(calls),
        denyExternal: true,
      })

      yield* Effect.gen(function* () {
        const workspaces = yield* Workspace.Service
        const access = yield* FileAccess.Service
        yield* workspaces.create({ id: wrkID, provider: "fake" })

        const resolved = yield* access.resolve({ path: "/outside/target" })
        expect(resolved.externalDirectory).toEqual({
          action: "external_directory",
          directory: AbsolutePath.make("/outside/target"),
          resource: "/outside/target",
        })
        const denied = yield* access
          .authorizeRead("../secret.txt", invocation(SessionSchema.ID.make("ses_cold_loc_deny"), "cold_loc"))
          .pipe(Effect.flip)
        expect(denied._tag).toBe("Permission.BlockedError")
        expect(calls).toEqual([])
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("does not provision a cold sandbox when authorizeRead is denied", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const layer = buildLayer({
        directory: AbsolutePath.make(tmp.path),
        driver: makeSandboxDriver(calls),
        denyExternal: true,
      })

      yield* Effect.gen(function* () {
        const workspaces = yield* Workspace.Service
        const access = yield* FileAccess.Service
        const wrkID = yield* workspaces.create({ provider: "fake" })

        const denied = yield* access
          .authorizeRead(`${wrkID}:/workspace/secret.txt`, {
            sessionID: SessionSchema.ID.make("ses_deny"),
            agent: Agent.ID.make("build"),
            messageID: SessionMessage.ID.make("msg_1"),
            id: Tool.CallID.make("call_1"),
          })
          .pipe(Effect.flip)
        expect(denied._tag).toBe("Permission.BlockedError")
        expect(calls).toEqual([])
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("enforces warm scoped external_directory rules and single-prompt cold approvals", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const driver = makeMemoryDriver()
      const files = Environment.makeFiles(driver)
      yield* files.mkdir("/outside/secrets")
      yield* files.mkdir("/outside/gated")
      yield* files.mkdir("/outside/prompted")
      yield* files.write("/outside/prompted/ok.txt", bytes("ok"))

      const calls: string[] = []
      const layer = buildLayer({ directory: AbsolutePath.make(tmp.path), driver: makeSandboxDriver(calls, driver) })
      yield* Effect.gen(function* () {
        const workspaces = yield* Workspace.Service
        const access = yield* FileAccess.Service
        const permission = yield* Permission.Service
        const saved = yield* PermissionSaved.Service
        const [denyWrk, askWrk, promptWrk] = yield* Effect.all(
          Array.from({ length: 3 }, () => workspaces.create({ provider: "fake" })),
        )

        // Pre-allowed cold paths still enforce warm scoped deny and ask rules once stat resolves the directory glob.
        const scoped = SessionSchema.ID.make("ses_cold_scoped")
        yield* seedSession(tmp.path, scoped, [
          { action: "*", resource: "*", effect: "allow" },
          { action: "external_directory", resource: `${denyWrk}:/outside/secrets/*`, effect: "deny" },
          { action: "external_directory", resource: `${askWrk}:/outside/gated/*`, effect: "ask" },
        ])
        expect(
          yield* access.authorizeRead(`${denyWrk}:/outside/secrets`, invocation(scoped, "deny")).pipe(Effect.flip),
        ).toMatchObject({ _tag: "Permission.BlockedError", resources: [`${denyWrk}:/outside/secrets/*`] })
        expect(
          yield* access
            .authorizeRead(`${askWrk}:/outside/gated`, invocation(scoped, "ask"))
            .pipe(Effect.provideService(Permission.Unattended, []), Effect.flip),
        ).toMatchObject({ _tag: "Permission.BlockedError", resources: [`${askWrk}:/outside/gated/*`] })

        // Cold prompt omits save (no dead exact-path rule), prompts before waking, and does not re-prompt once woken.
        const prompted = SessionSchema.ID.make("ses_cold_prompt")
        yield* seedSession(tmp.path, prompted, [
          { action: "*", resource: "*", effect: "allow" },
          { action: "external_directory", resource: "*", effect: "ask" },
        ])
        const beforeCalls = calls.length
        const okFiber = yield* access
          .authorizeRead(`${promptWrk}:/outside/prompted/ok.txt`, invocation(prompted, "prompt_ok"))
          .pipe(Effect.forkScoped)
        const [coldReq] = yield* eventually(permission.list(), (list) => list.length === 1)
        expect(calls.length).toBe(beforeCalls)
        expect([coldReq.resources, coldReq.save]).toEqual([[`${promptWrk}:/outside/prompted/ok.txt`], undefined])
        yield* permission.reply({ requestID: coldReq.id, reply: "always" })
        expect((yield* Fiber.join(okFiber)).resource).toBe(`${promptWrk}:/outside/prompted/ok.txt`)
        expect(yield* saved.list({ projectID: Project.ID.global })).toEqual([])
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("confines a sandboxed workspace Location so local:/ cannot escape to the host", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const wrkID = Workspace.ID.make("wrk_confined")
      const layer = buildLayer({
        directory: AbsolutePath.make("/workspace"),
        dataDirectory: tmp.path,
        workspaceID: wrkID,
        driver: makeSandboxDriver(calls),
      })

      yield* Effect.gen(function* () {
        const access = yield* FileAccess.Service
        for (const attempt of ["local:/etc/passwd", "local:~/secret", `${wrkID}:~/secret`]) {
          const target = yield* access.resolve({ path: attempt, kind: "file" })
          // Stays inside the sandbox environment instead of jumping to the server host.
          expect(target.environment.id).toBe(Environment.ID.make(wrkID))
        }
        const machineShaped = yield* access.resolve({ path: "gpu:/secret", kind: "file" })
        expect(machineShaped.environment.id).toBe(Environment.ID.make(wrkID))
        expect(machineShaped.resource).toBe("./gpu:/secret")
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("treats local:/ and wrk_...:/ as plain paths when the machines flag is off", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const layer = buildLayer({
        directory: AbsolutePath.make(tmp.path),
        driver: makeSandboxDriver(calls),
        machinesFlag: false,
      })

      yield* Effect.gen(function* () {
        const access = yield* FileAccess.Service
        const localPrefixed = yield* access.resolve({ path: "local:/x", kind: "file" })
        expect(localPrefixed.environment.id).toBe(Environment.localID)
        expect(`${localPrefixed.absolute}`).toBe(path.join(tmp.path, "local:/x"))
        // Reserved prefixes stay escaped so a saved rule from when `machines` was off never collides when it turns on.
        expect(localPrefixed.resource).toBe("./local:/x")

        const wrkPrefixed = yield* access.resolve({ path: "wrk_other:/x", kind: "file" })
        expect(wrkPrefixed.environment.id).toBe(Environment.localID)
        expect(`${wrkPrefixed.absolute}`).toBe(path.join(tmp.path, "wrk_other:/x"))
        expect(wrkPrefixed.resource).toBe("./wrk_other:/x")
        expect(calls).toEqual([])
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("skips AGENTS.md probe on a cold lazy sandbox and loads it once connected", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const layer = buildLayer({ directory: AbsolutePath.make(tmp.path), driver: makeSandboxDriver(calls) })

      yield* Effect.gen(function* () {
        const db = (yield* Database.Service).db
        const environments = yield* Environments.Service
        const workspaces = yield* Workspace.Service
        const cwdInstructions = yield* SessionCwdInstructions.Service

        const dir = AbsolutePath.make(tmp.path)
        const sessionID = SessionSchema.ID.make("ses_lazy_sandbox_inst")
        yield* db
          .insert(ProjectTable)
          .values({ id: Project.ID.global, worktree: dir, sandboxes: [] })
          .onConflictDoNothing()
          .run()
          .pipe(Effect.orDie)
        yield* db
          .insert(SessionTable)
          .values({ id: sessionID, project_id: Project.ID.global, directory: dir, slug: "lazy", version: "test" })
          .run()
          .pipe(Effect.orDie)

        const wrkID = yield* workspaces.create({ provider: "fake" })
        const wrkEnvID = Environment.ID.make(wrkID)
        const sandbox = yield* environments.get(wrkEnvID)
        const cwd: SessionCwd.Resolved = { absolute: AbsolutePath.make("/workspace"), environment: sandbox }

        // Step 1: sandbox is cold -> instruction read returns removed without waking or provisioning.
        const coldList = yield* cwdInstructions.load(cwd, sessionID)
        const coldObs = yield* InstructionState.observe(db, coldList, sessionID)
        expect(coldObs.current["core/cwd-instructions"]).toBeUndefined()
        expect(calls).toEqual([])

        // First tool wakes the sandbox and writes AGENTS.md.
        yield* sandbox.files.mkdir("/workspace")
        yield* sandbox.files.write("/workspace/AGENTS.md", bytes("Sandbox rules"))
        expect(calls).toEqual(["create", "connect"])

        // Step 2: sandbox is now ready -> AGENTS.md loads automatically.
        const warmList = yield* cwdInstructions.load(cwd, sessionID)
        const warmObs = yield* InstructionState.observe(db, warmList, sessionID)
        expect(warmObs.current["core/cwd-instructions"]).toBeDefined()
        const rendered = yield* readInitial(warmList)
        expect(rendered.text).toContain(`Instructions from: ${wrkID}:/workspace/AGENTS.md\nSandbox rules`)
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live(
    "runs workspace shells with sh or provider options.shell in one connect even at keepWarm 0 and never wakes when denied",
    () =>
      Effect.gen(function* () {
        const makeRecordingSpawner = (spawned: ChildProcess.Command[]) =>
          ChildProcessSpawner.make((command) =>
            Effect.sync(() => {
              spawned.push(command)
              return makeHandle({
                pid: ProcessId(1),
                exitCode: Effect.succeed(ExitCode(0)),
                exitStatus: Effect.succeed({ _tag: "Exited", code: ExitCode(0) }),
                isRunning: Effect.succeed(false),
                kill: () => Effect.void,
                stdin: Sink.drain,
                stdout: Stream.empty,
                stderr: Stream.empty,
                all: Stream.empty,
                getInputFd: () => Sink.drain,
                getOutputFd: () => Stream.empty,
                unref: Effect.succeed(Effect.void),
              })
            }),
          )

        const tmp = yield* tmpdirScoped()
        const defaultCalls: string[] = []
        const customCalls: string[] = []
        const defaultSpawns: ChildProcess.Command[] = []
        const customSpawns: ChildProcess.Command[] = []
        const layer = buildLayer({
          directory: AbsolutePath.make(tmp.path),
          driver: makeSandboxDriver(defaultCalls, {
            ...makeMemoryDriver(),
            spawner: makeRecordingSpawner(defaultSpawns),
          }),
          drivers: {
            custom: makeSandboxDriver(
              customCalls,
              { ...makeMemoryDriver(), spawner: makeRecordingSpawner(customSpawns) },
              { shell: "/bin/dash" },
            ),
          },
          keepWarm: 0,
        })
        yield* Effect.gen(function* () {
          const environments = yield* Environments.Service
          const workspaces = yield* Workspace.Service
          const shell = yield* Shell.Service

          const defaultID = yield* workspaces.create({ provider: "fake" })
          const defaultSandbox = yield* environments.get(Environment.ID.make(defaultID))
          expect(defaultSandbox.shell).toBe("sh")

          // A denied command before spawn never wakes or provisions the cold workspace.
          const denied = yield* shell
            .create(
              { command: "echo blocked", cwd: "/workspace", environment: defaultSandbox, shell: "/bin/zsh" },
              (invocation) => {
                expect(invocation.shell).toBe("sh")
                return Effect.fail(new Error("permission denied"))
              },
            )
            .pipe(Effect.flip)
          expect(denied.message).toBe("permission denied")
          expect(defaultCalls).toEqual([])

          // An allowed command connects once (no extra connect to read shell) and uses "sh", not "/bin/zsh".
          const started = yield* shell.create({
            command: "echo hi",
            cwd: "/workspace",
            environment: defaultSandbox,
            shell: "/bin/zsh",
          })
          yield* shell.wait(started.id)
          expect(started.shell).toBe("sh")
          expect(defaultSpawns).toHaveLength(1)
          expect(ChildProcess.isStandardCommand(defaultSpawns[0]) && defaultSpawns[0].command).toBe("sh")
          expect(defaultCalls).toEqual(["create", "connect"])

          // Provider static options.shell overrides the default "sh" with only 1 connect at keepWarm: 0.
          const customID = yield* workspaces.create({ provider: "custom" })
          const customSandbox = yield* environments.get(Environment.ID.make(customID))
          expect(customSandbox.shell).toBe("/bin/dash")
          const customStarted = yield* shell.create({
            command: "echo custom",
            cwd: "/workspace",
            environment: customSandbox,
            shell: "/bin/zsh",
          })
          yield* shell.wait(customStarted.id)
          expect(customStarted.shell).toBe("/bin/dash")
          expect(customSpawns).toHaveLength(1)
          // The file-writing wrapper is always sh; the provider shell runs the command inside it.
          expect(ChildProcess.isStandardCommand(customSpawns[0]) && customSpawns[0].command).toBe("sh")
          expect(ChildProcess.isStandardCommand(customSpawns[0]) && customSpawns[0].args).toContain("/bin/dash")
          expect(customCalls).toEqual(["create", "connect"])
        }).pipe(Effect.provide(layer))
      }),
  )

  it.live(
    "resolves workspace home from cached connections (even after keepWarm 0 drop) or static provider options without waking cold sandboxes",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const calls: string[] = []
        const staticCalls: string[] = []
        const target: Environment.Driver = {
          ...makeMemoryDriver(),
          options: { home: Effect.succeed("/home/worker") },
        }
        const layer = buildLayer({
          directory: AbsolutePath.make(tmp.path),
          driver: makeSandboxDriver(calls, target),
          drivers: {
            staticHome: makeSandboxDriver(staticCalls, makeMemoryDriver(), { home: Effect.succeed("/home/static") }),
          },
          keepWarm: 0,
        })

        yield* Effect.gen(function* () {
          const environments = yield* Environments.Service
          const workspaces = yield* Workspace.Service
          const access = yield* FileAccess.Service

          const wrkID = yield* workspaces.create({ provider: "fake" })
          const wrkEnvID = Environment.ID.make(wrkID)
          const sandbox = yield* environments.get(wrkEnvID)

          // While cold without static home, resolving `~` fails with NotAbsolute and never wakes the sandbox.
          const coldErr = yield* access.locate(`${wrkID}:~/sub/file.ts`).pipe(Effect.flip)
          expect(coldErr.cause).toBeInstanceOf(EnvironmentPath.NotAbsolute)
          expect(calls).toEqual([])

          // Once a real operation opens and drops at keepWarm: 0, cached home still resolves `~` with no extra connect.
          yield* sandbox.files.mkdir("/workspace")
          expect(calls).toEqual(["create", "connect"])
          expect(yield* environments.availability(wrkEnvID)).toEqual({ _tag: "Cold" })
          expect(yield* access.locate(`${wrkID}:~/sub/file.ts`)).toEqual({
            absolute: AbsolutePath.make("/home/worker/sub/file.ts"),
            environment: { id: wrkEnvID },
          })
          expect(calls).toEqual(["create", "connect"])

          // Static provider options.home resolves even while cold, with zero wakes.
          const staticID = yield* workspaces.create({ provider: "staticHome" })
          expect(yield* access.locate(`${staticID}:~/notes.md`)).toEqual({
            absolute: AbsolutePath.make("/home/static/notes.md"),
            environment: { id: Environment.ID.make(staticID) },
          })
          expect(staticCalls).toEqual([])
        }).pipe(Effect.provide(layer))
      }),
  )

  it.live("disables workspace search when provider sets static options.rg to undefined", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const layer = buildLayer({
        directory: AbsolutePath.make(tmp.path),
        driver: makeSandboxDriver(calls, makeMemoryDriver(), { rg: undefined }),
      })

      yield* Effect.gen(function* () {
        const environments = yield* Environments.Service
        const workspaces = yield* Workspace.Service

        const wrkID = yield* workspaces.create({ provider: "fake" })
        const sandbox = yield* environments.get(Environment.ID.make(wrkID))

        expect(sandbox.rg).toBeUndefined()
        const unavailable = yield* ToolSearch.available(sandbox).pipe(Effect.flip)
        expect(unavailable.message).toBe(`Search is not available on ${wrkID} yet.`)
        expect(calls).toEqual([])
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("allows cross-environment workspace addressing from a non-local workerd server Location", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const calls: string[] = []
      const layer = buildLayer({
        directory: AbsolutePath.make("/"),
        dataDirectory: tmp.path,
        driver: makeSandboxDriver(calls),
        environment: Environment.bare(),
      })

      yield* Effect.gen(function* () {
        const workspaces = yield* Workspace.Service
        const access = yield* FileAccess.Service
        const wrkID = yield* workspaces.create({ provider: "fake" })

        const target = yield* access.resolve({ path: `${wrkID}:/workspace/hello.txt`, kind: "file" })
        expect(target.environment.id).toBe(Environment.ID.make(wrkID))
        expect(target.resource).toBe(`${wrkID}:/workspace/hello.txt`)
        expect(calls).toEqual([])
      }).pipe(Effect.provide(layer))
    }),
  )

  it.live("resolves ~/foo in a sandbox Location against sandbox home and never leaks host Global.Path.home", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const wrkID = Workspace.ID.make("wrk_sandbox_home")
      const withHome = Environment.workspace(wrkID, {
        ...makeMemoryDriver(),
        options: { home: Effect.succeed("/home/sandbox") },
      })
      const withHomeLayer = buildLayer({
        directory: AbsolutePath.make("/workspace"),
        dataDirectory: tmp.path,
        workspaceID: wrkID,
        driver: makeSandboxDriver([]),
        environment: withHome,
      })

      yield* Effect.gen(function* () {
        const access = yield* FileAccess.Service
        const file = yield* access.resolve({ path: "~/notes.md", kind: "file" })
        expect(`${file.absolute}`).toBe("/home/sandbox/notes.md")
        expect(file.resource).toBe("/home/sandbox/notes.md")
        expect(file.externalDirectory).toMatchObject({
          directory: "/home/sandbox",
          resource: "/home/sandbox/*",
        })

        const cwd = yield* access.resolve({ path: ".", kind: "directory" })
        const requests = yield* ShellPermissions.requests(access, {
          command: "cd ~/sub",
          program: "sh",
          target: cwd,
          policy: Effect.succeed(PermissionPolicy.empty),
        })
        expect(requests).toMatchObject([{ action: "external_directory", resources: ["/home/sandbox/sub/*"] }])

        // Unexpanded ~other must never read host /etc/passwd or silently resolve under /workspace.
        const otherErr = yield* ShellPermissions.requests(access, {
          command: "cd ~other/sub",
          program: "sh",
          target: cwd,
          policy: Effect.succeed(PermissionPolicy.empty),
        }).pipe(Effect.flip)
        expect(otherErr).toBeInstanceOf(Environment.Failed)
        expect((otherErr as Environment.Failed).cause).toBeInstanceOf(EnvironmentPath.NotAbsolute)
      }).pipe(Effect.provide(withHomeLayer))

      const withoutHomeLayer = buildLayer({
        directory: AbsolutePath.make("/workspace"),
        dataDirectory: tmp.path,
        workspaceID: Workspace.ID.make("wrk_sandbox_no_home"),
        driver: makeSandboxDriver([]),
        environment: Environment.workspace(Workspace.ID.make("wrk_sandbox_no_home"), makeMemoryDriver()),
      })

      yield* Effect.gen(function* () {
        const access = yield* FileAccess.Service
        for (const tilde of ["~", "~/notes.md"]) {
          const err = yield* access.resolve({ path: tilde, kind: "file" }).pipe(Effect.flip)
          expect(err.cause).toBeInstanceOf(EnvironmentPath.NotAbsolute)
        }
        const cwd = yield* access.resolve({ path: ".", kind: "directory" })
        const shellErr = yield* ShellPermissions.requests(access, {
          command: "cd ~/sub",
          program: "sh",
          target: cwd,
          policy: Effect.succeed(PermissionPolicy.empty),
        }).pipe(Effect.flip)
        expect(shellErr).toBeInstanceOf(Environment.Failed)
        expect((shellErr as Environment.Failed).cause).toBeInstanceOf(EnvironmentPath.NotAbsolute)
      }).pipe(Effect.provide(withoutHomeLayer))
    }),
  )

  it.live("keeps unprefixed internal and external paths case-sensitive in a Linux sandbox Location", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const linuxID = Workspace.ID.make("wrk_linux_case")
      const linuxDriver = makeMemoryDriver()
      const linuxEnv = Environment.workspace(linuxID, linuxDriver)
      yield* linuxEnv.files.mkdir("/outside/public")
      yield* linuxEnv.files.mkdir("/outside/PUBLIC")

      yield* Effect.gen(function* () {
        const workspaces = yield* Workspace.Service
        const access = yield* FileAccess.Service
        const saved = yield* PermissionSaved.Service
        yield* workspaces.create({ id: linuxID, provider: "fake" })
        const sessionID = SessionSchema.ID.make("ses_linux_case")
        const ctx = invocation(sessionID, "linux")
        yield* seedSession("/workspace", sessionID, [
          { action: "*", resource: "*", effect: "ask" },
          { action: "read", resource: "src/public/*", effect: "allow" },
        ])
        yield* saved.add({
          projectID: Project.ID.global,
          action: "external_directory",
          resources: ["/outside/public/*"],
        })
        yield* saved.add({ projectID: Project.ID.global, action: "read", resources: ["/outside/public/*"] })

        expect((yield* access.authorizeRead("src/public/ok.ts", ctx)).resource).toBe("src/public/ok.ts")
        expect((yield* access.authorizeRead("/outside/public/ok.ts", ctx)).resource).toBe("/outside/public/ok.ts")
        for (const blocked of ["src/PUBLIC/secret.ts", "/outside/PUBLIC/secret.ts"]) {
          expect(
            yield* access
              .authorizeRead(blocked, ctx)
              .pipe(Effect.provideService(Permission.Unattended, []), Effect.flip),
          ).toBeInstanceOf(Permission.BlockedError)
        }
      }).pipe(
        Effect.provide(
          buildLayer({
            directory: AbsolutePath.make("/workspace"),
            dataDirectory: tmp.path,
            workspaceID: linuxID,
            driver: makeSandboxDriver([], linuxDriver),
            environment: linuxEnv,
          }),
        ),
      )
    }),
  )

  it.live(
    "reports has=false and Unavailable for non-existent and destroyed workspace IDs without waking cold ones",
    () =>
      Effect.gen(function* () {
        const tmp = yield* tmpdirScoped()
        const calls: string[] = []
        const layer = buildLayer({ directory: AbsolutePath.make(tmp.path), driver: makeSandboxDriver(calls) })

        yield* Effect.gen(function* () {
          const environments = yield* Environments.Service
          const workspaces = yield* Workspace.Service

          const ghost = Environment.ID.make("wrk_ghost")
          expect(yield* environments.has(ghost)).toBe(false)
          const ghostAvail = yield* environments.availability(ghost)
          expect(ghostAvail._tag).toBe("Unavailable")
          if (ghostAvail._tag === "Unavailable") expect(ghostAvail.error).toBeInstanceOf(Workspace.NotFound)

          const wrkID = yield* workspaces.create({ provider: "fake" })
          const wrkEnvID = Environment.ID.make(wrkID)
          expect(yield* environments.has(wrkEnvID)).toBe(true)
          expect(yield* environments.availability(wrkEnvID)).toEqual({ _tag: "Cold" })
          expect(calls).toEqual([])

          yield* workspaces.destroy(wrkID)
          expect(yield* environments.has(wrkEnvID)).toBe(false)
          const destroyedAvail = yield* environments.availability(wrkEnvID)
          expect(destroyedAvail._tag).toBe("Unavailable")
          if (destroyedAvail._tag === "Unavailable") expect(destroyedAvail.error).toBeInstanceOf(Workspace.NotFound)
        }).pipe(Effect.provide(layer))
      }),
  )
})
