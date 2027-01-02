export * as CodeModeWorker from "./codemode-worker.js"

import { Cause, Deferred, Effect, Exit, Queue, Result, Scope } from "effect"
import { CodeModeAgents } from "../../codemode/agents.js"
import { ExecutionLease } from "../../session/execution/lease.js"
import type { SessionSchema } from "../../session/schema.js"

type AskCommand = {
  readonly kind: "ask"
  readonly epoch: number
  readonly input: CodeModeAgents.AskInput
  readonly done: Deferred.Deferred<unknown, CodeModeAgents.CallError>
}

type StopCommand = {
  readonly kind: "stop"
  readonly done: Deferred.Deferred<void, CodeModeAgents.CallError>
}

type CloseCommand = {
  readonly kind: "close"
  readonly done: Deferred.Deferred<void>
}

type Command = AskCommand | StopCommand | CloseCommand

export interface Options {
  readonly id: SessionSchema.ID
  readonly scope: Scope.Closeable
  readonly lease?: ExecutionLease.Lease
  readonly gate: CodeModeAgents.TurnGate
  readonly runAsk: (
    input: CodeModeAgents.AskInput,
    isClosing: () => boolean,
  ) => Effect.Effect<unknown, CodeModeAgents.CallError>
  readonly listJobs: () => Effect.Effect<ReadonlyArray<CodeModeAgents.WorkerJob>, CodeModeAgents.CallError>
  readonly onStop: () => Effect.Effect<void>
  readonly onClose: () => Effect.Effect<void>
  readonly callError: (error: unknown) => CodeModeAgents.CallError
}

/**
 * Serializes one Code Mode worker's `ask`, `stop`, and `close` operations through a single FIFO queue fiber.
 * Enqueueing happens synchronously in each method so calls register in JS invocation order.
 */
export const make = Effect.fn("CodeModeWorker.make")(function* (options: Options) {
  const leases = new Map(options.lease ? [[options.lease.key, options.lease]] : [])
  const queue = yield* Queue.unbounded<Command>()
  const exited = Deferred.makeUnsafe<void>()
  const deferredStops: Array<Deferred.Deferred<void, CodeModeAgents.CallError>> = []
  let epoch = 0
  let activeCancel: Deferred.Deferred<void> | undefined
  let failActive: ((error: CodeModeAgents.CallError) => void) | undefined
  let closing: Deferred.Deferred<void> | undefined
  let dead: CodeModeAgents.CallError | undefined

  const isClosing = () => closing !== undefined
  const closedError = () => new CodeModeAgents.CallError({ message: `Worker ${options.id} is closed.`, limit: false })
  const stoppedError = () =>
    new CodeModeAgents.CallError({
      message: isClosing() ? `Worker ${options.id} is closed.` : `Worker ${options.id} was stopped.`,
      limit: false,
    })

  const finishClose = () =>
    options.onClose().pipe(
      Effect.andThen(
        Effect.sync(() => {
          for (const done of deferredStops.splice(0)) Deferred.doneUnsafe(done, Exit.void)
        }),
      ),
    )

  const loop = Effect.gen(function* () {
    while (true) {
      const command = yield* Queue.take(queue)
      if (command.kind === "close") {
        yield* finishClose()
        Deferred.doneUnsafe(command.done, Exit.void)
        return
      }
      if (command.kind === "stop") {
        if (isClosing()) {
          deferredStops.push(command.done)
          continue
        }
        failActive = (error) => Deferred.doneUnsafe(command.done, Exit.fail(error))
        yield* options.onStop()
        Deferred.doneUnsafe(command.done, Exit.void)
        failActive = undefined
        continue
      }
      if (command.epoch < epoch) {
        Deferred.doneUnsafe(command.done, Exit.fail(stoppedError()))
        continue
      }
      const cancel = Deferred.makeUnsafe<void>()
      activeCancel = cancel
      failActive = (error) => Deferred.doneUnsafe(command.done, Exit.fail(error))
      const outcome = yield* Effect.result(
        Effect.raceFirst(
          options.gate(options.runAsk(command.input, isClosing), command.input.retries ?? 0),
          Deferred.await(cancel).pipe(Effect.andThen(Effect.suspend(() => Effect.fail(stoppedError())))),
        ),
      )
      Deferred.doneUnsafe(
        command.done,
        Result.isSuccess(outcome) ? Exit.succeed(outcome.success) : Exit.fail(outcome.failure),
      )
      activeCancel = undefined
      failActive = undefined
    }
  })

  yield* ExecutionLease.run(leases, Effect.interruptible(loop)).pipe(
    Effect.onExit((exit) =>
      Effect.gen(function* () {
        if (Exit.isFailure(exit)) {
          const error = Cause.hasInterruptsOnly(exit.cause)
            ? closedError()
            : options.callError(Cause.squash(exit.cause))
          dead ??= error
          failActive?.(error)
          failActive = undefined
          activeCancel = undefined
          for (const item of yield* Queue.clear(queue)) {
            if (item.kind === "ask") Deferred.doneUnsafe(item.done, Exit.fail(error))
            if (item.kind !== "stop") continue
            if (isClosing()) {
              deferredStops.push(item.done)
              continue
            }
            Deferred.doneUnsafe(item.done, Exit.fail(error))
          }
          if (!isClosing()) {
            for (const done of deferredStops.splice(0)) Deferred.doneUnsafe(done, Exit.fail(error))
          }
        }
        Deferred.doneUnsafe(exited, Exit.void)
      }),
    ),
    Effect.forkIn(options.scope, { startImmediately: true, uninterruptible: false }),
  )

  const ask: CodeModeAgents.Worker["ask"] = (input) => {
    if (isClosing()) return Effect.fail(closedError())
    if (dead !== undefined) return Effect.fail(dead)
    const done = Deferred.makeUnsafe<unknown, CodeModeAgents.CallError>()
    Queue.offerUnsafe(queue, { kind: "ask", epoch, input, done })
    return Deferred.await(done)
  }

  const jobs: CodeModeAgents.Worker["jobs"] = () => {
    if (isClosing()) return Effect.fail(closedError())
    if (dead !== undefined) return Effect.fail(dead)
    return options.listJobs()
  }

  const stop: CodeModeAgents.Worker["stop"] = () => {
    if (isClosing()) return Effect.fail(closedError())
    if (dead !== undefined) return Effect.fail(dead)
    epoch += 1
    if (activeCancel !== undefined) Deferred.doneUnsafe(activeCancel, Exit.void)
    const done = Deferred.makeUnsafe<void, CodeModeAgents.CallError>()
    Queue.offerUnsafe(queue, { kind: "stop", done })
    return Deferred.await(done)
  }

  const close: CodeModeAgents.Worker["close"] = () => {
    if (closing !== undefined) return Effect.uninterruptible(Deferred.await(closing))
    const finished = Deferred.makeUnsafe<void>()
    const handled = Deferred.makeUnsafe<void>()
    closing = finished
    epoch += 1
    CodeModeAgents.releaseWorker(options.id)
    CodeModeAgents.markStopping(options.id)
    if (activeCancel !== undefined) Deferred.doneUnsafe(activeCancel, Exit.void)
    Queue.offerUnsafe(queue, { kind: "close", done: handled })
    return Effect.uninterruptible(
      Effect.gen(function* () {
        yield* Effect.raceFirst(Deferred.await(handled), Deferred.await(exited))
        if (!Deferred.isDoneUnsafe(handled)) {
          yield* ExecutionLease.under(leases, finishClose())
          Deferred.doneUnsafe(handled, Exit.void)
        }
      }).pipe(
        Effect.ensuring(Scope.close(options.scope, Exit.void)),
        Effect.ensuring(
          Effect.sync(() => {
            CodeModeAgents.unmarkStopping(options.id)
            Deferred.doneUnsafe(finished, Exit.void)
          }),
        ),
      ),
    )
  }

  const worker: CodeModeAgents.Worker = { id: options.id, ask, jobs, stop, close }
  return worker
})
