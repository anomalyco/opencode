import { describe, expect } from "bun:test"
import { stat } from "node:fs/promises"
import path from "node:path"
import { Deferred, Duration, Effect, Exit, Fiber, Layer, PlatformError, Tracer } from "effect"
import { ChildProcessSpawner } from "effect/process"
import { TestClock } from "effect/testing"
import { Config } from "@opencode/core/config"
import { Document, Info } from "@opencode/schema/config"
import { ConfigToolOutput } from "@opencode/schema/config/tool-output"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EnvironmentHost } from "@opencode/core/environment/host"
import { Environment, EnvironmentDriver, makeMemoryDriver } from "@opencode/core/environment/index"
import { EnvironmentPath } from "@opencode/core/environment/path"
import { EnvSecret } from "@opencode/core/env-secret"
import { FileAccess } from "@opencode/core/file-access"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Machine } from "@opencode/core/machine/index"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { AbsolutePath } from "@opencode/core/schema"
import { Shell } from "@opencode/core/shell"
import { ShellCapture } from "@opencode/core/shell/capture"
import { Workspace } from "@opencode/core/workspace"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { hostEnvironmentLayer } from "./fixture/environment"
import { tempGlobalLayer } from "./fixture/global"
import { location, tempLocationLayer } from "./fixture/location"
import { makeWorker } from "./fixture/machine-worker"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

const makeRemoteEnv = (
  id: string,
  options: {
    readonly chunks?: Uint8Array[]
    readonly pathRules?: path.PlatformPath
    readonly home?: string
    readonly trapTerm?: boolean
    readonly onSignal?: (signal: string) => void
  } = {},
) => {
  const memory = makeMemoryDriver()
  const writes: Array<{ op: "write" | "append" | "remove"; path: string; bytes: number }> = []
  const baseFiles = Environment.makeFiles(memory)
  const files: Environment.Files = {
    ...baseFiles,
    write: (file, bytes) =>
      Effect.sync(() => void writes.push({ op: "write", path: file, bytes: bytes.length })).pipe(
        Effect.andThen(baseFiles.write(file, bytes)),
      ),
    append: (file, bytes) =>
      Effect.sync(() => void writes.push({ op: "append", path: file, bytes: bytes.length })).pipe(
        Effect.andThen(baseFiles.append(file, bytes)),
      ),
    remove: (file) =>
      Effect.sync(() => void writes.push({ op: "remove", path: file, bytes: 0 })).pipe(
        Effect.andThen(baseFiles.remove(file)),
      ),
  }

  const spawned: EnvironmentDriver.SpawnToFileInput[] = []
  const spawnToFile: NonNullable<Environment.Driver["spawnToFile"]> = (input) =>
    Effect.gen(function* () {
      spawned.push(input)
      const exited = yield* Deferred.make<Environment.SpawnedFileExit, PlatformError.PlatformError>()
      const chunks = options.chunks ?? [Buffer.from("ok\n")]
      if (options.trapTerm !== true) {
        yield* files
          .write(input.outputFile, Buffer.concat(chunks))
          .pipe(
            Effect.mapError((cause) =>
              PlatformError.systemError({ _tag: "Unknown", module: "Test", method: "write", cause }),
            ),
          )
        yield* Deferred.succeed(exited, {
          code: 0,
          bytes: chunks.reduce((sum, chunk) => sum + chunk.length, 0),
        })
      }
      return {
        pid: 42,
        exit: Deferred.await(exited),
        kill: (killOptions) =>
          Effect.gen(function* () {
            const signal = killOptions?.killSignal ?? "SIGTERM"
            options.onSignal?.(signal)
            if (!options.trapTerm || signal === "SIGKILL") yield* Deferred.succeed(exited, { code: null, signal })
          }),
      }
    })

  const env: Environment.Interface = {
    id: Environment.ID.make(id),
    local: false,
    available: true,
    path: options.pathRules ?? path.posix,
    shell: "sh",
    ...(options.home !== undefined ? { home: Effect.succeed(options.home) } : {}),
    files,
    spawner: memory.spawner,
    spawnToFile,
  }
  return { env, writes, spawned }
}

/** A remote environment whose commands start only when the test lets them and exit only when it says so. */
const makeControlledFileEnv = (options: {
  readonly id?: string
  readonly home?: string
  readonly holdSpawn?: Deferred.Deferred<void>
  readonly onSpawned?: Deferred.Deferred<void>
  readonly onInterrupted?: Deferred.Deferred<void>
} = {}) => {
  const memory = makeMemoryDriver()
  const baseFiles = Environment.makeFiles(memory)
  const runs: Array<{
    readonly print: (bytes: Uint8Array) => Effect.Effect<void, Environment.Failed>
    readonly exitWith: (code: number) => Effect.Effect<void>
  }> = []
  const spawnToFile: NonNullable<Environment.Driver["spawnToFile"]> = (input) =>
    Effect.gen(function* () {
      const exited = yield* Deferred.make<Environment.SpawnedFileExit, PlatformError.PlatformError>()
      // The real wrapper opens the output file before starting the command, so it exists while the command runs.
      yield* baseFiles.write(input.outputFile, new Uint8Array(0)).pipe(Effect.orDie)
      runs.push({
        print: (bytes) => baseFiles.append(input.outputFile, bytes),
        exitWith: (code) => Deferred.succeed(exited, { code }),
      })
      if (options.onSpawned) yield* Deferred.succeed(options.onSpawned, undefined)
      if (options.holdSpawn) yield* Deferred.await(options.holdSpawn)
      return { pid: 7, exit: Deferred.await(exited), kill: () => Effect.void }
    }).pipe(
      Effect.onInterrupt(() =>
        options.onInterrupted ? Deferred.succeed(options.onInterrupted, undefined).pipe(Effect.asVoid) : Effect.void,
      ),
    )
  const env: Environment.Interface = {
    id: Environment.ID.make(options.id ?? "pro"),
    local: false,
    available: true,
    path: path.posix,
    shell: "sh",
    ...(options.home !== undefined ? { home: Effect.succeed(options.home) } : {}),
    files: baseFiles,
    spawner: memory.spawner,
    spawnToFile,
  }
  return { env, files: baseFiles, baseFiles, runs }
}

const shellLayer = (extra: LayerNode.Replacements = []) =>
  AppNodeBuilder.build(LayerNode.group([Shell.node, Environment.node, Location.node]), [
    Location.node.replace(tempLocationLayer),
    Global.node.replace(tempGlobalLayer),
    Config.node.replace(Config.testLayer()),
    PersistentPty.node.replace(disabledPersistentPtyLayer),
    ...extra,
  ])

describe("Shell unified lifecycle and remote output capture", () => {
  it.effect("escalates timeout SIGTERM to SIGKILL on spawned processes via unified lifecycle", () =>
    Effect.gen(function* () {
      const signals: string[] = []
      const firstSignal = yield* Deferred.make<string>()
      const { env } = makeRemoteEnv("pro", {
        trapTerm: true,
        onSignal: (sig) => {
          signals.push(sig)
          Deferred.doneUnsafe(firstSignal, Exit.succeed(sig))
        },
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({
          command: "trap '' TERM; sleep 60",
          cwd: "/repo",
          timeout: 100,
          environment: env,
        })
        expect(info.status).toBe("running")

        yield* TestClock.adjust("100 millis")
        expect(yield* Deferred.await(firstSignal)).toBe("SIGTERM")
        expect(signals).toEqual(["SIGTERM"])
        expect((yield* shell.get(info.id)).status).toBe("running")

        // Advance past the 3-second STOP_GRACE escalation window.
        yield* TestClock.adjust("3 seconds")
        const done = yield* shell.wait(info.id)
        expect(signals).toEqual(["SIGTERM", "SIGKILL"])
        expect(done.status).toBe("timeout")
        expect(done.signal).toBe("SIGKILL")

        // Calling stop after exit is a no-op and sends no extra signals.
        yield* shell.stop(info.id, "killed")
        expect(signals).toEqual(["SIGTERM", "SIGKILL"])
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.live("runs a remote command through spawnToFile and truncates large output from the target file", () =>
    Effect.gen(function* () {
      // 640 lines of 1 KiB: large enough to be reported as a cut.
      const line = "a".repeat(1023) + "\n"
      const chunk = Buffer.from(line.repeat(16))
      const chunks = Array.from({ length: 40 }, () => chunk)
      const totalBytes = chunk.length * chunks.length
      const { env, writes, spawned } = makeRemoteEnv("pro", { chunks })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const loc = yield* Location.Service
        const info = yield* shell.create({
          command: "big-build",
          cwd: "/repo",
          timeout: 0,
          environment: env,
        })

        // Off-Location remote output path is project-scoped under /tmp when home is absent and prefixed with target ID.
        const expectedPath = `/tmp/opencode-shell-${loc.project.id}/${info.id}.out`
        expect(info.file).toBe(EnvironmentPath.format(env.id, expectedPath))
        const parsed = EnvironmentPath.parse(info.file)
        expect(parsed).toEqual({ environment: env.id, path: expectedPath })

        // The remote target writes the file itself: one spawn request carries the shell, args, cwd and output path.
        expect(spawned[0]).toMatchObject({
          command: "sh",
          args: ["-c", "big-build"],
          cwd: "/repo",
          outputFile: expectedPath,
        })

        const res = yield* shell.result(info)
        expect(res.info.status).toBe("exited")
        expect(res.info.exit).toBe(0)
        expect(res.capture?.truncated).toBe(true)
        expect(res.capture?.output).toContain(
          `\n\n[lines 26-615 of 640 cut (590 KB); full output saved to ${info.file}]\n\n`,
        )

        // The full output file is readable directly on the target Environment.
        const full = yield* env.files.read(parsed!.path)
        expect(full.info.size).toBe(totalBytes)
        expect(full.bytes.length).toBe(totalBytes)

        // Shell.output reads the same file from a byte cursor.
        const head = yield* shell.output(info.id, { cursor: 0, limit: 16 })
        expect(head).toEqual({ output: "a".repeat(16), cursor: 16, size: totalBytes, truncated: false })

        // Removing the command deletes its output file on the target Environment.
        yield* shell.remove(info.id)
        expect(writes.some((w) => w.op === "remove" && w.path === parsed!.path)).toBe(true)
        expect(yield* Environment.exists(env.files, parsed!.path)).toBe(false)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.live("serves small remote output and background files straight from the target file", () =>
    Effect.gen(function* () {
      const small = makeRemoteEnv("pro", { chunks: [Buffer.from("hello\n")] })
      const bg = makeRemoteEnv("pro", { chunks: [Buffer.from("bg-line\n")] })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service

        const smallInfo = yield* shell.create({ command: "echo hello", cwd: "/repo", environment: small.env })
        const smallRes = yield* shell.result(smallInfo)
        expect(smallRes.capture).toEqual({ output: "hello\n", truncated: false })
        // The target wrote the file the result reads; nothing else had to materialize it.
        expect(small.writes.filter((w) => w.op === "write")).toHaveLength(1)

        const bgInfo = yield* shell.create({
          command: "echo bg-line",
          cwd: "/repo",
          metadata: { background: true },
          environment: bg.env,
        })
        const bgParsed = EnvironmentPath.parse(bgInfo.file)!
        // Background commands reference their output file immediately, without waiting for a read.
        expect(Buffer.from((yield* bg.env.files.read(bgParsed.path)).bytes).toString("utf8")).toBe("bg-line\n")
        yield* shell.wait(bgInfo.id)
        expect((yield* shell.get(bgInfo.id)).status).toBe("exited")
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("interrupting shell.create during spawn interrupts the manager scope without orphaning the process", () =>
    Effect.gen(function* () {
      const spawnStarted = yield* Deferred.make<void>()
      const neverFinish = yield* Deferred.make<void>()
      const spawnInterrupted = yield* Deferred.make<void>()
      const remote = makeControlledFileEnv({
        onSpawned: spawnStarted,
        holdSpawn: neverFinish,
        onInterrupted: spawnInterrupted,
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const creating = yield* Effect.forkChild(
          shell.create({
            command: "slow-bg",
            cwd: "/repo",
            metadata: { background: true },
            environment: remote.env,
          }),
          { startImmediately: true },
        )
        yield* Deferred.await(spawnStarted)
        yield* Fiber.interrupt(creating)
        // Interrupting create before registration must tear down the pending spawn immediately.
        yield* Deferred.await(spawnInterrupted)
        expect(yield* shell.list()).toEqual([])
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("annotates background spans while the worker owns the output file", () =>
    Effect.gen(function* () {
      const remote = makeControlledFileEnv()
      const spans: Tracer.NativeSpan[] = []
      const tracer = Tracer.make({
        span(options) {
          const span = new Tracer.NativeSpan(options)
          spans.push(span)
          return span
        },
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({
          command: "session-bg",
          cwd: "/repo",
          metadata: { sessionID: "ses_bg_meta", background: true },
          environment: remote.env,
        })
        const parsed = EnvironmentPath.parse(info.file)!
        const run = remote.runs[0]!

        yield* run.print(Buffer.from("hello-bg\n"))
        expect(Buffer.from((yield* remote.files.read(parsed.path)).bytes).toString("utf8")).toBe("hello-bg\n")
        expect((yield* shell.get(info.id)).metadata.background).toBe(true)

        yield* run.exitWith(0)
        yield* shell.wait(info.id)

        const createSpan = spans.find((span) => span.name === "Shell.create")
        const getSpan = spans.find((span) => span.name === "Shell.get")
        expect(createSpan?.attributes.get("opencode.shell.background")).toBe(true)
        expect(getSpan?.attributes.get("opencode.shell.background")).toBe(true)
      }).pipe(Effect.provide(shellLayer()), Effect.withTracer(tracer))
    }),
  )

  it.live("formats Windows remote output paths using Windows path rules and home directory", () =>
    Effect.gen(function* () {
      const { env } = makeRemoteEnv("win", {
        pathRules: path.win32,
        home: "C:\\Users\\dev",
        chunks: [Buffer.from("ok\n")],
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "echo ok", cwd: "C:\\repo", environment: env })
        const expected = `C:\\Users\\dev\\AppData\\Local\\Temp\\opencode-shell\\${info.id}.out`
        expect(info.file).toBe(EnvironmentPath.format(env.id, expected))
        expect(EnvironmentPath.parse(info.file)).toEqual({ environment: env.id, path: expected })
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.live("falls back to C:\\ for Windows remote storage paths when home is absent and cwd has no drive root", () =>
    Effect.gen(function* () {
      const { env } = makeRemoteEnv("win-no-home", {
        pathRules: path.win32,
        chunks: [Buffer.from("ok\n")],
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const loc = yield* Location.Service

        const posixCwd = yield* shell.create({ command: "echo posix", cwd: "/repo", environment: env })
        expect(EnvironmentPath.parse(posixCwd.file)).toEqual({
          environment: env.id,
          path: `C:\\opencode-shell-${loc.project.id}\\${posixCwd.id}.out`,
        })

        const driveRelative = yield* shell.create({ command: "echo rel", cwd: "C:sub", environment: env })
        expect(EnvironmentPath.parse(driveRelative.file)).toEqual({
          environment: env.id,
          path: `C:\\opencode-shell-${loc.project.id}\\${driveRelative.id}.out`,
        })

        const driveRoot = yield* shell.create({ command: "echo d", cwd: "D:\\work", environment: env })
        expect(EnvironmentPath.parse(driveRoot.file)).toEqual({
          environment: env.id,
          path: `D:\\opencode-shell-${loc.project.id}\\${driveRoot.id}.out`,
        })
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.live("keeps workspace-location output paths unprefixed and readable via FileAccess", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const workspaceID = Workspace.ID.make("wrk_shell_remote_test")
      const { env } = makeRemoteEnv(workspaceID, {
        chunks: [Buffer.from(Array.from({ length: 2050 }, (_, i) => `line ${i + 1}\n`).join(""))],
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const loc = yield* Location.Service
        const access = yield* FileAccess.Service
        const info = yield* shell.create({ command: "seq 2050", cwd: "/workspace" })
        // Same environment as the sandboxed Location: plain POSIX path (no wrk_...: prefix).
        expect(info.file).toBe(`/tmp/opencode-shell-${loc.project.id}/${info.id}.out`)
        const res = yield* shell.result(info)
        expect(res.capture?.truncated).toBe(true)

        const resolved = yield* access.resolve({ path: info.file, kind: "file" })
        expect(resolved.environment.id).toBe(env.id)
        const file = yield* resolved.environment.files.read(resolved.absolute)
        expect(Buffer.from(file.bytes).toString("utf8")).toContain("line 2050\n")
      }).pipe(
        Effect.provide(
          AppNodeBuilder.build(LayerNode.group([Shell.node, FileAccess.node, Location.node]), [
            Location.node.replace(
              Layer.succeed(
                Location.Service,
                Location.Service.of(
                  location(Location.Ref.make({ directory: AbsolutePath.make(tmp.path), workspaceID })),
                ),
              ),
            ),
            Environment.node.replace(Layer.succeed(Environment.Service, env)),
            Global.node.replace(tempGlobalLayer),
            Config.node.replace(Config.testLayer()),
            PersistentPty.node.replace(disabledPersistentPtyLayer),
          ]).pipe(Layer.provide(Layer.succeed(Flag.Overrides, undefined))),
        ),
      )
    }),
  )

  it.live("prefixes local outputPath with local: when the session cwd is on a remote machine", () =>
    Effect.gen(function* () {
      const { env: remoteEnv } = makeRemoteEnv("pro")

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const hostEnv = yield* Environment.Service
        const info = yield* Effect.provideService(
          shell.create({
            ...(process.platform === "win32" ? {} : { shell: "/bin/sh" }),
            command: process.platform === "win32" ? "echo local-ok" : "printf local-ok",
            environment: hostEnv,
          }),
          Environment.CurrentWorkingDirectory,
          { absolute: AbsolutePath.make("/remote/repo"), environment: remoteEnv },
        )
        expect(info.file.startsWith("local:")).toBe(true)
        const parsed = EnvironmentPath.parse(info.file)
        expect(parsed?.environment).toBe(Environment.localID)
        const res = yield* shell.result(info)
        expect(res.capture?.output.trim()).toBe("local-ok")
        // Underlying local file exists at the raw (unprefixed) path with owner-only permissions on POSIX.
        expect(yield* Environment.exists(hostEnv.files, parsed!.path)).toBe(true)
        if (process.platform !== "win32") {
          const dirStat = yield* Effect.promise(() => stat(path.dirname(parsed!.path)))
          const fileStat = yield* Effect.promise(() => stat(parsed!.path))
          expect(dirStat.mode & 0o777).toBe(0o700)
          expect(fileStat.mode & 0o777).toBe(0o600)
        }
        yield* shell.remove(info.id)
        expect(yield* Environment.exists(hostEnv.files, parsed!.path)).toBe(false)
      }).pipe(Effect.provide(shellLayer([Environment.node.replace(hostEnvironmentLayer)])))
    }),
  )

  it.live("evicts remote exited commands past the retention cap and keeps their output files", () =>
    Effect.gen(function* () {
      const { env } = makeRemoteEnv("pro", {
        chunks: [Buffer.from(Array.from({ length: 2050 }, (_, i) => `r${i}\n`).join(""))],
      })
      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const first = yield* shell.create({ command: "run 0", cwd: "/repo", environment: env })
        yield* shell.result(first)
        const firstPath = EnvironmentPath.parse(first.file)!.path
        expect(yield* Environment.exists(env.files, firstPath)).toBe(true)

        for (let i = 1; i <= 25; i++) {
          const info = yield* shell.create({ command: `run ${i}`, cwd: "/repo", environment: env })
          yield* shell.wait(info.id)
        }
        // 26th exited command evicts the oldest but keeps its remote output file.
        expect(yield* shell.get(first.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
        expect(yield* Environment.exists(env.files, firstPath)).toBe(true)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.live("keeps remote output files across Location teardown and sweeps expired files on the first command", () =>
    Effect.gen(function* () {
      const longOutput = [Buffer.from(Array.from({ length: 2050 }, (_, i) => `line ${i}\n`).join(""))]
      const remote = makeRemoteEnv("pro", { home: "/home/alice", chunks: longOutput })
      const offline = makeRemoteEnv("broken", { home: "/home/bob", chunks: longOutput })
      const remoteDir = "/home/alice/.cache/opencode/shell"
      const expiredShell = `${remoteDir}/sh_000000000001expired.out`
      const expiredOther = `${remoteDir}/notes.out`
      const recentShell = `${remoteDir}/sh_ffffffffffffrecent.out`
      const expiredAt = Date.now() - Duration.toMillis(Shell.RETENTION) - 10_000

      // Seed an earlier output file in a first Location and verify it survives Location teardown/eviction.
      const survivedPath = yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "seq 2050", cwd: "/repo", environment: remote.env })
        yield* shell.result(info)
        const parsed = EnvironmentPath.parse(info.file)!
        expect(yield* Environment.exists(remote.env.files, parsed.path)).toBe(true)
        return parsed.path
      }).pipe(Effect.provide(shellLayer()))
      expect(yield* Environment.exists(remote.env.files, survivedPath)).toBe(true)

      // Seed expired + recent + unrelated files in the remote shell dir before starting a new Location.
      yield* remote.env.files.write(expiredShell, Buffer.from("old"))
      yield* remote.env.files.write(expiredOther, Buffer.from("keep-me"))
      yield* remote.env.files.write(recentShell, Buffer.from("recent"))

      const expiredRemoved = yield* Deferred.make<void>()
      let listCalls = 0
      let activeShellFile: string | undefined
      const statCalls: string[] = []
      const sweepEnv: Environment.Interface = {
        ...remote.env,
        files: {
          ...remote.env.files,
          list: (dir) =>
            Effect.sync(() => {
              listCalls++
            }).pipe(Effect.andThen(remote.env.files.list(dir))),
          stat: (file) =>
            Effect.sync(() => {
              statCalls.push(file)
            }).pipe(
              Effect.andThen(remote.env.files.stat(file)),
              Effect.map((info) =>
                file === expiredShell || file === expiredOther || file === activeShellFile
                  ? { ...info, mtimeMs: expiredAt }
                  : info,
              ),
            ),
          remove: (file) =>
            remote.env.files
              .remove(file)
              .pipe(
                Effect.tap(() => (file === expiredShell ? Deferred.succeed(expiredRemoved, undefined) : Effect.void)),
              ),
        },
      }
      const offlineEnv: Environment.Interface = {
        ...offline.env,
        files: {
          ...offline.env.files,
          list: (dir) => Effect.fail(new Environment.Failed({ path: dir, cause: new Error("offline") })),
        },
      }

      const quiet = makeControlledFileEnv({ id: "pro-quiet", home: "/home/alice" })
      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        // A quiet active shell whose file on disk has an expired mtime must be exempted from another shell's sweep.
        const active = yield* shell.create({ command: "sleep 60", cwd: "/repo", environment: quiet.env })
        activeShellFile = EnvironmentPath.parse(active.file)!.path
        yield* remote.env.files.write(activeShellFile, Buffer.from("active-output"))

        const first = yield* shell.create({ command: "seq 2050", cwd: "/repo", environment: sweepEnv })
        yield* shell.result(first)
        // Wait deterministically for the non-blocking age sweep to remove the expired file.
        yield* Deferred.await(expiredRemoved)

        expect(yield* Environment.exists(remote.env.files, expiredShell)).toBe(false)
        expect(yield* Environment.exists(remote.env.files, expiredOther)).toBe(true)
        expect(yield* Environment.exists(remote.env.files, recentShell)).toBe(true)
        expect(yield* Environment.exists(remote.env.files, survivedPath)).toBe(true)
        expect(yield* Environment.exists(remote.env.files, activeShellFile)).toBe(true)
        expect(statCalls).not.toContain(activeShellFile)
        expect(yield* Environment.exists(remote.env.files, EnvironmentPath.parse(first.file)!.path)).toBe(true)
        expect(listCalls).toBe(1)
        yield* quiet.runs[0]!.exitWith(0)
        yield* shell.wait(active.id)

        // A second remote command in the same directory of this Location does not trigger another sweep.
        const second = yield* shell.create({ command: "seq 2050", cwd: "/repo", environment: sweepEnv })
        yield* shell.result(second)
        expect(listCalls).toBe(1)

        // A failing remote list during sweep never breaks the command or its output file.
        const third = yield* shell.create({ command: "seq 2050", cwd: "/repo", environment: offlineEnv })
        const thirdResult = yield* shell.result(third)
        expect(thirdResult.capture?.truncated).toBe(true)
        expect(yield* Environment.exists(offline.env.files, EnvironmentPath.parse(third.file)!.path)).toBe(true)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("skips the periodic shell-output-cleanup timer when no local execution plane exists (workerd)", () =>
    Effect.gen(function* () {
      let reads = 0
      const spyFs = Layer.effect(
        FSUtil.Service,
        Effect.map(FSUtil.Service, (base) =>
          FSUtil.Service.of({
            ...base,
            readDirectoryEntries: (dir) =>
              Effect.sync(() => {
                reads++
              }).pipe(Effect.andThen(base.readDirectoryEntries(dir))),
          }),
        ),
      )
      const layer = AppNodeBuilder.build(Shell.node, [
        EnvironmentHost.node.replace(EnvironmentHost.unavailableLayer),
        Location.node.replace(tempLocationLayer),
        Global.node.replace(tempGlobalLayer),
        Config.node.replace(Config.testLayer()),
        PersistentPty.node.replace(disabledPersistentPtyLayer),
        FSUtil.node.replace(
          Layer.provide(spyFs, AppNodeBuilder.build(FSUtil.node, [Global.node.replace(tempGlobalLayer)])),
        ),
      ])

      yield* Effect.gen(function* () {
        yield* Shell.Service
        yield* TestClock.adjust("2 hours")
        expect(reads).toBe(0)
      }).pipe(Effect.provide(layer))
    }),
  )
})

describe("Shell worker-owned remote output files", () => {
  const fsCalls = (received: ReadonlyArray<Machine.ToWorker>, call: Machine.FileCall["call"]) =>
    received.filter((m): m is Machine.FileCall => m.type === "fs" && m.call === call)

  const connectWorker = (name = "gpu", system?: Parameters<typeof makeWorker>[2]) =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make(name))
      const worker = yield* makeWorker(machine, undefined, system)
      yield* worker.restore
      return { machine, worker }
    })

  it.effect("reads 0-byte and small worker-owned output files with zero output frames and minimal fs.read RPCs", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service

        const empty = yield* shell.create({ command: "true", cwd: "/work", environment: machine.environment })
        expect(worker.runs[0]?.outputFile).toBe(`/home/worker/.cache/opencode/shell/${empty.id}.out`)
        yield* worker.runs[0]!.exit(0)
        expect((yield* shell.result(empty)).capture).toEqual({ output: "", truncated: false })
        expect(fsCalls(worker.received, "read")).toHaveLength(0)

        const small = yield* shell.create({ command: "echo hi", cwd: "/work", environment: machine.environment })
        yield* worker.runs[1]!.print("hello\nworld\n")
        yield* worker.runs[1]!.exit(0)
        expect((yield* shell.result(small)).capture).toEqual({ output: "hello\nworld\n", truncated: false })
        expect(fsCalls(worker.received, "read")).toHaveLength(1)

        expect(worker.emitted.filter((m) => m.type === "output")).toEqual([])
        expect(fsCalls(worker.received, "write")).toEqual([])
        expect(fsCalls(worker.received, "append")).toEqual([])
        expect(fsCalls(worker.received, "stat")).toEqual([])
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect(
    "truncates large worker-owned output files in two head/tail reads and removes the file on shell.remove",
    () =>
      Effect.gen(function* () {
        const { machine, worker } = yield* connectWorker()

        yield* Effect.gen(function* () {
          const shell = yield* Shell.Service
          const line = `${"a".repeat(1023)}\n`
          const big = yield* shell.create({ command: "big-build", cwd: "/work", environment: machine.environment })
          yield* worker.runs[0]!.print(line.repeat(640))
          yield* worker.runs[0]!.exit(0)

          const bigRes = yield* shell.result(big)
          expect(bigRes.capture?.truncated).toBe(true)
          expect(bigRes.capture?.output).toContain(
            `\n\n[lines 26-615 of 640 cut (590 KB); full output saved to ${big.file}]\n\n`,
          )
          expect(fsCalls(worker.received, "read")).toHaveLength(2)
          expect(fsCalls(worker.received, "stat")).toEqual([])

          const bigPath = EnvironmentPath.parse(big.file)!.path
          expect(yield* Environment.exists(machine.environment.files, bigPath)).toBe(true)
          yield* shell.remove(big.id)
          expect(yield* Environment.exists(machine.environment.files, bigPath)).toBe(false)
        }).pipe(Effect.provide(shellLayer()))
      }),
  )

  it.effect("surfaces mid-run worker outputError alongside the written prefix", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const failed = yield* shell.create({ command: "fill-disk", cwd: "/work", environment: machine.environment })
        yield* worker.runs[0]!.print("kept\n")
        yield* worker.runs[0]!.failOutput("No space left on device")
        yield* worker.runs[0]!.print("discarded\n")
        yield* worker.runs[0]!.exit(1)

        const failedRes = yield* shell.result(failed)
        expect(failedRes.info.exit).toBe(1)
        expect(failedRes.capture?.output).toBe(
          `kept\n\n[output file ${failed.file} stopped early: No space left on device]`,
        )
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect(
    "caps configured tool_output.max_bytes at MAX_RESULT_BYTES so oversized remote files truncate cleanly",
    () =>
      Effect.gen(function* () {
        const { machine, worker } = yield* connectWorker()
        const customConfig = Config.node.replace(
          Config.testLayer([
            new Document({
              type: "document",
              info: new Info({
                tool_output: new ConfigToolOutput.Info({
                  max_bytes: ShellCapture.MAX_RESULT_BYTES * 2,
                  max_lines: 1_000_000,
                }),
              }),
            }),
          ]),
        )

        yield* Effect.gen(function* () {
          const shell = yield* Shell.Service
          const huge = yield* shell.create({ command: "huge-output", cwd: "/work", environment: machine.environment })
          const payload = Buffer.alloc(ShellCapture.MAX_RESULT_BYTES + 32, 120)
          payload.write("HEAD_MARKER\n", 0)
          payload.write("\nTAIL_MARKER", payload.length - 12)
          yield* worker.runs[0]!.print(payload)
          yield* worker.runs[0]!.exit(0)

          const res = yield* shell.result(huge)
          expect(res.capture?.truncated).toBe(true)
          expect(res.capture?.output.startsWith("HEAD_MARKER\n")).toBe(true)
          expect(res.capture?.output.endsWith("TAIL_MARKER")).toBe(true)
          expect(fsCalls(worker.received, "read")).toHaveLength(2)
        }).pipe(Effect.provide(shellLayer([customConfig])))
      }),
  )

  it.effect("polls live shell.output in one fs.read RTT and zero RTTs once caught up after exit", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "stream", cwd: "/work", environment: machine.environment })
        const run = worker.runs[0]!

        yield* run.print("part-1\n")
        const page1 = yield* shell.output(info.id, { cursor: 0, limit: 64 })
        expect(page1).toEqual({ output: "part-1\n", cursor: 7, size: 7, truncated: false })
        expect(fsCalls(worker.received, "read")).toHaveLength(1)
        expect(fsCalls(worker.received, "stat")).toEqual([])

        yield* run.print("part-2\n")
        const page2 = yield* shell.output(info.id, { cursor: page1.cursor, limit: 64 })
        expect(page2).toEqual({ output: "part-2\n", cursor: 14, size: 14, truncated: false })
        expect(fsCalls(worker.received, "read")).toHaveLength(2)
        expect(fsCalls(worker.received, "stat")).toEqual([])

        yield* run.exit(0)
        yield* shell.wait(info.id)
        const caughtUp = yield* shell.output(info.id, { cursor: page2.cursor, limit: 64 })
        expect(caughtUp).toEqual({ output: "", cursor: 14, size: 14, truncated: false })
        expect(fsCalls(worker.received, "read")).toHaveLength(2)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect(
    "returns actual file size when probing a running or exited file-backed command at Number.MAX_SAFE_INTEGER",
    () =>
      Effect.gen(function* () {
        const { machine, worker } = yield* connectWorker()

        yield* Effect.gen(function* () {
          const shell = yield* Shell.Service
          const info = yield* shell.create({ command: "tail-probe", cwd: "/work", environment: machine.environment })
          const run = worker.runs[0]!

          expect(yield* shell.output(info.id, { cursor: Number.MAX_SAFE_INTEGER })).toEqual({
            output: "",
            cursor: 0,
            size: 0,
            truncated: false,
          })

          yield* run.print("first\nsecond")
          expect(yield* shell.output(info.id, { cursor: Number.MAX_SAFE_INTEGER })).toEqual({
            output: "",
            cursor: 12,
            size: 12,
            truncated: false,
          })
          expect(yield* shell.output(info.id, { cursor: Number.MAX_SAFE_INTEGER, limit: 0 })).toEqual({
            output: "",
            cursor: 12,
            size: 12,
            truncated: false,
          })
          expect(fsCalls(worker.received, "read").at(-1)).toMatchObject({ range: { offset: 0, length: 0 } })

          // While transiently offline on a running command, tail-seek preserves lastSize rather than MAX_SAFE_INTEGER.
          yield* worker.cut
          expect(yield* shell.output(info.id, { cursor: Number.MAX_SAFE_INTEGER })).toEqual({
            output: "",
            cursor: 12,
            size: 12,
            truncated: false,
          })
          expect(yield* shell.output(info.id, { cursor: Number.MAX_SAFE_INTEGER, limit: 0 })).toEqual({
            output: "",
            cursor: 12,
            size: 12,
            truncated: false,
          })
          yield* worker.restore

          yield* run.exit(0)
          yield* shell.wait(info.id)
          expect(yield* shell.output(info.id, { cursor: Number.MAX_SAFE_INTEGER })).toEqual({
            output: "",
            cursor: 12,
            size: 12,
            truncated: false,
          })

          // Even after the output file is deleted, tail-seek after exit reports finalBytes rather than MAX_SAFE_INTEGER.
          yield* machine.environment.files.remove(EnvironmentPath.parse(info.file)!.path)
          expect(yield* shell.output(info.id, { cursor: Number.MAX_SAFE_INTEGER })).toEqual({
            output: "",
            cursor: 12,
            size: 12,
            truncated: false,
          })
        }).pipe(Effect.provide(shellLayer()))
      }),
  )

  it.effect("preserves a mid-stream cursor and reports full cut size when an exited output file is deleted", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const line = `${"a".repeat(1023)}\n`
        const deleted = yield* shell.create({
          command: "big-deleted",
          cwd: "/work",
          environment: machine.environment,
        })
        yield* worker.runs[0]!.print(line.repeat(640))
        yield* worker.runs[0]!.exit(0)
        yield* shell.wait(deleted.id)

        const firstPage = yield* shell.output(deleted.id, { cursor: 0, limit: 10_000 })
        expect(firstPage.cursor).toBe(10_000)
        yield* machine.environment.files.remove(EnvironmentPath.parse(deleted.file)!.path)

        expect(yield* shell.output(deleted.id, { cursor: 10_000, limit: 64 })).toEqual({
          output: "",
          cursor: 10_000,
          size: 10_000,
          truncated: false,
        })
        expect(yield* shell.output(deleted.id, { cursor: 10_000, limit: 0 })).toEqual({
          output: "",
          cursor: 10_000,
          size: 655_360,
          truncated: false,
        })

        const deletedRes = yield* shell.result(deleted)
        expect(deletedRes.capture?.truncated).toBe(true)
        expect(deletedRes.capture?.output).toBe(
          `[640 KB cut; full output saved to ${deleted.file}]\n\n[output file ${deleted.file} stopped early: output file not found]`,
        )
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect(
    "pauses a mid-stream shell.output cursor across a transient disconnect and resumes without duplicating bytes",
    () =>
      Effect.gen(function* () {
        const { machine, worker } = yield* connectWorker()

        yield* Effect.gen(function* () {
          const shell = yield* Shell.Service
          const payload = "A".repeat(10_000) + "B".repeat(5_000)
          const transient = yield* shell.create({
            command: "offline-resume",
            cwd: "/work",
            environment: machine.environment,
          })
          yield* worker.runs[0]!.print(payload)
          yield* worker.runs[0]!.exit(0)
          yield* shell.wait(transient.id)

          const head = yield* shell.output(transient.id, { cursor: 0, limit: 10_000 })
          expect(head).toEqual({ output: "A".repeat(10_000), cursor: 10_000, size: 15_000, truncated: false })

          yield* worker.cut
          const offlinePoll = yield* Effect.forkChild(
            shell.output(transient.id, { cursor: head.cursor, limit: 10_000 }),
            { startImmediately: true },
          )
          yield* Effect.yieldNow
          for (const delay of ["100 millis", "200 millis", "400 millis", "800 millis"] as const) {
            yield* TestClock.adjust(delay)
            yield* Effect.yieldNow
          }
          const paused = yield* Fiber.join(offlinePoll)
          expect(paused).toEqual({ output: "", cursor: 10_000, size: 10_000, truncated: false })

          yield* worker.restore
          const rest = yield* shell.output(transient.id, { cursor: paused.cursor, limit: 10_000 })
          expect(rest).toEqual({ output: "B".repeat(5_000), cursor: 15_000, size: 15_000, truncated: false })
        }).pipe(Effect.provide(shellLayer()))
      }),
  )

  it.effect("heals fs.read across a drained worker restart right after exit", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "make", cwd: "/work", environment: machine.environment })
        yield* worker.runs[0]!.print("recovered after drain restart\n")
        yield* worker.runs[0]!.exit(0)
        yield* shell.wait(info.id)
        yield* worker.cut

        const reading = yield* Effect.forkChild(shell.result(info), { startImmediately: true })
        yield* Effect.yieldNow
        yield* TestClock.adjust("50 millis")
        yield* worker.restart
        yield* TestClock.adjust("50 millis")
        const res = yield* Fiber.join(reading)
        expect(res.capture).toEqual({ output: "recovered after drain restart\n", truncated: false })
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("reports offline read error after retry budget when machine stays disconnected", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "make", cwd: "/work", environment: machine.environment })
        yield* worker.runs[0]!.print("unreachable\n")
        yield* worker.runs[0]!.exit(0)
        yield* shell.wait(info.id)
        yield* worker.cut

        const reading = yield* Effect.forkChild(shell.result(info), { startImmediately: true })
        yield* Effect.yieldNow
        for (const delay of ["100 millis", "200 millis", "400 millis", "800 millis"] as const) {
          yield* TestClock.adjust(delay)
          yield* Effect.yieldNow
        }
        const res = yield* Fiber.join(reading)
        expect(res.capture?.output).toContain(
          `[output file ${info.file} stopped early: gpu is offline, command not sent]`,
        )
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("reports missing output file immediately without retry sleep and terminates shell.output paging", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "make", cwd: "/work", environment: machine.environment })
        yield* worker.runs[0]!.print("deleted\n")
        yield* worker.runs[0]!.exit(0)
        yield* shell.wait(info.id)
        yield* machine.environment.files.remove(EnvironmentPath.parse(info.file)!.path)

        expect(yield* shell.output(info.id, { cursor: 0, limit: 64 })).toEqual({
          output: "",
          cursor: 0,
          size: 0,
          truncated: false,
        })
        const res = yield* shell.result(info)
        expect(res.capture?.output).toContain(`[output file ${info.file} stopped early: output file not found]`)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("cancels in-flight offline retry sleep immediately when shell is removed", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "make", cwd: "/work", environment: machine.environment })
        yield* worker.runs[0]!.print("cancelled\n")
        yield* worker.runs[0]!.exit(0)
        yield* shell.wait(info.id)
        yield* worker.cut

        const reading = yield* Effect.forkChild(shell.result(info), { startImmediately: true })
        yield* Effect.yieldNow
        yield* shell.remove(info.id)
        expect((yield* Fiber.join(reading)).info.id).toBe(info.id)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("marks command lost on mid-run worker restart while preserving pre-crash output", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const crashed = yield* shell.create({ command: "make", cwd: "/work", environment: machine.environment })
        yield* worker.runs[0]!.print("before worker crash\n")
        yield* worker.restart

        const res = yield* shell.result(crashed)
        expect(res.info.status).toBe("exited")
        expect(res.capture).toEqual({
          output: "before worker crash\n",
          truncated: false,
          killed: "gpu's worker restarted, the process was lost",
        })
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("reports offline error on a running command without poisoning later reads after reconnect", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker()

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const withOutput = yield* shell.create({ command: "build-1", cwd: "/work", environment: machine.environment })
        const silent = yield* shell.create({ command: "build-2", cwd: "/work", environment: machine.environment })
        yield* worker.runs[0]!.print("written before cut\n")
        yield* worker.cut

        const offlineWithOutput = yield* shell.result(withOutput, { wait: 0 })
        expect(offlineWithOutput.info.status).toBe("running")
        expect(offlineWithOutput.capture?.output).toContain(
          `[output file ${withOutput.file} stopped early: gpu is offline, command not sent]`,
        )

        const offlineSilent = yield* shell.result(silent, { wait: 0 })
        expect(offlineSilent.info.status).toBe("running")
        expect(offlineSilent.capture?.output).toContain(
          `[output file ${silent.file} stopped early: gpu is offline, command not sent]`,
        )

        yield* worker.restore
        yield* worker.runs[0]!.exit(0)
        yield* worker.runs[1]!.exit(0)

        expect((yield* shell.result(withOutput)).capture).toEqual({
          output: "written before cut\n",
          truncated: false,
        })
        expect((yield* shell.result(silent)).capture).toEqual({
          output: "",
          truncated: false,
        })
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("keeps lazy driver scope open while file-backed command runs and releases on exit", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker("wrk_lazy_file")
      let active = 0
      let releases = 0
      const baseDriver: Environment.Driver = {
        spawner: machine.environment.spawner,
        spawnToFile: machine.environment.spawnToFile,
        overrides: machine.environment.files,
        options: { path: path.posix, shell: "sh", home: machine.environment.home },
      }
      const lazyDriver = EnvironmentDriver.lazy(
        Effect.acquireRelease(
          Effect.sync(() => {
            active++
            return baseDriver
          }),
          () =>
            Effect.sync(() => {
              active--
              releases++
            }),
        ),
        { module: "Workspace", spawnDescription: "failed to wake", options: baseDriver.options },
      )
      const lazyEnv = Environment.workspace(Workspace.ID.make("wrk_lazy_file"), lazyDriver)

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "build", cwd: "/work", environment: lazyEnv })

        expect(active).toBeGreaterThanOrEqual(1)
        const releasesBeforeExit = releases

        yield* worker.runs[0]!.print("from lazy workspace\n")
        yield* worker.runs[0]!.exit(0)
        yield* shell.wait(info.id)
        expect(active).toBe(0)
        expect(releases).toBeGreaterThan(releasesBeforeExit)

        const res = yield* shell.result(info)
        expect(res.capture).toEqual({ output: "from lazy workspace\n", truncated: false })
        expect(active).toBe(0)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("falls back to project-scoped /tmp when remote POSIX home is /", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker("gpu", { os: "linux", home: "/" })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const loc = yield* Location.Service
        const info = yield* shell.create({ command: "build", cwd: "/work", environment: machine.environment })

        const expectedPath = `/tmp/opencode-shell-${loc.project.id}/${info.id}.out`
        expect(EnvironmentPath.parse(info.file)).toEqual({ environment: machine.environment.id, path: expectedPath })
        expect(worker.runs[0]?.outputFile).toBe(expectedPath)
        yield* worker.runs[0]!.exit(0)
        yield* shell.wait(info.id)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.live("preserves knownSize on local file stores and binds local capture to host files", () =>
    Effect.gen(function* () {
      const memory = Environment.makeFiles(makeMemoryDriver())
      yield* memory.write("/partial.out", new TextEncoder().encode("0123"))

      const localStore = ShellCapture.createFileStore({
        files: memory,
        storagePath: "/partial.out",
        retry: false,
        knownSize: () => 10,
        newlines: () => undefined,
        writeError: () => undefined,
      })
      const localSlice = yield* localStore.slice(0, 10)
      expect(localSlice.bytes.toString("utf8")).toBe("0123")
      expect(localSlice.size).toBe(10)

      const remoteStore = ShellCapture.createFileStore({
        files: memory,
        storagePath: "/partial.out",
        retry: true,
        knownSize: () => 10,
        newlines: () => undefined,
        writeError: () => undefined,
      })
      const remoteSlice = yield* remoteStore.slice(0, 10)
      expect(remoteSlice.bytes.toString("utf8")).toBe("0123")
      expect(remoteSlice.size).toBe(4)

      const tmp = yield* tmpdirScoped()
      const storagePath = path.join(tmp.path, "sh_local.out")
      const mismatchedLocal = Environment.make(Environment.localID, makeMemoryDriver(), { local: true })
      const capture = yield* ShellCapture.createLocalCapture(storagePath)
      yield* capture.write(new TextEncoder().encode("host-disk\n"))
      yield* capture.dispose()

      const sliced = yield* capture.slice(0, 64)
      expect(sliced.bytes.toString("utf8")).toBe("host-disk\n")
      expect(sliced.size).toBe(10)
      expect((yield* mismatchedLocal.files.stat(storagePath).pipe(Effect.flip))._tag).toBe("Environment.NotFound")

      yield* capture.removeFile()
      expect((yield* Environment.localFiles.stat(storagePath).pipe(Effect.flip))._tag).toBe("Environment.NotFound")
    }),
  )

  // The fallback wrapper's copier relies on GNU coreutils.
  const gnuTest = process.platform === "linux" ? it.live : it.live.skip

  gnuTest("previews the real end of output past the output file's limit", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const env = yield* Effect.gen(function* () {
        const spawner = yield* ChildProcessSpawner.ChildProcessSpawner
        return {
          id: Environment.ID.make("capped"),
          local: false,
          available: true,
          path: path.posix,
          shell: "sh",
          home: Effect.succeed(tmp.path),
          files: Environment.localFiles,
          spawner,
          spawnToFile: Environment.execSpawnToFile(spawner, path.posix, { limit: 64, files: Environment.localFiles }),
        } satisfies Environment.Interface
      }).pipe(Effect.provide(LayerNode.compile(CrossSpawnSpawner.node)))
      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({
          command: "seq 1 20000; echo FINAL ERROR",
          cwd: tmp.path,
          timeout: 0,
          environment: env,
        })
        const output = (yield* shell.result(info)).capture?.output
        expect(output).toStartWith("1\n2\n3\n")
        expect(output).toEndWith(
          `19999\n20000\nFINAL ERROR\n\n[output file ${info.file} stopped early: output reached the 64 byte limit]`,
        )
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  // A remote target whose wrapper stopped the file at `limit` bytes of `output` and kept the rest from `keptFrom` on.
  const cappedEnv = (output: Buffer, limit: number, keptFrom: number) => {
    const memory = makeMemoryDriver()
    const files = Environment.makeFiles(memory)
    const spawnToFile: NonNullable<Environment.Driver["spawnToFile"]> = (input) =>
      Effect.gen(function* () {
        yield* files.write(input.outputFile, output.subarray(0, limit)).pipe(Effect.orDie)
        return {
          pid: 1,
          exit: Effect.succeed({ code: 1 }),
          kill: () => Effect.void,
          tail: {
            read: (fileSize) =>
              Effect.succeed(
                fileSize === limit ? { size: output.length, bytes: output.subarray(keptFrom) } : undefined,
              ),
            remove: Effect.void,
          },
        }
      })
    return {
      id: Environment.ID.make("segments"),
      local: false,
      available: true,
      path: path.posix,
      shell: "sh",
      home: Effect.succeed("/home/worker"),
      files,
      spawner: memory.spawner,
      spawnToFile,
    } satisfies Environment.Interface
  }
  const toolOutputConfig = (maxBytes: number) =>
    Config.node.replace(
      Config.testLayer([
        new Document({
          type: "document",
          info: new Info({ tool_output: new ConfigToolOutput.Info({ max_bytes: maxBytes, max_lines: 1_000_000 }) }),
        }),
      ]),
    )
  // A Shell that redacts the secret `CAP_SECRET`.
  const withSecret = <A, E>(secret: string, maxBytes: number, body: (shell: Shell.Interface) => Effect.Effect<A, E>) =>
    Effect.gen(function* () {
      const secrets = yield* EnvSecret.Service
      yield* secrets.set({ name: EnvSecret.Name.make("CAP_SECRET"), value: secret, scope: "global" })
      return yield* body(yield* Shell.Service)
    }).pipe(
      Effect.provide(
        AppNodeBuilder.build(LayerNode.group([Shell.node, Environment.node, Location.node, EnvSecret.node]), [
          Location.node.replace(tempLocationLayer),
          Global.node.replace(tempGlobalLayer),
          PersistentPty.node.replace(disabledPersistentPtyLayer),
          toolOutputConfig(maxBytes),
        ]),
      ),
      Effect.provideService(Flag.Overrides, "env_secrets"),
    )
  const secret = "cap_secret_Q7v2Lm9Xw4Tz8Kp3Rb6N"

  it.live("starts a kept end at a whole character after a cut inside one, and says how much was saved", () =>
    Effect.gen(function* () {
      const encode = (text: string) => Buffer.from(text, "utf8")
      // The file stops inside the first "é"; past it only the last 50 KiB are kept.
      const output = Buffer.concat([encode("start é\n"), encode("é".repeat(60_000)), encode("\nend é!\n")])
      const tailStart = output.length - 50 * 1024
      expect(output[tailStart]! & 0xc0).toBe(0x80)
      const env = cappedEnv(output, 7, tailStart)
      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "flood", cwd: "/work", timeout: 0, environment: env })
        const result = yield* shell.result(info)
        const text = result.capture?.output ?? ""
        expect(text).not.toContain("\uFFFD")
        expect(text).toStartWith("start \n\n[")
        expect(text).toContain(`; only the first 7 bytes of the output saved to ${info.file}]\n\néé`)
        expect(text).toEndWith(
          `éé\nend é!\n\n[output file ${info.file} stopped early: output reached the 7 byte limit]`,
        )
        // Paging the file leaves out the character it cuts into; following on from its end reads the kept end.
        expect(yield* shell.output(info.id)).toEqual({
          output: "start ",
          cursor: 7,
          size: output.length,
          truncated: true,
        })
        const kept = yield* shell.output(info.id, { cursor: 7, limit: 100_000 })
        expect(kept).toMatchObject({ cursor: output.length, size: output.length, truncated: true })
        expect(kept.output).not.toContain("\uFFFD")
        expect(kept.output).toEndWith("éé\nend é!\n")
      }).pipe(Effect.provide(shellLayer([toolOutputConfig(200_000)])))
    }),
  )

  it.live("pages a capped file without the part of a secret its limit cuts into", () =>
    Effect.gen(function* () {
      const output = Buffer.from(`${"before\n".repeat(20)}${secret} after\nFINAL\n`)
      // The file keeps all but the secret's last character.
      const limit = output.indexOf(secret) + secret.length - 1
      yield* withSecret(secret, 50 * 1024, (shell) =>
        Effect.gen(function* () {
          const info = yield* shell.create({
            command: "leak",
            cwd: "/work",
            timeout: 0,
            environment: cappedEnv(output, limit, limit),
          })
          yield* shell.wait(info.id)
          const whole = yield* shell.output(info.id)
          expect(whole).toMatchObject({ cursor: limit, size: output.length, truncated: true })
          let cursor = 0
          let paged = ""
          while (cursor < limit) {
            const page = yield* shell.output(info.id, { cursor, limit: 16 })
            expect(page.cursor).toBeGreaterThan(cursor)
            paged += page.output
            cursor = page.cursor
          }
          for (const text of [whole.output, paged]) {
            expect(text).toStartWith("before\n")
            expect(text).not.toContain(secret.slice(0, 8))
          }
          // Following on from the file's end, the kept end doesn't give away the secret's last character either.
          const rest = yield* shell.output(info.id, { cursor })
          expect(rest).toEqual({
            output: expect.stringMatching(/ after\nFINAL\n$/),
            cursor: output.length,
            size: output.length,
            truncated: true,
          })
          expect(rest.output).not.toContain(`${secret.at(-1)} after`)
        }),
      )
    }),
  )

  it.live("previews a kept end without the part of a secret its start cuts into, whatever the preview width", () =>
    Effect.gen(function* () {
      const kept = 50 * 1024
      const filler = (bytes: number) => "f".repeat(bytes - 1) + "\n"
      // The secret starts one byte before the kept end does, on a line too long to start the preview's end at.
      const end = `${secret.slice(1)}${filler(30_001)}${filler(kept - (secret.length - 1) - 30_001 - 6)}FINAL\n`
      const output = Buffer.from(`${filler(100_000)}${secret.slice(0, 1)}${end}`)
      const keptFrom = output.length - kept
      expect(output.subarray(keptFrom).toString().startsWith(secret.slice(1))).toBe(true)
      for (const maxBytes of [102_392, 200_000]) {
        yield* withSecret(secret, maxBytes, (shell) =>
          Effect.gen(function* () {
            const info = yield* shell.create({
              command: "leak",
              cwd: "/work",
              timeout: 0,
              environment: cappedEnv(output, 64, keptFrom),
            })
            const text = (yield* shell.result(info)).capture?.output ?? ""
            expect(text).toEndWith(
              `FINAL\n\n[output file ${info.file} stopped early: output reached the 64 byte limit]`,
            )
            expect(text).not.toContain(secret.slice(-12))
          }),
        )
      }
    }),
  )
  it.live("keeps the last bytes of local capture in a ring across many small writes", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const capture = yield* ShellCapture.createLocalCapture(path.join(tmp.path, "sh_ring.out"), 1000)
      const chunks = Array.from({ length: 20_000 }, (_, index) => Buffer.from(`${index}\n`))
      yield* Effect.forEach(chunks, (chunk) => capture.write(chunk), { discard: true })
      yield* capture.dispose()
      const output = Buffer.concat(chunks)
      const tail = yield* capture.tail!(1000)
      expect(tail?.size).toBe(output.length)
      expect(tail?.bytes.equals(output.subarray(output.length - 50 * 1024))).toBe(true)
      expect(capture.newlines()).toBe(20_000)
    }),
  )
  it.live("stops local capture at the file limit and keeps the output's counts and end past it", () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped()
      const storagePath = path.join(tmp.path, "sh_capped.out")
      const capture = yield* ShellCapture.createLocalCapture(storagePath, 8)
      const encoder = new TextEncoder()
      yield* capture.write(encoder.encode("a\nb\n"))
      expect(capture.error()).toBeUndefined()
      yield* capture.write(encoder.encode("c\nd\ne\nf\n"))
      yield* capture.write(encoder.encode("g\n"))
      yield* capture.dispose()

      expect(capture.error()).toBe("output reached the 8 byte limit")
      expect(capture.knownSize?.()).toBe(8)
      expect(capture.newlines()).toBe(7)
      const tail = yield* capture.tail!(8)
      expect(tail?.size).toBe(14)
      expect(tail?.bytes.toString("utf8")).toBe("a\nb\nc\nd\ne\nf\ng\n")
      expect((yield* capture.slice(0, 64)).bytes.toString("utf8")).toBe("a\nb\nc\nd\n")
      expect((yield* Environment.localFiles.stat(storagePath)).size).toBe(8)
    }),
  )
})
