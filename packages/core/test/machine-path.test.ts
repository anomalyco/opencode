import fs from "fs/promises"
import path from "path"
import { describe, expect, test } from "bun:test"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppProcess } from "@opencode/util/process"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { FileAccess } from "@opencode/core/file-access"
import { FileMutation } from "@opencode/core/file-mutation"
import { FileWrite } from "@opencode/core/file-write"
import { Flag } from "@opencode/core/flag"
import { Formatter } from "@opencode/core/formatter"
import { Image } from "@opencode/core/image"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { Machine } from "@opencode/core/machine/index"
import { EnvironmentPath } from "@opencode/core/environment/path"
import { Machines } from "@opencode/core/machine/machines"
import { Permission } from "@opencode/core/permission"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Ripgrep } from "@opencode/core/ripgrep"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionTable } from "@opencode/core/session/sql"
import { SessionInstructions } from "@opencode/core/session/instructions"
import { RipgrepBinary } from "@opencode/core/ripgrep/binary"
import { Shell } from "@opencode/core/shell"
import { ShellSelect } from "@opencode/core/shell/select"
import { Skill } from "@opencode/core/skill"
import { Tool } from "@opencode/core/tool"
import { EditTool } from "@opencode/core/tool/plugin/edit"
import { GlobTool } from "@opencode/core/tool/plugin/glob"
import { GrepTool } from "@opencode/core/tool/plugin/grep"
import { PatchTool } from "@opencode/core/tool/plugin/patch"
import { ReadTool } from "@opencode/core/tool/plugin/read"
import { ShellTool } from "@opencode/core/tool/plugin/shell"
import { WriteTool } from "@opencode/core/tool/plugin/write"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Deferred, Effect, Fiber, Layer } from "effect"
import { TestClock } from "effect/testing"
import type { ChildProcess } from "effect/process"
import { makeWorker } from "./fixture/machine-worker"
import { location } from "./fixture/location"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { tempGlobalLayer } from "./fixture/global"
import { withTempDir } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { executeTool, registerToolPlugin, toolIdentity } from "./lib/tool"

const sessionID = Session.ID.make("ses_machine_path_test")

const toolPlugins = makeLocationNode({
  name: "test/machine-path-tools",
  layer: Layer.effectDiscard(
    Effect.all(
      [
        registerToolPlugin(ReadTool.Plugin),
        registerToolPlugin(WriteTool.Plugin),
        registerToolPlugin(EditTool.Plugin),
        registerToolPlugin(PatchTool.Plugin),
        registerToolPlugin(ShellTool.Plugin),
        registerToolPlugin(GrepTool.Plugin),
        registerToolPlugin(GlobTool.Plugin),
      ],
      { discard: true },
    ),
  ),
  deps: [
    Agent.node,
    Config.node,
    Environment.node,
    FileAccess.node,
    FileMutation.node,
    FileWrite.node,
    Flag.node,
    Formatter.node,
    FSUtil.node,
    Image.node,
    InstructionDiscovery.node,
    Job.node,
    Location.node,
    Permission.node,
    PersistentPty.node,
    Ripgrep.node,
    Session.node,
    SessionInstructions.node,
    Shell.node,
    RipgrepBinary.node,
    Shell.daemonNode,
    ShellSelect.node,
    Bus.node,
    Skill.node,
    Tool.node,
  ],
})

const revert: Session.Interface["revert"] = {
  stage: () => Effect.die("unused"),
  clear: () => Effect.die("unused"),
  commit: () => Effect.die("unused"),
}

interface Fixture {
  readonly directory: string
  readonly assertions: Permission.AssertInput[]
  readonly processes: ChildProcess.Command[]
}

const graph = (fixture: Fixture, realPermissions = false) =>
  AppNodeBuilder.build(
    LayerNode.group([
      Agent.node,
      Bus.node,
      Database.node,
      Environments.node,
      Permission.node,
      Tool.node,
      toolPlugins,
      FileAccess.node,
      FileMutation.node,
      Flag.node,
      Formatter.node,
      Location.node,
      Machines.node,
      PluginHooks.node,
      ShellSelect.node,
      Bus.node,
    ]),
    [
      Location.node.replace(
        Layer.succeed(
          Location.Service,
          Location.Service.of(location({ directory: AbsolutePath.make(fixture.directory) })),
        ),
      ),
      AppProcess.node.replace(
        Layer.effect(
          AppProcess.Service,
          Effect.gen(function* () {
            const processes = yield* AppProcess.Service
            return AppProcess.Service.of({
              ...processes,
              run: (command, options) =>
                Effect.sync(() => void fixture.processes.push(command)).pipe(
                  Effect.andThen(processes.run(command, options)),
                ),
            })
          }),
        ).pipe(Layer.provide(LayerNode.compile(AppProcess.node))),
      ),
      ...(realPermissions
        ? []
        : [
            Permission.node.replace(
              permissionLayer({
                assert: (input) => Effect.sync(() => void fixture.assertions.push(input)),
              }),
            ),
          ]),
      PersistentPty.node.replace(disabledPersistentPtyLayer),
      Session.node.replace(Layer.mock(Session.Service, { revert })),
      Config.node.replace(Config.testLayer()),
      Global.node.replace(tempGlobalLayer),
    ],
  )

const fixture = (directory: string): Fixture => ({ directory, assertions: [], processes: [] })

const connected = (
  machines: Machines.Interface,
  name: string,
  system?: Parameters<typeof makeWorker>[2],
  options?: Parameters<typeof makeWorker>[3],
) =>
  Effect.gen(function* () {
    const id = yield* machines.add(name)
    const worker = yield* makeWorker(
      { connect: (connection) => machines.connect(id, connection) },
      undefined,
      system,
      options,
    )
    yield* worker.restore
    return { id, worker }
  })

const call = (name: string, input: unknown, id = `call-${name}`) => ({
  sessionID,
  ...toolIdentity,
  call: { type: "tool-call" as const, id, name, input },
})

const text = (value: Uint8Array) => new TextDecoder().decode(value)
const bytes = (value: string) => new TextEncoder().encode(value)
const slash = (value: string) => value.replaceAll("\\", "/")

const on = testEffect(Layer.succeed(Flag.Overrides, "machines"))
const off = testEffect(Layer.succeed(Flag.Overrides, "-machines"))

on.live("reads, writes and runs commands on a paired machine without requesting approval under default rules", () =>
  withTempDir((tmp) =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      yield* database.db
        .insert(ProjectTable)
        .values({ id: Project.ID.global, worktree: AbsolutePath.make(tmp.path), sandboxes: [] })
        .run()
        .pipe(Effect.orDie)
      yield* database.db
        .insert(SessionTable)
        .values({
          id: sessionID,
          project_id: Project.ID.global,
          directory: tmp.path,
          slug: "test",
          version: "test",
          agent: toolIdentity.agent,
        })
        .run()
        .pipe(Effect.orDie)
      const agents = yield* Agent.Service
      yield* agents.transform((editor) => editor.update(toolIdentity.agent, () => {}))
      const bus = yield* Bus.Service
      const prompts: string[] = []
      const unsubscribe = yield* bus.listen((event) =>
        Effect.sync(() => {
          if (event.type === Permission.Event.Asked.type) prompts.push(event.type)
        }),
      )
      yield* Effect.addFinalizer(() => unsubscribe)
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      yield* machine.files.write("/work/a.txt", bytes("before\n"))
      const registry = yield* Tool.Service
      expect(yield* executeTool(registry, call("read", { path: "gpu:/work/a.txt" }))).toMatchObject({
        status: "completed",
        output: { type: "text", content: "before\n" },
      })
      expect(
        yield* executeTool(registry, call("write", { path: "gpu:/work/a.txt", content: "after\n" })),
      ).toMatchObject({ status: "completed" })
      expect(text((yield* machine.files.read("/work/a.txt")).bytes)).toBe("after\n")
      const running = yield* Effect.forkChild(
        executeTool(registry, call("shell", { command: "pwd", workdir: "gpu:/work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.runs[0].print("/work\n")
      yield* worker.runs[0].exit(0)
      expect(yield* Fiber.join(running)).toMatchObject({
        status: "completed",
        output: { exitCode: 0, output: "/work\n" },
      })
      const permission = yield* Permission.Service
      expect(yield* permission.list()).toEqual([])
      expect(prompts).toEqual([])
    }).pipe(Effect.provide(graph(fixture(tmp.path), true))),
  ),
)

describe("EnvironmentPath", () => {
  const environmentPaths: ReadonlyArray<readonly [string, { environment: string; path: string } | undefined]> = [
    ["gpu:/work/train.py", { environment: "gpu", path: "/work/train.py" }],
    ["gpu:/work/../a", { environment: "gpu", path: "/work/../a" }],
    ["gpu-2:/x", { environment: "gpu-2", path: "/x" }],
    ["gpu:/a//b", { environment: "gpu", path: "/a//b" }],
    ["gpu:/", { environment: "gpu", path: "/" }],
    ["gpu:~/notes", { environment: "gpu", path: "~/notes" }],
    ["gpu:~", { environment: "gpu", path: "~" }],
    ["local:/x", { environment: "local", path: "/x" }],
    ["C:/Users/x", undefined],
    ["C:\\x", undefined],
    ["skill://thing", undefined],
    ["https://host/x", undefined],
    ["gpu:relative", undefined],
    ["gpu:", undefined],
    ["/plain/path", undefined],
    ["relative/a:b/c", undefined],
    [":only", undefined],
    ["todo:list.txt", undefined],
    ["win:C:\\Users\\app", { environment: "win", path: "C:\\Users\\app" }],
    ["win:C:/Users/app", { environment: "win", path: "C:/Users/app" }],
    ["win:~/app", { environment: "win", path: "~/app" }],
    ["win:C:relative", undefined],
    ["win:\\\\server\\share", { environment: "win", path: "\\\\server\\share" }],
    ["win:\\foo", { environment: "win", path: "\\foo" }],
    ["wrk_box:C:\\x", undefined],
    ["C:\\Users\\app", undefined],
  ]

  const plain = (parsed: ReturnType<typeof EnvironmentPath.parse>) =>
    parsed && { environment: `${parsed.environment}`, path: `${parsed.path}` }

  for (const [input, expected] of environmentPaths)
    test(`parse ${JSON.stringify(input)}`, () => expect(plain(EnvironmentPath.parse(input))).toEqual(expected))

  test("reads a drive or UNC path on this server as an environment path only on a Windows host", () => {
    expect(plain(EnvironmentPath.parse("local:C:\\x"))).toEqual(
      process.platform === "win32" ? { environment: "local", path: "C:\\x" } : undefined,
    )
    expect(plain(EnvironmentPath.parse("local:\\\\server\\share\\x"))).toEqual(
      process.platform === "win32" ? { environment: "local", path: "\\\\server\\share\\x" } : undefined,
    )
  })

  test("rejects uppercase or invalid machine-like rooted prefixes in typed without breaking URLs, drives, or colon filenames", async () => {
    const known = () => Effect.succeed(false)
    for (const typo of [
      "GPU:/work/x",
      "GPU:~/notes",
      "GPU:C:\\Users\\x",
      "GPU:\\\\server\\share\\x",
      "LOCAL:/etc/passwd",
      "My_Box:/etc/passwd",
      "WRK_01JXYZ:/workspace",
      "wrk_:/x",
    ]) {
      expect(await Effect.runPromise(EnvironmentPath.typed(typo, known).pipe(Effect.flip))).toBeInstanceOf(
        Machines.NotFound,
      )
    }
    for (const allowed of [
      "HTTPS://host/x",
      "https://host/x",
      "skill://thing",
      "C:/Users/x",
      "C:\\Users\\x",
      "./GPU:/work/x",
      "relative/GPU:/work/x",
      "TODO:notes.txt",
      "12:30/log.txt",
    ]) {
      expect(await Effect.runPromise(EnvironmentPath.typed(allowed, known))).toBeUndefined()
    }
  })

  test("types a bare Windows drive as a plain path, and a drive-relative machine path as not absolute", async () => {
    const known = () => Effect.succeed(true)
    expect(await Effect.runPromise(EnvironmentPath.typed("C:\\Users\\app", known))).toBeUndefined()
    expect(plain(await Effect.runPromise(EnvironmentPath.typed("win:C:\\Users\\app", known)))).toEqual({
      environment: "win",
      path: "C:\\Users\\app",
    })
    expect(await Effect.runPromise(EnvironmentPath.typed("win:C:app", known).pipe(Effect.flip))).toBeInstanceOf(
      EnvironmentPath.NotAbsolute,
    )
  })

  test("resolvePrefixed expands ~, checks Windows drive roots, and optionally refuses UNC/device shares", async () => {
    const gpu = Environment.ID.make("gpu")
    const win = Environment.ID.make("win")

    expect(
      await Effect.runPromise(
        EnvironmentPath.resolvePrefixed({
          machine: gpu,
          written: "~/sub/../file.txt",
          rules: path.posix,
          home: Effect.succeed("/home/worker"),
        }),
      ),
    ).toBe("/home/worker/file.txt")

    expect(
      await Effect.runPromise(
        EnvironmentPath.resolvePrefixed({
          machine: win,
          written: "~\\Docs\\a.txt",
          rules: path.win32,
          home: Effect.succeed("C:\\Users\\worker"),
        }),
      ),
    ).toBe("C:\\Users\\worker\\Docs\\a.txt")

    // POSIX does not expand backslash tilde; missing home refuses `~`.
    expect(
      await Effect.runPromise(
        EnvironmentPath.resolvePrefixed({
          machine: gpu,
          written: "~\\x",
          rules: path.posix,
          home: Effect.succeed("/home/worker"),
        }).pipe(Effect.flip),
      ),
    ).toBeInstanceOf(EnvironmentPath.NotAbsolute)
    expect(
      await Effect.runPromise(
        EnvironmentPath.resolvePrefixed({
          machine: gpu,
          written: "~/x",
          rules: path.posix,
          home: Effect.undefined,
        }).pipe(Effect.flip),
      ),
    ).toBeInstanceOf(EnvironmentPath.NotAbsolute)

    // Windows UNC shares are allowed by default (for FileAccess) and refused when rejectWindowsShare is true (HTTP routes).
    expect(
      await Effect.runPromise(
        EnvironmentPath.resolvePrefixed({
          machine: win,
          written: "\\\\server\\share\\a.png",
          rules: path.win32,
        }),
      ),
    ).toBe("\\\\server\\share\\a.png")
    const shareErr = await Effect.runPromise(
      EnvironmentPath.resolvePrefixed({
        machine: win,
        written: "\\\\server\\share\\a.png",
        text: "win:\\\\server\\share\\a.png",
        rules: path.win32,
        rejectWindowsShare: true,
      }).pipe(Effect.flip),
    )
    expect(shareErr).toBeInstanceOf(EnvironmentPath.WindowsShareNotAllowed)
    expect(shareErr.message).toContain("Windows network shares and device paths are not read")

    // Bare Windows drives (`C:sub`) are always refused even when requireAbsolute is false.
    const driveRelativeErr = await Effect.runPromise(
      EnvironmentPath.resolvePrefixed({
        machine: win,
        written: "C:sub",
        rules: path.win32,
        origin: "D:\\work",
        requireAbsolute: false,
      }).pipe(Effect.flip),
    )
    expect(driveRelativeErr).toBeInstanceOf(EnvironmentPath.NotAbsolute)
    expect(driveRelativeErr instanceof EnvironmentPath.NotAbsolute && driveRelativeErr.windows).toBe(true)

    // Relative and drive-root-relative paths resolve against origin when requireAbsolute is false.
    expect(
      await Effect.runPromise(
        EnvironmentPath.resolvePrefixed({
          machine: win,
          written: "\\x",
          rules: path.win32,
          origin: "D:\\work",
          requireAbsolute: false,
        }),
      ),
    ).toBe("D:\\x")
  })
})

off.effect("resolves a machine-shaped path exactly as a local path with the flag off", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const access = yield* FileAccess.Service
      const location = yield* Location.Service
      const target = yield* access.resolve({ path: "gpu:/work/a" })
      expect(`${target.absolute}`).toBe(FileAccess.resolvePath(location.directory, "gpu:/work/a"))
      expect(`${target.absolute}`).toBe(path.join(tmp.path, "gpu:/work/a"))
      // With machines off there is no machine to collide with, so the name is exactly what it was.
      expect(target.resource).toBe("gpu:/work/a")
      expect(target.externalDirectory).toBeUndefined()
      expect(target.environment.id).toBe(Environment.localID)
      // "Always" saves what it saves for any local file, never a rule for a machine named gpu.
      expect(FileAccess.always(target)).toBe("*")

      // No machine's home is asked for either: `gpu:~` is a local folder like any other.
      const home = yield* access.resolve({ path: "gpu:~/x" })
      expect(`${home.absolute}`).toBe(FileAccess.resolvePath(location.directory, "gpu:~/x"))
      expect(`${home.absolute}`).toBe(path.join(tmp.path, "gpu:~/x"))
      expect(home.resource).toBe("gpu:~/x")
      expect(home.environment.id).toBe(Environment.localID)
    }).pipe(Effect.provide(graph(tools)))
  }),
)

off.effect("refuses a home on a base in another environment with the flag off, asking no machine for it", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      // Connected, so only the flag keeps its home from being read.
      const { id } = yield* connected(machines, "gpu")
      const access = yield* FileAccess.Service
      for (const text of ["~", "~/x"])
        expect(
          (yield* access.locate(text, { absolute: AbsolutePath.make("/work"), environment: { id } }).pipe(Effect.flip))
            .cause,
        ).toBeInstanceOf(EnvironmentPath.NotAbsolute)
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("locates a machine path from its text, rejecting another user's home there", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const access = yield* FileAccess.Service
      const place = yield* access.locate("gpu:/work/../train.py")
      expect(`${place.absolute}`).toBe("/train.py")
      expect(place.environment.id).toBe(Environment.ID.make("gpu"))

      for (const refused of ["gpu:~other/notes", "gpu:~+", "gpu:~+/notes", "gpu:~~"])
        expect((yield* access.locate(refused).pipe(Effect.flip)).cause).toBeInstanceOf(EnvironmentPath.NotAbsolute)
      // A home is asked of the target environment, which knows no gpu here.
      expect((yield* access.locate("gpu:~/notes").pipe(Effect.flip)).cause).toBeInstanceOf(Machines.NotFound)

      // Only `name:/` and `name:~` are read as a machine: a relative rest stays this server's own path.
      const relative = yield* access.locate("gpu:relative")
      expect(`${relative.absolute}`).toBe(path.join(tmp.path, "gpu:relative"))
      expect(relative.environment.id).toBe(Environment.localID)
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("reads, writes, edits, patches and lists a machine's files, leaving this server's disk alone", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      // A repository marker above the machine's directory: the saved rule stays the directory's own glob.
      yield* machine.files.mkdir("/.git")
      yield* machine.files.write("/work/a.txt", bytes("alpha\n"))
      const registry = yield* Tool.Service
      // A formatter that appends to its file: a machine write must not start it.
      const formatter = yield* Formatter.Service
      yield* formatter.transform((editor) =>
        editor.set({
          name: "append",
          extensions: [".txt"],
          enabled: Effect.succeed([
            process.execPath,
            "-e",
            "require('fs').appendFileSync(process.argv.at(-1), 'formatted\\n')",
            "$FILE",
          ]),
        }),
      )

      expect(yield* executeTool(registry, call("read", { path: "gpu:/work/a.txt" }))).toMatchObject({
        status: "completed",
        output: { type: "text", content: "alpha\n" },
      })
      expect(yield* executeTool(registry, call("read", { path: "gpu:/work" }))).toMatchObject({
        status: "completed",
        output: { type: "directory", entries: ["a.txt"] },
      })
      expect(
        yield* executeTool(registry, call("write", { path: "gpu:/work/new.txt", content: "created\n" })),
      ).toMatchObject({ status: "completed", output: "Created file successfully: gpu:/work/new.txt" })
      expect(
        yield* executeTool(registry, call("edit", { path: "gpu:/work/a.txt", oldString: "alpha", newString: "beta" })),
      ).toMatchObject({ status: "completed", output: "Edited gpu:/work/a.txt (1 replacement)" })
      expect(
        yield* executeTool(
          registry,
          call("patch", {
            patchText: "*** Begin Patch\n*** Update File: gpu:/work/a.txt\n@@\n-beta\n+gamma\n*** End Patch",
          }),
        ),
      ).toMatchObject({ status: "completed", metadata: { files: [{ file: "gpu:/work/a.txt" }] } })

      expect(text((yield* machine.files.read("/work/a.txt")).bytes)).toBe("gamma\n")
      expect(text((yield* machine.files.read("/work/new.txt")).bytes)).toBe("created\n")
      expect(tools.processes).toEqual([])
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual([])
      expect(worker.runs).toEqual([])

      const external = tools.assertions.filter((entry) => entry.action === "external_directory")
      expect(external[0]).toMatchObject({ resources: ["gpu:/work/*"], save: ["gpu:/work/*"] })
      const reads = tools.assertions.filter((entry) => entry.action === "read")
      expect(reads[0]?.resources).toEqual(["gpu:/work/a.txt"])
      expect(tools.assertions.some((entry) => entry.resources.includes("gpu:/work/a.txt"))).toBe(true)
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("reads a file under the machine's home and asks approval for its resolved path", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.write("/home/worker/notes.txt", bytes("home\n"))

      const access = yield* FileAccess.Service
      expect(`${(yield* access.locate("gpu:~")).absolute}`).toBe("/home/worker")
      expect(`${(yield* access.locate("gpu:~/a/../notes.txt")).absolute}`).toBe("/home/worker/notes.txt")
      expect(`${(yield* access.locate("gpu:~/../other")).absolute}`).toBe("/home/other")

      expect(yield* executeTool(yield* Tool.Service, call("read", { path: "gpu:~/notes.txt" }))).toMatchObject({
        status: "completed",
        output: { type: "text", content: "home\n" },
      })
      expect(tools.assertions.map((entry) => [entry.action, entry.resources, entry.save])).toEqual([
        ["external_directory", ["gpu:/home/worker/*"], ["gpu:/home/worker/*"]],
        ["read", ["gpu:/home/worker/notes.txt"], ["gpu:*"]],
      ])
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("reads a recovered filename on the machine, not this server's disk", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      // The machine's own root, so a lost machine context would look on this server's disk instead.
      yield* machine.files.mkdir("/mwork")
      yield* machine.files.write("/mwork/a b.txt", bytes("machine\n"))

      const result = yield* executeTool(
        yield* Tool.Service,
        // A different space character names no file, so the read falls back to the one that only differs by it.
        call("read", { path: "gpu:/mwork/a\u00a0b.txt" }),
      )
      expect(result).toMatchObject({ status: "completed", output: { type: "text", content: "machine\n" } })

      const external = tools.assertions.filter((entry) => entry.action === "external_directory")
      expect(external.some((entry) => entry.resources.includes("gpu:/mwork/*"))).toBe(true)
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("matches machine-qualified paths and keeps machine-specific saved rules", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      yield* machine.files.write("/work/a.txt", bytes("alpha\n"))
      yield* executeTool(yield* Tool.Service, call("read", { path: "gpu:/work/a.txt" }))

      const read = tools.assertions.find((entry) => entry.action === "read")
      expect(read?.resources).toEqual(["gpu:/work/a.txt"])
      expect(read?.save).toEqual(["gpu:*"])

      const allow = (resource: string) => [{ action: "read" as const, resource, effect: "allow" as const }]
      expect(Permission.evaluate("read", "gpu:/work/a.txt", allow("gpu:*")).effect).toBe("allow")
      expect(Permission.evaluate("read", "cpu:/work/a.txt", allow("gpu:*")).effect).toBe("ask")
      expect(Permission.evaluate("read", "gpu:/work/a.txt", allow("*")).effect).toBe("allow")
      expect(Permission.evaluate("read", "gpu:/work/a.txt", allow("/work/*")).effect).toBe("ask")
      expect(Permission.evaluate("read", "gpu:/work/a.txt", allow("gpu:/work/*")).effect).toBe("allow")
      const external = (resource: string) => [
        { action: "external_directory" as const, resource, effect: "allow" as const },
      ]
      expect(Permission.evaluate("external_directory", "gpu:/work/*", external("/work/*")).effect).toBe("ask")
      expect(Permission.evaluate("external_directory", "gpu:/work/*", external("gpu:/work/*")).effect).toBe("allow")
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("runs a shell command on the machine in its working directory", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      const registry = yield* Tool.Service
      const running = yield* Effect.forkChild(
        executeTool(registry, call("shell", { command: "nvidia-smi", workdir: "gpu:/work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.runs[0].print("NVIDIA-SMI 550.54\n")
      yield* worker.runs[0].exit(0)

      const result = yield* Fiber.join(running)
      expect(result).toMatchObject({
        status: "completed",
        output: { exitCode: 0, output: "NVIDIA-SMI 550.54\n" },
      })
      // A command the machine finished has nothing to say about its connection.
      expect(result.output).not.toHaveProperty("killed")
      expect(worker.runs[0].argv).toEqual(["sh", "-c", "nvidia-smi"])
      expect(worker.runs[0].cwd).toBe("/work")
      expect(worker.runs[0].env.OPENCODE_SESSION_ID).toBe(sessionID)
      expect(tools.assertions[0]).toMatchObject({ action: "external_directory", resources: ["gpu:/work/*"] })
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("leaves a local command's result without a connection notice", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "echo local", workdir: tmp.path }),
      )
      expect(result).toMatchObject({ status: "completed", output: { exitCode: 0 } })
      expect(result.output).not.toHaveProperty("killed")
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("runs a shell command in the machine's home", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/home/worker")
      const registry = yield* Tool.Service
      const running = yield* Effect.forkChild(
        executeTool(registry, call("shell", { command: "ls", workdir: "gpu:~" })),
        {
          startImmediately: true,
        },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.runs[0].exit(0)

      expect(yield* Fiber.join(running)).toMatchObject({ status: "completed" })
      expect(worker.runs[0].cwd).toBe("/home/worker")
      expect(tools.assertions[0]).toMatchObject({ action: "external_directory", resources: ["gpu:/home/worker/*"] })
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("resolves a directory a command names on the machine, never as another machine", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      const registry = yield* Tool.Service
      const running = yield* Effect.forkChild(
        // To `sh` this is the relative directory `/work/cpu:/secret`, not a machine named cpu.
        executeTool(registry, call("shell", { command: "cd cpu:/secret", workdir: "gpu:/work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.runs[0].exit(0)

      expect(yield* Fiber.join(running)).toMatchObject({ status: "completed" })
      const external = tools.assertions.filter((entry) => entry.action === "external_directory")
      expect(external.some((entry) => entry.resources.includes("gpu:/work/cpu:/secret/*"))).toBe(true)
      expect(external.some((entry) => entry.resources.some((resource) => String(resource).startsWith("cpu:")))).toBe(
        false,
      )
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("resolves a machine-shaped directory a local command names as a local folder", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      // No machine named gpu exists: the flag is on, but this text came from a local working directory.
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "cd gpu:/work", workdir: tmp.path }),
      )
      expect(result.status).toBe("completed")
      const external = tools.assertions.filter((entry) => entry.action === "external_directory")
      expect(external.some((entry) => entry.resources.some((resource) => String(resource).startsWith("gpu:")))).toBe(
        false,
      )
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("keeps a hook-moved working directory on the machine the command was asked for", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      // The moved path exists on gpu, so only its placement decides whether this runs.
      yield* machine.files.mkdir("/work/cpu:/secret")
      const hooks = yield* PluginHooks.Service
      yield* hooks.register("shell", "create.before", (invocation) =>
        Effect.sync(() => {
          invocation.cwd = "cpu:/secret"
        }),
      )
      const registry = yield* Tool.Service
      const running = yield* Effect.forkChild(
        executeTool(registry, call("shell", { command: "pwd", workdir: "gpu:/work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.runs[0].exit(0)

      expect(yield* Fiber.join(running)).toMatchObject({ status: "completed" })
      expect(worker.runs[0].cwd).toBe("/work/cpu:/secret")
      const external = tools.assertions.filter((entry) => entry.action === "external_directory")
      expect(external.some((entry) => entry.resources.includes("gpu:/work/cpu:/secret/*"))).toBe(true)
      expect(external.some((entry) => entry.resources.some((resource) => String(resource).startsWith("cpu:")))).toBe(
        false,
      )
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("keeps a hook-moved working directory local when the command is local", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      yield* hooks.register("shell", "create.before", (invocation) =>
        Effect.sync(() => {
          invocation.cwd = "gpu:/work"
        }),
      )
      const result = yield* executeTool(yield* Tool.Service, call("shell", { command: "pwd", workdir: tmp.path }))
      // The moved path is a local folder that does not exist, not a machine named gpu.
      expect(result.status).toBe("error")
      expect(result.error?.message).toContain("Working directory does not exist")
    }).pipe(Effect.provide(graph(tools)))
  }),
)

for (const [command, directory] of [
  ["cd ~", "gpu:/home/worker/*"],
  ["cd ~/src", "gpu:/home/worker/src/*"],
  // To `sh` a quoted or escaped tilde is a directory of that name, and a tilde before a quoted rest is still the home.
  ['cd "~/src"', "gpu:/work/~/src/*"],
  ["cd '~'", "gpu:/work/~/*"],
  ["cd \\~", "gpu:/work/~/*"],
  ['cd ~/"a b"', "gpu:/home/worker/a b/*"],
] as const)
  on.effect(`asks approval for the directory sh enters on the machine, never this server's home, for ${command}`, () =>
    withTempDir((tmp) => {
      const tools = fixture(tmp.path)
      return Effect.gen(function* () {
        const machines = yield* Machines.Service
        const { id, worker } = yield* connected(machines, "gpu")
        const machine = yield* machines.get(id)
        yield* machine.files.mkdir("/work")
        const registry = yield* Tool.Service
        const running = yield* Effect.forkChild(
          executeTool(registry, call("shell", { command, workdir: "gpu:/work" })),
          { startImmediately: true },
        )
        while (worker.runs.length === 0) yield* Effect.yieldNow
        yield* worker.runs[0].exit(0)

        expect(yield* Fiber.join(running)).toMatchObject({ status: "completed" })
        expect(worker.runs[0].cwd).toBe("/work")
        expect(tools.assertions[0]).toMatchObject({
          action: "external_directory",
          resources: ["gpu:/work/*", directory],
        })
      }).pipe(Effect.provide(graph(tools)))
    }),
  )

on.effect("refuses another user's home in a command on a machine", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "cd ~other/src", workdir: "gpu:/work" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe(
        "Machine paths are absolute or start with ~/: write gpu:/… or gpu:~/… (for a local folder with that name, start with ./)",
      )
      expect(tools.assertions.filter((entry) => entry.action === "external_directory")).toEqual([])
      expect(worker.runs).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

for (const [flag, flagged] of [
  ["off", off],
  ["on", on],
] as const)
  flagged.effect(`keeps expanding a home directory for a local command with the flag ${flag}`, () =>
    withTempDir((tmp) => {
      const tools = fixture(tmp.path)
      return Effect.gen(function* () {
        const result = yield* executeTool(yield* Tool.Service, call("shell", { command: "cd ~", workdir: tmp.path }))
        expect(result.status).toBe("completed")
        const external = tools.assertions.filter((entry) => entry.action === "external_directory")
        expect(external.some((entry) => entry.resources.includes(slash(path.join(Global.Path.home, "*"))))).toBe(true)

        // The parser expanded that one. A `~` that reaches the locator from a local directory, as a hook-moved
        // working directory does, is this server's home too.
        const access = yield* FileAccess.Service
        const home = yield* access.locate("~", {
          absolute: AbsolutePath.make(tmp.path),
          environment: { id: Environment.localID },
        })
        expect(home).toEqual({
          absolute: AbsolutePath.make(Global.Path.home),
          environment: { id: Environment.localID },
        })
      }).pipe(Effect.provide(graph(tools)))
    }),
  )

off.effect("resolves a directory a command names against its working directory", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      yield* Effect.promise(() => fs.mkdir(path.join(tmp.path, "sub")))
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "cd ..", workdir: path.join(tmp.path, "sub") }),
      )
      expect(result.status).toBe("completed")
      // `..` is the Location again, not a directory outside it.
      expect(tools.assertions.filter((entry) => entry.action === "external_directory")).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

const windows = { os: "win32", home: "C:\\Users\\worker", shell: "pwsh" } as const

on.effect("counts a machine ready only while its worker is connected", () =>
  withTempDir((tmp) =>
    Effect.gen(function* () {
      const machines = yield* Machines.Service
      const environments = yield* Environments.Service
      const id = yield* machines.add("gpu")
      expect((yield* environments.availability(id))._tag).toBe("Unavailable")
      const worker = yield* makeWorker({ connect: (connection) => machines.connect(id, connection) })
      yield* worker.restore
      expect((yield* environments.availability(id))._tag).toBe("Ready")
      yield* worker.cut
      expect((yield* environments.availability(id))._tag).toBe("Unavailable")
      expect((yield* environments.availability(Environment.ID.make("ghost")))._tag).toBe("Unavailable")
    }).pipe(Effect.provide(graph(fixture(tmp.path)))),
  ),
)

on.effect("resolves a Windows machine's paths by its own rules, with forward-slash resources", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      yield* connected(machines, "win", windows)
      const access = yield* FileAccess.Service
      for (const text of [
        "win:~/app",
        "win:~\\app",
        "win:C:/Users/worker/app",
        "win:C:\\Users\\worker\\app",
        "win:C:\\Users\\worker\\sub\\..\\app",
      ]) {
        const target = yield* access.resolve({ path: text, kind: "directory" })
        expect(`${target.absolute}`).toBe("C:\\Users\\worker\\app")
        expect(target.resource).toBe("win:C:/Users/worker/app")
        expect(target.externalDirectory).toMatchObject({
          directory: "C:\\Users\\worker\\app",
          resource: "win:C:/Users/worker/app/*",
          save: "win:C:/Users/worker/app/*",
        })
      }
      const file = yield* access.resolve({ path: "win:~/app/a.txt", kind: "file" })
      expect(`${file.absolute}`).toBe("C:\\Users\\worker\\app\\a.txt")
      expect(file.externalDirectory?.resource).toBe("win:C:/Users/worker/app/*")
      // A path derived from a target on the machine follows its rules too.
      const sibling = yield* access.resolve({ path: "..\\b.txt", base: file, kind: "file" })
      expect(`${sibling.absolute}`).toBe("C:\\Users\\worker\\app\\b.txt")
      expect(
        Permission.evaluate("read", file.resource, [{ action: "read", resource: "win:C:\\Users\\*", effect: "allow" }])
          .effect,
      ).toBe("allow")
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("expands a Windows home written with a backslash", () =>
  withTempDir((tmp) =>
    Effect.gen(function* () {
      const machines = yield* Machines.Service
      yield* connected(machines, "win", windows)
      const access = yield* FileAccess.Service
      expect(`${(yield* access.locate("win:~\\Documents")).absolute}`).toBe("C:\\Users\\worker\\Documents")
      expect(`${(yield* access.locate("win:~\\Documents\\..\\notes.txt")).absolute}`).toBe(
        "C:\\Users\\worker\\notes.txt",
      )
    }).pipe(Effect.provide(graph(fixture(tmp.path)))),
  ),
)

on.effect("refuses a machine path that is not absolute by that machine's rules, sending nothing", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const gpu = yield* connected(machines, "gpu")
      const win = yield* connected(machines, "win", windows)
      const access = yield* FileAccess.Service
      // A drive is relative on a POSIX machine, and `~\` is no home there: neither may resolve against this server's
      // working directory.
      for (const text of ["gpu:C:/x", "gpu:C:\\x", "gpu:~\\x"]) {
        const refused = (yield* access.locate(text).pipe(Effect.flip)).cause
        expect(refused).toBeInstanceOf(EnvironmentPath.NotAbsolute)
        expect(String(refused)).toContain("write gpu:/… or gpu:~/…")
      }
      // A path without a drive on Windows would land on whatever drive the worker is on, and a UNC path needs its share.
      for (const text of ["win:/foo", "win:\\foo", "win:\\\\server", "win:\\\\", "win:foo", "win:C:app"]) {
        const refused = (yield* access.resolve({ path: text, kind: "file" }).pipe(Effect.flip)).cause
        expect(refused).toBeInstanceOf(EnvironmentPath.NotAbsolute)
        expect(String(refused)).toContain("write win:C:\\… or win:~/…")
      }
      expect(yield* access.locate("win:\\\\server\\share\\x")).toMatchObject({ absolute: "\\\\server\\share\\x" })
      // UNC permission resources keep backslashes so they round-trip through EnvironmentPath.parse.
      const unc = yield* access.resolve({ path: "win:\\\\server\\share\\sub\\x", kind: "file" })
      expect(unc.resource).toBe("win:\\\\server\\share\\sub\\x")
      expect(unc.externalDirectory?.resource).toBe("win:\\\\server\\share\\sub\\*")
      expect(EnvironmentPath.parse(unc.resource)).toEqual({
        environment: Environment.ID.make("win"),
        path: "\\\\server\\share\\sub\\x",
      })
      // An unknown machine's drive path is no path at all, rather than one under this server's working directory.
      expect((yield* access.locate("ghost:C:/x").pipe(Effect.flip)).cause).toBeInstanceOf(EnvironmentPath.NotAbsolute)

      // From a directory on the machine, a bare drive is relative to that drive's own directory, which is unknown here.
      const base = { absolute: AbsolutePath.make("D:\\work"), environment: { id: win.id } }
      expect((yield* access.locate("C:sub", base).pipe(Effect.flip)).cause).toBeInstanceOf(EnvironmentPath.NotAbsolute)
      expect(`${(yield* access.locate("sub", base)).absolute}`).toBe("D:\\work\\sub")
      expect(`${(yield* access.locate("\\x", base)).absolute}`).toBe("D:\\x")

      const read = yield* executeTool(yield* Tool.Service, call("read", { path: "gpu:C:/x" }))
      expect(read.status).toBe("error")
      expect(read.error?.message).toBe(
        "Machine paths are absolute or start with ~/: write gpu:/… or gpu:~/… (for a local folder with that name, start with ./)",
      )
      expect(tools.assertions).toEqual([])
      expect([...gpu.worker.received, ...win.worker.received].filter((message) => message.type === "fs")).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("looks for a missing file on a Windows machine in its own folders", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "win", windows)
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("C:\\work")
      const registry = yield* Tool.Service
      const lists = () =>
        worker.received.flatMap((message) => (message.type === "fs" && message.call === "list" ? [message.path] : []))

      const file = yield* executeTool(registry, call("read", { path: "win:C:\\work\\note.txt" }))
      expect(file.error?.message).toBe("File not found: win:C:\\work\\note.txt")
      expect(lists()).toEqual(["C:\\work", "C:\\work"])

      worker.received.length = 0
      const folder = yield* executeTool(registry, call("read", { path: "win:C:\\gone\\a.txt" }, "call-folder"))
      expect(folder.error?.message).toBe("File not found: win:C:\\gone\\a.txt")
      expect(lists()).toEqual(["C:\\gone", "C:\\gone", "C:\\"])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("runs a command on a Windows machine under its PowerShell from a POSIX home", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "win", windows)
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("C:\\work")
      const registry = yield* Tool.Service
      // The directory a PowerShell variable names is unknown here: this server's variables are not the machine's.
      const command = "Set-Location sub; Set-Location $env:USERPROFILE"
      const running = yield* Effect.forkChild(
        executeTool(registry, call("shell", { command, workdir: "win:C:\\work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.runs[0].print("done\r\n")
      yield* worker.runs[0].exit(0)

      expect(yield* Fiber.join(running)).toMatchObject({ status: "completed", output: { exitCode: 0 } })
      expect(worker.runs[0].argv).toEqual(["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command])
      expect(worker.runs[0].cwd).toBe("C:\\work")
      const external = tools.assertions.filter((entry) => entry.action === "external_directory")
      expect(external.flatMap((entry) => entry.resources)).toEqual(["win:C:/work/*", "win:C:/work/sub/*"])
      expect(tools.assertions.find((entry) => entry.action === "shell")?.resources).toEqual([
        "Set-Location $env:USERPROFILE",
      ])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("refuses unknown and removed machines with the list's message", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const result = yield* executeTool(yield* Tool.Service, call("read", { path: "gpu:/work/a.txt" }))
      expect(result.status).toBe("error")
      expect(result.error?.message).toContain('No machine named "gpu".')
      const machines = yield* Machines.Service
      const { id } = yield* connected(machines, "gpu")
      yield* machines.remove(id)
      const removed = yield* executeTool(yield* Tool.Service, call("read", { path: "gpu:/work/a.txt" }))
      expect(removed.status).toBe("error")
      expect(removed.error?.message).toContain('No machine named "gpu".')
      expect(tools.assertions).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("fails an offline machine with the driver's message and writes nothing", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      yield* machines.add("gpu")
      // Neither located nor asked for: its path rules wait on its worker's next hello.
      const access = yield* FileAccess.Service
      expect((yield* access.resolve({ path: "gpu:/work/new.txt" }).pipe(Effect.flip)).cause).toBeInstanceOf(
        Machine.NotSent,
      )
      const result = yield* executeTool(
        yield* Tool.Service,
        call("write", { path: "gpu:/work/new.txt", content: "created\n" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toContain("gpu is offline, command not sent")
      const read = yield* executeTool(yield* Tool.Service, call("read", { path: "gpu:/work/new.txt" }))
      expect(read.error?.message).toBe("gpu is offline, command not sent")
      expect(tools.assertions).toEqual([])
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("fails a home path on an offline machine with the driver's message and writes nothing", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      yield* machines.add("gpu")
      // Locating makes no call to the machine, so this is its home being unknown, not a file call failing.
      const access = yield* FileAccess.Service
      expect((yield* access.locate("gpu:~/new.txt").pipe(Effect.flip)).cause).toBeInstanceOf(Machine.NotSent)
      const result = yield* executeTool(
        yield* Tool.Service,
        call("write", { path: "gpu:~/new.txt", content: "created\n" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe("gpu is offline, command not sent")
      expect(tools.assertions).toEqual([])
      expect(yield* Effect.promise(() => fs.readdir(tmp.path))).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("refuses another user's home on a machine and says what a machine path may be", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      yield* connected(machines, "gpu")
      const result = yield* executeTool(yield* Tool.Service, call("read", { path: "gpu:~other/x" }))
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe(
        "Machine paths are absolute or start with ~/: write gpu:/… or gpu:~/… (for a local folder with that name, start with ./)",
      )
      expect(tools.assertions).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("refuses a relative machine path in a shell working directory, naming the fix", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { worker } = yield* connected(machines, "gpu")
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "pwd", workdir: "gpu:machines-test" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe(
        "Machine paths are absolute or start with ~/: write gpu:/… or gpu:~/… (for a local folder with that name, start with ./)",
      )
      expect(tools.assertions).toEqual([])
      expect(worker.runs).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("refuses a relative machine path in a file tool, naming the fix", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      yield* connected(machines, "gpu")
      const result = yield* executeTool(yield* Tool.Service, call("read", { path: "gpu:notes.txt" }))
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe(
        "Machine paths are absolute or start with ~/: write gpu:/… or gpu:~/… (for a local folder with that name, start with ./)",
      )
      expect(tools.assertions).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("keeps a relative machine-shaped path local when no machine has that name", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "pwd", workdir: "gpu:machines-test" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe(
        `Working directory does not exist: ${path.join(tmp.path, "gpu:machines-test")}`,
      )
    }).pipe(Effect.provide(graph(tools)))
  }),
)

off.effect("keeps a relative machine-shaped path local with the flag off, even when that machine exists", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      yield* connected(machines, "gpu")
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "pwd", workdir: "gpu:machines-test" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe(
        `Working directory does not exist: ${path.join(tmp.path, "gpu:machines-test")}`,
      )
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("names the machine when its working directory does not exist", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { worker } = yield* connected(machines, "gpu", undefined, { validateCwd: true })
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "pwd", workdir: "gpu:/no/such/dir" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe("Working directory does not exist on gpu: /no/such/dir")
      expect(worker.runs).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("skips the upfront stat RPC on a remote shell happy path", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu", undefined, { validateCwd: true })
      const gpu = yield* machines.get(id)
      yield* gpu.files.mkdir("/work")
      worker.received.length = 0

      const running = yield* Effect.forkChild(
        executeTool(yield* Tool.Service, call("shell", { command: "true", workdir: "gpu:/work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.runs[0]!.exit(0)
      const result = yield* Fiber.join(running)

      expect(result.status).toBe("completed")
      expect(worker.received.filter((m) => m.type === "fs" && m.call === "stat")).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("reports a non-directory remote working directory when spawn fails", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu", undefined, { validateCwd: true })
      const gpu = yield* machines.get(id)
      yield* gpu.files.write("/not-a-dir", bytes("hello"))
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "pwd", workdir: "gpu:/not-a-dir" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe("Working directory is not a directory: /not-a-dir")
      expect(worker.runs).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("does not blame the session directory for the same path missing on a machine", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { worker } = yield* connected(machines, "gpu", undefined, { validateCwd: true })
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "pwd", workdir: `gpu:${tmp.path}` }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe(`Working directory does not exist on gpu: ${slash(tmp.path)}`)
      expect(worker.runs).toEqual([])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("fails a shell on an offline machine with the driver's message", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      yield* machines.add("gpu")
      const result = yield* executeTool(
        yield* Tool.Service,
        call("shell", { command: "nvidia-smi", workdir: "gpu:/work" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toContain("gpu is offline, command not sent")
    }).pipe(Effect.provide(graph(tools)))
  }),
)

off.effect("leaves a local file failure's model-visible text as it was", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      yield* Effect.promise(() => fs.writeFile(path.join(tmp.path, "blocker"), "not a folder"))
      const result = yield* executeTool(
        yield* Tool.Service,
        call("write", { path: "blocker/child.txt", content: "blocked\n" }),
      )
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe("Unable to write blocker/child.txt")
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("names a local folder that looks like a machine path apart from the machine's file", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const access = yield* FileAccess.Service
      const local = yield* access.resolve({ path: "./gpu:/work/a" })
      expect(local.resource).toBe("./gpu:/work/a")
      expect(local.externalDirectory).toBeUndefined()

      const machines = yield* Machines.Service
      const { id } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      yield* machine.files.write("/work/a", bytes("machine\n"))
      expect(FileAccess.key(local)).not.toBe(FileAccess.key(yield* access.resolve({ path: "gpu:/work/a" })))

      const allow = [{ action: "read" as const, resource: "gpu:/work/a", effect: "allow" as const }]
      expect(Permission.evaluate("read", local.resource, allow).effect).toBe("ask")
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("reports a lost connection when a machine's worker stays away before the command starts", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      const registry = yield* Tool.Service
      worker.drop("home", "started")
      const running = yield* Effect.forkChild(
        executeTool(registry, call("shell", { command: "nvidia-smi", workdir: "gpu:/work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.cut
      yield* Effect.yieldNow
      yield* TestClock.adjust("15 seconds")

      const result = yield* Fiber.join(running)
      expect(result.status).toBe("error")
      expect(result.error?.message).toContain("Lost connection to gpu. The command may or may not have started.")
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("reports the machine's own sentence when its worker restarts mid-command", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      const registry = yield* Tool.Service
      const running = yield* Effect.forkChild(
        executeTool(registry, call("shell", { command: "sleep 100", workdir: "gpu:/work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.runs[0].print("partial\n")
      yield* worker.restart

      const result = yield* Fiber.join(running)
      expect(result.status).toBe("completed")
      const content = (result.content ?? []).map((part) => ("text" in part ? part.text : "")).join("\n")
      expect(content).toContain("gpu's worker restarted, the process was lost")
      expect(content).toContain("partial")
      // Code Mode sees only the structured output, which now carries the same reason.
      expect(result).toMatchObject({
        output: { exitCode: null, killed: "gpu's worker restarted, the process was lost" },
      })
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("reports a process a machine forgot mid-command as no longer there", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, worker } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      const registry = yield* Tool.Service
      const running = yield* Effect.forkChild(
        executeTool(registry, call("shell", { command: "sleep 100", workdir: "gpu:/work" })),
        { startImmediately: true },
      )
      while (worker.runs.length === 0) yield* Effect.yieldNow
      yield* worker.cut
      worker.forget(worker.runs[0].id)
      yield* worker.restore

      const result = yield* Fiber.join(running)
      expect(result.status).toBe("completed")
      const content = (result.content ?? []).map((part) => ("text" in part ? part.text : "")).join("\n")
      expect(content).toContain("gpu's worker no longer has the process")
      // Code Mode sees only the structured output, which now carries the same reason.
      expect(result).toMatchObject({
        output: { exitCode: null, killed: "gpu's worker no longer has the process" },
      })
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("locks a typed path and a resolved target to one file through a symlinked directory", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      yield* Effect.promise(() => fs.mkdir(path.join(tmp.path, "real")))
      yield* Effect.promise(() => fs.writeFile(path.join(tmp.path, "real", "a"), "one"))
      yield* Effect.promise(() => fs.symlink("real", path.join(tmp.path, "link")))
      const access = yield* FileAccess.Service
      const fileMutation = yield* FileMutation.Service
      // The resolved target keeps the symlinked text; the typed path names the real directory.
      const resolved = yield* access.resolve({ path: "link/a", kind: "file" })
      const typed = yield* access.locate("real/a")
      expect(FileAccess.key(resolved)).not.toBe(FileAccess.key(typed))

      const held = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const finished = yield* Deferred.make<void>()
      const first = yield* Effect.forkChild(
        fileMutation.withLock([resolved])(
          Deferred.succeed(held, undefined).pipe(Effect.andThen(Deferred.await(release))),
        ),
        { startImmediately: true },
      )
      yield* Deferred.await(held)
      const second = yield* Effect.forkChild(fileMutation.withLock([typed])(Deferred.succeed(finished, undefined)), {
        startImmediately: true,
      })
      for (let turn = 0; turn < 100; turn++) yield* Effect.yieldNow
      expect(yield* Deferred.isDone(finished)).toBe(false)

      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(first)
      yield* Fiber.join(second)
      expect(yield* Deferred.isDone(finished)).toBe(true)
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("locks a machine file apart from a local file with the same path, and together with itself", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      yield* machine.files.write("/work/a", bytes("one"))
      const access = yield* FileAccess.Service
      const fileMutation = yield* FileMutation.Service
      const lock = yield* access.locate("gpu:/work/a")

      expect(FileAccess.key(lock)).toBe(FileAccess.key(yield* access.resolve({ path: "gpu:/work/a" })))
      expect(FileAccess.key(lock)).not.toBe(FileAccess.key(yield* access.locate("/work/a")))

      const held = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const started = yield* Deferred.make<void>()
      const order: string[] = []
      const first = yield* Effect.forkChild(
        fileMutation.withLock([lock])(
          Effect.gen(function* () {
            yield* Deferred.succeed(held, undefined)
            yield* Deferred.await(release)
            order.push("machine")
          }),
        ),
        { startImmediately: true },
      )
      yield* Deferred.await(held)

      // A local lock with the same path is available while the machine file is held.
      yield* fileMutation.withLock([yield* access.locate("/work/a")])(Effect.sync(() => void order.push("local")))
      expect(order).toEqual(["local"])

      // A second lock on the same machine file waits.
      const second = yield* Effect.forkChild(
        Effect.gen(function* () {
          yield* Deferred.succeed(started, undefined)
          yield* fileMutation.withLock([lock])(Effect.sync(() => void order.push("second")))
        }),
        { startImmediately: true },
      )
      yield* Deferred.await(started)
      for (let turn = 0; turn < 5; turn++) yield* Effect.yieldNow
      expect(order).toEqual(["local"])

      // The edit tool takes the same machine lock: it cannot finish, or even ask for edit approval, while the file is held.
      const edited = yield* Deferred.make<void>()
      const edit = yield* Effect.forkChild(
        executeTool(
          yield* Tool.Service,
          call("edit", { path: "gpu:/work/a", oldString: "one", newString: "two" }),
        ).pipe(Effect.tap(() => Deferred.succeed(edited, undefined))),
        { startImmediately: true },
      )
      for (let turn = 0; turn < 1000; turn++) {
        if ((yield* Deferred.isDone(edited)) || tools.assertions.some((entry) => entry.action === "edit")) break
        yield* Effect.yieldNow
      }
      expect(yield* Deferred.isDone(edited)).toBe(false)
      expect(tools.assertions.some((entry) => entry.action === "edit")).toBe(false)

      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(first)
      yield* Fiber.join(second)
      expect(yield* Fiber.join(edit)).toMatchObject({
        status: "completed",
        output: "Edited gpu:/work/a (1 replacement)",
      })
      expect(order).toEqual(["local", "machine", "second"])
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("refuses search on a machine instead of searching this server's disk", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id } = yield* connected(machines, "gpu")
      const machine = yield* machines.get(id)
      yield* machine.files.mkdir("/work")
      const registry = yield* Tool.Service
      for (const [name, input] of [
        ["grep", { pattern: "alpha", path: "gpu:/work" }],
        ["glob", { pattern: "*", path: "gpu:/work" }],
      ] as const) {
        const result = yield* executeTool(registry, call(name, input))
        expect(result.status).toBe("error")
        expect(result.error?.message).toBe("Search is not available on gpu yet.")
      }
    }).pipe(Effect.provide(graph(tools)))
  }),
)

on.effect("refuses uppercase machine typos instead of silently resolving locally under cwd", () =>
  withTempDir((tmp) => {
    const tools = fixture(tmp.path)
    return Effect.gen(function* () {
      const result = yield* executeTool(yield* Tool.Service, call("read", { path: "GPU:/work/a.txt" }))
      expect(result.status).toBe("error")
      expect(result.error?.message).toBe('No machine named "GPU".')
      expect(tools.assertions).toEqual([])

      // Explicit ./ still escapes to a local directory with that name.
      const access = yield* FileAccess.Service
      const escaped = yield* access.resolve({ path: "./GPU:/work/a.txt", kind: "file" })
      expect(escaped.environment.id).toBe(Environment.localID)
      expect(`${escaped.absolute}`).toBe(path.join(tmp.path, "GPU:/work/a.txt"))
    }).pipe(Effect.provide(graph(tools)))
  }),
)
