import { expect } from "bun:test"
import { Deferred, Effect, Exit, Fiber, Layer, Sink, Stream } from "effect"
import { ChildProcessSpawner } from "effect/process"
import { ExitCode, makeHandle, ProcessId } from "effect/process/ChildProcessSpawner"
import { TestClock } from "effect/testing"
import { Bus } from "@opencode/core/bus"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { Location } from "@opencode/core/location"
import { Shell } from "@opencode/core/shell"
import { Event } from "@opencode/schema/shell"
import { Global } from "@opencode/util/global"
import { isRecord } from "@opencode/util/record"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { disabledPersistentPtyLayer } from "./fixture/persistent-pty"
import { tempGlobalLayer } from "./fixture/global"
import { tempLocationLayer } from "./fixture/location"
import { drain } from "./lib/clock"
import { it } from "./lib/effect"

const neverEnding = (record: (event: string) => Effect.Effect<unknown>) =>
  AppNodeBuilder.build(Shell.node, [
    Location.node.replace(tempLocationLayer),
    Global.node.replace(tempGlobalLayer),
    Config.node.replace(Config.testLayer()),
    Environment.node.replace(
      Layer.succeed(
        Environment.Service,
        // A command that never exits or ends its output on its own, so only interruption stops its fibers.
        Environment.local(
          ChildProcessSpawner.make(() =>
            Effect.gen(function* () {
              // Releasing the spawn scope is what kills a real process.
              yield* Effect.addFinalizer(() => record("released"))
              return makeHandle({
                pid: ProcessId(1),
                exitCode: Effect.never.pipe(Effect.onInterrupt(() => record("exit watch"))),
                isRunning: Effect.succeed(true),
                kill: () => Effect.void,
                stdin: Sink.drain,
                stdout: Stream.never,
                stderr: Stream.empty,
                all: Stream.never.pipe(Stream.ensuring(record("output"))),
                getInputFd: () => Sink.drain,
                getOutputFd: () => Stream.empty,
                unref: Effect.succeed(Effect.void),
              })
            }),
          ),
        ),
      ),
    ),
    PersistentPty.node.replace(disabledPersistentPtyLayer),
  ])

it.live("closing the Location stops its running commands' fibers before it finishes closing", () =>
  Effect.gen(function* () {
    const stopped = new Set<string>()
    const info = yield* Effect.gen(function* () {
      const shell = yield* Shell.Service
      return yield* shell.create({ shell: "sh", command: "running", timeout: 0 })
    }).pipe(Effect.provide(neverEnding((event) => Effect.sync(() => stopped.add(event)))))

    expect(info.status).toBe("running")
    expect([...stopped].toSorted()).toEqual(["exit watch", "output", "released"])
  }),
)

it.live("creating a command after its Location closed is interrupted instead of waiting forever", () =>
  Effect.gen(function* () {
    const shell = yield* Shell.Service.pipe(Effect.provide(neverEnding(() => Effect.void)))
    const exit = yield* shell.create({ shell: "sh", command: "late", timeout: 0 }).pipe(Effect.exit)
    expect(Exit.hasInterrupts(exit)).toBe(true)
  }),
)

it.effect("publishes terminal timeout and stop results when an unreapable D-state child ignores SIGKILL", () =>
  Effect.gen(function* () {
    const signals: string[] = []
    const reaps: Array<Deferred.Deferred<ExitCode>> = []
    const stuckLayer = AppNodeBuilder.build(LayerNode.group([Shell.node, Bus.node, Location.node]), [
      Location.node.replace(tempLocationLayer),
      Global.node.replace(tempGlobalLayer),
      Config.node.replace(Config.testLayer()),
      Environment.node.replace(
        Layer.succeed(
          Environment.Service,
          Environment.local(
            ChildProcessSpawner.make(() =>
              Effect.gen(function* () {
                const reap = yield* Deferred.make<ExitCode>()
                reaps.push(reap)
                return makeHandle({
                  pid: ProcessId(reaps.length),
                  exitCode: Deferred.await(reap),
                  isRunning: Effect.succeed(true),
                  kill: (options) =>
                    Effect.sync(() => {
                      signals.push(String(options?.killSignal ?? "SIGTERM"))
                    }),
                  stdin: Sink.drain,
                  stdout: Stream.succeed(Buffer.from("stuck\n")),
                  stderr: Stream.empty,
                  all: Stream.concat(
                    Stream.succeed(Buffer.from("stuck\n")),
                    Stream.fromEffect(Deferred.await(reap)).pipe(Stream.drain),
                  ),
                  getInputFd: () => Sink.drain,
                  getOutputFd: () => Stream.empty,
                  unref: Effect.succeed(Effect.void),
                })
              }),
            ),
          ),
        ),
      ),
      PersistentPty.node.replace(disabledPersistentPtyLayer),
    ])

    yield* Effect.gen(function* () {
      const shell = yield* Shell.Service
      const bus = yield* Bus.Service
      const location = yield* Location.Service
      const exited: Array<{ readonly id: string; readonly status: string }> = []
      yield* bus.subscribe().pipe(
        Stream.provideService(Location.Service, location),
        Stream.runForEach((event) =>
          Effect.sync(() => {
            if (
              event.type === Event.Exited.type &&
              isRecord(event.data) &&
              typeof event.data.id === "string" &&
              typeof event.data.status === "string"
            )
              exited.push({ id: event.data.id, status: event.data.status })
          }),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )

      const timedOut = yield* shell.create({ shell: "sh", command: "stuck", timeout: 500 })
      const waiting = yield* shell.result(timedOut).pipe(Effect.forkChild({ startImmediately: true }))

      yield* drain
      expect(signals).toEqual(["SIGTERM"])
      expect((yield* shell.get(timedOut.id)).status).toBe("running")

      yield* TestClock.adjust("3 seconds")
      yield* drain
      expect(signals).toEqual(["SIGTERM", "SIGKILL"])

      yield* TestClock.adjust("3 seconds")
      yield* drain
      expect(waiting.pollUnsafe()).toBeDefined()
      const settled = yield* Fiber.join(waiting)
      expect(settled.info.status).toBe("timeout")
      expect(settled.info.time.completed).toEqual(expect.any(Number))
      expect(settled.capture?.output).toBe("stuck\n")
      expect(yield* shell.list()).toEqual([])
      expect(exited).toEqual([{ id: timedOut.id, status: "timeout" }])

      // Explicit stop on an unreapable process also settles after SIGTERM + SIGKILL grace.
      const killed = yield* shell.create({ shell: "sh", command: "hung-io", timeout: 0 })
      const awaited = yield* shell.wait(killed.id).pipe(Effect.forkChild({ startImmediately: true }))
      yield* shell.stop(killed.id, "killed")
      yield* TestClock.adjust("6 seconds")
      yield* drain
      expect(awaited.pollUnsafe()).toBeDefined()
      expect((yield* Fiber.join(awaited)).status).toBe("killed")
      expect(exited).toEqual([
        { id: timedOut.id, status: "timeout" },
        { id: killed.id, status: "killed" },
      ])

      // If the hung syscalls eventually unwind later, the already-published terminal outcomes stay idempotent.
      yield* Effect.forEach(reaps, (reap) => Deferred.succeed(reap, ExitCode(137)), { discard: true })
      yield* drain
      expect(exited).toEqual([
        { id: timedOut.id, status: "timeout" },
        { id: killed.id, status: "killed" },
      ])
      expect((yield* shell.get(timedOut.id)).status).toBe("timeout")
      expect((yield* shell.get(killed.id)).status).toBe("killed")
    }).pipe(Effect.provide(stuckLayer))
  }),
)
