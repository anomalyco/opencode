import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { Effect, Layer, Sink, Stream } from "effect"
import type { ChildProcess } from "effect/process"
import { ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { AbsolutePath } from "@opencode/core/schema"
import { Shell } from "@opencode/core/shell"
import { Document, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { ConfigSandbox } from "@opencode/schema/config/sandbox"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { withEnv } from "./fixture/env"
import { tempGlobalLayer } from "./fixture/global"
import { location } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

// The launcher never really runs: the spawner only records commands and replays a fixed exit.
const recordingSpawner = (spawns: ChildProcess.Command[]) =>
  ChildProcessSpawner.make((command) => {
    spawns.push(command)
    const output = Stream.succeed(Buffer.from("ok"))
    return Effect.succeed(
      makeHandle({
        pid: ProcessId(1),
        exitCode: Effect.succeed(ExitCode(0)),
        isRunning: Effect.succeed(false),
        kill: () => Effect.void,
        stdin: Sink.drain,
        stdout: output,
        stderr: Stream.empty,
        all: output,
        getInputFd: () => Sink.drain,
        getOutputFd: () => Stream.empty,
        unref: Effect.succeed(Effect.void),
      }),
    )
  })

const mxc = (overrides: Partial<ConfigSandbox.Mxc> = {}) =>
  new ConfigSandbox.Mxc({ backend: "mxc", image: "mcr.microsoft.com/azurelinux/base/core:3.0", ...overrides })

const windows = process.platform === "win32"

// Creates an empty file that stands in for an executable the test never runs.
const stage = (file: string) =>
  Effect.promise(async () => {
    await fs.mkdir(path.dirname(file), { recursive: true })
    await fs.writeFile(file, "")
  })

// Runs `body` with a Shell service whose location is a fresh directory and whose config holds `sandbox`. The launcher
// never runs, but the sandbox resolves one under MXC_BIN_DIR before it builds a request. The process daemon counts the
// commands it is asked to run and reports itself unavailable, so they fall back to the Environment's spawner.
const withSandbox = <A, E>(
  sandbox: ConfigSandbox.Info | undefined,
  body: (input: {
    shell: Shell.Interface
    directory: string
    spawns: ChildProcess.Command[]
    daemon: () => number
  }) => Effect.Effect<A, E>,
) =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const bin = yield* tmpdirScoped()
    yield* stage(path.join(bin.path, process.arch === "arm64" ? "arm64" : "x64", windows ? "wxc-exec.exe" : "wxc-exec"))
    const spawns: ChildProcess.Command[] = []
    let pipes = 0
    return yield* withEnv({ MXC_BIN_DIR: bin.path }, () =>
      Effect.gen(function* () {
        return yield* body({ shell: yield* Shell.Service, directory: tmp.path, spawns, daemon: () => pipes })
      }).pipe(
        Effect.provide(
          AppNodeBuilder.build(Shell.node, [
            Location.node.replace(
              Layer.succeed(
                Location.Service,
                Location.Service.of(location(Location.Ref.make({ directory: AbsolutePath.make(tmp.path) }))),
              ),
            ),
            Global.node.replace(tempGlobalLayer),
            Config.node.replace(
              Config.testLayer([
                new Document({
                  type: "document",
                  info: new Info({ experimental: new ConfigExperimental.Info({ sandbox }) }),
                }),
              ]),
            ),
            Environment.node.replace(Layer.succeed(Environment.Service, Environment.local(recordingSpawner(spawns)))),
            PersistentPty.node.replace(
              Layer.mock(PersistentPty.Service, {
                createPipe: () =>
                  Effect.sync(() => pipes++).pipe(
                    Effect.andThen(
                      Effect.fail(new PersistentPty.UnavailableError({ message: "process daemon disabled" })),
                    ),
                  ),
                listPipes: () => Effect.succeed([]),
                handoffPrepared: () => false,
              }),
            ),
          ]),
        ),
      ),
    )
  })

const decodeRequest = (command: ChildProcess.Command | undefined) => {
  if (!command || command._tag !== "StandardCommand") throw new Error("expected a standard command")
  const index = command.args.indexOf("--config-base64")
  return JSON.parse(Buffer.from(String(command.args[index + 1]), "base64").toString("utf8"))
}

it.live("runs the command line through the MXC launcher using the guest shell, outside the process daemon", () =>
  withSandbox(mxc(), ({ shell, directory, spawns, daemon }) =>
    Effect.gen(function* () {
      const seen: string[] = []
      const info = yield* shell.create({ shell: "bash", command: "echo hi && echo there", timeout: 0 }, (invocation) =>
        Effect.sync(() => void seen.push(invocation.shell)),
      )
      expect(yield* shell.result(info)).toMatchObject({
        info: { status: "exited", exit: 0, shell: "/bin/sh", sandbox: "mxc", cwd: directory },
        capture: { output: "ok" },
      })

      // Hooks and command scanning see the guest shell, not the host shell the caller asked for.
      expect(seen).toEqual(["/bin/sh"])
      expect(daemon()).toBe(0)
      expect(spawns).toHaveLength(1)
      const launcher = spawns[0]
      expect(launcher?._tag === "StandardCommand" ? path.basename(launcher.command) : undefined).toMatch(/^wxc-exec/)
      const request = decodeRequest(launcher)
      expect(request.process.commandLine).toBe("echo hi && echo there")
      expect(request.microvm.image).toBe("mcr.microsoft.com/azurelinux/base/core:3.0")
      expect(request.filesystem.readwritePaths).toEqual([FSUtil.resolve(directory)])
      expect(request.process.cwd.endsWith(path.basename(directory))).toBe(true)
    }),
  ),
)

it.live("uses the configured guest shell", () =>
  withSandbox(mxc({ shell: "/bin/bash" }), ({ shell, spawns }) =>
    Effect.gen(function* () {
      const seen: string[] = []
      const info = yield* shell.create({ command: "true", timeout: 0 }, (invocation) =>
        Effect.sync(() => void seen.push(invocation.shell)),
      )
      yield* shell.result(info)
      expect(seen).toEqual(["/bin/bash"])
      expect(decodeRequest(spawns[0]).process.commandLine).toBe("/bin/bash -c true")
    }),
  ),
)

it.live("runs process container commands through the configured host shell at host paths", () =>
  Effect.gen(function* () {
    const host = yield* tmpdirScoped()
    const powershell = path.join(host.path, "Host Shells", windows ? "powershell.exe" : "powershell")
    yield* stage(powershell)
    yield* withSandbox(
      new ConfigSandbox.Mxc({ backend: "mxc", containment: "processcontainer", shell: powershell }),
      ({ shell, directory, spawns }) =>
        Effect.gen(function* () {
          const seen: string[] = []
          const info = yield* shell.create({ shell: "bash", command: "Get-Location", timeout: 0 }, (invocation) =>
            Effect.sync(() => void seen.push(invocation.shell)),
          )
          expect(yield* shell.result(info)).toMatchObject({
            info: { status: "exited", exit: 0, shell: powershell, sandbox: "mxc" },
          })

          // Hooks and command scanning see the host shell the container runs, not the one the caller asked for.
          expect(seen).toEqual([powershell])
          const request = decodeRequest(spawns[0])
          expect(request.containment).toBe("processcontainer")
          expect(request.process.commandLine).toBe(
            `"${powershell}" -NoLogo -NoProfile -NonInteractive -Command Get-Location`,
          )
          expect(request.process.cwd).toBe(FSUtil.resolve(directory))
          expect(request.filesystem.readwritePaths).toEqual([FSUtil.resolve(directory)])
        }),
    )
  }),
)

it.live("runs commands on the host when no sandbox is configured", () =>
  withSandbox(undefined, ({ shell, spawns, daemon }) =>
    Effect.gen(function* () {
      const info = yield* shell.create({ shell: "/bin/sh", command: "echo hi", timeout: 0 })
      yield* shell.result(info)
      expect(info.sandbox).toBeUndefined()
      // The process daemon is offered host commands first.
      expect(daemon()).toBe(1)
      expect(spawns).toMatchObject([{ command: "/bin/sh", args: ["-c", "echo hi"] }])
    }),
  ),
)

it.live("runs commands on the host when the sandbox is disabled or turned off", () =>
  Effect.forEach([false, mxc({ enabled: false })] as const, (sandbox) =>
    withSandbox(sandbox, ({ shell, spawns }) =>
      Effect.gen(function* () {
        const info = yield* shell.create({ shell: "/bin/sh", command: "echo hi", timeout: 0 })
        yield* shell.result(info)
        expect(info.sandbox).toBeUndefined()
        expect(spawns).toMatchObject([{ command: "/bin/sh", args: ["-c", "echo hi"] }])
      }),
    ),
  ),
)

it.live("fails the command before it starts when the sandbox cannot run it", () =>
  withSandbox(mxc({ image: " " }), ({ shell, spawns }) =>
    Effect.gen(function* () {
      const seen: string[] = []
      const error = yield* shell
        .create({ command: "echo hi", timeout: 0 }, (invocation) => Effect.sync(() => void seen.push(invocation.shell)))
        .pipe(Effect.flip)
      expect(error.message).toContain("experimental.sandbox.image must not be blank")
      // Nothing ran, and permission hooks were not asked about a command that cannot start.
      expect(seen).toEqual([])
      expect(spawns).toEqual([])
    }),
  ),
)

it.live("fails the command when the sandbox rejects the working directory", () =>
  withSandbox(mxc(), ({ shell, directory, spawns }) =>
    Effect.gen(function* () {
      const error = yield* shell
        .create({ command: "echo hi", cwd: path.dirname(directory), timeout: 0 })
        .pipe(Effect.flip)
      expect(error.message).toContain("outside the configured mount")
      expect(spawns).toEqual([])
    }),
  ),
)
