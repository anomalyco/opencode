/// <reference path="../../markdown.d.ts" />

export * as CodeModeAgentsPlugin from "./codemode-agents.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Cause, Duration, Effect, Exit, Option, Result, type Schema, Schedule, Scope } from "effect"
import { Agent } from "../../agent.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { CodeModeRepl } from "../../codemode/repl.js"
import { CodeModeJob } from "../../codemode/job.js"
import { Config } from "../../config.js"
import { Flag } from "../../flag.js"
import { Job } from "../../job.js"
import { Model } from "../../model.js"
import { ModelBatch } from "../../model-batch.js"
import { Permission } from "../../permission.js"
import { AbsolutePath } from "../../schema.js"
import { Session } from "../../session.js"
import type { SessionMessage } from "../../session/message.js"
import { SessionSchema } from "../../session/schema.js"
import { SubagentCompletion } from "../../session/subagent-completion.js"
import { SubagentDepth } from "../../session/subagent-depth.js"
import { SessionStopTree } from "../../session/stop-tree.js"
import { toSessionError } from "../../session/to-session-error.js"
import { Skill } from "../../skill.js"
import { CodeModeWorker } from "./codemode-worker.js"
import { resolveModelRef } from "./subagent.js"
import skillContent from "./codemode-agents.md" with { type: "text" }

/** The tool an agent() child with a schema returns its result through. Only those children see it. */
export const OUTPUT_TOOL = CodeModeAgents.OUTPUT_TOOL

const DEFAULT_AGENT = "general"
const LLM_ATTEMPTS = 3
/** Rounds a resumed agent() wait allows its child to consume its own script notices before giving up. */
const BACKGROUND_ROUNDS = 100

const REMINDER_PROMPT = `You ended without calling ${OUTPUT_TOOL}. Call it now with your result, and do nothing else.`

const schemaMissError = (sessionID: SessionSchema.ID) =>
  `The agent finished without returning a result that matches the schema (session ${sessionID}).`

const assistantCallError = (sessionID: SessionSchema.ID, error: { readonly message: string; readonly type: string }) =>
  new CodeModeAgents.CallError({ message: `${error.message} (session ${sessionID})`, limit: isLimit(error.type) })

export const SkillDescription =
  "Read before writing a Code Mode script that calls agent(), agent.start() or llm(): the full API, schemas, and patterns for fanning work out, verifying it and combining the results."

export const Plugin = {
  id: "opencode.tool.codemode-agents",
  effect: Effect.fn("CodeModeAgentsPlugin")(function* (ctx: Context) {
    if (!(yield* Flag.enabled("codemode_agents"))) return
    // Only full Code Mode resumes a script as a background job that outlives its session's turn.
    const fullCodemode = yield* Flag.enabled("full_codemode")
    const sessions = yield* Session.Service
    const agents = yield* Agent.Service
    const config = yield* Config.Service
    const permission = yield* Permission.Service
    const models = yield* Model.Service
    const registry = yield* CodeModeAgents.Service
    const skills = yield* Skill.Service
    const jobs = yield* Job.Service
    const repl = yield* CodeModeRepl.Service
    // Absent where the host provides no batch backends, as in plugin tests.
    const batches = Option.getOrUndefined(yield* Effect.serviceOption(ModelBatch.Service))
    const batching = batches !== undefined && (yield* Flag.enabled("codemode_batch"))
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

    const { cancelPendingInbox, stopTree } = SessionStopTree.make(sessions, jobs)

    const closeAgent = (childID: SessionSchema.ID) =>
      Effect.gen(function* () {
        CodeModeAgents.releaseWorker(childID)
        const current = yield* sessions.get(childID).pipe(Effect.orElseSucceed(() => undefined))
        if (current !== undefined && !CodeModeAgents.isClosedWorker(current.id, current.metadata)) {
          yield* sessions
            .setMetadata({
              sessionID: childID,
              metadata: CodeModeAgents.closedMetadata(childID, current.metadata),
            })
            .pipe(Effect.ignore)
        }
        yield* stopTree(childID).pipe(Effect.ignore)
        repl.forget(childID)
      })

    // Only inspects assistant messages created after `afterID`, so a later ask() never reads a prior turn's output.
    const recordedOutput = (childID: SessionSchema.ID, output: CodeModeAgents.Output, afterID?: SessionMessage.ID) =>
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
        const model =
          input.model === undefined ? (info.model ?? parent.model) : yield* resolveModelRef(models, input.model)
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
      // `kind: "agent"` marks a child whose script waits on it durably, and `runID` names the exact run whose wait
      // reconnects to it: a restart keeps it only when that run resumes.
      const marker: Record<string, Schema.Json> = {
        childID: id,
        structured: output !== undefined,
        kind: "agent",
        ...(execution.runID === undefined ? {} : { runID: execution.runID }),
        ...(output === undefined
          ? {}
          : {
              schema: output.json as Schema.Json,
              wrapped: output.wrapped,
            }),
      }
      const child = yield* sessions.create({
        id,
        parentID: parent.id,
        title: input.label ?? title(input.prompt),
        agent: info.id,
        model,
        metadata: { ...(parent.metadata ?? {}), [CodeModeAgents.METADATA_KEY]: marker },
        // Deny-by-default subagents such as `explore` strip tools outside their allowlist; let them return their
        // structured answer.
        permissions: [
          ...(parent.permissions ?? []),
          ...(output === undefined ? [] : [{ action: OUTPUT_TOOL, resource: "*", effect: "allow" as const }]),
        ],
      })
      // Wake it now, so it keeps running while the script waits, and across a suspend.
      yield* sessions.prompt({ sessionID: child.id, text: frame(input.prompt, output !== undefined) })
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

      // A resumed child can end its turn while its own resumed script is still running. The script's notice is a later
      // turn that wakes the child, so wait for it and resume the child again before reading its reply. Closing the
      // child here would cancel the script it is still waiting on and report the interim text as the result. The
      // script itself is not visible in the job table after it settles: its delivery admits the notice, so wait on
      // that delivery instead of polling for the row.
      const awaitScripts = Effect.fnUntraced(function* (): Effect.fn.Return<unknown> {
        for (let turn = 0; turn < BACKGROUND_ROUNDS; ) {
          if (yield* CodeModeJob.waitBackground(childID)) continue
          // A wake may already have started the child's next turn, which promotes the notice and leaves none in the
          // inbox while it still runs. Wait for that turn before reading the reply.
          if ((yield* sessions.active).has(childID)) {
            yield* sessions.wait(childID).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
            continue
          }
          const hasNotice = (yield* sessions.inbox(childID).pipe(Effect.orElseSucceed(() => []))).some(
            (item) => item.type === "synthetic" && item.payload.metadata?.source === "codemode",
          )
          if (!hasNotice) return undefined
          turn++
          const next = yield* Effect.result(
            sessions.resume(childID).pipe(Effect.catchTag("Session.ClosedError", () => Effect.void)),
          )
          if (Result.isFailure(next)) return next.failure
        }
        return undefined
      })

      // Counts what the child's durable history already recorded, so a retry after a resume does not start over.
      // Every attempt sends exactly one task prompt, so this is also the total attempt budget for errors and
      // schema misses alike.
      const taskPrompts = () =>
        sessions
          .messages({ sessionID: childID, type: "user" })
          .pipe(
            Effect.map(
              (messages) => messages.filter((message) => message.type === "user" && message.text === task).length,
            ),
          )

      // A failed attempt retries the task in the same child while retries remain, counting attempts already recorded
      // in its history so a resume never starts the count over.
      const failed = (error: CodeModeAgents.CallError): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          if (error.limit || (yield* taskPrompts()) > retries) return yield* error
          yield* sessions.prompt({ sessionID: childID, text: task })
          return yield* attempt()
        })

      // A schema miss is a failed attempt too: run the task again while retries remain.
      const schemaMiss = (): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          if ((yield* taskPrompts()) > retries) return yield* fail(schemaMissError(childID))
          yield* sessions.prompt({ sessionID: childID, text: task })
          return yield* attempt()
        })

      const attempt = (): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          // A failed turn both records the assistant error and fails resume; read the message either way, so retries
          // and limit detection use the child's durable outcome rather than the transient resume error.
          const resumed = yield* Effect.result(
            sessions.resume(childID).pipe(Effect.catchTag("Session.ClosedError", () => Effect.void)),
          )
          const background = fullCodemode ? yield* awaitScripts() : undefined
          const [last] = yield* sessions.messages({ sessionID: childID, limit: 1, order: "desc", type: "assistant" })
          if (last?.type === "assistant" && last.error !== undefined)
            return yield* failed(assistantCallError(childID, last.error))
          if (Result.isFailure(resumed)) return yield* Effect.fail(resumed.failure)
          if (background !== undefined) return yield* Effect.fail(background)
          if (output === undefined) return SubagentCompletion.text(last)
          const recorded = yield* recordedOutput(childID, output)
          if (recorded !== undefined) return recorded.value
          // One reminder per attempt: a model that answered in text usually calls the tool when told. A resumed wait
          // finds that reminder as the latest user turn already, and resume above waited for its answer to settle.
          const [lastUser] = yield* sessions.messages({ sessionID: childID, limit: 1, order: "desc", type: "user" })
          if (lastUser?.type === "user" && lastUser.text === REMINDER_PROMPT) return yield* schemaMiss()
          yield* sessions.prompt({ sessionID: childID, text: REMINDER_PROMPT })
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
              return yield* failed(assistantCallError(childID, lastReminder.error))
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
        kind: "worker",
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
            // Deny-by-default subagents such as `explore` strip tools outside their allowlist; let workers return
            // structured answers on any ask() turn.
            permissions: [...(parent.permissions ?? []), { action: OUTPUT_TOOL, resource: "*", effect: "allow" }],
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
          const drainTurn = (text: string): Effect.Effect<SessionMessage.Info | undefined, CodeModeAgents.CallError> =>
            Effect.gen(function* () {
              const [before] = yield* sessions.messages({
                sessionID: child.id,
                limit: 1,
                order: "desc",
                type: "assistant",
              })
              yield* sessions.prompt({ sessionID: child.id, text, resume: false })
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
                  const last = yield* drainTurn(promptText)
                  return last === undefined || last.id === askAfterID ? "" : SubagentCompletion.text(last)
                }
                if (isClosing()) return yield* fail(`Worker ${child.id} is closed.`)
                yield* setMarker(output)
                yield* drainTurn(promptText)
                const first = yield* recordedOutput(child.id, output, askAfterID)
                if (first !== undefined) return first.value
                // One reminder: a model that answered in text usually calls the tool when told.
                yield* drainTurn(REMINDER_PROMPT)
                const second = yield* recordedOutput(child.id, output, askAfterID)
                if (second === undefined) return yield* fail(schemaMissError(child.id))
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
      const model = yield* lowVariant(
        models,
        input.model === undefined ? parent.model : yield* resolveModelRef(models, input.model),
      )
      const request = {
        sessionID: execution.sessionID,
        history: false,
        ...(input.system === undefined ? {} : { system: input.system }),
        ...(model === undefined ? {} : { model }),
      }
      const output = input.output
      if (output === undefined) return (yield* sessions.generate({ ...request, prompt: input.prompt })).text
      // Each attempt tells the model what was wrong with the last answer.
      const attempt = (issues: string | undefined, remaining: number): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          const result = yield* sessions.generate({
            ...request,
            output: output.json,
            prompt:
              issues === undefined
                ? input.prompt
                : `${input.prompt}\n\nYour previous answer did not match the required schema:\n${issues}\nAnswer again, fixing these.`,
          })
          const checked =
            result.output === undefined
              ? Result.fail("- the answer did not use the required output tool")
              : CodeModeAgents.check(output, result.output)
          if (Result.isSuccess(checked)) return checked.success
          if (remaining > 1) return yield* attempt(checked.failure, remaining - 1)
          return yield* fail(
            `llm() did not return a value that matches the schema after ${LLM_ATTEMPTS} attempts:\n${checked.failure}`,
          )
        })
      return yield* attempt(undefined, LLM_ATTEMPTS)
    })

    const batchBackend = Effect.fn("CodeModeAgents.batchBackend")(function* (providerID: string, model: string) {
      const backend = batches === undefined ? undefined : yield* batches.get(providerID)
      if (backend !== undefined) return backend
      return yield* fail(
        `llm.batch() runs only on models whose provider has a batch API, which today is OpenCode Console's (opencode/...). ${providerID}/${model} can't be batched; use llm() instead.`,
      )
    })

    const startBatch = Effect.fn("CodeModeAgents.startBatch")(function* (
      input: CodeModeAgents.BatchInput,
      execution: Parameters<CodeModeAgents.Implementation["llm"]>[1],
    ): Effect.fn.Return<CodeModeAgents.BatchData, unknown> {
      const parent = yield* sessions.get(execution.sessionID)
      const model = input.model === undefined ? parent.model : yield* resolveModelRef(models, input.model)
      if (model === undefined) return yield* fail('llm.batch() needs a model: pass { model: "providerID/modelID" }.')
      const backend = yield* batchBackend(model.providerID, model.id)
      if (input.items.length > backend.maxRequests)
        return yield* fail(
          `llm.batch() takes at most ${backend.maxRequests.toLocaleString("en-US")} items on ${model.providerID}; split the ${input.items.length.toLocaleString("en-US")} items into several calls.`,
        )
      const submitted = yield* backend.submit({
        model: model.id,
        requests: input.items.map((item) => ({
          customID: item.id,
          prompt: item.prompt,
          ...(input.system === undefined ? {} : { system: input.system }),
          ...(input.output === undefined ? {} : { schema: input.output.json }),
          maxOutputTokens: input.maxTokens,
        })),
      })
      return { providerID: model.providerID, batchID: submitted.id }
    })

    const waitBatch = Effect.fn("CodeModeAgents.waitBatch")(function* (
      data: CodeModeAgents.BatchData,
      input: CodeModeAgents.BatchInput,
    ): Effect.fn.Return<ReadonlyArray<CodeModeAgents.BatchResult>, unknown> {
      const backend = yield* batchBackend(data.providerID, data.batchID)
      // The batch keeps running and charging whatever happens to this wait, so a failure that may pass, such as the
      // provider being unreachable for a while, is retried rather than failing a call the script would resubmit.
      const patiently = <A>(call: () => Effect.Effect<A, ModelBatch.BatchError>) =>
        Effect.suspend(call).pipe(
          Effect.retry({
            while: (error) => error.retryable === true,
            schedule: Schedule.min([Schedule.exponential(Duration.seconds(1)), Schedule.spaced(Duration.minutes(5))]),
          }),
        )
      // Checks often while a batch is new, when most end, then less often.
      for (let polls = 0; !(yield* patiently(() => backend.status(data.batchID))).ended; polls++)
        yield* Effect.sleep(polls < 12 ? Duration.seconds(10) : polls < 30 ? Duration.seconds(30) : Duration.minutes(1))
      const outcomes = new Map(
        (yield* patiently(() => backend.results(data.batchID))).map((outcome) => [outcome.customID, outcome]),
      )
      return input.items.map((item): CodeModeAgents.BatchResult => {
        const outcome = outcomes.get(item.id)
        if (outcome === undefined) return { id: item.id, error: "The provider returned no result for this item" }
        if ("error" in outcome) return { id: item.id, error: outcome.error }
        const output = input.output
        if (output === undefined) return { id: item.id, value: outcome.text }
        const parsed = Result.try(() => JSON.parse(outcome.text) as unknown)
        if (Result.isFailure(parsed)) return { id: item.id, error: "The answer was not valid JSON" }
        const checked = CodeModeAgents.check(output, parsed.success)
        return Result.isSuccess(checked)
          ? { id: item.id, value: checked.success }
          : { id: item.id, error: `The answer did not match the schema:\n${checked.failure}` }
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
      ...(batching
        ? {
            batch: {
              start: (input, execution) => startBatch(input, execution).pipe(Effect.mapError(callError)),
              wait: (data, input) => waitBatch(data, input).pipe(Effect.mapError(callError)),
              cancel: (data) =>
                batchBackend(data.providerID, data.batchID).pipe(
                  Effect.flatMap((backend) => backend.cancel(data.batchID)),
                  Effect.ignoreCause,
                ),
            },
          }
        : {}),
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

// llm() picks the model's low variant (else minimal/none) unless the ref already has one, so fast calls don't burn heavy reasoning tokens.
const lowVariant = Effect.fn("CodeModeAgents.lowVariant")(function* (
  models: Model.Interface,
  ref: Model.Ref | undefined,
) {
  if (ref === undefined || ref.variant !== undefined) return ref
  const info = yield* models.get(ref.providerID, ref.id)
  const pick = (["low", "minimal", "none"] as const).find((id) => info?.variants.some((variant) => variant.id === id))
  if (pick === undefined) return ref
  return Model.Ref.make({ providerID: ref.providerID, id: ref.id, variant: Model.VariantID.make(pick) })
})

const fail = (message: string) => Effect.fail(new CodeModeAgents.CallError({ message, limit: false }))

const isLimit = (type: string) => /rate-limit|quota|-limit$/.test(type)

const callError = (error: unknown) => {
  if (error instanceof CodeModeAgents.CallError) return error
  if (error instanceof ModelBatch.BatchError)
    return new CodeModeAgents.CallError({ message: error.message, limit: error.limit })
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
    "- If a background script or shell command is running and your answer depends on it, wait for it before finishing instead of ending your turn early. Anything still running when the worker closes is stopped.",
    structured
      ? `- When you are done, call the \`${OUTPUT_TOOL}\` tool once with your result. Its input schema is the shape the script needs; your turn ends as soon as it is accepted. Do not put the result in a text reply.`
      : "- End with the result itself as your final message: no greetings, confirmations or summary of what you did. If asked for JSON, reply with only the JSON, with no code fence.",
    "",
    "Task:",
    prompt,
  ].join("\n")
