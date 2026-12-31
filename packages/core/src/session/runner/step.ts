export * as SessionStep from "./step.js"

import { AI, AIError, type TextRequest, type ToolCallEvent } from "@opencode/ai/effect"
import type { Agent } from "@opencode/schema/agent"
import { Cause, Clock, Context, Data, Deferred, Effect, Exit, Fiber, Option, Stream } from "effect"
import { isReadonlyArrayNonEmpty } from "effect/Array"
import { SessionError } from "@opencode/schema/session-error"
import { Bus } from "../../bus.js"
import { Snapshot } from "../../snapshot.js"
import { Tool } from "../../tool.js"
import { ToolOutput } from "../../tool-output.js"
import { Interaction } from "../interaction.js"
import { StepFailedError } from "../error.js"
import { SessionEvent } from "../event.js"
import { SessionMessage } from "../message.js"
import { SessionModelRequest } from "../model-request.js"
import { SessionSchema } from "../schema.js"
import { legacyNames, toSessionError } from "../to-session-error.js"
import { SessionUsage } from "../usage.js"
import { SessionRunnerModel } from "./model.js"
import { createStreamEventPublisher } from "./publish-stream-event.js"
import { SessionRunnerRetry } from "./retry.js"

export type Outcome = Data.TaggedEnum<{
  Completed: { readonly needsContinuation: boolean }
  Reloaded: {}
  Retry: {
    readonly error: SessionError.Error
    readonly decision: SessionRunnerRetry.Decision
    readonly freshAssistant?: boolean
  }
  RecoverFull: {}
  Compacted: {}
  TrimMedia: {}
  RequireSignature: {}
  OutputLimit: { readonly needsContinuation: boolean }
  EmptyResponse: {}
}>
export const Outcome = Data.taggedEnum<Outcome>()

interface Input {
  readonly isClosing?: () => boolean
  readonly isLocationClosed: () => boolean
  /** Why the execution is being interrupted, once it is: `"user"` when someone stopped it. */
  readonly interruption?: () => "user" | "shutdown" | undefined
  /** Records that the step is about to stop the execution itself, so it settles as that stop rather than teardown. */
  readonly stopReason?: (reason: "user") => Effect.Effect<void>
  /** Whether a daemon ticket or a Code Mode handoff is in flight. */
  readonly handoffPrepared?: () => boolean
  readonly sessionID: SessionSchema.ID
  readonly assistantMessageID: SessionMessage.ID
  readonly agent: Agent.ID
  readonly model: SessionRunnerModel.Resolved
  readonly placement?: Interaction.Placement
  readonly prepared: Omit<SessionModelRequest.Prepared, "event">
  /** Set when this attempt runs because an earlier one in the step scheduled a retry. */
  readonly retryAttempt?: number
  readonly retry: (
    cause: AIError,
    error: SessionError.Error,
    retry: boolean,
  ) => Effect.Effect<{ readonly retry: false } | SessionRunnerRetry.Decision>
  readonly recoverContinuation: boolean
  /** A tool whose successful call ends this turn without another model step. */
  readonly endsTurnTool?: string
  /** Final step of the agent's step allowance: refuse other tool calls and end the turn. */
  readonly lastStep?: boolean
  /** Whether background work owned by this session (or a descendant) was running when the step started. */
  readonly hasBackgroundWork?: boolean
  /** The runner owns compaction policy; the attempt invokes it only before durable output. */
  readonly recoverOverflow: Effect.Effect<boolean>
  /** Tightens learned media bounds after a media-limit or payload-too-large rejection before durable output. */
  readonly recoverMedia?: (failure: AIError, request: TextRequest) => Effect.Effect<boolean>
  /** Records that the route rejects empty thinking signatures, so the retry drops unsigned thinking. */
  readonly recoverSignature: Effect.Effect<boolean>
}

const TOOLS_INTERRUPTED = { type: "aborted", message: "Tool execution interrupted" } as const
const TOOLS_SHUTDOWN = {
  type: "tool.interrupted",
  message: "Tool execution interrupted because the location shut down",
} as const
const STEP_INTERRUPTED = { type: "aborted", message: "Step interrupted" } as const
const RESULT_MISSING = { type: "tool.result-missing", message: "Provider did not return a tool result" } as const

/** Captures Location-scoped dependencies without introducing another service or execution loop. */
export const make = Effect.gen(function* () {
  const bus = yield* Bus.Service
  const llm = yield* AI.Service
  const snapshots = yield* Snapshot.Service
  const toolOutput = yield* ToolOutput.Service

  const attempt = Effect.fn("SessionStep.attempt")(function* (input: Input) {
    // The start snapshot only has to exist before local tools run, which cannot happen before Step.Started,
    // so it is captured while the provider request is in flight instead of delaying it.
    const pendingStartSnapshot = yield* snapshots.capture().pipe(Effect.forkScoped)
    const started = yield* Clock.currentTimeMillis
    let firstOutputAt: number | undefined
    const modelAttributes = {
      "gen_ai.provider.name": input.model.ref.providerID,
      "gen_ai.request.model": input.model.ref.id,
    }
    yield* Effect.annotateCurrentSpan({
      ...modelAttributes,
      "gen_ai.agent.name": input.agent,
      ...(input.retryAttempt === undefined ? {} : { "opencode.retry.attempt": input.retryAttempt }),
    })
    const metadataKey = input.model.model.api.metadataKey ?? input.model.model.provider
    const publisher = createStreamEventPublisher(bus, {
      sessionID: input.sessionID,
      assistantMessageID: input.assistantMessageID,
      agent: input.agent,
      model: input.model.ref,
      credentialID: input.model.credentialID,
      metadataKey,
      pendingSnapshot: Fiber.join(pendingStartSnapshot),
      started,
    })
    let endsTurn = false
    let suspending = false
    const suspend = () =>
      (suspending || input.isClosing?.() === true) &&
      input.interruption?.() !== "user" &&
      input.placement !== undefined &&
      publisher.record().finish !== undefined &&
      !publisher.providerFailed()
    const toolRuns: Array<{
      readonly call: ToolCallEvent
      readonly fiber: Fiber.Fiber<void, SessionModelRequest.InteractionError>
      readonly cancel: Cancel
      readonly interaction: Interaction.Call
    }> = []
    const interruptTools = Effect.suspend(() => Fiber.interruptAll(toolRuns.map((run) => run.fiber)))
    // A user's stop asks each tool awaiting `cancel` to stop and settle its own call, and interrupts every other
    // tool. A tool that does not settle in time is interrupted too. Teardown interrupts every tool.
    const stopTools = Effect.suspend(() => {
      // A reloaded Location still serves the steps that borrow it, so its tools can stop on their own too.
      const user = input.interruption?.() === "user"
      const immediate = toolRuns.flatMap((run) => (user && run.cancel.trigger() ? [] : [run.fiber]))
      return Fiber.interruptAll(immediate).pipe(
        Effect.andThen(Fiber.awaitAll(toolRuns.map((run) => run.fiber)).pipe(Effect.timeoutOption(COOPERATIVE_STOP))),
        Effect.flatMap((settled) => (Option.isSome(settled) ? Effect.void : interruptTools)),
      )
    })
    // A daemon ticket, or a planned Code Mode handoff that issued no ticket: either leaves the
    // interrupted step as a crash would for the next server to settle.
    const handingOff = () => input.handoffPrepared?.() === true
    const executeTool = (call: ToolCallEvent, cancel: Cancel, interaction: Interaction.Call) => {
      if (input.lastStep && call.name !== input.endsTurnTool)
        return new Tool.Error({ message: "Tools are disabled on the last step." })
      return input.prepared.executeTool({
        sessionID: input.sessionID,
        agent: input.agent,
        messageID: input.assistantMessageID,
        call,
        interaction: input.placement ? interaction : undefined,
        progress: (update) => publisher.progress(call.id, update),
        cancel: cancel.effect,
      })
    }

    // Provider and tool fibers retain per-source order without a shared writer queue.
    // A local execution starts only after its Tool.Called publication completes.
    // Read to the end, not just the finish event, so the next request can reuse this response.
    // The span covers only the provider stream, so model time separates from tools, which run in this consumer.
    const providerStream = llm.stream(input.prepared.request, { ...input.prepared.options, retry: false }).pipe(
      Stream.provideContext(input.prepared.context ?? Context.empty()),
      Stream.withSpan("LLM.stream", { attributes: modelAttributes }),
      Stream.runForEach((event) =>
        Effect.gen(function* () {
          if (publisher.providerFailed()) return
          // Wait here, where cancellation still works, rather than inside the uninterruptible publish.
          if (!publisher.hasStarted()) yield* Fiber.join(pendingStartSnapshot)
          yield* publisher.publish(event)
          if (firstOutputAt === undefined && publisher.outputStarted()) firstOutputAt = yield* Clock.currentTimeMillis
          if (event.type !== "tool-call" || event.providerExecuted) return
          const cancel = makeCancel()
          const interaction = { id: event.id, suspend }
          toolRuns.push({
            interaction,
            call: event,
            cancel,
            fiber: yield* Effect.uninterruptibleMask((restore) =>
              restore(executeTool(event, cancel, interaction)).pipe(
                Effect.flatMap(toolOutput.truncate),
                Effect.flatMap((outcome) => {
                  if (input.endsTurnTool !== undefined && event.name === input.endsTurnTool) endsTurn = true
                  return publisher.toolExecution(event.id, event.name, outcome)
                }),
                Effect.catchTag("Tool.Error", (error) =>
                  Effect.gen(function* () {
                    const failure = toSessionError(error)
                    const message = yield* ToolOutput.truncateText(toolOutput, failure.message)
                    yield* publisher.failTool(event.id, { ...failure, message }, error.metadata)
                  }),
                ),
              ),
            ).pipe(Effect.forkScoped),
          })
        }),
      ),
      Effect.ensuring(publisher.flush()),
    )

    // Keep the final tool and Step events uninterruptible, even when the work itself is cancelled.
    return yield* Effect.uninterruptibleMask((restore) =>
      Effect.gen(function* () {
        const stream = yield* restore(providerStream).pipe(Effect.exit)
        const streamFailure = Option.getOrUndefined(Exit.findErrorOption(stream))
        const streamDefect =
          Exit.isFailure(stream) && Cause.hasDies(stream.cause) ? Cause.squash(stream.cause) : undefined
        const streamInterrupted = Exit.hasInterrupts(stream)
        // Cancelled before the start snapshot existed: record nothing, as when the capture preceded the request.
        if (
          Exit.isFailure(stream) &&
          streamInterrupted &&
          !publisher.hasStarted() &&
          !pendingStartSnapshot.pollUnsafe()
        )
          return yield* Effect.failCause(stream.cause)
        if (publisher.hasStarted()) yield* publisher.streamed()
        if (streamInterrupted) yield* stopTools
        const fibers = toolRuns.map((run) => run.fiber)
        // Waiting for every tool hides a failure behind a sibling that keeps running, so a decline would leave the
        // step waiting for that sibling instead of stopping it. Watch for the first failure and stop the rest. During a
        // handoff an interrupt-only exit is not a failure: a tool that already saved its work ends that way, and
        // stopping its siblings would take them down mid-save. Outside one, it fails the step as it always has.
        const joined =
          fibers.length === 0
            ? yield* restore(Effect.succeed<Array<Exit.Exit<void, SessionModelRequest.InteractionError>>>([])).pipe(
                Effect.exit,
              )
            : yield* restore(
                Effect.raceAll([
                  Fiber.awaitAll(fibers),
                  Effect.raceAll(
                    fibers.map((fiber) =>
                      Fiber.await(fiber).pipe(
                        Effect.flatMap((exit) =>
                          Exit.isFailure(exit) && !(handingOff() && Cause.hasInterruptsOnly(exit.cause))
                            ? Effect.void
                            : Effect.never,
                        ),
                      ),
                    ),
                  ).pipe(Effect.andThen(stopTools), Effect.andThen(Fiber.awaitAll(fibers))),
                ]),
              ).pipe(Effect.exit)
        const recorded = publisher.record()
        if (!streamInterrupted && Exit.isFailure(joined) && fibers.length > 0) {
          suspending = Exit.isSuccess(stream) && !input.isLocationClosed()
          yield* stopTools
        }
        // Read each tool's exit once all have ended, so what they raised while stopping (a decline, a defect) counts.
        const exits = fibers.length === 0 ? [] : Exit.isSuccess(joined) ? joined.value : yield* Fiber.awaitAll(fibers)
        const tools = classifyToolExits(exits, toolRuns, Exit.hasInterrupts(joined), input.isLocationClosed())
        // A normal shutdown can leave a finished provider step open. Only calls that detached
        // from an actual wait qualify. A user stop, a failed sibling or a partial stream never does.
        if (
          suspend() &&
          input.placement &&
          recorded.finish &&
          !recorded.failure &&
          recorded.finish.finish !== "unknown" &&
          (Exit.isSuccess(stream) || Cause.hasInterruptsOnly(stream.cause)) &&
          !tools.failure &&
          !tools.interactions.length
        ) {
          const { usage, ...finish } = recorded.finish
          const end = {
            sessionID: input.sessionID,
            assistantMessageID: input.assistantMessageID,
            ...finish,
            ...SessionUsage.record(usage, input.model.cost),
          }
          const placement = input.placement
          const pending = toolRuns.flatMap(({ interaction: { id, waiting, shell } }) =>
            waiting
              ? [
                  [
                    SessionEvent.Tool.Durable,
                    {
                      sessionID: input.sessionID,
                      assistantMessageID: input.assistantMessageID,
                      id,
                      data: Interaction.encode({
                        ...placement,
                        type: "interaction@1",
                        end,
                        wait: waiting,
                        ...(shell ? { shell } : {}),
                      }),
                    },
                  ] as const,
                ]
              : [],
          )
          if (isReadonlyArrayNonEmpty(pending)) {
            yield* bus.publishAll(pending)
            return yield* Effect.interrupt
          }
        }
        // A server handing its process daemon or Code Mode scripts over leaves the step as a crash would: unsettled
        // calls and no step end. The next server settles them when the Session resumes, and takes over the shell
        // commands still running for them. Any other interrupt settles the calls here.
        if (
          (streamInterrupted || tools.interrupted) &&
          tools.interactions.length === 0 &&
          input.interruption?.() !== "user" &&
          handingOff()
        )
          return yield* Effect.interrupt

        if (
          !recorded.outputStarted &&
          streamFailure instanceof AIError &&
          (streamFailure.reason._tag === "MediaLimit" || streamFailure.reason._tag === "PayloadTooLarge") &&
          input.recoverMedia !== undefined &&
          (yield* restore(input.recoverMedia(streamFailure, input.prepared.request)))
        ) {
          yield* Effect.logWarning("provider rejected request media; trimming older media and retrying", {
            sessionID: input.sessionID,
            model: input.model.ref,
            kind: legacyNames(streamFailure.reason).kind,
            message: streamFailure.message,
          })
          return Outcome.TrimMedia()
        }

        if (
          !recorded.outputStarted &&
          streamFailure instanceof AIError &&
          (streamFailure.reason._tag === "ContextOverflow" || streamFailure.reason._tag === "PayloadTooLarge") &&
          (yield* restore(input.recoverOverflow))
        ) {
          yield* Effect.logWarning("provider rejected the request as too long; compacting", {
            sessionID: input.sessionID,
            model: input.model.ref,
            kind: legacyNames(streamFailure.reason).kind,
            message: streamFailure?.message,
          })
          return Outcome.Compacted()
        }

        if (
          !recorded.outputStarted &&
          streamFailure instanceof AIError &&
          streamFailure.reason._tag === "InvalidReasoning" &&
          sendsEmptySignature(input.prepared.request, metadataKey) &&
          (yield* restore(input.recoverSignature))
        ) {
          yield* Effect.logWarning("provider rejected thinking with an empty signature; requiring signatures", {
            sessionID: input.sessionID,
            provider: input.model.ref.providerID,
            model: input.model.ref.id,
          })
          return Outcome.RequireSignature()
        }
        const contentFiltered =
          Exit.isSuccess(stream) && recorded.finish?.finish === "content-filter" ? recorded.failure : undefined
        const unknownFinish =
          Exit.isSuccess(stream) && recorded.finish?.finish === "unknown"
            ? new AIError({
                reason: new AIError.Provider({
                  message: "The provider response ended with an unknown finish reason.",
                  problem: "incomplete-stream",
                }),
              })
            : undefined
        const contentFilterFailure = contentFiltered
          ? new AIError({ reason: new AIError.ContentFilter({ message: contentFiltered.message }) })
          : undefined
        const llmFailure =
          (streamFailure instanceof AIError ? streamFailure : undefined) ?? unknownFinish ?? contentFilterFailure
        const llmError =
          contentFiltered ??
          (llmFailure && !recorded.providerFailed ? toSessionError(llmFailure) : undefined) ??
          // The publisher dies on an invariant violation in provider data, such as a repeated tool call id.
          // Settle the assistant and its tools with that defect before the cause leaves the step.
          (streamDefect !== undefined && recorded.outputStarted ? toSessionError(streamDefect) : undefined)
        const tokens = recorded.finish?.usage
        yield* Effect.annotateCurrentSpan({
          ...(firstOutputAt === undefined ? {} : { "opencode.llm.first_output_ms": firstOutputAt - started }),
          ...(recorded.finish === undefined ? {} : { "gen_ai.response.finish_reasons": [recorded.finish.finish] }),
          ...(tokens?.inputTokens === undefined ? {} : { "gen_ai.usage.input_tokens": tokens.inputTokens }),
          ...(tokens?.outputTokens === undefined ? {} : { "gen_ai.usage.output_tokens": tokens.outputTokens }),
          ...(tokens?.cacheReadInputTokens === undefined
            ? {}
            : { "gen_ai.usage.cache_read.input_tokens": tokens.cacheReadInputTokens }),
          ...(tokens?.cacheWriteInputTokens === undefined
            ? {}
            : { "gen_ai.usage.cache_creation.input_tokens": tokens.cacheWriteInputTokens }),
          ...(llmFailure === undefined ? {} : { "error.type": legacyNames(llmFailure.reason).tag }),
        })
        if (
          input.recoverContinuation &&
          llmFailure?.reason._tag === "Network" &&
          (llmFailure.reason.recovery === "retry-full" || llmFailure.reason.recovery === "rotate-and-retry-full") &&
          !recorded.outputStarted
        )
          return Outcome.RecoverFull()
        const retry =
          llmFailure &&
          llmError &&
          llmFailure.reason._tag !== "ContextOverflow" &&
          llmFailure.reason._tag !== "PayloadTooLarge" &&
          llmFailure.reason._tag !== "MediaLimit"
            ? yield* restore(
                input.retry(
                  llmFailure,
                  llmError,
                  llmFailure.isRetryable || (recorded.outputStarted && isInterruptedStream(llmFailure)),
                ),
              )
            : undefined
        if (llmError && retry?.retry && !recorded.outputStarted) {
          // Retry state projects onto the existing assistant, even before it has produced output.
          yield* publisher.startAssistant()
          return Outcome.Retry({ error: llmError, decision: retry })
        }
        if (llmError) yield* publisher.failAssistant(llmError)

        // A reload cancels pending interactions (and their running siblings) without ending the turn;
        // record them as tool.interrupted so providers can distinguish them from user stops.
        const stopped = Exit.hasInterrupts(joined) || input.interruption?.() !== undefined
        const locationShutdown =
          Exit.isSuccess(stream) &&
          !recorded.providerFailed &&
          !stopped &&
          input.isLocationClosed() &&
          tools.interactions.length > 0 &&
          !tools.interactions.some((interaction) => interaction.user)
        for (const interaction of tools.interactions)
          yield* publisher.failTool(interaction.call.id, {
            type: locationShutdown ? "tool.interrupted" : "aborted",
            message: interaction.message,
          })
        const interrupted = tools.interactions.length > 0 || streamInterrupted || tools.interrupted
        const toolFailure = locationShutdown
          ? TOOLS_SHUTDOWN
          : interrupted
            ? TOOLS_INTERRUPTED
            : tools.failure !== undefined
              ? toSessionError(Cause.squash(tools.failure))
              : recorded.providerFailed
                ? TOOLS_INTERRUPTED
                : undefined
        if (toolFailure) yield* publisher.failUnsettledTools(toolFailure)
        if (interrupted) yield* publisher.failAssistant(STEP_INTERRUPTED)

        // Parsers may leave unfinished calls without an execution event. Skip when the provider already
        // failed the step (e.g. content-filter, which also sets llmError), since tools were settled above.
        if (!recorded.providerFailed && (llmError || Exit.isSuccess(stream))) {
          const missing = yield* publisher.failUnsettledTools(RESULT_MISSING, "hosted")
          if (missing && !llmError && !recorded.finish) yield* publisher.failAssistant(RESULT_MISSING)
          yield* publisher.failIncompleteTools()
        }

        const record = publisher.record()
        if (record.finish || record.failure) {
          const startSnapshot = yield* Fiber.join(pendingStartSnapshot)
          // Skip a second full git tree capture only when no local tools ran and no background work was active
          // when the step started; a job finishing mid-step may still write files that revert must record.
          const snapshot =
            toolRuns.length === 0 && !input.hasBackgroundWork ? startSnapshot : yield* snapshots.capture()
          const files =
            startSnapshot && snapshot
              ? startSnapshot === snapshot
                ? []
                : yield* snapshots
                    .files({ from: startSnapshot, to: snapshot })
                    .pipe(Effect.orElseSucceed(() => undefined))
              : undefined
          const usage = record.finish ? SessionUsage.record(record.finish.usage, input.model.cost) : undefined
          if (usage) yield* Effect.annotateCurrentSpan("opencode.usage.cost_usd", usage.cost)
          if (record.failure) yield* publisher.publishStepFailure({ ...usage, snapshot, files })
          if (record.finish && usage && !record.failure)
            yield* bus.publish(SessionEvent.Step.Ended, {
              sessionID: input.sessionID,
              assistantMessageID: yield* publisher.startAssistant(),
              finish: record.finish.finish,
              rawFinish: record.finish.rawFinish,
              native: record.finish.native,
              ...usage,
              snapshot,
              files,
            })
        }

        if (llmError && retry?.retry && tools.interactions.length === 0 && !tools.interrupted)
          return Outcome.Retry({ error: llmError, decision: retry, freshAssistant: true })

        if (Exit.isFailure(stream)) return yield* Effect.failCause(stream.cause)
        if (tools.interactions.length > 0) {
          // A user rejection still stops the session if a sibling was cancelled by a reload.
          if (tools.interactions.some((interaction) => interaction.user)) {
            if (input.stopReason) yield* input.stopReason("user")
            return yield* Effect.interrupt
          }
          // Only a closed Location hands off to a new one. Otherwise keep the claim for restart.
          if (locationShutdown) return Outcome.Reloaded()
          if (input.isLocationClosed() && !stopped) return Outcome.Completed({ needsContinuation: true })
          return yield* Effect.interrupt
        }
        if (tools.interrupted && tools.failure) return yield* Effect.failCause(tools.failure)
        if (tools.interrupted && Exit.isFailure(joined)) return yield* Effect.failCause(joined.cause)
        if (record.failure) return yield* new StepFailedError({ error: record.failure })
        const needsContinuation = !endsTurn && !input.lastStep && record.needsContinuation
        if (record.finish?.finish === "length") return Outcome.OutputLimit({ needsContinuation })
        // A tool-calls finish that carried no tool calls is as empty as a bare stop.
        if ((record.finish?.finish === "stop" || record.finish?.finish === "tool-calls") && !record.hasVisibleOutput)
          return Outcome.EmptyResponse()
        return Outcome.Completed({ needsContinuation })
      }),
    )
  }, Effect.scoped)

  return { attempt }
})

export function classifyInteraction(error: SessionModelRequest.InteractionError, closed: boolean) {
  if (error._tag === "Permission.DeclinedError") return { user: true, message: "The user declined this tool call" }
  if (error._tag === "Permission.CancelledError") return { user: false, message: error.message }
  // Questions use the same error for a dismissal and for a form closed by shutdown.
  if (closed) return { user: false, message: "Interaction cancelled because the location shut down" }
  return { user: true, message: error.message }
}

// Thinking the route streamed with an empty signature goes back the same way unless config requires signatures.
const sendsEmptySignature = (request: TextRequest, key: string) =>
  request.model.compatibility?.requireSignature === undefined &&
  request.messages.some(
    (message) =>
      message.role === "assistant" &&
      message.content.some(
        (part) => part.type === "reasoning" && part.text.trim() !== "" && part.native?.[key]?.signature === "",
      ),
  )

const isInterruptedStream = (failure: AIError) => {
  if (failure.reason._tag === "Provider") return failure.reason.problem === "incomplete-stream"
  if (failure.reason._tag === "Network" || failure.reason._tag === "Timeout") return failure.reason.operation === "read"
  return false
}

/** Tool.Error settles in each fiber; only interaction errors remain in the typed error channel. */
const classifyToolExits = (
  exits: ReadonlyArray<Exit.Exit<void, SessionModelRequest.InteractionError>>,
  runs: ReadonlyArray<{ readonly call: ToolCallEvent }>,
  // The step was interrupted while it waited for its tools.
  interruptedWhileWaiting: boolean,
  closed: boolean,
) => {
  const interactions = exits.flatMap((exit, index) =>
    Exit.isFailure(exit)
      ? exit.cause.reasons.flatMap((reason) =>
          Cause.isFailReason(reason) ? [{ call: runs[index].call, ...classifyInteraction(reason.error, closed) }] : [],
        )
      : [],
  )
  const causes = exits.flatMap((exit) => (Exit.isFailure(exit) ? [exit.cause] : []))
  const failure = causes
    .flatMap((cause) => {
      if (Cause.hasInterrupts(cause)) return []
      const reasons = cause.reasons.filter(Cause.isDieReason)
      return reasons.length > 0 ? [Cause.fromReasons<never>(reasons)] : []
    })
    .at(0)
  return { interrupted: interruptedWhileWaiting || causes.some(Cause.hasInterrupts), interactions, failure }
}

// How long a user's stop waits for the tools it asked to stop before interrupting them.
const COOPERATIVE_STOP = "5 seconds"

type Cancel = ReturnType<typeof makeCancel>

/**
 * A tool call's `cancel`. `trigger` completes it, and reports whether the tool was awaiting it, so would stop on its
 * own; a tool that was not is interrupted instead.
 */
export const makeCancel = () => {
  let listeners = 0
  let cancelled = false
  const gate = Deferred.makeUnsafe<void>()
  return {
    effect: Effect.suspend(() => {
      if (cancelled) return Effect.void
      listeners++
      return Deferred.await(gate).pipe(
        Effect.ensuring(
          Effect.sync(() => {
            listeners--
          }),
        ),
      )
    }),
    trigger: () => {
      cancelled = true
      if (listeners === 0) return false
      Deferred.doneUnsafe(gate, Exit.void)
      return true
    },
  }
}
