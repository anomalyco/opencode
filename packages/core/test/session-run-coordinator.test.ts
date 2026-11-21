import { describe, expect } from "bun:test"
import { Cause, Deferred, Effect, Exit, Fiber, Layer } from "effect"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionOperationLock } from "@opencode/core/session/operation-lock"
import { SessionRunCoordinator } from "@opencode/core/session/run-coordinator"
import { SessionSchema } from "@opencode/core/session/schema"
import { testEffect } from "./lib/effect"

const it = testEffect(Layer.empty)

describe("SessionRunCoordinator", () => {
  it.effect("joins concurrent resumes for one key", () =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<void>()
      let runs = 0
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () => Effect.sync(() => runs++).pipe(Effect.andThen(Deferred.await(gate))),
      })

      const first = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Effect.yieldNow
      const second = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Effect.yieldNow

      expect(runs).toBe(1)
      yield* Deferred.succeed(gate, undefined)
      yield* Effect.all([Fiber.join(first), Fiber.join(second)])
      expect(runs).toBe(1)
    }),
  )

  it.effect("joins a wake-started execution without forcing a successor", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const gate = yield* Deferred.make<void>()
      const forces: boolean[] = []
      const coordinator = yield* SessionRunCoordinator.make<string, never>({
        drain: (_key, force) =>
          Effect.sync(() => forces.push(force)).pipe(
            Effect.andThen(Deferred.succeed(started, undefined)),
            Effect.andThen(Deferred.await(gate)),
          ),
      })

      yield* coordinator.wake("session")
      yield* Deferred.await(started)
      const resumed = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Effect.yieldNow
      yield* Deferred.succeed(gate, undefined)
      yield* Fiber.join(resumed)

      expect(forces).toEqual([false])
    }),
  )

  it.effect("starts execution when woken while idle", () =>
    Effect.gen(function* () {
      const drained = yield* Deferred.make<void>()
      const coordinator = yield* SessionRunCoordinator.make({ drain: () => Deferred.succeed(drained, undefined) })

      yield* coordinator.wake("session")
      yield* Deferred.await(drained)
    }),
  )

  it.effect("conditionally wakes an idle key with the requested scope", () =>
    Effect.gen(function* () {
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) => Effect.sync(() => void scopes.push(scope)),
      })

      expect(yield* coordinator.wakeIfIdle("session")).toBeTrue()
      yield* coordinator.awaitIdle("session")
      expect(yield* coordinator.wakeIfIdle("session", "steer")).toBeTrue()
      yield* coordinator.awaitIdle("session")
      expect(scopes).toEqual(["input", "steer"])
    }),
  )

  it.effect("only one parallel conditional wake claims an idle key", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) =>
          Effect.sync(() => void scopes.push(scope)).pipe(
            Effect.andThen(Deferred.succeed(started, undefined)),
            Effect.andThen(Deferred.await(release)),
          ),
      })

      const results = yield* Effect.all(
        [coordinator.wakeIfIdle("session", "steer"), coordinator.wakeIfIdle("session", "input")],
        { concurrency: "unbounded" },
      )
      expect(results.filter(Boolean)).toHaveLength(1)
      yield* Deferred.await(started)
      yield* Deferred.succeed(release, undefined)
      yield* coordinator.awaitIdle("session")
      expect(scopes).toEqual([results[0] ? "steer" : "input"])
    }),
  )

  it.effect("rejects a busy conditional wake without ringing the doorbell", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) =>
          Effect.sync(() => void scopes.push(scope)).pipe(
            Effect.andThen(Deferred.succeed(started, undefined)),
            Effect.andThen(Deferred.await(release)),
          ),
      })

      expect(yield* coordinator.wakeIfIdle("session", "steer")).toBeTrue()
      yield* Deferred.await(started)
      expect(yield* coordinator.wakeIfIdle("session", "input")).toBeFalse()
      yield* Deferred.succeed(release, undefined)
      yield* coordinator.awaitIdle("session")
      expect(scopes).toEqual(["steer"])
    }),
  )

  it.effect("rejects a conditional wake during terminal settlement without a successor", () =>
    Effect.gen(function* () {
      const settling = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) => Effect.sync(() => void scopes.push(scope)),
        settled: () => Deferred.succeed(settling, undefined).pipe(Effect.andThen(Deferred.await(release))),
      })

      expect(yield* coordinator.wakeIfIdle("session", "steer")).toBeTrue()
      yield* Deferred.await(settling)
      expect(yield* coordinator.wakeIfIdle("session", "input")).toBeFalse()
      yield* Deferred.succeed(release, undefined)
      yield* coordinator.awaitIdle("session")
      expect(scopes).toEqual(["steer"])
    }),
  )

  it.effect("rejects a conditional wake while stopping without restarting", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const cleanupStarted = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) =>
          Effect.sync(() => void scopes.push(scope)).pipe(
            Effect.andThen(Deferred.succeed(started, undefined)),
            Effect.andThen(Effect.never),
            Effect.onInterrupt(() =>
              Deferred.succeed(cleanupStarted, undefined).pipe(Effect.andThen(Deferred.await(release))),
            ),
          ),
      })

      expect(yield* coordinator.wakeIfIdle("session", "steer")).toBeTrue()
      yield* Deferred.await(started)
      expect(yield* coordinator.interrupt("session")).toBeTrue()
      yield* Deferred.await(cleanupStarted)
      expect(yield* coordinator.wakeIfIdle("session", "input")).toBeFalse()
      yield* Deferred.succeed(release, undefined)
      yield* coordinator.awaitIdle("session")
      expect(scopes).toEqual(["steer"])
    }),
  )

  it.effect("snapshots only active executions", () =>
    Effect.gen(function* () {
      const firstStarted = yield* Deferred.make<void>()
      const secondStarted = yield* Deferred.make<void>()
      const firstGate = yield* Deferred.make<void>()
      const secondGate = yield* Deferred.make<void>()
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (key: string) =>
          Deferred.succeed(key === "first" ? firstStarted : secondStarted, undefined).pipe(
            Effect.andThen(Deferred.await(key === "first" ? firstGate : secondGate)),
          ),
      })
      const firstActive = coordinator.isActive("first")

      expect(Array.from(yield* coordinator.active)).toEqual([])
      expect(yield* firstActive).toBe(false)
      const first = yield* coordinator.run("first").pipe(Effect.forkChild)
      yield* Deferred.await(firstStarted)
      expect(Array.from(yield* coordinator.active)).toEqual(["first"])
      expect(yield* firstActive).toBe(true)
      expect(yield* coordinator.isActive("second")).toBe(false)

      const second = yield* coordinator.run("second").pipe(Effect.forkChild)
      yield* Deferred.await(secondStarted)
      expect(Array.from(yield* coordinator.active)).toEqual(["first", "second"])
      expect(yield* coordinator.isActive("second")).toBe(true)

      yield* Deferred.succeed(firstGate, undefined)
      yield* Fiber.join(first)
      expect(Array.from(yield* coordinator.active)).toEqual(["second"])
      expect(yield* firstActive).toBe(false)
      expect(yield* coordinator.isActive("second")).toBe(true)
      yield* Deferred.succeed(secondGate, undefined)
      yield* Fiber.join(second)
      expect(Array.from(yield* coordinator.active)).toEqual([])
      expect(yield* coordinator.isActive("second")).toBe(false)
    }),
  )

  it.effect("cleans active executions after failure and defect", () =>
    Effect.gen(function* () {
      const failure = new Error("failed")
      const defect = new Error("defect")
      const settled: Exit.Exit<void, Error>[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (key: string) => (key === "failure" ? Effect.fail(failure) : Effect.die(defect)),
        settled: (_key, exit) => Effect.sync(() => void settled.push(exit)),
      })

      const failed = yield* coordinator.run("failure").pipe(Effect.exit)
      expect(Exit.isFailure(failed) && Cause.hasFails(failed.cause)).toBeTrue()
      expect(Array.from(yield* coordinator.active)).toEqual([])
      expect(yield* coordinator.isActive("failure")).toBe(false)

      const died = yield* coordinator.run("defect").pipe(Effect.exit)
      expect(Exit.isFailure(died) && Cause.hasDies(died.cause)).toBeTrue()
      expect(Array.from(yield* coordinator.active)).toEqual([])
      expect(yield* coordinator.isActive("defect")).toBe(false)
      expect(settled).toHaveLength(2)
    }),
  )

  it.effect("preserves settlement hook defects while releasing ownership", () =>
    Effect.gen(function* () {
      const defect = new Error("terminal publication failed")
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () => Effect.void,
        settled: () => Effect.die(defect),
      })

      const exit = yield* coordinator.run("session").pipe(Effect.exit)

      expect(Exit.isFailure(exit) && Cause.hasDies(exit.cause)).toBe(true)
      if (Exit.isFailure(exit)) expect(Cause.squash(exit.cause)).toBe(defect)
      expect(yield* coordinator.active).toEqual(new Set())
    }),
  )

  it.effect("cleans active executions when its scope closes", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const coordinator = yield* Effect.scoped(
        Effect.gen(function* () {
          const coordinator = yield* SessionRunCoordinator.make({
            drain: () => Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never)),
          })
          yield* coordinator.wake("session")
          yield* Deferred.await(started)
          expect(Array.from(yield* coordinator.active)).toEqual(["session"])
          return coordinator
        }),
      )

      expect(Array.from(yield* coordinator.active)).toEqual([])
    }),
  )

  it.effect("coalesces wakes received during active execution", () =>
    Effect.gen(function* () {
      const firstStarted = yield* Deferred.make<void>()
      const firstGate = yield* Deferred.make<void>()
      const secondStarted = yield* Deferred.make<void>()
      let runs = 0
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () =>
          Effect.sync(() => ++runs).pipe(
            Effect.flatMap((run) =>
              run === 1
                ? Deferred.succeed(firstStarted, undefined).pipe(Effect.andThen(Deferred.await(firstGate)))
                : Deferred.succeed(secondStarted, undefined),
            ),
          ),
      })

      const resumed = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Deferred.await(firstStarted)
      yield* Effect.all([coordinator.wake("session"), coordinator.wake("session"), coordinator.wake("session")], {
        concurrency: "unbounded",
      })
      yield* Deferred.succeed(firstGate, undefined)
      yield* Deferred.await(secondStarted)
      yield* Fiber.join(resumed)

      expect(runs).toBe(2)
    }),
  )

  it.effect("runs again when woken during the follow-up", () =>
    Effect.gen(function* () {
      const firstGate = yield* Deferred.make<void>()
      const secondStarted = yield* Deferred.make<void>()
      const secondGate = yield* Deferred.make<void>()
      const thirdStarted = yield* Deferred.make<void>()
      let runs = 0
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () =>
          Effect.sync(() => ++runs).pipe(
            Effect.flatMap((run) =>
              run === 1
                ? Deferred.await(firstGate)
                : run === 2
                  ? Deferred.succeed(secondStarted, undefined).pipe(Effect.andThen(Deferred.await(secondGate)))
                  : Deferred.succeed(thirdStarted, undefined),
            ),
          ),
      })

      const resumed = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Effect.yieldNow
      yield* coordinator.wake("session")
      yield* Deferred.succeed(firstGate, undefined)
      yield* Deferred.await(secondStarted)
      yield* coordinator.wake("session")
      yield* Deferred.succeed(secondGate, undefined)
      yield* Deferred.await(thirdStarted)
      yield* Fiber.join(resumed)

      expect(runs).toBe(3)
    }),
  )

  it.effect("does nothing when interrupted while idle", () =>
    Effect.gen(function* () {
      const reasons: Array<string | undefined> = []
      const coordinator = yield* SessionRunCoordinator.make<string, never, string>({
        drain: () => Effect.void,
        settled: (_key, _exit, reason) => Effect.sync(() => void reasons.push(reason)),
      })
      expect(yield* coordinator.interrupt("session", "user")).toBeFalse()
      yield* coordinator.run("session")
      expect(reasons).toEqual([undefined])
    }),
  )

  it.effect("does not attach a late interrupt reason after terminal settlement starts", () =>
    Effect.gen(function* () {
      const settling = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const reasons: Array<string | undefined> = []
      const coordinator = yield* SessionRunCoordinator.make<string, never, string>({
        drain: () => Effect.void,
        settled: (_key, _exit, reason) =>
          Deferred.succeed(settling, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.sync(() => void reasons.push(reason))),
          ),
      })

      const run = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Deferred.await(settling)
      expect(yield* coordinator.interrupt("session", "user")).toBeFalse()
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(run)
      yield* coordinator.run("session")

      expect(reasons).toEqual([undefined, undefined])
    }),
  )

  it.effect("a settlement-window wake starts a fresh execution with its own scope", () =>
    Effect.gen(function* () {
      const settling = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) => Effect.sync(() => scopes.push(scope)),
        settled: () => Deferred.succeed(settling, undefined).pipe(Effect.andThen(Deferred.await(release))),
      })

      yield* coordinator.wake("session", "steer")
      yield* Deferred.await(settling)
      yield* coordinator.wake("session", "input")
      yield* Deferred.succeed(release, undefined)
      yield* coordinator.awaitIdle("session")

      expect(scopes).toEqual(["steer", "input"])
    }),
  )

  it.effect("a resume during terminal settlement runs fresh instead of joining the settled execution", () =>
    Effect.gen(function* () {
      const settling = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const forces: boolean[] = []
      let settled = 0
      const coordinator = yield* SessionRunCoordinator.make<string, never>({
        drain: (_key, force) => Effect.sync(() => forces.push(force)),
        settled: () =>
          Effect.suspend(() =>
            ++settled === 1
              ? Deferred.succeed(settling, undefined).pipe(Effect.andThen(Deferred.await(release)))
              : Effect.void,
          ),
      })

      yield* coordinator.wake("session")
      yield* Deferred.await(settling)
      const resumed = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Effect.yieldNow
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(resumed)

      expect(forces).toEqual([false, true])
      expect(settled).toBe(2)
    }),
  )

  it.effect("interrupts active execution and clears its pending wake", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const interrupted = yield* Deferred.make<void>()
      let runs = 0
      const reasons: Array<string | undefined> = []
      const coordinator = yield* SessionRunCoordinator.make<string, never, string>({
        drain: () =>
          Effect.sync(() => ++runs).pipe(
            Effect.andThen(Deferred.succeed(started, undefined)),
            Effect.andThen(Effect.never),
            Effect.onInterrupt(() => Deferred.succeed(interrupted, undefined)),
          ),
        settled: (_key, _exit, reason) => Effect.sync(() => void reasons.push(reason)),
      })

      const first = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Deferred.await(started)
      const second = yield* coordinator.run("session").pipe(Effect.forkChild)
      const idle = yield* coordinator.awaitIdle("session").pipe(Effect.forkChild)
      yield* Effect.yieldNow
      yield* coordinator.wake("session")
      expect(yield* coordinator.interrupt("session", "user")).toBeTrue()
      yield* Deferred.await(interrupted)

      const exits = yield* Fiber.awaitAll([first, second, idle])
      expect(exits.slice(0, 2).every((exit) => Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause))).toBeTrue()
      expect(exits.slice(2).every(Exit.isSuccess)).toBeTrue()
      expect(Array.from(yield* coordinator.active)).toEqual([])
      expect(runs).toBe(1)
      expect(reasons).toEqual(["user"])
    }),
  )

  it.effect("tells why an execution is being stopped while it cleans up", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const seen: Array<string | undefined> = []
      const coordinator: SessionRunCoordinator.Coordinator<string, never, "user"> = yield* SessionRunCoordinator.make<
        string,
        never,
        "user"
      >({
        drain: (key) =>
          Effect.sync(() => void seen.push(coordinator.interruption(key))).pipe(
            Effect.andThen(Deferred.succeed(started, undefined)),
            Effect.andThen(Effect.never),
            Effect.ensuring(Effect.sync(() => void seen.push(coordinator.interruption(key)))),
          ),
      })
      const run = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Deferred.await(started)
      expect(yield* coordinator.interrupt("session", "user")).toBeTrue()
      yield* Fiber.await(run)
      expect(seen).toEqual([undefined, "user"])
      expect(coordinator.interruption("session")).toBeUndefined()
    }),
  )

  it.effect("runs a wake registered during interruption cleanup", () =>
    Effect.gen(function* () {
      const firstStarted = yield* Deferred.make<void>()
      const cleanupStarted = yield* Deferred.make<void>()
      const cleanupGate = yield* Deferred.make<void>()
      const secondStarted = yield* Deferred.make<void>()
      let runs = 0
      let starts = 0
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () =>
          Effect.sync(() => ++runs).pipe(
            Effect.flatMap((run) =>
              run === 1
                ? Deferred.succeed(firstStarted, undefined).pipe(
                    Effect.andThen(Effect.never),
                    Effect.onInterrupt(() =>
                      Deferred.succeed(cleanupStarted, undefined).pipe(Effect.andThen(Deferred.await(cleanupGate))),
                    ),
                  )
                : Deferred.succeed(secondStarted, undefined),
            ),
          ),
        started: () => Effect.sync(() => starts++).pipe(Effect.asVoid),
      })

      yield* coordinator.wake("session")
      yield* Deferred.await(firstStarted)
      const interrupt = yield* coordinator.interrupt("session").pipe(Effect.forkChild)
      yield* Deferred.await(cleanupStarted)
      yield* coordinator.wake("session")
      yield* Deferred.succeed(cleanupGate, undefined)
      yield* Fiber.join(interrupt)
      yield* Deferred.await(secondStarted)

      expect(runs).toBe(2)
      expect(starts).toBe(2)
    }),
  )

  it.effect("coalesces drain scopes with input taking precedence", () =>
    Effect.gen(function* () {
      const firstStarted = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) =>
          Effect.gen(function* () {
            scopes.push(scope)
            if (scopes.length !== 1) return
            yield* Deferred.succeed(firstStarted, undefined)
            yield* Deferred.await(release)
          }),
      })

      yield* coordinator.wake("session", "steer")
      yield* Deferred.await(firstStarted)
      yield* coordinator.wake("session", "steer")
      yield* coordinator.wake("session", "input")
      yield* Deferred.succeed(release, undefined)
      yield* coordinator.awaitIdle("session")

      expect(scopes).toEqual(["steer", "input"])
    }),
  )

  it.effect("does not carry a completed input scope into a steer drain", () =>
    Effect.gen(function* () {
      const firstStarted = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) =>
          Effect.gen(function* () {
            scopes.push(scope)
            if (scopes.length !== 1) return
            yield* Deferred.succeed(firstStarted, undefined)
            yield* Deferred.await(release)
          }),
      })

      yield* coordinator.wake("session", "input")
      yield* Deferred.await(firstStarted)
      yield* coordinator.wake("session", "steer")
      yield* Deferred.succeed(release, undefined)
      yield* coordinator.awaitIdle("session")

      expect(scopes).toEqual(["input", "steer"])
    }),
  )

  it.effect("a cleanup-era wake starts a successor with its own scope", () =>
    Effect.gen(function* () {
      const firstStarted = yield* Deferred.make<void>()
      const cleanupStarted = yield* Deferred.make<void>()
      const cleanupGate = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key, _force, scope) =>
          Effect.gen(function* () {
            scopes.push(scope)
            if (scopes.length !== 1) return
            yield* Deferred.succeed(firstStarted, undefined)
            yield* Effect.never.pipe(
              Effect.onInterrupt(() =>
                Deferred.succeed(cleanupStarted, undefined).pipe(Effect.andThen(Deferred.await(cleanupGate))),
              ),
            )
          }),
      })

      yield* coordinator.wake("session", "input")
      yield* Deferred.await(firstStarted)
      const interrupt = yield* coordinator.interrupt("session").pipe(Effect.forkChild)
      yield* Deferred.await(cleanupStarted)
      // A new admission during cancellation restarts normally: interruption only
      // claims the wakes recorded before it.
      yield* coordinator.wake("session", "input")
      yield* Deferred.succeed(cleanupGate, undefined)
      yield* Fiber.join(interrupt)
      yield* coordinator.awaitIdle("session")

      expect(scopes).toEqual(["input", "input"])
    }),
  )

  it.effect("starts a resume registered during interruption cleanup", () =>
    Effect.gen(function* () {
      const firstStarted = yield* Deferred.make<void>()
      const cleanupStarted = yield* Deferred.make<void>()
      const cleanupGate = yield* Deferred.make<void>()
      const secondStarted = yield* Deferred.make<void>()
      const forces: boolean[] = []
      const coordinator = yield* SessionRunCoordinator.make<string, never>({
        drain: (_key, force) => {
          forces.push(force)
          return forces.length === 1
            ? Deferred.succeed(firstStarted, undefined).pipe(
                Effect.andThen(Effect.never),
                Effect.onInterrupt(() =>
                  Deferred.succeed(cleanupStarted, undefined).pipe(Effect.andThen(Deferred.await(cleanupGate))),
                ),
              )
            : Deferred.succeed(secondStarted, undefined)
        },
      })

      yield* coordinator.wake("session")
      yield* Deferred.await(firstStarted)
      const interrupt = yield* coordinator.interrupt("session").pipe(Effect.forkChild)
      yield* Deferred.await(cleanupStarted)
      const resumed = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Deferred.succeed(cleanupGate, undefined)
      yield* Effect.all([Fiber.join(interrupt), Fiber.join(resumed)])
      yield* Deferred.await(secondStarted)

      expect(forces).toEqual([false, true])
    }),
  )

  it.effect("starts one follow-up when a wake races with failure", () =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<void>()
      const secondStarted = yield* Deferred.make<void>()
      const failure = new Error("failed")
      let runs = 0
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () =>
          Effect.sync(() => ++runs).pipe(
            Effect.flatMap((run) =>
              run === 1
                ? Deferred.await(gate).pipe(Effect.andThen(Effect.fail(failure)))
                : Deferred.succeed(secondStarted, undefined),
            ),
          ),
      })

      const resumed = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Effect.yieldNow
      yield* coordinator.wake("session")
      yield* Deferred.succeed(gate, undefined)

      expect(yield* Fiber.join(resumed).pipe(Effect.flip)).toBe(failure)
      yield* Deferred.await(secondStarted)
      expect(runs).toBe(2)
    }),
  )

  it.effect("does not cancel execution when a joined waiter is interrupted", () =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<void>()
      let runs = 0
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () => Effect.sync(() => runs++).pipe(Effect.andThen(Deferred.await(gate))),
      })

      const first = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Effect.yieldNow
      const second = yield* coordinator.run("session").pipe(Effect.forkChild)
      yield* Fiber.interrupt(second)
      yield* Deferred.succeed(gate, undefined)
      yield* Fiber.join(first)

      expect(runs).toBe(1)
    }),
  )

  it.effect("runs different keys concurrently", () =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<void>()
      const bothStarted = yield* Deferred.make<void>()
      let active = 0
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () =>
          Effect.sync(() => ++active).pipe(
            Effect.tap(() => (active === 2 ? Deferred.succeed(bothStarted, undefined) : Effect.void)),
            Effect.andThen(Deferred.await(gate)),
          ),
      })

      const first = yield* coordinator.run("first").pipe(Effect.forkChild)
      const second = yield* coordinator.run("second").pipe(Effect.forkChild)
      yield* Deferred.await(bothStarted)
      yield* Deferred.succeed(gate, undefined)
      yield* Effect.all([Fiber.join(first), Fiber.join(second)])
    }),
  )

  it.effect("settles once per execution across coalesced drains", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const gate = yield* Deferred.make<void>()
      const idle = yield* Deferred.make<void>()
      let drains = 0
      let starts = 0
      const settled: Exit.Exit<void, never>[] = []
      const coordinator = yield* SessionRunCoordinator.make<string, never>({
        drain: () =>
          Effect.sync(() => ++drains).pipe(
            Effect.flatMap((run) =>
              run === 1 ? Deferred.succeed(started, undefined).pipe(Effect.andThen(Deferred.await(gate))) : Effect.void,
            ),
            Effect.asVoid,
          ),
        started: () => Effect.sync(() => starts++).pipe(Effect.asVoid),
        settled: (_key, exit) =>
          Effect.sync(() => void settled.push(exit)).pipe(
            Effect.andThen(Deferred.succeed(idle, undefined)),
            Effect.asVoid,
          ),
      })

      yield* coordinator.wake("session")
      yield* Deferred.await(started)
      yield* coordinator.wake("session")
      yield* Deferred.succeed(gate, undefined)
      yield* Deferred.await(idle)

      expect(drains).toBe(2)
      expect(starts).toBe(1)
      expect(settled).toHaveLength(1)
      expect(Exit.isSuccess(settled[0]!)).toBe(true)
    }),
  )

  it.effect("settles interrupted executions before waiters resolve", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const gate = yield* Deferred.make<void>()
      const settled: Exit.Exit<void, never>[] = []
      const coordinator = yield* SessionRunCoordinator.make<string, never>({
        drain: () => Deferred.succeed(started, undefined).pipe(Effect.andThen(Deferred.await(gate))),
        settled: (_key, exit) => Effect.sync(() => void settled.push(exit)),
      })

      yield* coordinator.wake("session")
      yield* Deferred.await(started)
      yield* coordinator.interrupt("session")
      yield* coordinator.awaitIdle("session")

      expect(settled).toHaveLength(1)
      expect(settled[0] !== undefined && Exit.isFailure(settled[0]) && Cause.hasInterrupts(settled[0].cause)).toBe(true)
      expect(yield* coordinator.active).toEqual(new Set())
    }),
  )

  it.effect("acknowledges interruption before cleanup settles", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const cleanupStarted = yield* Deferred.make<void>()
      const cleanupGate = yield* Deferred.make<void>()
      const settled: Array<string | undefined> = []
      const coordinator = yield* SessionRunCoordinator.make<string, never, string>({
        drain: () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Effect.never),
            Effect.onInterrupt(() =>
              Deferred.succeed(cleanupStarted, undefined).pipe(Effect.andThen(Deferred.await(cleanupGate))),
            ),
          ),
        settled: (_key, _exit, reason) => Effect.sync(() => void settled.push(reason)),
      })

      yield* coordinator.wake("session")
      yield* Deferred.await(started)
      // Interrupt resolves while the cleanup gate is still closed: acceptance, not settlement.
      yield* coordinator.interrupt("session", "user")
      expect(settled).toHaveLength(0)
      expect(Array.from(yield* coordinator.active)).toEqual(["session"])
      expect(yield* coordinator.isActive("session")).toBe(true)
      // Repeating the interrupt during cleanup stays an immediate no-op.
      yield* coordinator.interrupt("session", "user")

      yield* Deferred.await(cleanupStarted)
      yield* Deferred.succeed(cleanupGate, undefined)
      yield* coordinator.awaitIdle("session")

      expect(settled).toEqual(["user"])
      expect(yield* coordinator.active).toEqual(new Set())
      expect(yield* coordinator.isActive("session")).toBe(false)
    }),
  )

  it.effect("a stopping begin retries after settlement rather than starting inside its wait", () =>
    Effect.gen(function* () {
      const started = yield* Deferred.make<void>()
      const cleanup = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const drains: boolean[] = []
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key: string, force: boolean) =>
          Effect.sync(() => void drains.push(force)).pipe(
            Effect.andThen(Deferred.succeed(started, undefined)),
            Effect.andThen(force ? Effect.void : Effect.never),
            Effect.onInterrupt(() => Deferred.succeed(cleanup, undefined).pipe(Effect.andThen(Deferred.await(release)))),
          ),
      })
      yield* coordinator.wake("session")
      yield* Deferred.await(started)
      yield* coordinator.interrupt("session")
      yield* Deferred.await(cleanup)
      const beginning = yield* coordinator.begin("session")
      expect(beginning.retry).toBe(true)
      const waiter = yield* beginning.wait.pipe(Effect.forkChild)
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(waiter)
      expect(drains).toEqual([false])
      const next = yield* coordinator.begin("session")
      expect(next.retry).toBe(false)
      yield* next.wait
      expect(drains).toEqual([false, true])
    }),
  )

  it.effect("serializes settlement successor with an external conditional operation", () =>
    Effect.gen(function* () {
      const settling = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const entered = yield* Deferred.make<void>()
      const unlock = yield* Deferred.make<void>()
      const transitioning = yield* Deferred.make<void>()
      const scopes: SessionInbox.Promotable[] = []
      const key = SessionSchema.ID.make("ses_transition")
      const coordinator = yield* SessionRunCoordinator.make({
        drain: (_key: SessionSchema.ID, _force: boolean, scope: SessionInbox.Promotable) =>
          Effect.sync(() => void scopes.push(scope)),
        settled: () => Deferred.succeed(settling, undefined).pipe(Effect.andThen(Deferred.await(release))),
        transition: (sessionID, effect) =>
          Deferred.succeed(transitioning, undefined).pipe(
            Effect.andThen(SessionOperationLock.serialized(sessionID, effect)),
          ),
      })
      yield* coordinator.wake(key, "steer")
      yield* Deferred.await(settling)
      yield* coordinator.wake(key, "input")
      const operation = yield* SessionOperationLock.serialized(
        key,
        Deferred.succeed(entered, undefined).pipe(
          Effect.andThen(Deferred.await(unlock)),
          Effect.andThen(coordinator.interrupt(key)),
        ),
      ).pipe(Effect.forkChild)
      yield* Deferred.await(entered)
      yield* Deferred.succeed(release, undefined)
      yield* Deferred.await(transitioning)
      expect(scopes).toEqual(["steer"])
      yield* Deferred.succeed(unlock, undefined)
      yield* Fiber.join(operation)
      yield* coordinator.awaitIdle(key)
      expect(scopes).toEqual(["steer"])
    }),
  )

  it.effect("an interrupt during terminal settlement claims the recorded wake", () =>
    Effect.gen(function* () {
      const settling = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      let drains = 0
      const coordinator = yield* SessionRunCoordinator.make({
        drain: () => Effect.sync(() => void drains++),
        settled: () => Deferred.succeed(settling, undefined).pipe(Effect.andThen(Deferred.await(release))),
      })

      yield* coordinator.wake("session")
      yield* Deferred.await(settling)
      expect(yield* coordinator.isActive("session")).toBe(true)
      // The owner has exited; this wake lands on the settling execution's doorbell.
      yield* coordinator.wake("session")
      // The interrupt claims it: settle must not start a successor for the dead intent.
      yield* coordinator.interrupt("session")
      yield* Deferred.succeed(release, undefined)
      yield* coordinator.awaitIdle("session")

      expect(drains).toBe(1)
      expect(yield* coordinator.active).toEqual(new Set())
      expect(yield* coordinator.isActive("session")).toBe(false)
    }),
  )

  it.effect("trampolines synchronous self-waking execution", () =>
    Effect.gen(function* () {
      const limit = 20_000
      const completed = yield* Deferred.make<void>()
      let runs = 0
      let wake: (key: string) => Effect.Effect<void> = () => Effect.void
      const coordinator = yield* SessionRunCoordinator.make<string, never>({
        drain: (key) =>
          Effect.sync(() => ++runs).pipe(
            Effect.tap((run) => (run < limit ? wake(key) : Deferred.succeed(completed, undefined))),
            Effect.asVoid,
          ),
      })
      wake = coordinator.wake

      yield* coordinator.wake("session")
      yield* Deferred.await(completed)

      expect(runs).toBe(limit)
    }),
  )
})
