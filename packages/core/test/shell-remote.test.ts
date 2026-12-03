import { describe, expect } from "bun:test"
import { stat } from "node:fs/promises"
import path from "node:path"
import {
  Cause,
  Deferred,
  Duration,
  Effect,
  Exit,
  Fiber,
  Layer,
  PlatformError,
  Queue,
  Sink,
  Stream,
  Tracer,
} from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { TestClock } from "effect/testing"
import { Config } from "@opencode/core/config"
import { Document, Info } from "@opencode/schema/config"
import { ConfigToolOutput } from "@opencode/schema/config/tool-output"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EnvironmentHost } from "@opencode/core/environment/host"
import { Environment, EnvironmentDriver, makeMemoryDriver } from "@opencode/core/environment/index"
import { EnvironmentPath } from "@opencode/core/environment/path"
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

  const spawned: ChildProcess.Command[] = []
  const spawner = ChildProcessSpawner.make((command) =>
    Effect.gen(function* () {
      spawned.push(command)
      const exited = yield* Deferred.make<ExitCode, CrossSpawnSpawner.KilledBySignal>()
      const stream =
        options.trapTerm === true
          ? Stream.never.pipe(Stream.interruptWhen(Deferred.await(exited).pipe(Effect.ignore)))
          : Stream.fromIterable(options.chunks ?? [Buffer.from("ok\n")])
      if (options.trapTerm !== true) yield* Deferred.succeed(exited, ExitCode(0))
      return makeHandle({
        pid: ProcessId(42),
        exitCode: Deferred.await(exited).pipe(
          Effect.mapError((signal) =>
            PlatformError.systemError({ _tag: "Unknown", module: "Test", method: "exitCode", cause: signal }),
          ),
        ),
        isRunning: Deferred.isDone(exited).pipe(Effect.map((done) => !done)),
        kill: (killOptions) =>
          Effect.gen(function* () {
            const sig = killOptions?.killSignal ?? "SIGTERM"
            options.onSignal?.(sig)
            if (!options.trapTerm || sig === "SIGKILL") {
              yield* Deferred.fail(exited, new CrossSpawnSpawner.KilledBySignal(sig as NodeJS.Signals))
            }
          }),
        stdin: Sink.drain,
        stdout: stream,
        stderr: Stream.empty,
        all: stream,
        getInputFd: () => Sink.drain,
        getOutputFd: () => Stream.empty,
        unref: Effect.succeed(Effect.void),
      })
    }),
  )

  const env: Environment.Interface = {
    id: Environment.ID.make(id),
    local: false,
    available: true,
    path: options.pathRules ?? path.posix,
    shell: "sh",
    ...(options.home !== undefined ? { home: Effect.succeed(options.home) } : {}),
    files,
    spawner,
  }
  return { env, writes, spawned }
}

const makeStreamingRemoteEnv = Effect.fnUntraced(function* (
  options: {
    readonly id?: string
    readonly pid?: number
    readonly home?: string
    readonly exitedImmediately?: boolean
    readonly wrapFiles?: (base: Environment.Files) => Environment.Files
    readonly onSpawned?: () => Effect.Effect<void>
    readonly onFinalized?: () => Effect.Effect<void>
  } = {},
) {
  const memory = makeMemoryDriver()
  const baseFiles = Environment.makeFiles(memory)
  const files = options.wrapFiles ? options.wrapFiles(baseFiles) : baseFiles
  const chunks = yield* Queue.unbounded<
    { readonly bytes: Uint8Array; readonly consumed?: Deferred.Deferred<void> },
    Cause.Done
  >()
  const exited = yield* Deferred.make<ExitCode>()
  if (options.exitedImmediately) yield* Deferred.succeed(exited, ExitCode(0))
  const stream = Stream.unfold<Deferred.Deferred<void> | undefined, Uint8Array, never, never>(
    undefined,
    (prevConsumed) =>
      Effect.gen(function* () {
        if (prevConsumed) yield* Deferred.succeed(prevConsumed, undefined)
        const next = yield* Queue.take(chunks).pipe(Effect.catchTag("Done", () => Effect.succeed(undefined)))
        return next ? ([next.bytes, next.consumed] as const) : undefined
      }),
  )
  const env: Environment.Interface = {
    id: Environment.ID.make(options.id ?? "pro"),
    local: false,
    available: true,
    path: path.posix,
    shell: "sh",
    ...(options.home !== undefined ? { home: Effect.succeed(options.home) } : {}),
    files,
    spawner: ChildProcessSpawner.make(() =>
      Effect.acquireRelease(
        Effect.succeed(
          makeHandle({
            pid: ProcessId(options.pid ?? 7),
            exitCode: Deferred.await(exited),
            isRunning: Deferred.isDone(exited).pipe(Effect.map((done) => !done)),
            kill: () => Deferred.succeed(exited, ExitCode(0)).pipe(Effect.andThen(Queue.end(chunks)), Effect.asVoid),
            stdin: Sink.drain,
            stdout: stream,
            stderr: Stream.empty,
            all: stream,
            getInputFd: () => Sink.drain,
            getOutputFd: () => Stream.empty,
            unref: Effect.succeed(Effect.void),
          }),
        ),
        () => options.onFinalized?.() ?? Effect.void,
      ).pipe(Effect.tap(() => options.onSpawned?.() ?? Effect.void)),
    ),
  }
  return {
    env,
    files,
    baseFiles,
    offer: (bytes: Uint8Array) => Queue.offer(chunks, { bytes }).pipe(Effect.asVoid),
    emit: (bytes: Uint8Array) =>
      Effect.gen(function* () {
        const consumed = yield* Deferred.make<void>()
        yield* Queue.offer(chunks, { bytes, consumed })
        yield* Deferred.await(consumed)
      }),
    end: () => Queue.end(chunks).pipe(Effect.asVoid),
    exit: (code = 0) => Deferred.succeed(exited, ExitCode(code)).pipe(Effect.asVoid),
  }
})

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

  it.live(
    "streams large remote output in bounded chunks to target.files, formats outputPath, and cleans up on remove",
    () =>
      Effect.gen(function* () {
        // 40 chunks x 16 KiB = 640 KiB (well above the 128 KiB spill & tail threshold).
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

          // Remote spawns extend the remote environment instead of wiping remote PATH/HOME.
          expect(spawned[0]?._tag === "StandardCommand" && spawned[0].options.extendEnv).toBe(true)

          // Off-Location remote output path is project-scoped under /tmp when home is absent and prefixed with target ID.
          const expectedPath = `/tmp/opencode-shell-${loc.project.id}/${info.id}.out`
          expect(info.file).toBe(EnvironmentPath.format(env.id, expectedPath))
          const parsed = EnvironmentPath.parse(info.file)
          expect(parsed).toEqual({ environment: env.id, path: expectedPath })

          const res = yield* shell.result(info)
          expect(res.info.status).toBe("exited")
          expect(res.info.exit).toBe(0)
          expect(res.capture?.truncated).toBe(true)
          expect(res.capture?.output).toContain(
            `\n\n[lines 26-615 of 640 cut (590 KB); full output saved to ${info.file}]\n\n`,
          )

          // Streaming used chunked write + append (bounded chunks, never buffering the whole 640 KiB before writing).
          const writeOps = writes.filter((w) => w.op === "write")
          const appendOps = writes.filter((w) => w.op === "append")
          expect(writeOps).toHaveLength(1)
          expect(appendOps.length).toBeGreaterThanOrEqual(3)
          expect(writes.reduce((sum, w) => sum + w.bytes, 0)).toBe(totalBytes)

          // The full output file is readable directly on the target Environment.
          const full = yield* env.files.read(parsed!.path)
          expect(full.info.size).toBe(totalBytes)
          expect(full.bytes.length).toBe(totalBytes)

          // Shell.output can read bytes from cursor 0 (before the in-memory 128 KiB tail) via target.files.
          const head = yield* shell.output(info.id, { cursor: 0, limit: 16 })
          expect(head).toEqual({ output: "a".repeat(16), cursor: 16, size: totalBytes, truncated: false })

          // Removing the command cleans up the spilled file on the target Environment.
          yield* shell.remove(info.id)
          expect(writes.some((w) => w.op === "remove" && w.path === parsed!.path)).toBe(true)
          expect(yield* Environment.exists(env.files, parsed!.path)).toBe(false)
        }).pipe(Effect.provide(shellLayer()))
      }),
  )

  it.live(
    "skips remote writes for small non-truncated output, spills lazily when truncated, and materializes background files",
    () =>
      Effect.gen(function* () {
        const small = makeRemoteEnv("pro", { chunks: [Buffer.from("hello\n")] })
        const bg = makeRemoteEnv("pro", { chunks: [Buffer.from("bg-line\n")] })
        const manyLines = makeRemoteEnv("pro", {
          chunks: [Buffer.from(Array.from({ length: 2100 }, (_, i) => `L${i + 1}\n`).join(""))],
        })

        yield* Effect.gen(function* () {
          const shell = yield* Shell.Service

          // Small non-truncated foreground command: zero remote writes, served straight from memory.
          const smallInfo = yield* shell.create({ command: "echo hello", cwd: "/repo", environment: small.env })
          const smallRes = yield* shell.result(smallInfo)
          expect(smallRes.capture).toEqual({ output: "hello\n", truncated: false })
          expect(small.writes).toEqual([])

          // Background remote command: file is materialized immediately and final bytes flushed on exit.
          const bgInfo = yield* shell.create({
            command: "echo bg-line",
            cwd: "/repo",
            metadata: { background: true },
            environment: bg.env,
          })
          yield* shell.wait(bgInfo.id)
          const bgParsed = EnvironmentPath.parse(bgInfo.file)!
          const bgRead = yield* bg.env.files.read(bgParsed.path)
          expect(Buffer.from(bgRead.bytes).toString("utf8")).toBe("bg-line\n")

          // Small byte count (< 128 KiB) but > 2000 lines (truncated): lazily spills on result().
          const truncInfo = yield* shell.create({ command: "seq 2100", cwd: "/repo", environment: manyLines.env })
          const truncRes = yield* shell.result(truncInfo)
          expect(truncRes.capture?.truncated).toBe(true)
          const truncParsed = EnvironmentPath.parse(truncInfo.file)!
          const truncRead = yield* manyLines.env.files.read(truncParsed.path)
          expect(Buffer.from(truncRead.bytes).toString("utf8")).toContain("L2100\n")
        }).pipe(Effect.provide(shellLayer()))
      }),
  )

  it.effect("flushes small background remote output to outputPath after the debounce delay while still running", () =>
    Effect.gen(function* () {
      const flushed = yield* Deferred.make<void>()
      const remote = yield* makeStreamingRemoteEnv({
        home: "/home/alice",
        wrapFiles: (base) => ({
          ...base,
          append: (file, bytes) =>
            base.append(file, bytes).pipe(Effect.tap(() => Deferred.succeed(flushed, undefined))),
        }),
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({
          command: "tail -f log",
          cwd: "/repo",
          metadata: { background: true },
          environment: remote.env,
        })
        // POSIX remote machine with home stores output under user's private home cache, not shared /tmp.
        expect(info.file).toBe(
          EnvironmentPath.format(remote.env.id, `/home/alice/.cache/opencode/shell/${info.id}.out`),
        )
        const parsed = EnvironmentPath.parse(info.file)!

        // Emit 10 bytes (< 128 KiB) while the command keeps running.
        yield* remote.emit(Buffer.from("0123456789"))
        // Before the 1s flush delay expires, bytes are still buffered in memory.
        expect(Buffer.from((yield* remote.files.read(parsed.path)).bytes).toString("utf8")).toBe("")

        // Advance TestClock past the 1s flush delay: remote file now holds the 10 bytes while still running.
        yield* TestClock.adjust("1 second")
        yield* Deferred.await(flushed)
        expect((yield* shell.get(info.id)).status).toBe("running")
        expect(Buffer.from((yield* remote.files.read(parsed.path)).bytes).toString("utf8")).toBe("0123456789")

        // Clean shutdown: finish stream and exit.
        yield* remote.end()
        yield* remote.exit(0)
        yield* shell.wait(info.id)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect(
    "materializes remote outputPath when timeout(id, 0) promotes while output is still draining after exit",
    () =>
      Effect.gen(function* () {
        // Process already exited, while stdout stream stays open draining.
        const remote = yield* makeStreamingRemoteEnv({ pid: 8, exitedImmediately: true })

        yield* Effect.gen(function* () {
          const shell = yield* Shell.Service
          const info = yield* shell.create({ command: "fast", cwd: "/repo", environment: remote.env })
          yield* remote.emit(Buffer.from("draining\n"))

          // Promote to background after exitCode resolved but before stream closed.
          yield* shell.timeout(info.id, 0)
          const parsed = EnvironmentPath.parse(info.file)!
          expect(Buffer.from((yield* remote.files.read(parsed.path)).bytes).toString("utf8")).toBe("draining\n")

          yield* remote.end()
          yield* shell.wait(info.id)
        }).pipe(Effect.provide(shellLayer()))
      }),
  )

  it.live("waits for an in-flight first spill during remove and never leaves an orphan remote file", () =>
    Effect.gen(function* () {
      const writeStarted = yield* Deferred.make<void>()
      const releaseWrite = yield* Deferred.make<void>()
      let writeCalls = 0
      const remote = yield* makeStreamingRemoteEnv({
        pid: 9,
        wrapFiles: (base) => ({
          ...base,
          write: (file, bytes) =>
            Effect.gen(function* () {
              writeCalls++
              yield* Deferred.succeed(writeStarted, undefined)
              yield* Deferred.await(releaseWrite)
              yield* base.write(file, bytes)
            }),
        }),
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "stream", cwd: "/repo", environment: remote.env })
        const parsed = EnvironmentPath.parse(info.file)!

        // Trigger the first spill (>= 128 KiB), which pauses inside files.write.
        yield* remote.offer(Buffer.alloc(128 * 1024, 65))
        yield* Deferred.await(writeStarted)
        expect(writeCalls).toBe(1)

        // Start remove concurrently while the first spill is in flight, then release the write.
        const removing = yield* Effect.forkChild(shell.remove(info.id), { startImmediately: true })
        yield* Deferred.succeed(releaseWrite, undefined)
        yield* Fiber.join(removing)

        // File must not remain on the remote machine, and no second write should have run.
        expect(writeCalls).toBe(1)
        expect(yield* Environment.exists(remote.baseFiles, parsed.path)).toBe(false)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("interrupting shell.create during spawn interrupts the manager scope without orphaning the process", () =>
    Effect.gen(function* () {
      const spawnStarted = yield* Deferred.make<void>()
      const neverFinish = yield* Deferred.make<void>()
      const scopeClosed = yield* Deferred.make<void>()
      const remote = yield* makeStreamingRemoteEnv({
        pid: 10,
        onSpawned: () => Deferred.succeed(spawnStarted, undefined).pipe(Effect.andThen(Deferred.await(neverFinish))),
        onFinalized: () => Deferred.succeed(scopeClosed, undefined).pipe(Effect.asVoid),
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
        // Interrupting create before registration must tear down the manager's spawn scope immediately.
        yield* Deferred.await(scopeClosed)
        expect(yield* shell.list()).toEqual([])
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("preserves remote flush bytes and offsets when a concurrent shell.output call is interrupted", () =>
    Effect.gen(function* () {
      const appendStarted = yield* Deferred.make<void>()
      const releaseAppend = yield* Deferred.make<void>()
      let readCalls = 0
      const remote = yield* makeStreamingRemoteEnv({
        pid: 12,
        wrapFiles: (base) => ({
          ...base,
          append: (file, bytes) =>
            Effect.gen(function* () {
              yield* Deferred.succeed(appendStarted, undefined)
              yield* Deferred.await(releaseAppend)
              yield* base.append(file, bytes)
            }),
          read: (file, options) =>
            Effect.sync(() => {
              readCalls++
            }).pipe(Effect.andThen(base.read(file, options))),
        }),
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({ command: "stream-interrupt", cwd: "/repo", environment: remote.env })
        const parsed = EnvironmentPath.parse(info.file)!
        const chunkA = Buffer.alloc(64 * 1024, 65)
        const chunkB = Buffer.alloc(64 * 1024, 66)
        const chunkC = Buffer.alloc(64 * 1024, 67)
        const chunkD = Buffer.alloc(128 * 1024, 68)

        // First 128 KiB spills via files.write; next 64 KiB evicts chunkA from tail while staying buffered in pending.
        yield* remote.emit(chunkA)
        yield* remote.emit(chunkB)
        yield* remote.emit(chunkC)

        // Reading at cursor 0 (< tailOffset) triggers an on-demand flush (files.append) on the caller fiber.
        const reading = yield* Effect.forkChild(shell.output(info.id, { cursor: 0, limit: 16 }), {
          startImmediately: true,
        })
        yield* Deferred.await(appendStarted)

        // Interrupt shell.output while files.append is in flight, then let the underlying remote append finish.
        const interrupting = yield* Effect.forkChild(Fiber.interrupt(reading), { startImmediately: true })
        yield* Deferred.succeed(releaseAppend, undefined)
        yield* Fiber.join(interrupting)
        expect(Exit.hasInterrupts(yield* Fiber.await(reading))).toBe(true)
        // Interruption took effect right after the uninterruptible flush, before files.read ran.
        expect(readCalls).toBe(0)

        // Emit another 128 KiB so chunkC is evicted from the in-memory tail and must be read from the remote file.
        yield* remote.emit(chunkD)
        yield* remote.end()
        yield* remote.exit(0)
        yield* shell.wait(info.id)

        const sliceC = yield* shell.output(info.id, { cursor: 128 * 1024, limit: 16 })
        expect(sliceC).toEqual({
          output: "C".repeat(16),
          cursor: 128 * 1024 + 16,
          size: 320 * 1024,
          truncated: false,
        })
        const full = yield* remote.baseFiles.read(parsed.path)
        expect(full.bytes.length).toBe(320 * 1024)
        expect(
          Buffer.from(full.bytes)
            .subarray(128 * 1024, 128 * 1024 + 16)
            .toString("utf8"),
        ).toBe("C".repeat(16))
        expect(
          Buffer.from(full.bytes)
            .subarray(192 * 1024, 192 * 1024 + 16)
            .toString("utf8"),
        ).toBe("D".repeat(16))
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.effect("materializes remote output and annotates background spans when background is set in metadata", () =>
    Effect.gen(function* () {
      const flushed = yield* Deferred.make<void>()
      const remote = yield* makeStreamingRemoteEnv({
        pid: 11,
        wrapFiles: (base) => ({
          ...base,
          append: (file, bytes) =>
            base.append(file, bytes).pipe(Effect.tap(() => Deferred.succeed(flushed, undefined))),
        }),
      })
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
        expect(yield* Environment.exists(remote.baseFiles, parsed.path)).toBe(true)

        yield* remote.emit(Buffer.from("hello-bg\n"))
        yield* TestClock.adjust("1 second")
        yield* Deferred.await(flushed)
        expect(Buffer.from((yield* remote.files.read(parsed.path)).bytes).toString("utf8")).toBe("hello-bg\n")
        expect((yield* shell.get(info.id)).metadata.background).toBe(true)

        yield* remote.end()
        yield* remote.exit(0)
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

  it.effect(
    "stops size drift, preserves pre-error output, and never stalls cursor when remote write or append fails",
    () =>
      Effect.gen(function* () {
        const drainOutput = (shell: Shell.Interface, id: Parameters<Shell.Interface["output"]>[0]) =>
          Effect.gen(function* () {
            let cursor = 0
            let collected = ""
            let size = 0
            for (;;) {
              const page = yield* shell.output(id, { cursor, limit: 65536 })
              size = page.size
              collected += page.output
              if (page.cursor >= page.size) return { collected, size }
              expect(page.cursor).toBeGreaterThan(cursor)
              cursor = page.cursor
            }
          })

        // Case 1: initial files.write fails on a 192 KiB chunk (only the first 128 KiB slice is accepted).
        let firstWriteCalls = 0
        let firstAppendCalls = 0
        let firstRemoveCalls = 0
        const writeFailRemote = yield* makeStreamingRemoteEnv({
          id: "pro-write-fail",
          wrapFiles: (base) => ({
            ...base,
            write: (file) =>
              Effect.sync(() => {
                firstWriteCalls++
              }).pipe(
                Effect.andThen(Effect.fail(new Environment.Failed({ path: file, cause: new Error("disk full") }))),
              ),
            append: (file, bytes) =>
              Effect.sync(() => {
                firstAppendCalls++
              }).pipe(Effect.andThen(base.append(file, bytes))),
            remove: (file) =>
              Effect.sync(() => {
                firstRemoveCalls++
              }).pipe(Effect.andThen(base.remove(file))),
          }),
        })

        // Case 2: first 128 KiB files.write succeeds, second 128 KiB files.append fails; trailing 128 KiB is ignored.
        let secondWriteCalls = 0
        let secondAppendCalls = 0
        const appendFailRemote = yield* makeStreamingRemoteEnv({
          id: "pro-append-fail",
          wrapFiles: (base) => ({
            ...base,
            write: (file, bytes) =>
              Effect.sync(() => {
                secondWriteCalls++
              }).pipe(Effect.andThen(base.write(file, bytes))),
            append: (file) =>
              Effect.sync(() => {
                secondAppendCalls++
              }).pipe(
                Effect.andThen(Effect.fail(new Environment.Failed({ path: file, cause: new Error("quota exceeded") }))),
              ),
          }),
        })

        yield* Effect.gen(function* () {
          const shell = yield* Shell.Service

          // Case 1: initial write failure
          const info1 = yield* shell.create({
            command: "emit-write-fail",
            cwd: "/repo",
            environment: writeFailRemote.env,
          })
          const blockA = Buffer.alloc(128 * 1024, 65)
          const blockB = Buffer.alloc(64 * 1024, 66)
          yield* writeFailRemote.emit(Buffer.concat([blockA, blockB]))
          yield* writeFailRemote.emit(Buffer.from("ignored-after-error\n"))
          yield* writeFailRemote.end()
          yield* writeFailRemote.exit(0)

          const res1 = yield* shell.result(info1)
          expect(firstWriteCalls).toBe(1)
          expect(firstAppendCalls).toBe(0)
          expect(res1.capture?.output).toContain(`[output file ${info1.file} stopped early: disk full]`)
          expect(res1.capture?.output).toContain("A".repeat(64))
          expect(res1.capture?.output).not.toContain("B".repeat(16))
          expect(res1.capture?.output).not.toContain("ignored-after-error")

          const drained1 = yield* drainOutput(shell, info1.id)
          expect(drained1.size).toBe(128 * 1024)
          expect(drained1.collected).toBe("A".repeat(128 * 1024))

          // Cleanup still attempts remove because the first write was attempted.
          yield* shell.remove(info1.id)
          expect(firstRemoveCalls).toBe(1)

          // Case 2: mid-stream append failure (storagePath holds [0..128 KiB), tail holds [128 KiB..256 KiB))
          const info2 = yield* shell.create({
            command: "emit-append-fail",
            cwd: "/repo",
            environment: appendFailRemote.env,
          })
          const chunkA = Buffer.alloc(128 * 1024, 65)
          const chunkB = Buffer.alloc(128 * 1024, 66)
          const chunkC = Buffer.alloc(128 * 1024, 67)
          yield* appendFailRemote.emit(chunkA)
          yield* appendFailRemote.emit(Buffer.concat([chunkB, chunkC]))
          yield* appendFailRemote.emit(Buffer.from("ignored-after-append-error\n"))
          yield* appendFailRemote.end()
          yield* appendFailRemote.exit(0)

          const res2 = yield* shell.result(info2)
          expect(secondWriteCalls).toBe(1)
          expect(secondAppendCalls).toBe(1)
          expect(res2.capture?.output).toContain(`[output file ${info2.file} stopped early: quota exceeded]`)
          expect(res2.capture?.output).toContain("B".repeat(64))
          expect(res2.capture?.output).not.toContain("C".repeat(16))
          expect(res2.capture?.output).not.toContain("ignored-after-append-error")

          // Draining across the 128 KiB storagePath/tail seam reads every pre-error byte with zero cursor stall.
          const drained2 = yield* drainOutput(shell, info2.id)
          expect(drained2.size).toBe(256 * 1024)
          expect(drained2.collected).toBe("A".repeat(128 * 1024) + "B".repeat(128 * 1024))

          // Case 3: an in-flight append triggered by shell.output fails while emit concurrently queues 128 KiB.
          // Serializing write() with lock ensures tail never evicts the unconfirmed batch before append settles.
          const appendStarted = yield* Deferred.make<void>()
          const releaseAppend = yield* Deferred.make<void>()
          const concurrentFailRemote = yield* makeStreamingRemoteEnv({
            id: "pro-concurrent-append-fail",
            wrapFiles: (base) => ({
              ...base,
              append: (file) =>
                Deferred.succeed(appendStarted, undefined).pipe(
                  Effect.andThen(Deferred.await(releaseAppend)),
                  Effect.andThen(
                    Effect.fail(new Environment.Failed({ path: file, cause: new Error("concurrent boom") })),
                  ),
                ),
            }),
          })

          const info3 = yield* shell.create({
            command: "emit-concurrent-append-fail",
            cwd: "/repo",
            environment: concurrentFailRemote.env,
          })
          // Emit two 64 KiB chunks to spill initial 128 KiB via write(), then 64 KiB into pending (size = 192 KiB, tailOffset = 64 KiB).
          yield* concurrentFailRemote.emit(Buffer.alloc(64 * 1024, 65))
          yield* concurrentFailRemote.emit(Buffer.alloc(64 * 1024, 65))
          const midChunk = Buffer.alloc(64 * 1024, 66)
          yield* concurrentFailRemote.emit(midChunk)

          // Trigger flush() immediately from shell.output(cursor: 0 < tailOffset) so append(midChunk) is in flight under lock.
          const readerFiber = yield* Effect.forkScoped(shell.output(info3.id, { cursor: 0, limit: 16 }), {
            startImmediately: true,
          })
          yield* Deferred.await(appendStarted)

          // Concurrently emit 128 KiB so pumpFiber queues and parks on capture.write's lock while append(midChunk) is in flight.
          const emitFiber = yield* Effect.forkScoped(concurrentFailRemote.emit(Buffer.alloc(128 * 1024, 67)), {
            startImmediately: true,
          })
          yield* Effect.yieldNow
          yield* Deferred.succeed(releaseAppend, undefined)
          yield* Fiber.join(readerFiber)
          yield* Fiber.join(emitFiber)
          yield* concurrentFailRemote.end()
          yield* concurrentFailRemote.exit(0)

          const res3 = yield* shell.result(info3)
          expect(res3.capture?.output).toContain(`[output file ${info3.file} stopped early: concurrent boom]`)
          expect(res3.capture?.output).not.toContain("C".repeat(16))

          const drained3 = yield* drainOutput(shell, info3.id)
          expect(drained3.size).toBe(192 * 1024)
          expect(drained3.collected).toBe("A".repeat(128 * 1024) + "B".repeat(64 * 1024))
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

  it.live("evicts remote exited commands past the retention cap and keeps their spilled files", () =>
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
        // 26th exited command evicts the oldest but keeps its spilled remote file.
        expect(yield* shell.get(first.id).pipe(Effect.flip)).toBeInstanceOf(Shell.NotFoundError)
        expect(yield* Environment.exists(env.files, firstPath)).toBe(true)
      }).pipe(Effect.provide(shellLayer()))
    }),
  )

  it.live("keeps remote spilled files across Location teardown and sweeps expired files on first spill", () =>
    Effect.gen(function* () {
      const longOutput = [Buffer.from(Array.from({ length: 2050 }, (_, i) => `line ${i}\n`).join(""))]
      const remote = makeRemoteEnv("pro", { home: "/home/alice", chunks: longOutput })
      const offline = makeRemoteEnv("broken", { home: "/home/bob", chunks: longOutput })
      const remoteDir = "/home/alice/.cache/opencode/shell"
      const expiredShell = `${remoteDir}/sh_000000000001expired.out`
      const expiredOther = `${remoteDir}/notes.out`
      const recentShell = `${remoteDir}/sh_ffffffffffffrecent.out`
      const expiredAt = Date.now() - Duration.toMillis(Shell.RETENTION) - 10_000

      // Seed an earlier spill in a first Location and verify it survives Location teardown/eviction.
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

      const quiet = yield* makeStreamingRemoteEnv({ id: "pro", home: "/home/alice", pid: 13 })
      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        // A quiet active shell whose file on disk has an expired mtime must be exempted from another shell's sweep.
        const active = yield* shell.create({ command: "sleep 60", cwd: "/repo", environment: quiet.env })
        activeShellFile = EnvironmentPath.parse(active.file)!.path
        yield* remote.env.files.write(activeShellFile, Buffer.from("active-output"))

        const first = yield* shell.create({ command: "seq 2050", cwd: "/repo", environment: sweepEnv })
        yield* shell.result(first)
        // Wait deterministically for the non-blocking first-spill age sweep to remove the expired file.
        yield* Deferred.await(expiredRemoved)

        expect(yield* Environment.exists(remote.env.files, expiredShell)).toBe(false)
        expect(yield* Environment.exists(remote.env.files, expiredOther)).toBe(true)
        expect(yield* Environment.exists(remote.env.files, recentShell)).toBe(true)
        expect(yield* Environment.exists(remote.env.files, survivedPath)).toBe(true)
        expect(yield* Environment.exists(remote.env.files, activeShellFile)).toBe(true)
        expect(statCalls).not.toContain(activeShellFile)
        expect(yield* Environment.exists(remote.env.files, EnvironmentPath.parse(first.file)!.path)).toBe(true)
        expect(listCalls).toBe(1)
        yield* quiet.end()
        yield* quiet.exit(0)
        yield* shell.wait(active.id)

        // A second spill to the same remote directory in this Location does not trigger another sweep.
        const second = yield* shell.create({ command: "seq 2050", cwd: "/repo", environment: sweepEnv })
        yield* shell.result(second)
        expect(listCalls).toBe(1)

        // A failing remote list during sweep never breaks the command or its spilled output.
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
        expect((yield* shell.result(empty)).capture).toEqual({ output: "(no output)", truncated: false })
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

  it.effect("falls back to spawner and ShellCapture when the connected worker lacks output-file capability", () =>
    Effect.gen(function* () {
      const { machine, worker } = yield* connectWorker("gpu", {
        os: "linux",
        home: "/home/worker",
        capabilities: [],
      })

      yield* Effect.gen(function* () {
        const shell = yield* Shell.Service
        const info = yield* shell.create({
          command: "legacy-build",
          cwd: "/work",
          metadata: { background: true },
          environment: machine.environment,
        })
        expect(worker.runs).toHaveLength(1)
        expect(worker.runs[0]?.outputFile).toBeUndefined()

        yield* worker.runs[0]!.print("from legacy worker\n")
        yield* worker.runs[0]!.exit(0)
        const res = yield* shell.result(info)
        expect(res.capture).toEqual({ output: "from legacy worker\n", truncated: false })
        expect(worker.emitted.some((m) => m.type === "output")).toBe(true)
        expect(fsCalls(worker.received, "write").length + fsCalls(worker.received, "append").length).toBeGreaterThan(0)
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
          output: "(no output)",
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

  it.live("preserves un-flushed knownSize on local file stores and binds local capture to localFiles", () =>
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
      const context = yield* Effect.context()
      const capture = yield* ShellCapture.createCapture(
        mismatchedLocal,
        storagePath,
        (eff) => Effect.runForkWith(context)(eff),
        () => {},
      )
      yield* capture.write(new TextEncoder().encode("host-disk\n"))
      yield* capture.finish()
      yield* capture.dispose()

      const sliced = yield* capture.slice(0, 64)
      expect(sliced.bytes.toString("utf8")).toBe("host-disk\n")
      expect(sliced.size).toBe(10)
      expect((yield* mismatchedLocal.files.stat(storagePath).pipe(Effect.flip))._tag).toBe("Environment.NotFound")

      yield* capture.removeFile()
      expect((yield* Environment.localFiles.stat(storagePath).pipe(Effect.flip))._tag).toBe("Environment.NotFound")
    }),
  )
})
