export * as SessionRunnerLLM from "./llm.js"

import { Message } from "@opencode/ai/effect"
import { and, desc, eq, inArray, sql } from "drizzle-orm"
import { Cause, Effect, Exit, FiberMap, Layer, Option, Schema } from "effect"
import { Database } from "../../database/database.js"
import { Bus } from "../../bus.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { ServerHandoff } from "../../codemode/handoff-signal.js"
import { Environment } from "../../environment/index.js"
import { Flag } from "../../flag.js"
import { LocationLifecycle } from "../../location-lifecycle.js"
import { Location } from "../../location.js"
import { Environments } from "../../environments.js"
import { Agent } from "../../agent.js"
import { FileAccess } from "../../file-access.js"
import { ShellSelect } from "../../shell/select.js"
import { SessionCwd } from "../cwd.js"
import { InstructionState } from "../instruction-state.js"
import { SessionCompaction } from "../compaction.js"
import { CodeModeRepl } from "../../codemode/repl.js"
import { SessionContext } from "../context.js"
import { SessionEvent } from "../event.js"
import { SessionInbox } from "../inbox.js"
import { SessionBackground } from "../background.js"
import { Job } from "../../job.js"
import { KV } from "../../kv.js"
import { SessionHistory } from "../history.js"
import { SessionModelRequest } from "../model-request.js"
import { SessionModelTransport } from "../model-transport.js"
import { SessionMessage } from "../message.js"
import { SessionSchema } from "../schema.js"
import { SessionStore } from "../store.js"
import { SessionMessageTable } from "../sql.js"
import { SessionTitle } from "../title.js"
import { MediaLimit } from "../media-limit.js"
import { ThinkingSignature } from "../thinking-signature.js"
import { toSessionError } from "../to-session-error.js"
import { DrainResult, reach, Service, type Interface, type Position } from "./index.js"
import { Snapshot } from "../../snapshot.js"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { aiClient } from "../../effect/app-node-platform.js"
import { StepFailedError } from "../error.js"
import { SessionRunnerRetry } from "./retry.js"
import { SessionStep } from "./step.js"
import { PersistentPty } from "../../persistent-pty/index.js"
import { ToolOutput } from "../../tool-output.js"
import { Plugin } from "../../plugin.js"
import { PluginHooks } from "../../plugin/hooks.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { Instructions } from "../../instructions/index.js"
import { Skill } from "../../skill.js"
import { SessionAcpTurn } from "../acp/turn.js"
import { splitInput, transcript } from "../acp/history.js"
import { AcpBackend } from "../acp/backend.js"
import { backendOf } from "../acp/mapping.js"

const ACP_INSTRUCTION_KEYS = new Set(["core/instructions", "core/reference-guidance", "core/agent"])
const isAcpInstructionKey = (key: string) => ACP_INSTRUCTION_KEYS.has(key) || key.startsWith("api/")

const renderAcpSkills = (skills: ReadonlyArray<Skill.Info>) => {
  const available = skills
    .filter(
      (skill) =>
        skill.description !== undefined && skill.autoinvoke !== false && skill.path && !Skill.isUri(skill.path),
    )
    .toSorted((a, b) => a.id.localeCompare(b.id))
  if (available.length === 0) return undefined
  return [
    "Skills provide specialized instructions and workflows for specific tasks.",
    "When a task matches a skill's description, read its SKILL.md file at the listed path before proceeding.",
    "A skill already included in the user's message as <skill_content> does not need to be read again.",
    "<available_skills>",
    ...available.flatMap((skill) => [
      "  <skill>",
      `    <name>${skill.name}</name>`,
      `    <description>${skill.description}</description>`,
      `    <path>${skill.path}</path>`,
      "  </skill>",
    ]),
    "</available_skills>",
  ].join("\n")
}

const MAX_MEDIA_RECOVERIES = 4

const MAX_STEPS_PROMPT =
  "This is your last step: tools won't run. Reply with what you did, what's left, and what to do next."

const CONTINUE_AFTER_OUTPUT_LIMIT =
  "Your last response hit the output token limit (stop reason: length). Do not apologize, recap, or repeat yourself. Break the remaining work into smaller pieces."

const AcpContextUsage = Schema.Struct({
  contextSize: Schema.Number,
  contextUsed: Schema.Number,
})

export const shouldAutoCompactAcp = (
  messages: readonly SessionMessage.Info[],
  backendID: string,
  autoCeiling: (contextSize: number) => number | undefined,
  configuredLimit = 0,
) => {
  const last = messages.at(-1)
  if (!last || (last.type === "compaction" && last.status === "completed")) return false
  // Find the last reply for this ACP backend, stopping at any completed compaction or failed
  // automatic summary so switching to another provider and back still compacts a full ACP session
  // without retrying a failed automatic summary on the next wake.
  const reply = messages.findLast(
    (message) =>
      (message.type === "assistant" && backendOf(message) === backendID) ||
      (message.type === "compaction" &&
        (message.status === "completed" || (message.reason === "auto" && message.status === "failed"))),
  )
  if (reply?.type !== "assistant") return false
  const usage = Option.getOrUndefined(Schema.decodeUnknownOption(AcpContextUsage)(reply.native?.acp))
  if (!usage) return false
  const contextSize = configuredLimit > 0 ? Math.min(configuredLimit, usage.contextSize) : usage.contextSize
  const ceiling = autoCeiling(contextSize)
  return ceiling !== undefined && usage.contextUsed >= ceiling
}

type DrainInput = Parameters<Interface["drain"]>[0]

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const flags = yield* Flag.Service
    const lifecycle = yield* LocationLifecycle.Service
    const store = yield* SessionStore.Service
    const context = yield* SessionContext.Service
    const modelTransport = yield* SessionModelTransport.Service
    const db = (yield* Database.Service).db
    const inbox = yield* SessionInbox.Service
    const compaction = yield* SessionCompaction.Service
    const plugins = yield* Plugin.Service
    const hooks = yield* PluginHooks.Service
    const jobs = yield* Job.Service
    const title = yield* SessionTitle.Service
    const steps = yield* SessionStep.make
    const acp = yield* SessionAcpTurn.make
    const models = yield* Model.Service
    const backends = yield* AcpBackend.Service
    const skills = yield* Skill.Service
    const environment = yield* Environment.Service
    const cwd = yield* SessionCwd.make
    const pty = yield* PersistentPty.Service
    const handoff = yield* ServerHandoff.Service
    const repl = yield* CodeModeRepl.Service
    const mediaLimits = yield* MediaLimit.Service
    const signatures = yield* ThinkingSignature.Service
    // Title generation starts once input is visible and must not delay model execution.
    const titles = yield* FiberMap.make<SessionSchema.ID, void, never>()

    // Completes an assistant whose step never published a terminal, so its row cannot stay open.
    const settleAssistant = (sessionID: SessionSchema.ID, assistantMessageID: SessionMessage.ID, backend?: string) =>
      bus.publish(SessionEvent.Step.Failed, {
        sessionID,
        assistantMessageID,
        error: { type: "aborted", message: "Step interrupted" },
        ...(backend === undefined ? {} : { native: { acpBackend: backend } }),
      })

    // Each drain is one turn and starts its own trace, whatever fiber woke it.
    const drain = Effect.fn("SessionRunner.drain", { root: true })(function* (input: DrainInput) {
      const sessionID = input.sessionID
      const promotable = input.promotable ?? "input"
      let at: Position = input.at ?? { _tag: "Fresh", forced: false }
      // The step allowance. `at` carries it for a handoff: a mid-turn reset to step 1 always runs
      // that step, which records the next position, before the next handoff can happen.
      let step = at._tag === "Continue" ? at.step : 1
      let entering = true
      // A control can take over a boundary after its step hook ran; the rerun isn't the first step again.
      let hooked = false
      if (at._tag === "Fresh" && !at.forced) {
        const pending = yield* SessionInbox.boundary(db, sessionID, reach(at, entering, promotable))
        if (pending._tag === "Empty" || pending._tag === "Parked") return DrainResult.Complete()
      }
      yield* plugins.awaitActivation
      yield* settleStaleCompactions(sessionID)
      yield* settleStaleToolCalls(sessionID)

      const advanceToStep = Effect.fn("SessionRunner.advanceToStep")(() =>
        Effect.uninterruptibleMask((restore) =>
          Effect.gen(function* () {
            while (true) {
              if (lifecycle.isClosed()) {
                yield* restore(modelTransport.close(sessionID))
                return DrainResult.Reloaded({ at })
              }
              // Location entry and idle boundaries allow queued controls, not necessarily queued prompts.
              const pending = yield* inbox.serialized(
                sessionID,
                Effect.gen(function* () {
                  const next = yield* SessionInbox.boundary(db, sessionID, reach(at, entering, promotable))
                  if (next._tag !== "Control") return next
                  const item = next.item
                  if (item.type === "compaction")
                    yield* bus.publishAll([
                      [SessionEvent.InboxDelivered, { sessionID, inboxID: item.id }],
                      [SessionEvent.Compaction.Started, { sessionID, reason: "manual", inputID: item.id }],
                    ])
                  if (item.type === "move")
                    yield* restore(
                      Effect.gen(function* () {
                        yield* modelTransport.close(sessionID)
                        yield* bus.publishAll([
                          [SessionEvent.InboxDelivered, { sessionID, inboxID: item.id }],
                          [SessionEvent.Moved, { sessionID, ...item.payload }],
                        ])
                      }),
                    )
                  return next
                }),
              )
              // Anything but a steer outside a turn starts a fresh one, with a fresh step allowance.
              const steered =
                pending._tag === "Control"
                  ? pending.item.delivery === "steer"
                  : pending._tag === "Promote" && pending.items[0].delivery === "steer"
              if (at._tag !== "Continue" && !steered) {
                entering = true
                step = 1
              }
              // The destination drain picks up unforced: the move itself was this boundary's work.
              if (pending._tag === "Control" && pending.item.type === "move")
                return DrainResult.Moved({ at: at._tag === "Fresh" ? { _tag: "Fresh", forced: false } : at })
              if (pending._tag === "Control") {
                const inputID = pending.item.id
                const compacted = yield* restore(
                  Effect.gen(function* () {
                    yield* plugins.awaitActivation
                    const selected = yield* context.select(sessionID)
                    const model = selected.session.model
                    const backend = yield* acpBackend(model)
                    if (model && backend) {
                      const target = yield* resolveAcp(selected, sessionID, model, backend, "compaction")
                      const history = transcript(yield* store.context(sessionID, "local"))
                      return yield* acp.compact({
                        sessionID,
                        model: target.model,
                        backend,
                        modelID: target.modelID,
                        cwd: target.cwd,
                        history,
                        reason: "manual",
                        inputID,
                        unavailable: target.unavailable,
                      })
                    }
                    const resolved = yield* context.resolveModel(selected.session, {
                      kind: "compaction",
                      agent: selected.agent.id,
                    })
                    // Preview updates without admitting them after the already-delivered compaction marker.
                    const history = yield* SessionHistory.preview(db, sessionID, selected.instructions, resolved)
                    const result = yield* compaction.compact({
                      reason: "manual",
                      inputID,
                      context: {
                        session: selected.session,
                        agent: selected.agent,
                        tools: selected.tools,
                        model: resolved,
                        initial: history.initial,
                        messages: history.messages,
                      },
                    })
                    if (result.status === "completed") mediaLimits.clearSession(sessionID)
                    return result
                  }).pipe(
                    Effect.catch((error) =>
                      bus.publish(SessionEvent.Compaction.Failed, {
                        sessionID,
                        reason: "manual",
                        inputID,
                        error: toSessionError(error),
                      }),
                    ),
                  ),
                ).pipe(Effect.exit)
                if (Exit.isFailure(compacted)) {
                  yield* bus.publish(SessionEvent.Compaction.Failed, {
                    sessionID,
                    reason: "manual",
                    error: Cause.hasInterruptsOnly(compacted.cause)
                      ? { type: "aborted", message: "Compaction cancelled" }
                      : { type: "compaction.failed", message: Cause.pretty(compacted.cause) },
                    inputID,
                  })
                  return yield* Effect.failCause(compacted.cause)
                }
                if (at._tag === "Fresh") at = { _tag: "Fresh", forced: false }
                continue
              }
              if ((at._tag === "BetweenTurns" || (at._tag === "Fresh" && !at.forced)) && pending._tag !== "Promote") {
                // Control-only drains such as a manual compaction never ran the model, so they skip the hook.
                if (pending._tag === "Parked" || at._tag !== "BetweenTurns") return DrainResult.Complete()
                // The Session would go idle; a plugin may admit input to keep this execution working.
                yield* restore(
                  SessionBackground.outstanding(jobs, store, sessionID).pipe(
                    Effect.flatMap((background) =>
                      hooks.trigger("session", "experimental.idle", { sessionID, background }),
                    ),
                  ),
                )
                if (!(yield* SessionInbox.has(db, sessionID, "input"))) return DrainResult.Complete()
                continue
              }
              const ready = yield* restore(
                Effect.gen(function* () {
                  const selected = yield* prepareContext(sessionID)
                  const model = selected.session.model
                  const backend = yield* acpBackend(model)
                  const isAcp = Boolean(model && backend)
                  const promoteScope = entering && at._tag !== "Continue" ? promotable : "steer"
                  let recorded = 0
                  let stepMessages: ReadonlyArray<SessionInbox.SyntheticNote> | undefined
                  if (!isAcp) {
                    // Before the prompt this step delivers, so taking back an interrupted prompt still finds it unanswered.
                    recorded = yield* recordStep(
                      sessionID,
                      !hooked && (at._tag === "Fresh" || (at._tag === "BetweenTurns" && !steered)),
                    )
                    hooked = true
                  }
                  const autoCompact =
                    model && backend
                      ? yield* Effect.gen(function* () {
                          const priorMessages = transcript(yield* store.context(sessionID, "local"))
                          const catalog = (yield* models.all()).filter((info) => !info.package)
                          const matched = backend.resolve(catalog, model, selected.session.location.directory)
                          const limit =
                            matched?.limit ??
                            catalog.find((info) => info.providerID === model.providerID && info.id === model.id)?.limit
                          const configuredLimit = limit ? SessionCompaction.inputWindow(limit) : 0
                          if (
                            !shouldAutoCompactAcp(
                              priorMessages,
                              backend.id,
                              compaction.autoCeiling,
                              configuredLimit,
                            )
                          )
                            return
                          const target = yield* resolveAcp(selected, sessionID, model, backend, "compaction")
                          if (target.unavailable) return
                          return { priorMessages, target }
                        })
                      : undefined
                  if (isAcp && !autoCompact) {
                    const planned = yield* SessionInbox.boundary(db, sessionID, promoteScope)
                    if (planned._tag === "Promote" && planned.items.some((item) => item.type === "user")) {
                      // Run async plugin hooks outside the per-session inbox lock so hooks can call
                      // session controls (compact/move/cancel) without deadlocking or blocking user actions.
                      stepMessages = yield* collectStep(
                        sessionID,
                        !hooked && (at._tag === "Fresh" || (at._tag === "BetweenTurns" && !steered)),
                      )
                    }
                  }
                  const deferred = { compact: false }
                  let committedUser = false
                  // Delivery re-plans after preparation; only a fresh turn's entry may take a queued prompt.
                  const promoted = yield* inbox.promote(
                    sessionID,
                    promoteScope,
                    isAcp
                      ? (items) => {
                          if (!items.some((item) => item.type === "user")) return false
                          if (autoCompact) {
                            deferred.compact = true
                            return true
                          }
                          // Defer if a user steer arrived after our pre-check (either as next.items or joining a
                          // synthetic-only queued item) so experimental.step runs outside the lock before delivery.
                          if (stepMessages === undefined) return true
                          return false
                        }
                      : undefined,
                    isAcp
                      ? (items) => {
                          if (!items.some((item) => item.type === "user")) return undefined
                          committedUser = true
                          return stepMessages
                        }
                      : undefined,
                  )
                  if (committedUser) {
                    recorded = stepMessages?.length ?? 0
                    hooked = true
                  }
                  if (deferred.compact && autoCompact && backend) {
                    const compacted = yield* acp.compact({
                      sessionID,
                      model: autoCompact.target.model,
                      backend,
                      modelID: autoCompact.target.modelID,
                      cwd: autoCompact.target.cwd,
                      history: promoted
                        ? transcript(yield* store.context(sessionID, "local"))
                        : autoCompact.priorMessages,
                      reason: "auto",
                      unavailable: autoCompact.target.unavailable,
                    })
                    // Recoverable compaction failures (e.g. peer disconnect, timeout, truncated/empty summary)
                    // fall back to promoting the user prompt onto a fresh peer with bounded history.
                    if (compacted.status === "failed" && !compacted.recoverable)
                      return yield* new StepFailedError({ error: compacted.error })
                    // Re-enter the outer loop so lifecycle closure, controls, and model changes are re-checked.
                    return undefined
                  }
                  // A control admitted during context preparation owns this boundary.
                  if (promoted === undefined) return undefined
                  if (model && backend) {
                    // Forced recovery can settle an interrupted transcript, but only new user
                    // input may dispatch an external agent that can have performed side effects.
                    if (!promoted) {
                      if (at._tag !== "Continue") return DrainResult.Complete()
                      at = { _tag: "Fresh", forced: false }
                      return undefined
                    }
                    const messages = transcript(yield* store.context(sessionID, "local"))
                    const batch = splitInput(messages, promoted + recorded)
                    if (!batch?.current.some((message) => message.type === "user")) {
                      // A background-only batch cannot dispatch ACP, but queued user input may follow.
                      at = { _tag: "Fresh", forced: false }
                      return undefined
                    }
                    const target = yield* resolveAcp(selected, sessionID, model, backend, "primary")
                    const acpInstructions = target.unavailable
                      ? undefined
                      : yield* loadAcpInstructions(selected, sessionID)
                    if (
                      promoted > 0 &&
                      !selected.session.parentID &&
                      SessionTitle.isUntitled(selected.session) &&
                      !target.unavailable
                    ) {
                      const firstUser = batch.current.find((message) => message.type === "user")
                      if (firstUser?.type === "user" && firstUser.text.trim()) {
                        yield* FiberMap.run(
                          titles,
                          sessionID,
                          acp.title({
                            sessionID,
                            backend,
                            cwd: target.cwd,
                            modelID: target.modelID,
                            text: firstUser.text,
                          }),
                          { onlyIfMissing: true },
                        )
                      }
                    }
                    return {
                      _tag: "Acp" as const,
                      activeCwd: target.active,
                      input: {
                        sessionID,
                        agent: selected.agent.id,
                        model: target.model,
                        modelID: target.modelID,
                        backend,
                        cwd: target.cwd,
                        onContextLimit: target.onContextLimit,
                        instructions: acpInstructions,
                        agentSystem: selected.agent.info.system,
                        ...batch,
                        unavailable: target.unavailable,
                      },
                    }
                  }
                  if (promoted > 0 && !selected.session.parentID && SessionTitle.isUntitled(selected.session))
                    yield* FiberMap.run(titles, sessionID, title.generate(sessionID), {
                      onlyIfMissing: true,
                    })
                  if (promoted > 0) step = 1
                  return { _tag: "Ready" as const, context: yield* loadContext(selected) }
                }),
              )
              if (ready) return ready
            }
          }),
        ),
      )

      while (true) {
        const next = yield* advanceToStep()
        if (next._tag === "Acp") {
          hooked = false
          yield* acp.run(next.input).pipe(Effect.provideService(Environment.CurrentWorkingDirectory, next.activeCwd))
          at = { _tag: "BetweenTurns" }
          entering = false
          continue
        }
        if (next._tag !== "Ready") return next
        hooked = false
        const continuing = yield* runStep(next.context, step, input.interruption, input.stopReason)
        step++
        at = continuing ? { _tag: "Continue", step } : { _tag: "BetweenTurns" }
        entering = false
      }
    })

    const acpBackend = Effect.fnUntraced(function* (model: Model.Ref | undefined) {
      if (!model) return
      const info = yield* models.get(model.providerID, model.id)
      return yield* backends.get(model.providerID, Option.some(flags), info?.package)
    })

    const resolveAcp = Effect.fnUntraced(function* (
      selected: Effect.Success<ReturnType<typeof context.select>>,
      sessionID: SessionSchema.ID,
      model: Model.Ref,
      backend: AcpBackend.Descriptor,
      kind: "primary" | "compaction",
    ) {
      const resolved = (yield* hooks.trigger("session", "experimental.model.resolve", {
        sessionID,
        agent: selected.agent.id,
        kind,
        model,
      })).model
      const active = yield* cwd.current(sessionID)
      const enabled =
        !selected.session.parentID &&
        environment.local &&
        (!active || active.environment.local) &&
        (!backend.flag || (yield* flags.enabled(backend.flag)))
      const sameProvider = resolved.providerID === model.providerID
      const target =
        enabled && sameProvider
          ? backend.resolve(
              (resolved.id === model.id ? yield* models.available() : yield* models.all()).filter(
                (info) => !info.package,
              ),
              resolved,
              selected.session.location.directory,
            )
          : undefined
      return {
        ...target,
        model: resolved,
        active,
        cwd: active?.absolute ?? selected.session.location.directory,
        unavailable: target
          ? undefined
          : enabled
            ? (backend.unavailable?.(resolved) ?? `Model ${resolved.id} is unavailable for ${backend.name}`)
            : "ACP is only available for enabled, local, top-level Sessions",
      }
    })

    const loadAcpInstructions = Effect.fnUntraced(function* (
      selected: Effect.Success<ReturnType<typeof context.select>>,
      sessionID: SessionSchema.ID,
    ) {
      const portable = selected.instructions.filter((source) => isAcpInstructionKey(source.key))
      const rendered = Instructions.join(yield* InstructionState.renderCurrent(db, sessionID, portable))
      const policy = Permission.Policy.fromRules(selected.agent.info.permissions, selected.session.permissions ?? [])
      const catalog = renderAcpSkills(Skill.available(yield* skills.list(), policy))
      const combined = [rendered, catalog].filter((part): part is string => Boolean(part && part.trim())).join("\n\n")
      return combined || undefined
    })

    // Hook output is context, not input: written straight to history, so it never wakes the session or counts as a prompt.
    const collectStep = Effect.fn("SessionRunner.collectStep")(function* (sessionID: SessionSchema.ID, first: boolean) {
      const event = yield* hooks.trigger("session", "experimental.step", { sessionID, first, messages: [] })
      return event.messages
    })

    const recordStep = Effect.fn("SessionRunner.recordStep")(function* (sessionID: SessionSchema.ID, first: boolean) {
      const messages = yield* collectStep(sessionID, first)
      yield* Effect.forEach(messages, (item) =>
        bus.publish(SessionEvent.Synthetic, {
          sessionID,
          text: item.text,
          description: item.description,
          metadata: item.metadata,
        }),
      )
      return messages.length
    })

    const prepareContext = Effect.fn("SessionRunner.prepareContext")(function* (sessionID: SessionSchema.ID) {
      // Plugins can reload mid-turn; each step and retry must read the settled agents, models and skills.
      yield* plugins.awaitActivation
      const selected = yield* context.select(sessionID)
      // A blocked initial instruction baseline must leave admitted input pending.
      yield* InstructionState.prepare(db, bus, selected.instructions, sessionID)
      return selected
    })

    const loadContext = Effect.fn("SessionRunner.loadContext")(function* (selected: SessionContext.Selection) {
      const loaded = yield* context.load(selected)
      if (selected.replModeKey !== undefined && CodeModeRepl.needsEmptyNotice(loaded.messages)) {
        if (yield* repl.isEmpty(db, selected.session.id, selected.replModeKey)) {
          yield* bus.publish(SessionEvent.Synthetic, {
            sessionID: selected.session.id,
            text: CodeModeRepl.EMPTY_NOTICE,
            description: "Code Mode REPL reset",
            metadata: { notice: CodeModeRepl.NOTICE_KIND },
          })
          return yield* context.load(selected)
        }
      }
      return loaded
    })

    /** Owns logical Step policy; each attempt owns its streaming, tools, and durable settlement. */
    const runStep = Effect.fn("SessionRunner.runStep")(function* (
      first: SessionContext.Loaded,
      step: number,
      interruption: DrainInput["interruption"],
      stopReason: DrainInput["stopReason"],
    ) {
      const sessionID = first.session.id
      let assistantMessageID = SessionMessage.ID.create()
      const retry = yield* SessionRunnerRetry.make(bus, sessionID)
      let initial: SessionContext.Loaded | undefined = first
      let recoverOverflow = true
      let mediaRecoveries = MAX_MEDIA_RECOVERIES
      let recoverSignature = true
      let recoverContinuation = true
      let retryAttempt: number | undefined
      let compactedSinceStep = false
      while (true) {
        // Reuse boundary preparation once; retries refresh context without delivering more input.
        const checked =
          initial ??
          (yield* prepareContext(sessionID).pipe(
            Effect.flatMap(retryAttempt === undefined ? loadContext : context.load),
          ))
        initial = undefined
        const checkedEstimate = SessionCompaction.estimatePrompt(checked)
        const compacted = yield* compaction.compact({ reason: "auto", context: checked, estimate: checkedEstimate })
        if (compacted.status === "failed") return yield* new StepFailedError({ error: compacted.error })
        if (compacted.status === "completed") {
          mediaLimits.clearSession(sessionID)
          assistantMessageID = SessionMessage.ID.create()
          compactedSinceStep = true
          continue
        }
        // Only once the check has passed, so what the hook records can't start another compaction.
        const loaded =
          compactedSinceStep && (yield* recordStep(sessionID, false)) > 0
            ? yield* prepareContext(sessionID).pipe(Effect.flatMap(context.load))
            : checked
        compactedSinceStep = false
        const estimate = loaded === checked ? checkedEstimate : SessionCompaction.estimatePrompt(loaded)
        yield* compaction.precompute(Effect.succeed(loaded), estimate)
        const stepLimitReached = loaded.agent.info.steps !== undefined && step >= loaded.agent.info.steps
        const endsTurnTool =
          (yield* flags.enabled("codemode_agents")) &&
          CodeModeAgents.sessionMarker(loaded.session.id, loaded.session.metadata)?.structured === true
            ? CodeModeAgents.OUTPUT_TOOL
            : undefined
        const transcript = SessionModelRequest.baseTranscript({
          agent: loaded.agent.info,
          model: loaded.model,
          tools: loaded.tools,
          initial: loaded.initial,
          messages: loaded.messages,
          attachmentPaths: loaded.attachmentPaths,
        })
        const prepared = yield* context.request
          .primary({
            session: loaded.session,
            agent: loaded.agent.id,
            model: loaded.model,
            tools: loaded.tools,
            system: transcript.system,
            messages: stepLimitReached
              ? [
                  ...transcript.messages,
                  Message.assistant(
                    endsTurnTool === undefined
                      ? MAX_STEPS_PROMPT
                      : `This is your last step: only ${endsTurnTool} will run. Call ${endsTurnTool} now with your result.`,
                  ),
                ]
              : transcript.messages,
            webSocket: "session",
            inputTokens: estimate,
          })
          .pipe(
            // The hook event holds every message from before images are bounded, screenshots included, and is a separate
            // copy once a plugin hook has rewritten it. The step and its tool callbacks live as long as the slowest tool,
            // so they keep only what they use.
            Effect.map((prepared) => ({
              request: prepared.request,
              options: prepared.options,
              context: prepared.context,
              retry: prepared.retry,
              executeTool: prepared.executeTool,
            })),
          )
        const activeCwd = yield* cwd.current(sessionID)
        const outcome = yield* steps
          .attempt({
            isLocationClosed: lifecycle.isClosed,
            interruption,
            stopReason,
            // Flag off sees exactly the daemon ticket, as on dev.
            handoffPrepared: () => pty.handoffPrepared() || (flags.current().full_codemode.enabled && handoff.active()),
            sessionID,
            assistantMessageID,
            agent: loaded.agent.id,
            model: loaded.model,
            prepared: {
              ...prepared,
              // A tool call can arrive during a reload; its permission check reads the session's agent.
              executeTool: (call) => plugins.awaitActivation.pipe(Effect.andThen(prepared.executeTool(call))),
            },
            ...(endsTurnTool === undefined ? {} : { endsTurnTool }),
            ...(stepLimitReached ? { lastStep: true } : {}),
            retryAttempt,
            retry: (cause, error, proposed) =>
              retry.decide({
                cause,
                error,
                agent: loaded.agent.id,
                model: loaded.model.ref,
                hook: prepared.retry,
                retry: proposed,
              }),
            recoverContinuation,
            recoverOverflow: Effect.suspend(() =>
              recoverOverflow
                ? compaction
                    .compact({ reason: "overflow", context: loaded, estimate })
                    .pipe(Effect.map((result) => result.status === "completed"))
                : Effect.succeed(false),
            ),
            recoverMedia: (failure, request) =>
              Effect.sync(() => {
                if (mediaRecoveries <= 0) return false
                const media = SessionModelRequest.measureMedia(request.messages)
                if (failure.reason._tag === "MediaLimit") {
                  const detail = [failure.message, failure.reason.body]
                    .filter((v): v is string => Boolean(v))
                    .join("\n")
                  return mediaLimits.recordCountFailure(sessionID, loaded.model, detail, media.counts)
                }
                return mediaLimits.recordPayloadFailure(sessionID, loaded.model, media.bytes)
              }),
            recoverSignature: Effect.sync(() => {
              if (!recoverSignature) return false
              signatures.reject(loaded.model)
              return true
            }),
          })
          .pipe(Effect.provideService(Environment.CurrentWorkingDirectory, activeCwd))
        retryAttempt = undefined
        const completed = yield* SessionStep.Outcome.$match(outcome, {
          Completed: Effect.fnUntraced(function* (outcome) {
            // The Session is about to go idle, which leaves the background summary time to finish.
            if (!outcome.needsContinuation)
              yield* compaction.precompute(
                store.context(sessionID).pipe(Effect.map((messages) => ({ ...loaded, messages }))),
              )
            return outcome.needsContinuation
          }),
          Retry: Effect.fnUntraced(function* (outcome) {
            retryAttempt = outcome.decision.attempt
            yield* retry
              .wait({
                decision: outcome.decision,
                error: outcome.error,
                assistantMessageID,
              })
              .pipe(
                Effect.onInterrupt(() =>
                  outcome.freshAssistant || interruption?.() === "shutdown"
                    ? Effect.void
                    : settleAssistant(sessionID, assistantMessageID),
                ),
              )
            if (outcome.freshAssistant) assistantMessageID = SessionMessage.ID.create()
          }),
          OutputLimit: Effect.fn("SessionRunner.continueOutputLimit")(function* (outcome) {
            // The current response is included. User input or any other finish breaks the streak.
            const recent = yield* db
              .select({
                type: SessionMessageTable.type,
                finish: sql<string | null>`json_extract(${SessionMessageTable.data}, '$.finish')`,
              })
              .from(SessionMessageTable)
              .where(
                and(
                  eq(SessionMessageTable.session_id, sessionID),
                  inArray(SessionMessageTable.type, ["user", "assistant"]),
                ),
              )
              .orderBy(desc(SessionMessageTable.seq))
              .limit(3)
              .all()
              .pipe(Effect.orDie)
            const exhausted =
              recent.length === 3 && recent.every((row) => row.type === "assistant" && row.finish === "length")
            if (exhausted)
              return yield* new StepFailedError({
                error: {
                  type: "output-limit",
                  message: "Response still truncated after two output token limit continuations",
                },
              })
            if (outcome.needsContinuation) return true
            yield* bus.publish(SessionEvent.Synthetic, { sessionID, text: CONTINUE_AFTER_OUTPUT_LIMIT })
            assistantMessageID = SessionMessage.ID.create()
          }),
          Compacted: Effect.fnUntraced(function* () {
            recoverOverflow = false
            mediaLimits.clearSession(sessionID)
            assistantMessageID = SessionMessage.ID.create()
            compactedSinceStep = true
          }),
          TrimMedia: Effect.fnUntraced(function* () {
            mediaRecoveries--
          }),
          RequireSignature: Effect.fnUntraced(function* () {
            recoverSignature = false
          }),
          RecoverFull: Effect.fnUntraced(function* () {
            recoverContinuation = false
          }),
        })
        if (completed !== undefined) return completed
      }
    })

    const settleStaleCompactions = Effect.fn("SessionRunner.settleStaleCompactions")(function* (
      sessionID: SessionSchema.ID,
    ) {
      // A process death skips compaction finalizers. Include orphans behind a
      // completed checkpoint, and settle newest first to match event projection.
      const rows = yield* db
        .select()
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, sessionID),
            eq(SessionMessageTable.type, "compaction"),
            sql`json_extract(${SessionMessageTable.data}, '$.status') = 'running'`,
          ),
        )
        .orderBy(desc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
      for (const row of rows) {
        const message = yield* SessionHistory.decodeMessageRow(row)
        if (message.type !== "compaction") continue
        yield* bus.publish(SessionEvent.Compaction.Failed, {
          sessionID,
          reason: message.reason,
          inputID: message.id,
          error: { type: "compaction.interrupted", message: "Compaction was interrupted" },
        })
      }
    })

    const settleStaleToolCalls = Effect.fn("SessionRunner.settleStaleToolCalls")(function* (
      sessionID: SessionSchema.ID,
    ) {
      for (const message of yield* SessionHistory.incompleteAssistants(db, sessionID)) {
        if (message.type !== "assistant") continue
        for (const tool of message.content) {
          if (tool.type !== "tool" || (tool.state.status !== "streaming" && tool.state.status !== "running")) continue
          const metadata = tool.state.status === "running" ? tool.state.metadata : undefined
          const childID =
            tool.name === "subagent" && typeof metadata?.sessionID === "string" ? metadata.sessionID : undefined
          yield* bus.publish(SessionEvent.Tool.Failed, {
            sessionID,
            assistantMessageID: message.id,
            id: tool.id,
            error: {
              type: "aborted",
              message: `Tool execution interrupted: ${tool.name}${childID ? ` (sessionID: ${childID})` : ""}`,
            },
            ...(metadata && Object.keys(metadata).length > 0 ? { metadata } : {}),
            executed: tool.executed === true,
          })
        }
        yield* settleAssistant(sessionID, message.id, backendOf(message))
      }
    })

    return Service.of({
      drain: (input) => drain(input).pipe(Effect.annotateSpans("session.id", input.sessionID)),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [
    Bus.node,
    KV.node,
    Model.node,
    AcpBackend.node,
    Skill.node,
    Permission.node,
    Environment.node,
    FileAccess.node,
    ShellSelect.node,
    Agent.node,
    Flag.node,
    LocationLifecycle.node,
    Location.node,
    Environments.node,
    aiClient,
    SessionContext.node,
    SessionModelTransport.node,
    SessionStore.node,
    SessionInbox.node,
    SessionCompaction.node,
    Plugin.node,
    PluginHooks.node,
    Job.node,
    SessionTitle.node,
    MediaLimit.node,
    ThinkingSignature.node,
    Snapshot.node,
    PersistentPty.node,
    ServerHandoff.node,
    CodeModeRepl.node,
    ToolOutput.node,
    Database.node,
  ],
})
