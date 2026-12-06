import { describe, expect } from "bun:test"
import { posix, win32 } from "node:path"
import {
  Cause,
  Deferred,
  Effect,
  Exit,
  Fiber,
  Logger,
  PlatformError,
  Queue,
  Scheduler,
  Schema,
  Scope,
  Stream,
} from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { TestClock } from "effect/testing"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { Environment } from "../src/environment/index"
import { Frames } from "../src/machine/frames"
import { Machine } from "../src/machine/index"
import messages from "./fixture/machine-v3.json"
import { makeWorker } from "./fixture/machine-worker"
import { environmentConformance } from "./lib/environment-conformance"
import { it } from "./lib/effect"

const connected = Effect.gen(function* () {
  const machine = Machine.make(Environment.ID.make("gpu"))
  const worker = yield* makeWorker(machine)
  yield* worker.restore
  return { worker, environment: machine.environment }
})

const command = ChildProcess.make("/bin/sh", ["-c", "make"], { cwd: "/work" })
const bytes = (value: string) => new TextEncoder().encode(value)
const text = (stream: Stream.Stream<Uint8Array, PlatformError.PlatformError>) =>
  Stream.mkString(Stream.decodeText(stream))
const cause = (error: PlatformError.PlatformError) => error.reason.cause
const hello = (processes: Machine.Hello["processes"] = []): Machine.Hello => ({
  type: "hello",
  protocol: 3,
  os: "linux",
  arch: "x64",
  home: "/home/worker",
  instance: Machine.Instance.make("a"),
  processes,
})
const count = (received: ReadonlyArray<Machine.ToWorker>, type: Machine.ToWorker["type"]) =>
  received.filter((message) => message.type === type).length

describe("machine driver", () => {
  it.effect("runs a command and reports its output and exit code", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(
        ChildProcess.make("/bin/sh", ["-c", "echo hi"], { cwd: "/work", env: { K: "V", UNSET: undefined } }),
      )
      const run = worker.runs[0]
      expect([run.argv, run.cwd, run.env]).toEqual([["/bin/sh", "-c", "echo hi"], "/work", { K: "V" }])
      expect(handle.pid).toBe(ChildProcessSpawner.ProcessId(run.pid))
      yield* run.print("hi\n")
      yield* run.exit(3)
      expect(yield* text(handle.all)).toBe("hi\n")
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(3))
    }),
  )

  it.effect("delivers large output complete and in order", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      const chunks = Array.from({ length: 256 }, (_, index) => new Uint8Array(4096).fill(index))
      yield* Effect.forEach(chunks, (chunk) => worker.runs[0].print(chunk))
      yield* worker.runs[0].exit(0)
      const received = Buffer.concat(yield* Stream.runCollect(handle.all))
      expect(received.equals(Buffer.concat(chunks))).toBe(true)
    }),
  )

  it.effect("resumes output after a lost connection with no gap and no repeat", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      const run = worker.runs[0]
      yield* run.print("a")
      yield* run.print("b")
      yield* worker.cut
      yield* run.print("c")
      yield* worker.restore
      yield* run.print("d")
      yield* run.exit(2)
      expect(yield* text(handle.all)).toBe("abcd")
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(2))
      expect(count(worker.received, "start")).toBe(1)
    }),
  )

  it.effect("delivers the rest of a process that finished while disconnected", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      const run = worker.runs[0]
      yield* run.print("before ")
      yield* worker.cut
      yield* run.print("during")
      yield* run.exit(7)
      yield* worker.restore
      expect(yield* text(handle.all)).toBe("before during")
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(7))
      expect(count(worker.received, "start")).toBe(1)
    }),
  )

  it.effect("attaches again when an exit counts bytes that never arrived", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      const run = worker.runs[0]
      yield* run.print("a")
      worker.drop("home", "output")
      yield* run.print("b")
      yield* run.print("c")
      yield* run.exit(0)
      expect(yield* text(handle.all)).toBe("abc")
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
    }),
  )

  it.effect("fails at once with NotSent when there is no connection", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const environment = machine.environment
      const spawn = yield* environment.spawner.spawn(command).pipe(Effect.flip)
      expect(cause(spawn)).toBeInstanceOf(Machine.NotSent)
      expect(spawn.message).toContain("gpu is offline, command not sent")
      const read = yield* environment.files.read("/work/file").pipe(Effect.flip)
      expect(read).toBeInstanceOf(Environment.Failed)
      expect(read._tag === "Environment.Failed" && read.cause).toBeInstanceOf(Machine.NotSent)
      expect(read._tag === "Environment.Failed" && read.transient).toBe(true)

      machine.refuse({ type: "protocol-error" })
      const refused = yield* environment.files.read("/work/file").pipe(Effect.flip)
      expect(refused._tag === "Environment.Failed" && refused.transient).toBeUndefined()
    }),
  )

  it.effect("serves no connection that arrives after the machine is closed", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const worker = yield* makeWorker(machine)
      yield* worker.restore
      machine.close(new Error("gone"))
      yield* worker.restore
      expect(machine.status()._tag).toBe("Disconnected")
      expect(yield* machine.connected.pipe(Effect.flip)).toBeInstanceOf(Machine.NotSent)
      expect((yield* machine.environment.files.stat("/work").pipe(Effect.flip))._tag).toBe("Environment.Failed")
      // Nothing the dropped connection could answer was asked of it.
      expect(worker.received).toEqual([])
      yield* worker.cut
    }),
  )

  it.effect("reports NotSent when the worker never received the start", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      worker.drop("worker", "start")
      const spawn = yield* Effect.forkChild(Effect.scoped(environment.spawner.spawn(command)), {
        startImmediately: true,
      })
      yield* worker.cut
      yield* worker.restore
      expect(cause(yield* Fiber.join(spawn).pipe(Effect.flip))).toBeInstanceOf(Machine.NotSent)
      expect(worker.runs).toHaveLength(0)
      expect(count(worker.received, "start")).toBe(0)
    }),
  )

  it.effect("reports Unknown when the worker stays away past the start grace", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      worker.drop("home", "started")
      const spawn = yield* Effect.forkChild(Effect.scoped(environment.spawner.spawn(command)), {
        startImmediately: true,
      })
      yield* worker.cut
      yield* Effect.yieldNow
      yield* TestClock.adjust("15 seconds")
      const error = yield* Fiber.join(spawn).pipe(Effect.flip)
      expect(cause(error)).toBeInstanceOf(Machine.Unknown)
      expect(error.message).toContain("Lost connection to gpu. The command may or may not have started.")
      expect(worker.runs).toHaveLength(1)
    }),
  )

  it.effect("carries on when the worker comes back listing the start", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      worker.drop("home", "started")
      const spawn = yield* Effect.forkChild(environment.spawner.spawn(command), { startImmediately: true })
      yield* worker.cut
      yield* Effect.yieldNow
      yield* TestClock.adjust("10 seconds")
      yield* worker.restore
      const handle = yield* Fiber.join(spawn)
      const run = worker.runs[0]
      expect(handle.pid).toBe(ChildProcessSpawner.ProcessId(run.pid))
      yield* run.print("ok")
      yield* run.exit(0)
      expect(yield* text(handle.all)).toBe("ok")
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
      expect(count(worker.received, "start")).toBe(1)
    }),
  )

  it.effect("keeps the newest of two quick connections, with a start sent between them", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const closeFirst = yield* worker.redial
      worker.drop("home", "started")
      const spawn = yield* Effect.forkChild(environment.spawner.spawn(command), { startImmediately: true })
      const closeSecond = yield* worker.redial
      const handle = yield* Fiber.join(spawn)
      yield* closeFirst
      yield* closeSecond
      const run = worker.runs[0]
      yield* run.print("ok")
      yield* run.exit(0)
      expect(yield* text(handle.all)).toBe("ok")
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
      yield* environment.files.write("/work/newest.txt", bytes("newest"))
      expect(count(worker.received, "start")).toBe(1)
    }),
  )

  it.effect("sends a start only on the newest connection, wherever the spawn is paused", () =>
    Effect.forEach([0, 1, 2, 3], (pauses) =>
      Effect.gen(function* () {
        const machine = Machine.make(Environment.ID.make("gpu"))
        const late: Machine.ToWorker[] = []
        let replaced = false
        const dial = (send: Machine.Connection["send"]) =>
          Effect.forkChild(machine.connect({ hello: hello(), send, messages: Stream.never }), {
            startImmediately: true,
          })
        yield* dial((message) => replaced && late.push(message))
        // A scheduler that pauses the spawn every few steps, so the newer connection can arrive part-way through it.
        yield* Effect.forkChild(Effect.scoped(machine.environment.spawner.spawn(command)), {
          startImmediately: true,
        }).pipe(Effect.provideService(Scheduler.MaxOpsBeforeYield, 6))
        for (let index = 0; index < pauses; index++) yield* Effect.yieldNow
        replaced = true
        yield* dial(() => {})
        for (let index = 0; index < 50; index++) yield* Effect.yieldNow
        expect(late).toEqual([])
      }),
    ),
  )

  it.effect("ignores what a replaced connection still delivers, wherever its messages are paused", () =>
    Effect.forEach(
      Array.from({ length: 12 }, (_, index) => index),
      (pauses) =>
        Effect.gen(function* () {
          const machine = Machine.make(Environment.ID.make("gpu"))
          const messages = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>>()
          const late: Machine.ToWorker[] = []
          const started: Machine.ProcessID[] = []
          let replaced = false
          // A scheduler that pauses the connection every few steps, so the newer one can arrive between two messages.
          yield* Effect.forkChild(
            machine.connect({
              hello: hello(),
              send: (message) => {
                if (message.type === "start") started.push(message.id)
                if (replaced) late.push(message)
              },
              messages: Stream.fromQueue(messages),
            }),
            { startImmediately: true },
          ).pipe(Effect.provideService(Scheduler.MaxOpsBeforeYield, 6))
          // Never closed, so the test's end does not wait for the process to stop.
          yield* Effect.forkChild(machine.environment.spawner.spawn(command).pipe(Scope.provide(yield* Scope.make())), {
            startImmediately: true,
          })
          const id = started[0]
          // One chunk, long enough that the paused connection handles it in several steps.
          Queue.offerAllUnsafe(messages, [
            { type: "started", id, pid: 7 },
            ...Array.from({ length: 30 }, (_, offset) => ({
              type: "output" as const,
              stream: "stdout" as const,
              id,
              offset,
              data: bytes("a"),
            })),
            { type: "exit", id, bytes: 30, code: 0 },
          ])
          for (let index = 0; index < pauses; index++) yield* Effect.yieldNow
          replaced = true
          yield* Effect.forkChild(
            machine.connect({
              hello: hello([{ id, pid: 7, state: "running", bytes: 0 }]),
              send: () => {},
              messages: Stream.never,
            }),
            { startImmediately: true },
          )
          for (let index = 0; index < 50; index++) yield* Effect.yieldNow
          expect(late).toEqual([])
        }),
    ),
  )

  it.effect("fails a running process as lost when the worker restarts", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      yield* worker.runs[0].print("partial")
      yield* worker.restart
      const lost = yield* handle.exitCode.pipe(Effect.flip)
      expect(cause(lost)).toBeInstanceOf(Machine.ProcessLost)
      expect(lost.message).toContain("gpu's worker restarted, the process was lost")
      expect(cause(yield* Stream.runDrain(handle.all).pipe(Effect.flip))).toBeInstanceOf(Machine.ProcessLost)
      expect(count(worker.received, "start")).toBe(1)
    }),
  )

  it.effect("releases a process once its exit is accepted, and only then", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const finished = yield* environment.spawner.spawn(command)
      yield* environment.spawner.spawn(command)
      yield* worker.runs[0].exit(0)
      yield* finished.exitCode
      const released = worker.received.flatMap((message) => (message.type === "release" ? [message.id] : []))
      expect(released).toEqual([worker.runs[0].id])
    }),
  )

  it.effect("sends a lost release again on the next connection", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      worker.drop("worker", "release")
      yield* worker.runs[0].exit(0)
      yield* handle.exitCode
      yield* worker.cut
      yield* worker.restore
      // A worker still listing it would be told again on this connection.
      yield* worker.cut
      yield* worker.restore
      const released = worker.received.flatMap((message) => (message.type === "release" ? [message.id] : []))
      expect(released).toEqual([worker.runs[0].id])
    }),
  )

  it.effect("stops and releases a process whose scope closed while the machine was away", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const worker = yield* makeWorker(machine)
      yield* worker.restore
      const scope = yield* Scope.make()
      yield* machine.environment.spawner.spawn(command).pipe(Scope.provide(scope))
      yield* worker.cut
      yield* Scope.close(scope, Exit.void)
      yield* worker.restore
      const id = worker.runs[0].id
      expect(worker.received.slice(1)).toEqual([
        { type: "kill", id, signal: "SIGKILL" },
        { type: "release", id },
      ])
      yield* worker.cut
      yield* worker.restore
      expect((yield* machine.connected).processes).toEqual([])
    }),
  )

  it.effect("attaches to a running process it still tracks, without stopping it", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      yield* environment.spawner.spawn(command)
      yield* worker.cut
      yield* worker.restore
      expect(worker.received.map((message) => message.type)).toEqual(["start", "attach"])
    }),
  )

  it.effect("releases a process whose output is still being delivered only after its exit", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      const run = worker.runs[0]
      yield* run.print("a")
      yield* worker.cut
      yield* run.print("b")
      yield* run.exit(0)
      yield* worker.restore
      expect(yield* text(handle.all)).toBe("ab")
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
      expect(worker.received.map((message) => message.type)).toEqual(["start", "attach", "release"])
    }),
  )

  it.effect("fails a process the same worker forgot before reconnecting, without saying it restarted", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      yield* worker.cut
      worker.forget(worker.runs[0].id)
      yield* worker.restore
      const lost = yield* handle.exitCode.pipe(Effect.flip)
      expect(cause(lost)).toBeInstanceOf(Machine.ProcessLost)
      expect(lost.message).toContain("gpu's worker no longer has the process")
      expect(lost.message).not.toContain("restarted")
    }),
  )

  it.effect("fails a process at once when the worker refuses to attach to it", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      yield* worker.cut
      worker.forgetAfterHello(worker.runs[0].id)
      yield* worker.restore
      const lost = yield* handle.exitCode.pipe(Effect.flip)
      expect(cause(lost)).toBeInstanceOf(Machine.ProcessLost)
      expect(lost.message).toContain("gpu's worker refused to resume the process: unknown process")
      expect(cause(yield* Stream.runDrain(handle.all).pipe(Effect.flip))).toBeInstanceOf(Machine.ProcessLost)
      expect(count(worker.received, "kill")).toBe(1)
      expect(count(worker.received, "release")).toBe(1)
    }),
  )

  it.effect("ignores a refused kill of a process that already exited", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      worker.drop("home", "exit")
      yield* worker.runs[0].exit(3)
      const killing = yield* Effect.forkChild(handle.kill(), { startImmediately: true })
      yield* Effect.yieldNow
      expect(count(worker.received, "kill")).toBe(1)
      yield* worker.cut
      yield* worker.restore
      yield* Fiber.join(killing)
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(3))
    }),
  )

  it.effect("kills a running process and reports the signal", () =>
    Effect.gen(function* () {
      const { environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      yield* handle.kill()
      expect(yield* handle.isRunning).toBe(false)
      const killed = cause(yield* handle.exitCode.pipe(Effect.flip))
      expect(killed).toBeInstanceOf(CrossSpawnSpawner.KilledBySignal)
      expect(killed instanceof CrossSpawnSpawner.KilledBySignal && killed.signal).toBe("SIGTERM")
    }),
  )

  it.effect("sends a lost kill again on the next connection", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      worker.drop("worker", "kill")
      const killing = yield* Effect.forkChild(handle.kill(), { startImmediately: true })
      yield* worker.cut
      yield* worker.restore
      yield* Fiber.join(killing)
      expect(cause(yield* handle.exitCode.pipe(Effect.flip))).toBeInstanceOf(CrossSpawnSpawner.KilledBySignal)
      expect(count(worker.received, "start")).toBe(1)
    }),
  )

  it.effect("stops a process that ignores the first signal when its scope closes", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const scope = yield* Scope.make()
      yield* environment.spawner
        .spawn(ChildProcess.make("/bin/sh", ["-c", "make"], { cwd: "/work", forceKillAfter: "3 seconds" }))
        .pipe(Scope.provide(scope))
      worker.runs[0].traps.add("SIGTERM")
      const closing = yield* Effect.forkChild(Scope.close(scope, Exit.void), { startImmediately: true })
      yield* Effect.yieldNow
      yield* TestClock.adjust("3 seconds")
      yield* Fiber.join(closing)
      const signals = worker.received.flatMap((message) => (message.type === "kill" ? [message.signal] : []))
      expect(signals).toEqual(["SIGTERM", "SIGKILL"])
    }),
  )

  it.effect("returns from kill at once when the process already exited, even offline", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      yield* worker.runs[0].exit(0)
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
      yield* worker.cut
      yield* handle.kill()
      yield* worker.restore
      expect(count(worker.received, "kill")).toBe(0)
    }),
  )

  it.effect("replaces a connection with a newer one before the old one is seen to close", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const handle = yield* environment.spawner.spawn(command)
      const run = worker.runs[0]
      yield* run.print("a")
      worker.drop("home", "fs")
      const waiting = yield* Effect.forkChild(environment.files.stat("/work"), { startImmediately: true })
      const closeOld = yield* worker.redial
      // New work routes to the new connection right away while the same-instance old link is still draining.
      yield* run.print("b")
      yield* environment.files.write("/work/on-new.txt", bytes("new"))
      expect(waiting.pollUnsafe()).toBeUndefined()
      yield* closeOld
      const error = yield* Fiber.join(waiting).pipe(Effect.flip)
      expect(error._tag === "Environment.Failed" && error.cause).toBeInstanceOf(Machine.Unknown)
      yield* run.print("c")
      yield* run.exit(0)
      expect(yield* text(handle.all)).toBe("abc")
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
      expect(new TextDecoder().decode((yield* environment.files.read("/work/on-new.txt")).bytes)).toBe("new")
      expect([count(worker.received, "start"), count(worker.received, "fs")]).toEqual([1, 3])
    }),
  )

  it.effect("rejects inherited stdin at spawn", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      const error = yield* environment.spawner
        .spawn(ChildProcess.make("cat", [], { cwd: "/work", stdin: "inherit" }))
        .pipe(Effect.flip)
      expect(error.message).toContain("stdin is not supported on gpu")
      expect(worker.runs).toHaveLength(0)
    }),
  )

  it.effect("round-trips the file operations", () =>
    Effect.gen(function* () {
      const { environment } = yield* connected
      const files = environment.files
      yield* files.mkdir("/work/out")
      yield* files.write("/work/a.txt", bytes("hello"))
      yield* files.append("/work/a.txt", bytes(" world"))
      yield* files.append("/work/new.txt", bytes("made"))
      expect(new TextDecoder().decode((yield* files.read("/work/a.txt", { offset: 6, length: 5 })).bytes)).toBe("world")
      expect((yield* files.stat("/work/a.txt")).size).toBe(11)
      yield* files.move("/work/a.txt", "/work/out")
      expect(yield* files.list("/work/out")).toEqual([{ name: "a.txt", type: "file" }])
      expect(new TextDecoder().decode((yield* files.read("/work/new.txt")).bytes)).toBe("made")
      yield* files.remove("/work/out")
      expect(yield* files.stat("/work/out").pipe(Effect.flip)).toBeInstanceOf(Environment.NotFound)
      expect(yield* files.list("/work/new.txt").pipe(Effect.flip)).toBeInstanceOf(Environment.WrongKind)
    }),
  )

  it.effect("fails a waiting file call with Unknown as soon as the connection is lost", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected
      worker.drop("home", "fs")
      const read = yield* Effect.forkChild(environment.files.stat("/work"), { startImmediately: true })
      yield* worker.cut
      const error = yield* Fiber.join(read).pipe(Effect.flip)
      expect(error).toBeInstanceOf(Environment.Failed)
      expect(error._tag === "Environment.Failed" && error.cause).toBeInstanceOf(Machine.Unknown)
      expect(error._tag === "Environment.Failed" && error.transient).toBe(true)
    }),
  )

  it.effect("fails spawnToFile clearly on workers without output-file and sends them no start", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const legacy = yield* makeWorker(machine, undefined, {
        os: "linux",
        home: "/home/worker",
        capabilities: ["future-cap"],
      })
      yield* legacy.restore

      const unsupported = yield* Effect.flip(
        machine.environment.spawnToFile({
          command: "/bin/sh",
          args: ["-c", "echo hi"],
          cwd: "/work",
          env: {},
          outputFile: "/tmp/out.log",
        }),
      )
      expect(unsupported.message).toContain(
        "gpu's worker does not support output-file; update opencode-worker on that machine",
      )
      expect(legacy.received).toEqual([])
      expect(legacy.runs).toEqual([])
      yield* legacy.cut

      const capable = yield* makeWorker(machine, undefined, {
        os: "linux",
        home: "/home/worker",
        capabilities: ["output-file", "future-cap"],
      })
      yield* capable.restore
      const proc = yield* machine.environment.spawnToFile({
        command: "/bin/sh",
        args: ["-c", "echo hi"],
        cwd: "/work",
        env: { A: "1" },
        outputFile: "/tmp/out.log",
      })
      expect(capable.runs[0]?.outputFile).toBe("/tmp/out.log")
      yield* capable.runs[0]!.print("hi\n")
      yield* capable.runs[0]!.exit(0)
      expect(yield* proc.exit).toEqual({ code: 0, bytes: 3, lines: 1 })
      expect(capable.emitted.filter((m) => m.type === "output")).toEqual([])
      yield* capable.cut

      yield* legacy.restore
      const downgraded = yield* Effect.flip(
        machine.environment.spawnToFile({
          command: "/bin/sh",
          args: ["-c", "echo again"],
          cwd: "/work",
          env: {},
          outputFile: "/tmp/out2.log",
        }),
      )
      expect(downgraded.message).toContain("output-file")
      expect(legacy.received).toEqual([])
    }),
  )

  it.effect("reattaches file-backed processes across reconnects while running and after offline exit", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* connected

      const running = yield* environment.spawnToFile({
        command: "/bin/sh",
        args: ["-c", "build"],
        cwd: "/work",
        env: {},
        outputFile: "/tmp/run-1.out",
      })
      const first = worker.runs[0]!
      yield* first.print("a\n")
      yield* worker.cut
      yield* first.print("b\n")
      yield* worker.restore
      yield* first.exit(0)
      expect(yield* running.exit).toEqual({ code: 0, bytes: 4, lines: 2 })
      expect(worker.received.filter((m) => m.type === "attach" && m.id === first.id)).toEqual([
        { type: "attach", id: first.id, from: 0 },
      ])
      expect(worker.received.filter((m) => m.type === "release" && m.id === first.id)).toEqual([
        { type: "release", id: first.id },
      ])

      const offlineExit = yield* environment.spawnToFile({
        command: "/bin/sh",
        args: ["-c", "build-2"],
        cwd: "/work",
        env: {},
        outputFile: "/tmp/run-2.out",
      })
      const second = worker.runs[1]!
      yield* second.print("one\ntwo\n")
      yield* worker.cut
      yield* second.print("three\n")
      yield* second.failOutput("No space left on device")
      yield* second.print("ignored\n")
      yield* second.exit(2)
      yield* worker.restore
      expect(yield* offlineExit.exit).toEqual({
        code: 2,
        bytes: 14,
        lines: 3,
        outputError: "No space left on device",
      })
      expect(worker.emitted.filter((m) => m.type === "output")).toEqual([])
      expect(worker.received.filter((m) => m.type === "attach" && m.id === second.id)).toEqual([
        { type: "attach", id: second.id, from: 0 },
      ])
    }),
  )
})

describe("machine file replies", () => {
  /** A machine served one connection whose messages the test writes, recording what it sends. */
  const serving = Effect.gen(function* () {
    const machine = Machine.make(Environment.ID.make("gpu"))
    const sent: Machine.ToWorker[] = []
    const replies = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
    yield* Effect.forkChild(
      machine.connect({
        hello: hello(),
        send: (message) => void sent.push(message),
        messages: Stream.fromQueue(replies),
      }),
      { startImmediately: true },
    )
    return { machine, sent, replies }
  })

  it.effect("fails a call whose answer carries another call's result, and keeps serving", () =>
    Effect.gen(function* () {
      const link = yield* serving
      const stat = yield* Effect.forkChild(link.machine.environment.files.stat("/work"), { startImmediately: true })
      expect(link.sent).toEqual([{ type: "fs", req: 1, call: "stat", path: "/work" }])
      Queue.offerUnsafe(link.replies, { type: "fs", req: 1, ok: true, result: null })
      const error = yield* Fiber.join(stat).pipe(Effect.flip)
      expect(error).toBeInstanceOf(Environment.Failed)
      if (error instanceof Environment.Failed) expect(String(error.cause)).toContain("unexpected result")

      // One bad answer fails its own call, not the link.
      const next = yield* Effect.forkChild(link.machine.environment.files.stat("/work"), { startImmediately: true })
      Queue.offerUnsafe(link.replies, {
        type: "fs",
        req: 2,
        ok: true,
        result: { type: "directory", size: 0, mtimeMs: 0 },
      })
      expect(yield* Fiber.join(next)).toEqual({ type: "directory", size: 0, mtimeMs: 0 })
    }),
  )

  it.effect("reports a refusal the call cannot express as Failed, and the ones it can as themselves", () =>
    Effect.gen(function* () {
      const writing = yield* serving
      const write = yield* Effect.forkChild(writing.machine.environment.files.write("/work/a", bytes("x")), {
        startImmediately: true,
      })
      Queue.offerUnsafe(writing.replies, {
        type: "fs",
        req: 1,
        ok: false,
        error: { kind: "not_found", message: "gone" },
      })
      const refused = yield* Fiber.join(write).pipe(Effect.flip)
      expect(refused).toBeInstanceOf(Environment.Failed)
      if (refused instanceof Environment.Failed) expect(String(refused.cause)).toContain("gone")

      const stating = yield* serving
      const stat = yield* Effect.forkChild(stating.machine.environment.files.stat("/work"), {
        startImmediately: true,
      })
      Queue.offerUnsafe(stating.replies, {
        type: "fs",
        req: 1,
        ok: false,
        error: { kind: "not_found", message: "gone" },
      })
      expect(yield* Fiber.join(stat).pipe(Effect.flip)).toBeInstanceOf(Environment.NotFound)

      const listing = yield* serving
      const list = yield* Effect.forkChild(listing.machine.environment.files.list("/work"), {
        startImmediately: true,
      })
      Queue.offerUnsafe(listing.replies, {
        type: "fs",
        req: 1,
        ok: false,
        error: { kind: "wrong_kind", message: "a file", actual: "file" },
      })
      expect(yield* Fiber.join(list).pipe(Effect.flip)).toMatchObject({
        _tag: "Environment.WrongKind",
        actual: "file",
      })
    }),
  )
})

describe("machine update", () => {
  /** A machine served one connection whose messages the test writes, recording what it sends and logs. */
  const updatingWith = (version: string | undefined) =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const sent: Machine.ToWorker[] = []
      const busy: boolean[] = []
      const logs: unknown[] = []
      const replies = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
      yield* Effect.forkChild(
        machine
          .connect({
            hello: { ...hello(), ...(version === undefined ? {} : { version }) },
            send: (message) => void sent.push(message),
            messages: Stream.fromQueue(replies),
            busy: (value) => void busy.push(value),
          })
          .pipe(Effect.provide(Logger.layer([Logger.make((options) => void logs.push(options.message))]))),
        { startImmediately: true },
      )
      return { machine, sent, busy, logs, replies }
    })
  const updating = updatingWith("0.1.0")

  for (const state of ["downloading", "draining", "restarting", "up-to-date"] as const)
    it.effect(`returns the worker's first answer when it is ${state}`, () =>
      Effect.gen(function* () {
        const link = yield* updating
        const update = yield* Effect.forkChild(link.machine.update(), { startImmediately: true })
        expect(link.sent).toEqual([{ type: "update", req: 1, version: Machine.WORKER_VERSION, mode: "drain" }])
        Queue.offerUnsafe(link.replies, {
          type: "update",
          req: 1,
          ok: true,
          state,
          runningProcesses: 2,
          activeForwards: 1,
        })
        expect(yield* Fiber.join(update)).toEqual({
          version: Machine.WORKER_VERSION,
          state,
          runningProcesses: 2,
          activeForwards: 1,
        })
      }),
    )

  it.effect("sends the version and mode asked for, and counts the update as work in flight until answered", () =>
    Effect.gen(function* () {
      const link = yield* updating
      const update = yield* Effect.forkChild(link.machine.update({ version: "0.3.0", mode: "force" }), {
        startImmediately: true,
      })
      expect(link.sent).toEqual([{ type: "update", req: 1, version: "0.3.0", mode: "force" }])
      expect(link.busy).toEqual([false, true])
      Queue.offerUnsafe(link.replies, { type: "update", req: 1, ok: true, state: "restarting" })
      expect(yield* Fiber.join(update)).toEqual({ version: "0.3.0", state: "restarting" })
      expect(link.busy).toEqual([false, true, false])
    }),
  )

  it.effect("keeps busy true without dipping when peer-accept settles into an active peer link", () =>
    Effect.gen(function* () {
      const link = yield* updating
      const peerLink = Machine.PeerLink.make("peer-1")
      const accept = yield* Effect.forkChild(
        link.machine.peer({ type: "peer-accept", link: peerLink, key: "remote-key" }),
        { startImmediately: true },
      )
      expect(link.busy).toEqual([false, true])
      Queue.offerUnsafe(link.replies, { type: "peer", req: 1, ok: true })
      yield* Fiber.join(accept)
      expect(link.busy).toEqual([false, true])
      expect(link.machine.links().has(peerLink)).toBe(true)

      const close = yield* Effect.forkChild(link.machine.peer({ type: "peer-close", link: peerLink }), {
        startImmediately: true,
      })
      Queue.offerUnsafe(link.replies, { type: "peer", req: 2, ok: true })
      yield* Fiber.join(close)
      expect(link.busy).toEqual([false, true, false])
      expect(link.machine.links().has(peerLink)).toBe(false)
    }),
  )

  it.effect("fails with the reason a worker that refuses gives", () =>
    Effect.gen(function* () {
      const link = yield* updating
      const update = yield* Effect.forkChild(link.machine.update(), { startImmediately: true })
      Queue.offerUnsafe(link.replies, { type: "update", req: 1, ok: false, reason: "cooldown", message: "later" })
      const error = yield* Fiber.join(update).pipe(Effect.flip)
      expect(error).toBeInstanceOf(Machine.UpdateFailed)
      expect(error).toMatchObject({ reason: "cooldown", detail: "later" })
      expect(error.message).toBe("gpu's worker did not update: later")
    }),
  )

  it.effect("fails with Unknown when the connection is lost before the answer", () =>
    Effect.gen(function* () {
      const link = yield* updating
      const update = yield* Effect.forkChild(link.machine.update(), { startImmediately: true })
      Queue.endUnsafe(link.replies)
      expect(yield* Fiber.join(update).pipe(Effect.flip)).toBeInstanceOf(Machine.Unknown)
      expect(yield* link.machine.update().pipe(Effect.flip)).toBeInstanceOf(Machine.NotSent)
    }),
  )

  it.effect(
    "returns up-to-date without sending an update when version is omitted and hello is at or ahead of WORKER_VERSION, while sending an explicit rollback",
    () =>
      Effect.gen(function* () {
        for (const current of [Machine.WORKER_VERSION, "0.3.0", "0.10.0", "1.0.0"]) {
          const link = yield* updatingWith(current)
          expect(yield* link.machine.update()).toEqual({ version: current, state: "up-to-date" })
          expect(yield* link.machine.update({ mode: "force" })).toEqual({ version: current, state: "up-to-date" })
          expect(link.sent).toEqual([])
          expect(link.busy).toEqual([false])
        }

        const ahead = yield* updatingWith("0.3.0")
        const rollback = yield* Effect.forkChild(
          ahead.machine.update({ version: Machine.WORKER_VERSION, mode: "force" }),
          { startImmediately: true },
        )
        expect(ahead.sent).toEqual([{ type: "update", req: 1, version: Machine.WORKER_VERSION, mode: "force" }])
        Queue.offerUnsafe(ahead.replies, { type: "update", req: 1, ok: true, state: "downloading" })
        expect(yield* Fiber.join(rollback)).toEqual({ version: Machine.WORKER_VERSION, state: "downloading" })
      }),
  )

  it.effect("fails with unsupported UpdateFailed without sending an update when hello has no version", () =>
    Effect.gen(function* () {
      const unversioned = yield* updatingWith(undefined)
      for (const options of [undefined, { version: "0.3.0", mode: "force" as const }]) {
        const error = yield* unversioned.machine.update(options).pipe(Effect.flip)
        expect(error).toBeInstanceOf(Machine.UpdateFailed)
        expect(error).toMatchObject({ reason: "unsupported" })
        expect(error.message).toContain("worker predates remote updates")
      }
      expect(unversioned.sent).toEqual([])
      expect(unversioned.busy).toEqual([false])
      expect(unversioned.machine.status()._tag).toBe("Connected")
    }),
  )

  it.effect("fails after 30 seconds without an answer, and logs an answer that comes later", () =>
    Effect.gen(function* () {
      const link = yield* updating
      const update = yield* Effect.forkChild(link.machine.update(), { startImmediately: true })
      yield* TestClock.adjust("29 seconds")
      expect(update.pollUnsafe()).toBeUndefined()
      yield* TestClock.adjust("1 second")
      const error = yield* Fiber.join(update).pipe(Effect.flip)
      expect(error).toBeInstanceOf(Machine.UpdateTimeout)
      expect(error.message).toBe("gpu's worker did not answer the update within 30 seconds.")
      expect(link.busy).toEqual([false, true, false])
      Queue.offerUnsafe(link.replies, { type: "update", req: 1, ok: true, state: "downloading" })
      const next = yield* Effect.forkChild(link.machine.update(), { startImmediately: true })
      Queue.offerUnsafe(link.replies, { type: "update", req: 2, ok: true, state: "up-to-date" })
      expect(yield* Fiber.join(next)).toEqual({ version: Machine.WORKER_VERSION, state: "up-to-date" })
      expect(JSON.stringify(link.logs)).toContain("gpu's worker update is downloading")
    }),
  )

  it.effect("fails at once with NotSent while offline and InvalidVersion for a version that is not semver", () =>
    Effect.gen(function* () {
      const offline = Machine.make(Environment.ID.make("gpu"))
      expect(yield* offline.update().pipe(Effect.flip)).toBeInstanceOf(Machine.NotSent)
      const link = yield* updating
      for (const version of [
        "../evil",
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        "1.2.3-beta",
        " 1.2.3",
        "1..3",
        "01.2.3",
        "1.02.3",
        "1.2.03",
        "１.２.３",
      ]) {
        const error = yield* link.machine.update({ version }).pipe(Effect.flip)
        expect(error).toBeInstanceOf(Machine.InvalidVersion)
        expect(error.message).toContain(JSON.stringify(version))
      }
      expect(yield* offline.update({ version: "../evil" }).pipe(Effect.flip)).toBeInstanceOf(Machine.InvalidVersion)
      expect(link.sent).toEqual([])
    }),
  )

  it.effect("logs progress after the answer and updates no request asked for, and carries on", () =>
    Effect.gen(function* () {
      const link = yield* updating
      const update = yield* Effect.forkChild(link.machine.update(), { startImmediately: true })
      Queue.offerUnsafe(link.replies, { type: "update", req: 1, ok: true, state: "downloading" })
      // Same `req` as the answer, read straight after it: progress, not a second answer to the settled request.
      Queue.offerUnsafe(link.replies, { type: "update", req: 1, ok: false, reason: "failed", message: "disk full" })
      yield* Fiber.join(update)
      Queue.offerUnsafe(link.replies, { type: "update", req: 1, ok: true, state: "draining", runningProcesses: 1 })
      Queue.offerUnsafe(link.replies, { type: "update", req: 99, ok: true, state: "restarting" })
      Queue.offerUnsafe(link.replies, { type: "update", ok: false, reason: "failed", message: "checksum mismatch" })
      Queue.offerUnsafe(link.replies, { type: "update", ok: false })
      // Answered only once everything before it was read, so the progress above was handled.
      const next = yield* Effect.forkChild(link.machine.update(), { startImmediately: true })
      Queue.offerUnsafe(link.replies, { type: "update", req: 2, ok: true, state: "up-to-date" })
      expect(yield* Fiber.join(next)).toMatchObject({ state: "up-to-date" })
      const logged = JSON.stringify(link.logs)
      expect(logged).toContain("gpu's worker update failed: disk full")
      expect(logged).toContain("gpu's worker update is draining")
      expect(logged).toContain("gpu's worker update is restarting")
      expect(logged).toContain("gpu's worker update failed: checksum mismatch")
      expect(logged).toContain("gpu's worker update failed: no reason given")
      expect(link.machine.status()._tag).toBe("Connected")
    }),
  )
})

describe("machine stdio", () => {
  const ready = Effect.gen(function* () {
    const machine = Machine.make(Environment.ID.make("worker"))
    const worker = yield* makeWorker(machine)
    yield* worker.restore
    return { worker, environment: machine.environment }
  })

  it.effect("writes chunks with acknowledgments, splits large writes, and closes stdin", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* ready
      const handle = yield* environment.spawner.spawn(ChildProcess.make("cat", { cwd: "/work", stdin: "pipe" }))
      const large = new Uint8Array(65537).fill(65)
      yield* Stream.run(Stream.make(bytes("one"), large), handle.stdin)
      expect(worker.runs[0].input.map((data) => data.length)).toEqual([3, 65536, 1])
      expect(Buffer.concat(worker.runs[0].input)).toEqual(Buffer.concat([bytes("one"), large]))
      expect(worker.runs[0].inputClosed).toBe(true)
      const error = yield* Stream.run(Stream.make(bytes("late")), handle.stdin).pipe(Effect.flip)
      expect(error.message).toContain("Broken pipe")
      yield* worker.runs[0].exit(0)
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
    }),
  )

  it.effect("supports configured streams without closing on done", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* ready
      const writer = yield* Deferred.make<Fiber.Fiber<unknown, unknown>>()
      const handle = yield* environment.spawner.spawn(
        ChildProcess.make("cat", {
          cwd: "/work",
          stdin: {
            stream: Stream.make(bytes("stream")).pipe(
              Stream.onStart(Effect.withFiber((fiber) => Deferred.succeed(writer, fiber))),
            ),
            endOnDone: false,
          },
        }),
      )
      yield* Fiber.join(yield* Deferred.await(writer))
      expect(worker.runs[0].input).toEqual([bytes("stream")])
      expect(worker.runs[0].inputClosed).toBe(false)
      yield* worker.runs[0].exit(0)
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
    }),
  )

  it.effect("fails offline and unacknowledged input without resending after reconnect", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* ready
      const handle = yield* environment.spawner.spawn(ChildProcess.make("cat", { cwd: "/work", stdin: "pipe" }))
      worker.drop("home", "stdin")
      const writing = yield* Effect.forkChild(Stream.run(Stream.make(bytes("once"), bytes("never")), handle.stdin), {
        startImmediately: true,
      })
      expect(worker.runs[0].input).toEqual([bytes("once")])
      yield* worker.cut
      const unknown = yield* Fiber.join(writing).pipe(Effect.flip)
      expect(cause(unknown)).toBeInstanceOf(Machine.Unknown)
      expect(unknown.message).toContain("stdin operation's outcome is unknown")
      expect(cause(yield* Stream.run(Stream.make(bytes("offline")), handle.stdin).pipe(Effect.flip))).toBeInstanceOf(
        Machine.NotSent,
      )
      yield* worker.restore
      expect(count(worker.received, "stdin")).toBe(1)
      expect(count(worker.received, "start")).toBe(1)
      yield* worker.runs[0].exit(0)
      expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
    }),
  )

  it.effect("stops a process when a source stream loses an unacknowledged write", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* ready
      worker.drop("home", "stdin")
      const handle = yield* environment.spawner.spawn(
        ChildProcess.make("cat", { cwd: "/work", stdin: Stream.make(bytes("once"), bytes("never")) }),
      )
      yield* Deferred.await(worker.runs[0].inputReceived)
      expect(worker.runs[0].input).toEqual([bytes("once")])
      yield* worker.cut
      yield* worker.restore
      const killed = cause(yield* handle.exitCode.pipe(Effect.flip))
      expect(killed).toBeInstanceOf(CrossSpawnSpawner.KilledBySignal)
      expect(killed instanceof CrossSpawnSpawner.KilledBySignal && killed.signal).toBe("SIGTERM")
      expect(yield* handle.isRunning).toBe(false)
      expect(worker.received.filter((message) => message.type === "kill")).toEqual([
        { type: "kill", id: worker.runs[0].id, signal: "SIGTERM" },
      ])
      expect(count(worker.received, "stdin")).toBe(1)
    }),
  )

  for (const failure of ["closed input", "source failure"]) {
    it.effect(`keeps a process running after ${failure}`, () =>
      Effect.gen(function* () {
        const { worker, environment } = yield* ready
        const release = yield* Deferred.make<void>()
        const writer = yield* Deferred.make<Fiber.Fiber<unknown, unknown>>()
        const sourceError = PlatformError.systemError({
          _tag: "Unknown",
          module: "Test",
          method: "source",
          description: "source failed",
        })
        const handle = yield* environment.spawner.spawn(
          ChildProcess.make("cat", {
            cwd: "/work",
            stdin: Stream.fromEffect(
              Deferred.await(release).pipe(
                Effect.andThen(
                  failure === "source failure" ? Effect.fail(sourceError) : Effect.succeed(bytes("input")),
                ),
              ),
            ).pipe(Stream.onStart(Effect.withFiber((fiber) => Deferred.succeed(writer, fiber)))),
          }),
        )
        if (failure === "closed input") worker.runs[0].inputClosed = true
        yield* Deferred.succeed(release, undefined)
        const error = yield* Fiber.join(yield* Deferred.await(writer)).pipe(Effect.flip)
        if (failure === "closed input") {
          expect(error).toBeInstanceOf(PlatformError.PlatformError)
          expect(String(error)).toContain("Broken pipe")
          expect(count(worker.received, "stdin")).toBe(1)
        }
        if (failure === "source failure") expect(error).toBe(sourceError)
        expect(count(worker.received, "kill")).toBe(0)
        expect(yield* handle.isRunning).toBe(true)
        yield* worker.runs[0].print("still running")
        yield* worker.runs[0].exit(0)
        expect(yield* text(handle.stdout)).toBe("still running")
        expect(yield* handle.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
        expect(count(worker.received, "kill")).toBe(0)
      }),
    )
  }

  it.effect("the first output view allows its streams and rejects the other view", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* ready
      for (const view of ["separate", "merged"]) {
        const handle = yield* environment.spawner.spawn(command)
        const run = worker.runs[worker.runs.length - 1]
        yield* run.print("out")
        yield* run.print("err", "stderr")
        yield* run.exit(0)
        if (view === "separate") {
          expect(yield* text(handle.stdout)).toBe("out")
          expect(yield* text(handle.stderr)).toBe("err")
        }
        if (view === "merged") expect(yield* text(handle.all)).toBe("outerr")
        for (const rejected of view === "separate" ? [handle.all] : [handle.stdout, handle.stderr]) {
          const error = yield* text(rejected).pipe(Effect.flip)
          expect(error.reason._tag).toBe("BadArgument")
          expect(error.reason.description).toBe("read either all, or stdout and stderr, not both")
        }
      }
    }),
  )

  it.effect("keeps stream marks when replaying from a shared offset", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* ready
      const handle = yield* environment.spawner.spawn(command)
      const out = yield* Effect.forkChild(text(handle.stdout), { startImmediately: true })
      const err = yield* Effect.forkChild(text(handle.stderr), { startImmediately: true })
      yield* worker.runs[0].print("out")
      yield* worker.runs[0].print("err", "stderr")
      yield* worker.cut
      yield* worker.runs[0].print("offline-error", "stderr")
      yield* worker.runs[0].print("offline-out")
      yield* worker.restore
      yield* worker.runs[0].exit(0)
      expect(yield* Fiber.join(out)).toBe("outoffline-out")
      expect(yield* Fiber.join(err)).toBe("erroffline-error")
      expect(worker.received.filter((message) => message.type === "attach")).toEqual([
        { type: "attach", id: worker.runs[0].id, from: 6 },
      ])
    }),
  )

  it.effect("all keeps worker read order across reconnects", () =>
    Effect.gen(function* () {
      const { worker, environment } = yield* ready
      const handle = yield* environment.spawner.spawn(command)
      const all = yield* Effect.forkChild(text(handle.all), { startImmediately: true })
      yield* worker.runs[0].print("one", "stderr")
      yield* worker.runs[0].print("two")
      yield* worker.cut
      yield* worker.runs[0].print("three", "stderr")
      yield* worker.restore
      yield* worker.runs[0].exit(0)
      expect(yield* Fiber.join(all)).toBe("onetwothree")
    }),
  )
})

describe("machine wire", () => {
  it.effect("matches the shared v3 messages and requires explicit stdio fields", () =>
    Effect.sync(() => {
      for (const message of messages.to_worker)
        expect(
          Schema.encodeSync(Schema.fromJsonString(Machine.ToWorker))(
            Schema.decodeUnknownSync(Machine.ToWorker)(message),
          ),
        ).toBe(JSON.stringify(message))
      for (const message of messages.from_worker)
        expect(
          Schema.encodeSync(Schema.fromJsonString(Machine.FromWorker))(
            Schema.decodeUnknownSync(Machine.FromWorker)(message),
          ),
        ).toBe(JSON.stringify(message))
      expect(() =>
        Schema.decodeUnknownSync(Machine.ToWorker)({ type: "start", id: "p", argv: ["cat"], cwd: "/", env: {} }),
      ).toThrow()
      expect(() =>
        Schema.decodeUnknownSync(Machine.FromWorker)({ type: "output", id: "p", offset: 0, data: "" }),
      ).toThrow()
      expect(() => Schema.decodeUnknownSync(Machine.Hello)({ ...hello(), protocol: 1 })).toThrow()
    }),
  )

  it.effect("reads a Windows worker's hello, and a hello that names no shell as a POSIX sh", () =>
    Effect.sync(() => {
      const decode = Schema.decodeUnknownSync(Machine.Hello)
      for (const home of ["C:\\Users\\worker", "C:/Users/worker", "\\\\server\\share\\worker"])
        expect(decode({ ...hello(), os: "win32", home, shell: "pwsh" })).toMatchObject({ home, shell: "pwsh" })
      // A UNC home names its share: `\\\\server` alone is no directory.
      for (const home of ["Users\\worker", "C:Users", "~/worker", "", "\\\\", "\\\\server", "\\\\server\\"])
        expect(() => decode({ ...hello(), home })).toThrow()

      const windows = Machine.rules(decode({ ...hello(), os: "win32", home: "C:\\Users\\worker", shell: "pwsh" }))
      expect(windows.path).toBe(win32)
      expect(windows.shell).toBe("pwsh")
      expect(windows.caseInsensitive).toBe(true)
      expect(Machine.rules({ os: "darwin" }).caseInsensitive).toBe(true)
      const v3 = decode(hello())
      expect(Object.hasOwn(v3, "shell")).toBe(false)
      expect(Machine.rules(v3).path).toBe(posix)
      expect(Machine.rules(v3).shell).toBe("sh")
      expect(Machine.rules(v3).caseInsensitive).toBe(false)
    }),
  )

  it.effect("takes its path rules and shell from each hello and keeps them while offline", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("win"))
      // Taken before the worker first connects, as a session's working directory may hold it.
      const environment = machine.environment
      expect([environment.path === posix, environment.shell, environment.caseInsensitive]).toEqual([
        true,
        "sh",
        undefined,
      ])
      const serve = (served: Machine.Hello) =>
        Effect.forkChild(machine.connect({ hello: served, send: () => {}, messages: Stream.never }), {
          startImmediately: true,
        })

      const windows = yield* serve({ ...hello(), os: "win32", home: "C:\\Users\\worker", shell: "pwsh" })
      expect([environment.path === win32, environment.shell, environment.caseInsensitive]).toEqual([true, "pwsh", true])
      expect(yield* environment.home!).toBe("C:\\Users\\worker")
      yield* Fiber.interrupt(windows)
      expect([environment.path === win32, environment.shell, environment.caseInsensitive]).toEqual([true, "pwsh", true])
      expect(yield* environment.home!.pipe(Effect.flip)).toBeInstanceOf(Machine.NotSent)

      const linux = yield* serve(hello())
      expect([environment.path === posix, environment.shell, environment.caseInsensitive]).toEqual([true, "sh", false])
      yield* Fiber.interrupt(linux)
    }),
  )

  it.effect("reads a hello's version and writes it after the links, as the worker does", () =>
    Effect.sync(() => {
      const versioned = Schema.decodeUnknownSync(Machine.Hello)({
        ...hello(),
        links: ["l1"],
        version: "0.2.0",
      })
      expect(versioned.version).toBe("0.2.0")
      expect(Schema.encodeSync(Schema.fromJsonString(Machine.Hello))(versioned)).toEndWith(
        '"processes":[],"links":["l1"],"version":"0.2.0"}',
      )
      expect(Object.hasOwn(Schema.decodeUnknownSync(Machine.Hello)(hello()), "version")).toBe(false)
    }),
  )

  it.effect("matches the worker's update and hello-refused messages byte for byte", () =>
    Effect.sync(() => {
      const toWorker = Schema.fromJsonString(Machine.ToWorker)
      const fromWorker = Schema.fromJsonString(Machine.FromWorker)
      const same = <T>(schema: Schema.Codec<T, string>, json: string) =>
        expect(Schema.encodeSync(schema)(Schema.decodeUnknownSync(schema)(json))).toBe(json)
      for (const json of [
        '{"type":"update","version":"0.3.0"}',
        '{"type":"update","req":4,"version":"0.3.0","mode":"force"}',
        '{"type":"hello-refused","reason":"protocol","minProtocol":3,"maxProtocol":4,"recommendedVersion":"0.3.0"}',
        '{"type":"hello-refused","reason":"busy"}',
      ])
        same(toWorker, json)
      for (const json of [
        '{"type":"update","req":4,"ok":true,"state":"draining","runningProcesses":2,"activeForwards":0}',
        '{"type":"update","ok":false,"reason":"cooldown","message":"later"}',
        '{"type":"update","req":1,"ok":true,"state":"up-to-date","runningProcesses":0,"activeForwards":0}',
      ])
        same(fromWorker, json)
      expect(Schema.encodeSync(toWorker)({ type: "update", req: 4, version: "0.3.0", mode: "drain" })).toBe(
        '{"type":"update","req":4,"version":"0.3.0","mode":"drain"}',
      )
      for (const bad of [
        { type: "update", version: "0.3.0", mode: "now" },
        { type: "update", version: "../evil" },
        { type: "update", version: "01.2.3" },
        { type: "update", version: "1.02.3" },
        { type: "update", version: "1.2.03" },
        { type: "update", req: -1, version: "0.3.0" },
        { type: "hello-refused", reason: "protocol", recommendedVersion: "latest" },
        { type: "hello-refused", reason: "protocol", recommendedVersion: "00.1.0" },
        { type: "hello-refused" },
      ])
        expect(() => Schema.decodeUnknownSync(Machine.ToWorker)(bad)).toThrow()
      for (const bad of [
        { type: "update", req: 1, ok: true, state: "done" },
        { type: "update", req: 1, ok: true, runningProcesses: -1 },
        { type: "update", req: 1 },
      ])
        expect(() => Schema.decodeUnknownSync(Machine.FromWorker)(bad)).toThrow()
      for (const version of ["0.0.0", "0.2.0", "10.20.30", Machine.WORKER_VERSION])
        expect(Schema.is(Machine.Version)(version)).toBe(true)
    }),
  )

  it.effect("encodes bytes as base64 and decodes them back", () =>
    Effect.sync(() => {
      const id = Machine.ProcessID.make("p1")
      const output: Machine.FromWorker = { type: "output", id, offset: 0, stream: "stdout", data: bytes("hi") }
      const write: Machine.ToWorker = { type: "fs", req: 7, call: "write", path: "/a", bytes: bytes("hi") }
      const failed: Machine.FromWorker = { type: "failed", id, request: "attach", message: "unknown process" }
      const release: Machine.ToWorker = { type: "release", id }
      const json = JSON.parse(JSON.stringify(Schema.encodeSync(Machine.FromWorker)(output)))
      expect(json).toEqual({ type: "output", id: "p1", offset: 0, stream: "stdout", data: "aGk=" })
      expect(Schema.decodeUnknownSync(Machine.FromWorker)(json)).toEqual(output)
      expect(Schema.encodeSync(Machine.ToWorker)(write)).toEqual({ ...write, bytes: "aGk=" })
      expect(Schema.decodeUnknownSync(Machine.ToWorker)({ ...write, bytes: "aGk=" })).toEqual(write)
      expect(Schema.decodeUnknownSync(Machine.FromWorker)(JSON.parse(JSON.stringify(failed)))).toEqual(failed)
      expect(Schema.decodeUnknownSync(Machine.ToWorker)(JSON.parse(JSON.stringify(release)))).toEqual(release)
      expect(() => Schema.decodeUnknownSync(Machine.FromWorker)({ ...failed, request: "release" })).toThrow()
    }),
  )

  it.effect("fails oversized files.write and files.append before queuing so the machine link stays alive", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const worker = yield* makeWorker(machine)
      yield* worker.restore
      const files = machine.environment.files

      const oversized = new Uint8Array(Math.floor((Frames.MAX_MESSAGE * 3) / 4) + 1)
      const writeErr = yield* files.write("/huge.bin", oversized).pipe(Effect.flip)
      expect(writeErr).toBeInstanceOf(Environment.Failed)
      expect(String(writeErr.cause)).toContain("exceeds maximum message size")

      const appendErr = yield* files.append("/huge.bin", oversized).pipe(Effect.flip)
      expect(appendErr).toBeInstanceOf(Environment.Failed)

      // Invalid read range fails that single RPC cleanly without tearing down the link.
      const rangeErr = yield* files.read("/ok.txt", { offset: -1, length: 4 }).pipe(Effect.flip)
      expect(rangeErr).toBeInstanceOf(Environment.Failed)

      // The link remained online and serves subsequent RPCs normally.
      yield* files.write("/ok.txt", bytes("still-alive"))
      expect((yield* files.read("/ok.txt")).bytes).toEqual(bytes("still-alive"))
    }),
  )

  it.effect(
    "enforces integer and non-negative bounds on wire.ts numeric fields while allowing negative exit codes",
    () =>
      Effect.sync(() => {
        const id = Machine.ProcessID.make("p1")
        // Valid 0 values and negative exit codes still decode/encode cleanly.
        expect(Schema.decodeUnknownSync(Machine.FromWorker)({ type: "exit", id, bytes: 0, code: -1 })).toEqual({
          type: "exit",
          id,
          bytes: 0,
          code: -1,
        })
        expect(
          Schema.decodeUnknownSync(Machine.ToWorker)({
            type: "fs",
            req: 0,
            call: "read",
            path: "/a",
            range: { offset: 0, length: 0 },
          }),
        ).toEqual({
          type: "fs",
          req: 0,
          call: "read",
          path: "/a",
          range: { offset: 0, length: 0 },
        })

        // NaN, Infinity, floats, and negative unsigned fields fail schema validation before hitting the wire.
        const invalidToWorker: unknown[] = [
          { type: "fs", req: 1.5, call: "stat", path: "/a" },
          { type: "fs", req: -1, call: "stat", path: "/a" },
          { type: "fs", req: Number.NaN, call: "stat", path: "/a" },
          { type: "fs", req: Number.POSITIVE_INFINITY, call: "stat", path: "/a" },
          { type: "fs", req: 1, call: "read", path: "/a", range: { offset: -1, length: 10 } },
          { type: "fs", req: 1, call: "read", path: "/a", range: { offset: 0, length: 1.5 } },
          { type: "attach", id, from: -1 },
          { type: "stdin", id, req: 1.2, data: null },
        ]
        for (const bad of invalidToWorker) {
          expect(() => Schema.decodeUnknownSync(Machine.ToWorker)(bad)).toThrow()
          expect(() => Schema.encodeSync(Machine.ToWorker)(bad as Machine.ToWorker)).toThrow()
        }

        const invalidFromWorker: unknown[] = [
          { type: "started", id, pid: -1 },
          { type: "started", id, pid: 1.5 },
          { type: "output", id, offset: -1, stream: "stdout", data: "aGk=" },
          { type: "exit", id, bytes: -1, code: 0 },
          { type: "exit", id, bytes: 0, code: 1.5 },
          { type: "exit", id, bytes: 0, code: 0, lines: -1 },
          { type: "exit", id, bytes: 0, code: 0, lines: 1.5 },
          { type: "fs", req: 1, ok: true, result: { type: "file", size: -1, mtimeMs: 0 } },
          { type: "fs", req: 1, ok: true, result: { type: "file", size: 1, mtimeMs: Number.NaN } },
        ]
        for (const bad of invalidFromWorker) {
          expect(() => Schema.decodeUnknownSync(Machine.FromWorker)(bad)).toThrow()
        }
      }),
  )

  it.effect("round-trips output-file wire fields byte for byte on protocol 3", () =>
    Effect.sync(() => {
      const toWorker = Schema.fromJsonString(Machine.ToWorker)
      const fromWorker = Schema.fromJsonString(Machine.FromWorker)
      const same = <T>(schema: Schema.Codec<T, string>, json: string) =>
        expect(Schema.encodeSync(schema)(Schema.decodeUnknownSync(schema)(json))).toBe(json)

      same(
        toWorker,
        '{"type":"start","id":"p1","argv":["/bin/sh","-c","make"],"cwd":"/work","env":{"CI":"1"},"stdin":false,"outputFile":"/tmp/sh_1.out"}',
      )
      for (const json of [
        '{"type":"hello","protocol":3,"os":"linux","arch":"x64","home":"/home/worker","instance":"i1","processes":[],"version":"0.2.0","capabilities":["output-file","future-cap"]}',
        '{"type":"exit","id":"p1","bytes":128,"code":0,"lines":4}',
        '{"type":"exit","id":"p1","bytes":64,"code":1,"lines":2,"outputError":"No space left on device"}',
        '{"type":"exit","id":"p1","bytes":10,"code":null,"signal":"SIGTERM","lines":1,"outputError":"disk full"}',
      ])
        same(fromWorker, json)

      expect(Object.hasOwn(Schema.decodeUnknownSync(Machine.Hello)(hello()), "capabilities")).toBe(false)
    }),
  )

  it.effect("drains in-flight RPCs on the previous link after a same-instance replacement while routing new calls to current", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const firstQueue = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
      const secondQueue = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
      const firstSent: Machine.ToWorker[] = []
      const secondSent: Machine.ToWorker[] = []
      const firstBusy: boolean[] = []
      const secondBusy: boolean[] = []

      const first = yield* Effect.forkChild(
        machine.connect({
          hello: hello(),
          send: (message) => void firstSent.push(message),
          messages: Stream.fromQueue(firstQueue),
          busy: (value) => void firstBusy.push(value),
        }),
        { startImmediately: true },
      )

      const oldStat = yield* Effect.forkChild(machine.environment.files.stat("/old"), { startImmediately: true })
      expect(firstSent).toHaveLength(1)
      const oldReq = firstSent[0].type === "fs" ? firstSent[0].req : -1

      // Same worker instance switches transport while /old is still in flight on `first`.
      const second = yield* Effect.forkChild(
        machine.connect({
          hello: hello(),
          send: (message) => void secondSent.push(message),
          messages: Stream.fromQueue(secondQueue),
          busy: (value) => void secondBusy.push(value),
        }),
        { startImmediately: true },
      )
      expect(secondBusy).toEqual([true])
      expect(oldStat.pollUnsafe()).toBeUndefined()
      expect(first.pollUnsafe()).toBeUndefined()

      // New RPCs immediately route to `second`.
      const newStat = yield* Effect.forkChild(machine.environment.files.stat("/new"), { startImmediately: true })
      expect(secondSent).toHaveLength(1)
      const newReq = secondSent[0].type === "fs" ? secondSent[0].req : -1
      Queue.offerUnsafe(secondQueue, {
        type: "fs",
        req: newReq,
        ok: true,
        result: { type: "file", size: 7, mtimeMs: 1 },
      })
      expect(yield* Fiber.join(newStat)).toEqual({ type: "file", size: 7, mtimeMs: 1 })

      // Reply for `/old` arrives on `first`: settles oldStat, ends `first` cleanly, and keeps `second` connected.
      Queue.offerUnsafe(firstQueue, {
        type: "fs",
        req: oldReq,
        ok: true,
        result: { type: "file", size: 42, mtimeMs: 2 },
      })
      expect(yield* Fiber.join(oldStat)).toEqual({ type: "file", size: 42, mtimeMs: 2 })
      yield* Fiber.join(first)
      expect(second.pollUnsafe()).toBeUndefined()
      expect(secondBusy).toEqual([true, false])
      expect(machine.status()._tag).toBe("Connected")

      Queue.endUnsafe(secondQueue)
      yield* Fiber.join(second)
    }),
  )

  it.effect("fails unanswered RPCs on a draining link after 5 seconds without disconnecting the current link", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const firstQueue = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
      const secondQueue = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
      const secondSent: Machine.ToWorker[] = []

      const first = yield* Effect.forkChild(
        machine.connect({
          hello: hello(),
          send: () => {},
          messages: Stream.fromQueue(firstQueue),
        }),
        { startImmediately: true },
      )
      const oldStat = yield* Effect.forkChild(machine.environment.files.stat("/stuck"), { startImmediately: true })

      const second = yield* Effect.forkChild(
        machine.connect({
          hello: hello(),
          send: (message) => void secondSent.push(message),
          messages: Stream.fromQueue(secondQueue),
        }),
        { startImmediately: true },
      )
      yield* Effect.yieldNow

      yield* TestClock.adjust("4999 millis")
      expect(oldStat.pollUnsafe()).toBeUndefined()
      expect(first.pollUnsafe()).toBeUndefined()

      yield* TestClock.adjust("1 millis")
      const error = yield* Fiber.join(oldStat).pipe(Effect.flip)
      expect(error._tag === "Environment.Failed" && error.cause).toBeInstanceOf(Machine.Unknown)
      yield* Fiber.join(first)
      expect(second.pollUnsafe()).toBeUndefined()
      expect(machine.status()._tag).toBe("Connected")

      // `second` continues serving RPCs after `first` timed out.
      const probe = yield* Effect.forkChild(machine.environment.files.stat("/after"), { startImmediately: true })
      const probeReq = secondSent[0]?.type === "fs" ? secondSent[0].req : -1
      Queue.offerUnsafe(secondQueue, {
        type: "fs",
        req: probeReq,
        ok: true,
        result: { type: "file", size: 1, mtimeMs: 3 },
      })
      expect(yield* Fiber.join(probe)).toEqual({ type: "file", size: 1, mtimeMs: 3 })
      Queue.endUnsafe(secondQueue)
      yield* Fiber.join(second)
    }),
  )

  it.effect("fails previous pending RPCs immediately when a restarted worker instance connects", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const firstQueue = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
      const secondQueue = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()

      const first = yield* Effect.forkChild(
        machine.connect({
          hello: hello(),
          send: () => {},
          messages: Stream.fromQueue(firstQueue),
        }),
        { startImmediately: true },
      )
      const oldStat = yield* Effect.forkChild(machine.environment.files.stat("/old"), { startImmediately: true })

      const second = yield* Effect.forkChild(
        machine.connect({
          hello: { ...hello(), instance: Machine.Instance.make("restarted") },
          send: () => {},
          messages: Stream.fromQueue(secondQueue),
        }),
        { startImmediately: true },
      )

      const error = yield* Fiber.join(oldStat).pipe(Effect.flip)
      expect(error._tag === "Environment.Failed" && error.cause).toBeInstanceOf(Machine.Unknown)
      yield* Fiber.join(first)
      expect(second.pollUnsafe()).toBeUndefined()
      Queue.endUnsafe(secondQueue)
      yield* Fiber.join(second)
    }),
  )

  it.effect("does not report busy on a draining link while reconciling missing processes", () =>
    Effect.gen(function* () {
      const machine = Machine.make(Environment.ID.make("gpu"))
      const firstQueue = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
      const secondQueue = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
      const firstSent: Machine.ToWorker[] = []
      const firstBusy: boolean[] = []
      const secondBusy: boolean[] = []

      const first = yield* Effect.forkChild(
        machine.connect({
          hello: hello(),
          send: (message) => void firstSent.push(message),
          messages: Stream.fromQueue(firstQueue),
          busy: (value) => void firstBusy.push(value),
        }),
        { startImmediately: true },
      )

      const started = yield* Effect.forkChild(machine.environment.spawner.spawn(command), { startImmediately: true })
      const startMsg = firstSent.find((message) => message.type === "start")
      expect(startMsg?.type).toBe("start")
      if (startMsg?.type === "start") {
        Queue.offerUnsafe(firstQueue, { type: "started", id: startMsg.id, pid: 100 })
      }
      const handle = yield* Fiber.join(started)
      const oldStat = yield* Effect.forkChild(machine.environment.files.stat("/old"), { startImmediately: true })
      const statMsg = firstSent.find((message) => message.type === "fs")
      const oldReq = statMsg?.type === "fs" ? statMsg.req : -1
      // Reset busy state tracking before replacement: `first` must not receive any callback while reconciling.
      const beforeReplace = firstBusy.length

      // Same-instance reconnect without listing the running process deletes it during reconciliation while `first` drains.
      const second = yield* Effect.forkChild(
        machine.connect({
          hello: hello(),
          send: () => {},
          messages: Stream.fromQueue(secondQueue),
          busy: (value) => void secondBusy.push(value),
        }),
        { startImmediately: true },
      )

      expect(firstBusy.slice(beforeReplace)).toEqual([])
      expect(secondBusy).toEqual([true])
      expect(cause(yield* handle.exitCode.pipe(Effect.flip))).toBeInstanceOf(Machine.ProcessLost)

      Queue.offerUnsafe(firstQueue, {
        type: "fs",
        req: oldReq,
        ok: true,
        result: { type: "file", size: 9, mtimeMs: 1 },
      })
      expect(yield* Fiber.join(oldStat)).toEqual({ type: "file", size: 9, mtimeMs: 1 })
      yield* Fiber.join(first)
      expect(firstBusy.slice(beforeReplace)).toEqual([])
      expect(secondBusy).toEqual([true, false])
      Queue.endUnsafe(secondQueue)
      yield* Fiber.join(second)
    }),
  )
})

environmentConformance("machine environment", () =>
  Effect.gen(function* () {
    const scope = yield* Scope.make()
    const machine = Machine.make(Environment.ID.make("gpu"))
    const worker = yield* makeWorker(machine).pipe(Scope.provide(scope))
    yield* worker.restore
    return {
      files: machine.environment.files,
      root: `/workspace-${crypto.randomUUID()}`,
      symlink: worker.files.symlink,
      dispose: Scope.close(scope, Exit.void),
    }
  }),
)
