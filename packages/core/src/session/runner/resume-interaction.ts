import { Cause, DateTime, Effect, Exit, Option, Schema } from "effect"
import { Bus } from "../../bus.js"
import { Environment } from "../../environment/index.js"
import { Form } from "../../form.js"
import { LocationLifecycle } from "../../location-lifecycle.js"
import { LocationServiceMap } from "../../location-service-map.js"
import { Permission } from "../../permission.js"
import { Snapshot } from "../../snapshot.js"
import { Tool } from "../../tool.js"
import { ToolOutput } from "../../tool-output.js"
import { QuestionTool } from "../../tool/plugin/question.js"
import { settleError } from "../../tool/runtime.js"
import { SessionContext } from "../context.js"
import { SessionCwd } from "../cwd.js"
import { SessionEvent } from "../event.js"
import { Interaction } from "../interaction.js"
import { SessionMessage } from "../message.js"
import { SessionModelRequest } from "../model-request.js"
import { toSessionError } from "../to-session-error.js"
import type { Interface } from "./index.js"
import { SessionStep } from "./step.js"
import { createStreamEventPublisher } from "./publish-stream-event.js"

type Drain = Parameters<Interface["drain"]>[0]

export const makeResume = Effect.gen(function* () {
  const bus = yield* Bus.Service
  const context = yield* SessionContext.Service
  const forms = yield* Form.Service
  const permissions = yield* Permission.Service
  const output = yield* ToolOutput.Service
  const snapshots = yield* Snapshot.Service
  const cwd = yield* SessionCwd.make
  const lifecycle = yield* LocationLifecycle.Service
  const locations = yield* LocationServiceMap.Service

  return Effect.fn("SessionRunner.resumeInteraction")(function* (input: Drain, message: SessionMessage.Assistant) {
    const { sessionID } = input
    const assistantMessageID = message.id
    const calls = Interaction.pending(sessionID, message)
    if (!calls.length) return
    const { session, agent, tools } = yield* context.select(sessionID)
    const active = yield* cwd.current(sessionID)
    if (
      agent.id !== message.agent ||
      calls.some(
        ({ saved }) =>
          !LocationServiceMap.equal(saved.location, session.location) ||
          saved.cwd?.path !== active?.absolute ||
          saved.cwd?.environment !== active?.environment.id,
      )
    )
      return

    // The restart sweep has already reattached live jobs. Interrupted siblings must
    // have a result before this assistant can close, but must never be re-executed.
    for (const part of message.content) {
      if (part.type !== "tool" || (part.state.status !== "running" && part.state.status !== "streaming")) continue
      if (calls.some((call) => call.part.id === part.id)) continue
      yield* bus.publish(SessionEvent.Tool.Failed, {
        sessionID,
        assistantMessageID,
        id: part.id,
        executed: part.executed === true,
        error: { type: "tool.interrupted", message: "Tool interrupted by server restart" },
      })
    }
    const { end, step } = calls[0].saved
    const publisher = createStreamEventPublisher(bus, {
      sessionID,
      assistantMessageID,
      agent: message.agent,
      model: message.model,
      started: DateTime.toEpochMillis(message.time.created),
      metadataKey: message.model.providerID,
      running: calls.map(({ part }) => part),
    })
    let stopping = false
    const suspend = () =>
      !stopping &&
      input.interruption?.() !== "user" &&
      (locations.isClosing?.() === true || input.interruption?.() === "shutdown")
    const resume = Effect.fnUntraced(function* ({ part, saved, args }: (typeof calls)[number]) {
      const { id, name } = part
      const interaction: Interaction.Call = {
        id,
        suspend,
        shell: saved.shell,
        consume: bus
          .publish(SessionEvent.Tool.Durable, { sessionID, assistantMessageID, id, data: null })
          .pipe(Effect.asVoid),
      }
      const wait = saved.wait
      const resumeInteraction = Effect.gen(function* () {
        if (wait.kind === "question") {
          const decoded = yield* Schema.decodeUnknownEffect(QuestionTool.Input)(args).pipe(Effect.orDie)
          const state = yield* forms.ask(wait.form).pipe(Effect.orDie)
          return yield* QuestionTool.finish(decoded, state).pipe(Effect.mapError(settleError))
        }
        if (!permissions.restore) return yield* new Tool.Error({ message: "Permission recovery unavailable" })
        yield* permissions
          .restore(wait.request, agent.id)
          .pipe(
            Effect.catchTag(["Permission.DeclinedError", "Permission.CancelledError"], Effect.die),
            Effect.mapError(settleError),
          )
        interaction.approved = wait.request
      })
      yield* Effect.uninterruptibleMask((restore) =>
        restore(
          tools
            .execute({
              sessionID,
              messageID: assistantMessageID,
              agent: agent.id,
              call: { type: "tool-call", id, name, input: args },
              interaction,
              resumeInteraction,
              progress: (data) => publisher.progress(id, data),
            })
            .pipe(SessionModelRequest.catchInteraction),
        ).pipe(
          Effect.flatMap(output.truncate),
          Effect.flatMap((result) => publisher.toolExecution(id, name, result)),
          Effect.catchTag("Tool.Error", (error) =>
            Effect.gen(function* () {
              const failure = toSessionError(error)
              const message = yield* ToolOutput.truncateText(output, failure.message)
              yield* publisher.failTool(id, { ...failure, message }, error.metadata)
            }),
          ),
          Effect.tapError(() =>
            Effect.sync(() => {
              stopping = true
            }),
          ),
          Effect.onInterrupt(() =>
            interaction.waiting && !interaction.consume && suspend()
              ? bus.publish(SessionEvent.Tool.Durable, {
                  sessionID,
                  assistantMessageID,
                  id,
                  data: Interaction.encode({ ...saved, wait: interaction.waiting }),
                })
              : Effect.void,
          ),
        ),
      )
    })

    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        const result = yield* restore(
          Effect.forEach(calls, resume, { concurrency: "unbounded", discard: true }).pipe(
            Effect.provideService(Environment.CurrentWorkingDirectory, active),
          ),
        ).pipe(Effect.exit)
        if (Exit.isFailure(result) && suspend() && Cause.hasInterruptsOnly(result.cause)) return yield* Effect.interrupt
        const start = message.snapshot?.start
        const snapshot = yield* snapshots.capture()
        const files =
          start && snapshot
            ? yield* snapshots.files({ from: start, to: snapshot }).pipe(Effect.orElseSucceed(() => undefined))
            : undefined
        if (Exit.isFailure(result)) {
          const failure = Option.getOrUndefined(Exit.findErrorOption(result))
          const interaction = failure && SessionStep.classifyInteraction(failure, lifecycle.isClosed())
          const reloaded = interaction && !interaction.user && lifecycle.isClosed() && !input.interruption?.()
          const error = { type: "aborted", message: interaction?.message ?? "Step interrupted" } as const
          yield* publisher.failUnsettledTools(reloaded ? { ...error, type: "tool.interrupted" } : error)
          yield* bus.publish(SessionEvent.Step.Failed, {
            sessionID,
            assistantMessageID,
            error,
            cost: end.cost,
            tokens: end.tokens,
            snapshot,
            files,
          })
          if (Cause.hasDies(result.cause)) return yield* Effect.die(Cause.squash(result.cause))
          if (reloaded) return { step: step + 1, reloaded: true }
          if (interaction?.user && input.stopReason) yield* input.stopReason("user")
          return yield* Effect.interrupt
        }
        yield* bus.publish(SessionEvent.Step.Ended, { ...end, snapshot, files })
        return { step: step + 1, reloaded: false }
      }),
    )
  })
})
