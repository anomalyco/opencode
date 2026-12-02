/// <reference path="../../markdown.d.ts" />

export * as CodeModeAgentsPlugin from "./codemode-agents.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Cause, Effect, Exit, Result, type Schema, Scope } from "effect"
import { Agent } from "../../agent.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { Config } from "../../config.js"
import { Flag } from "../../flag.js"
import { Job } from "../../job.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { AbsolutePath } from "../../schema.js"
import { Session } from "../../session.js"
import type { SessionMessage } from "../../session/message.js"
import { SessionSchema } from "../../session/schema.js"
import { SubagentCompletion } from "../../session/subagent-completion.js"
import { SubagentDepth } from "../../session/subagent-depth.js"
import { toSessionError } from "../../session/to-session-error.js"
import { Skill } from "../../skill.js"
import { CodeModeWorker } from "./codemode-worker.js"
import { resolveModelRef } from "./subagent.js"
import skillContent from "./codemode-agents.md" with { type: "text" }

/** The tool an agent() child with a schema returns its result through. Only those children see it. */
export const OUTPUT_TOOL = CodeModeAgents.OUTPUT_TOOL

const DEFAULT_AGENT = "general"
const REMINDER = `You ended without calling ${OUTPUT_TOOL}. Call it now with your result, and do nothing else.`
// Tags the prompts agent() and ask() send to a child, so attempts and reminders are counted from its history
// whatever the prompt text ends up as.
const TASK_TAG = { [CodeModeAgents.METADATA_KEY]: "task" }
const REMINDER_TAG = { [CodeModeAgents.METADATA_KEY]: "reminder" }
const tagOf = (message: SessionMessage.Info | undefined) =>
  message?.type === "user" ? message.metadata?.[CodeModeAgents.METADATA_KEY] : undefined

export const SkillDescription =
  "Read before writing a Code Mode script that calls agent(), agent.start() or llm(): the full API, schemas, and patterns for fanning work out, verifying it and combining the results."

export const Plugin = {
  id: "opencode.tool.codemode-agents",
  effect: Effect.fn("CodeModeAgentsPlugin")(function* (ctx: Context) {
    if (!(yield* Flag.enabled("codemode_agents"))) return
    const sessions = yield* Session.Service
    const agents = yield* Agent.Service
    const config = yield* Config.Service
    const permission = yield* Permission.Service
    const models = yield* Model.Service
    const registry = yield* CodeModeAgents.Service
    const skills = yield* Skill.Service
    const jobs = yield* Job.Service
    const pluginScope = yield* Effect.scope

    const expectedOutput = (sessionID: SessionSchema.ID) =>
      sessions.get(sessionID).pipe(
        Effect.map((session) => {
          const marker = CodeModeAgents.sessionMarker(session.id, session.metadata)
          if (!marker?.structured || marker.closed === true || marker.schema === undefined) return undefined
          return { schema: marker.schema, wrapped: marker.wrapped === true }
        }),
        Effect.orElseSucceed(() => undefined),
      )

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name: OUTPUT_TOOL,
          options: { codemode: false },
          description:
            "Return your final result to the script that started you. Call it once when your work is done; your turn ends immediately once the result is accepted.",
          // Each child is shown its own schema by the context hook below; the result is checked against it here.
          input: { type: "object" },
          execute: (input: unknown, context) =>
            Effect.gen(function* () {
              const expected = yield* expectedOutput(context.sessionID)
              if (expected === undefined)
                return yield* new ToolFailure({
                  message: `${OUTPUT_TOOL} only works in an agent started by a Code Mode script with a schema.`,
                })
              const compiled = CodeModeAgents.compile(expected.schema, expected.wrapped)
              if (Result.isFailure(compiled))
                return yield* new ToolFailure({ message: `Invalid stored output schema: ${compiled.failure}` })
              const checked = CodeModeAgents.check(compiled.success, input)
              if (Result.isFailure(checked))
                return yield* new ToolFailure({
                  message: `The result does not match the required schema:\n${checked.failure}\n\nCall ${OUTPUT_TOOL} again with a corrected result.`,
                })
              return { content: "Result recorded and returned to the script." }
            }),
        }),
      )
      .pipe(Effect.orDie)

    const shape = (event: SessionHooks["context"]) =>
      Effect.gen(function* () {
        const tool = event.tools[OUTPUT_TOOL]
        if (tool === undefined) return
        const expected = yield* expectedOutput(event.sessionID)
        if (expected === undefined) {
          delete event.tools[OUTPUT_TOOL]
          return
        }
        tool.input = expected.schema
      })
    yield* ctx.session.hook("context", shape)
    yield* ctx.session.hook("compaction", shape)
    yield* ctx.session.hook("generate", shape)

    const cancelPendingInbox = (sessionID: SessionSchema.ID) =>
      Effect.gen(function* () {
        const pending = yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => []))
        yield* Effect.forEach(
          pending,
          (item) => sessions.cancelInbox({ sessionID, inboxID: item.id }).pipe(Effect.ignore),
          { discard: true },
        )
      })

    // Stops and joins everything a worker owns: queued inbox items, background jobs, its active execution, and any
    // descendants. Marks children stopping before cancelling their jobs so no late settlement reports to a parent.
    const stopTree = (sessionID: SessionSchema.ID): Effect.Effect<void> =>
      Effect.gen(function* () {
        CodeModeAgents.markStopping(sessionID)
        return yield* Effect.gen(function* () {
          const stoppedChildren = new Set<SessionSchema.ID>()
          while (true) {
            yield* cancelPendingInbox(sessionID)
            const knownChildren = yield* sessions.list({ parentID: sessionID, limit: 1000 }).pipe(Effect.orDie)
            for (const item of knownChildren.data) CodeModeAgents.markStopping(item.id)
            yield* Effect.gen(function* () {
              yield* jobs.cancelSession(sessionID)
              yield* sessions.interrupt(sessionID)
              yield* sessions.wait(sessionID).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
              yield* jobs.cancelSession(sessionID)
              const children = yield* sessions.list({ parentID: sessionID, limit: 1000 }).pipe(Effect.orDie)
              for (const item of children.data) {
                stoppedChildren.add(item.id)
                yield* stopTree(item.id)
              }
            }).pipe(
              Effect.ensuring(
                Effect.sync(() => {
                  for (const item of knownChildren.data) CodeModeAgents.unmarkStopping(item.id)
                }),
              ),
            )
            const remainingInbox = yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => []))
            const stillActive = (yield* sessions.active).has(sessionID)
            const nextChildren = yield* sessions.list({ parentID: sessionID, limit: 1000 }).pipe(Effect.orDie)
            const hasNewChild = nextChildren.data.some((item) => !stoppedChildren.has(item.id))
            if (remainingInbox.length === 0 && !stillActive && !hasNewChild) return
          }
        }).pipe(Effect.ensuring(Effect.sync(() => CodeModeAgents.unmarkStopping(sessionID))))
      })

    const closeAgent = (childID: SessionSchema.ID) =>
      Effect.gen(function* () {
        CodeModeAgents.releaseWorker(childID)
        const current = yield* sessions.get(childID).pipe(Effect.orElseSucceed(() => undefined))
        if (current !== undefined && !CodeModeAgents.isClosedWorker(current.id, current.metadata)) {
          yield* sessions
            .setMetadata({
              sessionID: childID,
              metadata: {
                ...(current.metadata ?? {}),
                [CodeModeAgents.METADATA_KEY]: { childID, structured: false, closed: true },
              },
            })
            .pipe(Effect.ignore)
        }
        yield* stopTree(childID).pipe(Effect.ignore)
      })

    // Only inspects assistant messages created after `afterID`, so a later ask() never reads a prior turn's output.
    const recordedOutput = (
      childID: SessionSchema.ID,
      output: CodeModeAgents.Output,
      afterID?: SessionMessage.ID,
    ) =>
      sessions.messages({ sessionID: childID, order: "desc", type: "assistant" }).pipe(
        Effect.map((messages) => {
          for (const message of messages) {
            if (afterID !== undefined && message.id === afterID) break
            if (message.type !== "assistant") continue
            for (const part of [...message.content].reverse()) {
              if (part.type !== "tool" || part.name !== OUTPUT_TOOL || part.state.status !== "completed") continue
              const checked = CodeModeAgents.check(output, part.state.input)
              if (Result.isSuccess(checked)) return { value: checked.success }
            }
          }
          return undefined
        }),
      )

    type Execution = Parameters<CodeModeAgents.Implementation["llm"]>[1]

    const prepareChild = (
      input: {
        readonly agent?: string
        readonly model?: string
        readonly effort?: CodeModeAgents.Effort
      },
      execution: Execution,
    ) =>
      Effect.gen(function* () {
        const parent = yield* sessions.get(execution.sessionID)
        const depth = yield* SubagentDepth.reached(parent, sessions, config)
        if (depth !== undefined)
          return yield* fail(
            `agent() cannot start agents this deep (limit ${depth}). Increase "experimental.subagent_depth" to allow nested agents.`,
          )
        const info = yield* agents.resolve(input.agent ?? DEFAULT_AGENT)
        if (info === undefined) return yield* fail(`Unknown agent: ${input.agent ?? DEFAULT_AGENT}`)
        if (info.mode === "primary") return yield* fail(`Agent ${info.id} cannot run as a subagent`)
        yield* permission.assert({
          action: "subagent",
          resources: [info.id],
          save: [info.id],
          ...Permission.invocation(execution),
        })
        const baseModel =
          input.model === undefined ? (info.model ?? parent.model) : yield* resolveModelRef(models, input.model)
        const model = yield* applyEffort(models, baseModel, input.effort, false)
        return { parent, info, model }
      })

    // Creates the child and wakes it, then returns the handle a resumed wait reconnects to.
    const startAgent = Effect.fn("CodeModeAgents.agent.start")(function* (
      input: CodeModeAgents.AgentInput,
      execution: Execution,
    ): Effect.fn.Return<CodeModeAgents.AgentData, unknown> {
      const { parent, info, model } = yield* prepareChild(input, execution)
      const output = input.output
      const id = SessionSchema.ID.create()
      // Stored durably on the child so schema validation and restart handling never depend on process memory.
      const marker: Record<string, Schema.Json> =
        output === undefined
          ? { childID: id, structured: false }
          : { childID: id, structured: true, schema: output.json as Schema.Json, wrapped: output.wrapped }
      const child = yield* sessions.create({
        id,
        parentID: parent.id,
        title: input.label ?? title(input.prompt),
        agent: info.id,
        model,
        metadata: { ...(parent.metadata ?? {}), [CodeModeAgents.METADATA_KEY]: marker },
        // Deny-by-default subagents such as `explore` strip tools outside their allowlist; let them wait on their
        // own background jobs and return their structured answer.
        permissions: [
          ...(parent.permissions ?? []),
          { action: "wait", resource: "*", effect: "allow" },
          ...(output === undefined ? [] : [{ action: OUTPUT_TOOL, resource: "*", effect: "allow" as const }]),
        ],
      })
      // Wake it now, so it keeps running while the script waits, and across a suspend.
      yield* sessions.prompt({ sessionID: child.id, text: frame(input.prompt, output !== undefined), metadata: TASK_TAG })
      return { childSessionID: child.id }
    })

    // Reconnects to the child and reads its result. The child outlives this process, so a resumed wait starts from
    // its message history rather than from anything start kept in memory.
    const waitAgent = Effect.fn("CodeModeAgents.agent.wait")(function* (
      data: CodeModeAgents.AgentData,
      input: CodeModeAgents.AgentInput,
      _execution: Execution,
    ): Effect.fn.Return<unknown, unknown> {
      const childID = SessionSchema.ID.make(data.childSessionID)
      const output = input.output
      const retries = input.retries ?? 0
      const task = frame(input.prompt, output !== undefined)

      // Counts what the child's durable history already recorded, so a retry after a resume does not start over.
      // Every attempt sends exactly one task prompt, so this is also the total attempt budget for errors and
      // schema misses alike.
      const taskPrompts = () =>
        sessions
          .messages({ sessionID: childID, type: "user" })
          .pipe(Effect.map((messages) => messages.filter((message) => tagOf(message) === "task").length))

      const callError = (error: { readonly message: string; readonly type: string }) =>
        new CodeModeAgents.CallError({
          message: `${error.message} (session ${childID})`,
          limit: isLimit(error.type),
        })

      // A failed attempt retries the task in the same child while retries remain, counting attempts already recorded
      // in its history so a resume never starts the count over.
      const failed = (error: CodeModeAgents.CallError): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          if (error.limit || (yield* taskPrompts()) > retries) return yield* error
          yield* sessions.prompt({ sessionID: childID, text: task, metadata: TASK_TAG })
          return yield* attempt()
        })

      // A schema miss is a failed attempt too: run the task again while retries remain.
      const schemaMiss = (): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          if ((yield* taskPrompts()) > retries)
            return yield* fail(
              `The agent finished without returning a result that matches the schema (session ${childID}).`,
            )
          yield* sessions.prompt({ sessionID: childID, text: task, metadata: TASK_TAG })
          return yield* attempt()
        })

      const attempt = (): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          // A failed turn both records the assistant error and fails resume; read the message either way, so retries
          // and limit detection use the child's durable outcome rather than the transient resume error.
          const resumed = yield* Effect.result(
            sessions.resume(childID).pipe(Effect.catchTag("Session.ClosedError", () => Effect.void)),
          )
          const [last] = yield* sessions.messages({ sessionID: childID, limit: 1, order: "desc", type: "assistant" })
          if (last?.type === "assistant" && last.error !== undefined) return yield* failed(callError(last.error))
          if (Result.isFailure(resumed)) return yield* Effect.fail(resumed.failure)
          if (output === undefined) return SubagentCompletion.text(last)
          const recorded = yield* recordedOutput(childID, output)
          if (recorded !== undefined) return recorded.value
          // One reminder per attempt: a model that answered in text usually calls the tool when told. A resumed wait
          // finds that reminder as the latest tagged prompt already, and resume above waited for its answer to settle.
          const lastTagged = (yield* sessions.messages({ sessionID: childID, order: "desc", type: "user" })).find(
            (message) => tagOf(message) !== undefined,
          )
          if (tagOf(lastTagged) === "reminder") return yield* schemaMiss()
          yield* sessions.prompt({ sessionID: childID, text: REMINDER, metadata: REMINDER_TAG })
          const reminder = yield* Effect.result(sessions.resume(childID))
          const reminded = yield* recordedOutput(childID, output)
          if (reminded !== undefined) return reminded.value
          if (Result.isFailure(reminder)) {
            const [lastReminder] = yield* sessions.messages({
              sessionID: childID,
              limit: 1,
              order: "desc",
              type: "assistant",
            })
            if (lastReminder?.type === "assistant" && lastReminder.error !== undefined)
              return yield* failed(callError(lastReminder.error))
            return yield* Effect.fail(reminder.failure)
          }
          return yield* schemaMiss()
        })
      // Close and tear down the child on success or terminal failure, never when interrupted (e.g. program.suspend()).
      // Real aborts run cancelAgent below.
      return yield* attempt().pipe(
        Effect.onExit((exit) =>
          Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause) ? Effect.void : closeAgent(childID),
        ),
      )
    })

    // Only a real abort reaches here; a suspend detaches the wait and leaves the child running.
    const cancelAgent = Effect.fn("CodeModeAgents.agent.cancel")(function* (
      data: CodeModeAgents.AgentData,
      _execution: Execution,
    ) {
      yield* closeAgent(SessionSchema.ID.make(data.childSessionID))
    })

    const start = Effect.fn("CodeModeAgents.start")(function* (
      input: CodeModeAgents.StartInput,
      execution: Execution,
    ): Effect.fn.Return<CodeModeAgents.Worker, unknown> {
      const { parent, info, model } = yield* prepareChild(input, execution)
      const id = SessionSchema.ID.create()
      const markerFor = (output?: CodeModeAgents.Output, closed?: boolean): Record<string, Schema.Json> => ({
        childID: id,
        structured: output !== undefined,
        ...(output === undefined ? {} : { schema: output.json as Schema.Json, wrapped: output.wrapped }),
        ...(closed === true ? { closed: true } : {}),
      })
      // Uninterruptible once validation and permissions pass so session creation, live registration, mailbox startup,
      // and caller scope cleanup happen with no interruption boundary in between.
      return yield* Effect.uninterruptible(
        Effect.gen(function* () {
          const child = yield* sessions.create({
            id,
            parentID: parent.id,
            title: input.label ?? info.id,
            agent: info.id,
            model,
            // Stored permanently on the child so schema validation, read-only guards, and restart cleanup never lose it.
            metadata: { ...(parent.metadata ?? {}), [CodeModeAgents.METADATA_KEY]: markerFor(undefined) },
            // Deny-by-default subagents such as `explore` strip tools outside their allowlist; let workers wait on
            // their own background jobs and return structured answers on any ask() turn.
            permissions: [
              ...(parent.permissions ?? []),
              { action: "wait", resource: "*", effect: "allow" },
              { action: OUTPUT_TOOL, resource: "*", effect: "allow" },
            ],
          })
          const workerScope = yield* Scope.fork(pluginScope)
          CodeModeAgents.openWorker(child.id)
          yield* Scope.addFinalizer(
            workerScope,
            Effect.sync(() => CodeModeAgents.releaseWorker(child.id)),
          )

          const setMarker = (output?: CodeModeAgents.Output, closed?: boolean) =>
            Effect.gen(function* () {
              const current = yield* sessions.get(child.id)
              yield* sessions.setMetadata({
                sessionID: child.id,
                metadata: { ...(current.metadata ?? {}), [CodeModeAgents.METADATA_KEY]: markerFor(output, closed) },
              })
            })

          // Runs one turn until idle, admitting the prompt with resume: false so execution runs through sessions.resume.
          const drainTurn = (
            text: string,
            metadata: Record<string, string>,
          ): Effect.Effect<SessionMessage.Info | undefined, CodeModeAgents.CallError> =>
            Effect.gen(function* () {
              const [before] = yield* sessions.messages({
                sessionID: child.id,
                limit: 1,
                order: "desc",
                type: "assistant",
              })
              yield* sessions.prompt({ sessionID: child.id, text, metadata, resume: false })
              yield* sessions
                .resume(child.id)
                .pipe(
                  Effect.onInterrupt(() =>
                    sessions.interrupt(child.id).pipe(Effect.andThen(sessions.wait(child.id).pipe(Effect.ignore))),
                  ),
                )
              const [last] = yield* sessions.messages({
                sessionID: child.id,
                limit: 1,
                order: "desc",
                type: "assistant",
              })
              if (last === undefined || last.id === before?.id) return undefined
              if (last.type === "assistant" && last.error !== undefined)
                return yield* new CodeModeAgents.CallError({
                  message: `${last.error.message} (session ${child.id})`,
                  limit: isLimit(last.error.type),
                })
              return last
            }).pipe(Effect.mapError(callError))

          const runAsk = (
            askInput: CodeModeAgents.AskInput,
            isClosing: () => boolean,
          ): Effect.Effect<unknown, CodeModeAgents.CallError> =>
            Effect.gen(function* () {
              const output = askInput.output
              const [beforeAsk] = yield* sessions.messages({
                sessionID: child.id,
                limit: 1,
                order: "desc",
                type: "assistant",
              })
              const askAfterID = beforeAsk?.id
              const firstTurn = (yield* sessions.messages({ sessionID: child.id, limit: 1, type: "user" })).length === 0
              const promptText = firstTurn
                ? frame(askInput.message, output !== undefined)
                : output === undefined
                  ? askInput.message
                  : followUpStructured(askInput.message)
              return yield* Effect.gen(function* () {
                if (output === undefined) {
                  const last = yield* drainTurn(promptText, TASK_TAG)
                  return last === undefined || last.id === askAfterID ? "" : SubagentCompletion.text(last)
                }
                if (isClosing()) return yield* fail(`Worker ${child.id} is closed.`)
                yield* setMarker(output)
                yield* drainTurn(promptText, TASK_TAG)
                const first = yield* recordedOutput(child.id, output, askAfterID)
                if (first !== undefined) return first.value
                // One reminder: a model that answered in text usually calls the tool when told.
                yield* drainTurn(REMINDER, REMINDER_TAG)
                const second = yield* recordedOutput(child.id, output, askAfterID)
                if (second === undefined)
                  return yield* fail(
                    `The agent finished without returning a result that matches the schema (session ${child.id}).`,
                  )
                return second.value
              }).pipe(
                Effect.ensuring(
                  output === undefined
                    ? Effect.void
                    : Effect.suspend(() => (isClosing() ? Effect.void : setMarker(undefined).pipe(Effect.ignore))),
                ),
              )
            }).pipe(Effect.mapError(callError))

          const listJobs = (): Effect.Effect<ReadonlyArray<CodeModeAgents.WorkerJob>, CodeModeAgents.CallError> =>
            jobs.backgroundJobs.pipe(
              Effect.map((items) =>
                items.flatMap((item): ReadonlyArray<CodeModeAgents.WorkerJob> => {
                  if (item.sessionID !== child.id || item.status !== "running") return []
                  if (item.kind === "shell") {
                    return [
                      {
                        id: item.id,
                        kind: "shell",
                        title: item.title ?? item.command,
                        command: item.command,
                        status: "running",
                        startedAt: item.time.started,
                      },
                    ]
                  }
                  if (item.kind === "codemode") {
                    return [
                      {
                        id: item.id,
                        kind: "codemode",
                        title: item.title ?? "Code Mode script",
                        status: "running",
                        startedAt: item.time.started,
                      },
                    ]
                  }
                  return []
                }),
              ),
              Effect.mapError(callError),
            )

          const worker = yield* CodeModeWorker.make({
            id: child.id,
            scope: workerScope,
            gate:
              input.gate ??
              ((effect, retries = 0) => effect.pipe(Effect.retry({ times: retries, while: (error) => !error.limit }))),
            runAsk,
            listJobs,
            onStop: () =>
              Effect.gen(function* () {
                yield* cancelPendingInbox(child.id)
                yield* sessions.interrupt(child.id)
                yield* sessions.wait(child.id).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
                yield* cancelPendingInbox(child.id)
              }),
            onClose: () =>
              Effect.gen(function* () {
                yield* setMarker(undefined, true).pipe(Effect.ignore)
                yield* stopTree(child.id).pipe(Effect.ignore)
              }),
            callError,
          })
          if (input.onStart !== undefined) yield* input.onStart(worker)
          return worker
        }),
      )
    })

    const llm = Effect.fn("CodeModeAgents.llm")(function* (
      input: CodeModeAgents.LlmInput,
      execution: Parameters<CodeModeAgents.Implementation["llm"]>[1],
    ): Effect.fn.Return<unknown, unknown> {
      const parent = yield* sessions.get(execution.sessionID)
      const baseModel = input.model === undefined ? parent.model : yield* resolveModelRef(models, input.model)
      // llm() defaults to lower reasoning effort unless the caller asked for a specific effort or #variant.
      const model = yield* applyEffort(
        models,
        baseModel,
        input.effort,
        input.effort === undefined && baseModel?.variant === undefined,
      )
      const request = {
        sessionID: execution.sessionID,
        history: false,
        ...(input.system === undefined ? {} : { system: input.system }),
        ...(model === undefined ? {} : { model }),
      }
      const output = input.output
      if (output === undefined) return (yield* sessions.generate({ ...request, prompt: input.prompt })).text
      // A retry after a schema miss tells the model what was wrong with the last answer.
      const result = yield* sessions.generate({
        ...request,
        output: output.json,
        prompt:
          input.issues === undefined
            ? input.prompt
            : `${input.prompt}\n\nYour previous answer did not match the required schema:\n${input.issues}\nAnswer again, fixing these.`,
      })
      const checked =
        result.output === undefined
          ? Result.fail("- the answer did not use the required output tool")
          : CodeModeAgents.check(output, result.output)
      if (Result.isSuccess(checked)) return checked.success
      return yield* new CodeModeAgents.CallError({
        message: `llm() did not return a value that matches the schema:\n${checked.failure}`,
        limit: false,
        issues: checked.failure,
      })
    })

    yield* registry.register({
      agent: {
        start: (input, execution) => startAgent(input, execution).pipe(Effect.mapError(callError)),
        wait: (data, input, execution) => waitAgent(data, input, execution).pipe(Effect.mapError(callError)),
        cancel: (data, execution) => cancelAgent(data, execution),
      },
      start: (input, execution) => start(input, execution).pipe(Effect.mapError(callError)),
      llm: (input, execution) => llm(input, execution).pipe(Effect.mapError(callError)),
    })

    yield* skills.transform((editor) => {
      editor.add(
        Skill.Info.make({
          id: Skill.ID.make("codemode-agents"),
          name: Skill.Name.make("Code Mode agents"),
          description: SkillDescription,
          path: AbsolutePath.make("skill://codemode-agents/SKILL.md"),
          content: skillContent,
        }),
      )
    })
  }),
}

// Maps a requested effort level onto the model's supported variants (exact match, else nearest lower variant).
// For `defaultLow`, prefers `low` (then `minimal`/`none`) so fast `llm()` calls don't burn heavy reasoning tokens.
const applyEffort = Effect.fn("CodeModeAgents.applyEffort")(function* (
  models: Model.Interface,
  ref: Model.Ref | undefined,
  effort: CodeModeAgents.Effort | undefined,
  defaultLow: boolean,
) {
  if (ref === undefined) return undefined
  if (effort === undefined && !defaultLow) return ref
  const info = yield* models.get(ref.providerID, ref.id)
  if (info === undefined || info.variants.length === 0) return ref
  const available = new Set<string>(info.variants.map((item) => item.id))
  const pick =
    effort !== undefined
      ? (CodeModeAgents.EFFORTS.slice(0, CodeModeAgents.EFFORTS.indexOf(effort) + 1)
          .toReversed()
          .find((candidate) => available.has(candidate)) ??
        CodeModeAgents.EFFORTS.slice(CodeModeAgents.EFFORTS.indexOf(effort) + 1).find((candidate) =>
          available.has(candidate),
        ))
      : (["low", "minimal", "none"] as const).find((candidate) => available.has(candidate))
  if (pick === undefined) return ref
  return Model.Ref.make({ providerID: ref.providerID, id: ref.id, variant: Model.VariantID.make(pick) })
})

const fail = (message: string) => Effect.fail(new CodeModeAgents.CallError({ message, limit: false }))

const isLimit = (type: string) => /rate-limit|quota|-limit$/.test(type)

const callError = (error: unknown) => {
  if (error instanceof CodeModeAgents.CallError) return error
  const session = toSessionError(error)
  return new CodeModeAgents.CallError({ message: session.message, limit: isLimit(session.type) })
}

const title = (prompt: string) => {
  const line = prompt.trim().split("\n", 1)[0] ?? ""
  return line.length > 60 ? `${line.slice(0, 59)}…` : line
}

const followUpStructured = (message: string) =>
  `${message}\n\nWhen you are done, call the \`${OUTPUT_TOOL}\` tool once with your result. Its input schema is the shape the script needs; your turn ends as soon as it is accepted. Do not put the result in a text reply.`

const frame = (prompt: string, structured: boolean) =>
  [
    "You are a subagent started by a Code Mode script. The script reads your response as data as soon as you stop; no person reads it.",
    "- Do the task below, and only that task.",
    "- If a background script or shell command is running and your answer depends on it, wait for it (`tools.wait(...)` when available) before finishing instead of ending your turn early. Anything still running when the worker closes is stopped.",
    structured
      ? `- When you are done, call the \`${OUTPUT_TOOL}\` tool once with your result. Its input schema is the shape the script needs; your turn ends as soon as it is accepted. Do not put the result in a text reply.`
      : "- End with the result itself as your final message: no greetings, confirmations or summary of what you did. If asked for JSON, reply with only the JSON, with no code fence.",
    "",
    "Task:",
    prompt,
  ].join("\n")
