/// <reference path="../../markdown.d.ts" />

export * as CodeModeAgentsPlugin from "./codemode-agents.js"

import { AI, ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Cause, Deferred, Effect, Exit, Option, Result, type Schema, Scope } from "effect"
import { and, eq } from "drizzle-orm"
import { Agent } from "../../agent.js"
import { Bus } from "../../bus.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { CodeModeRepl } from "../../codemode/repl.js"
import { CodeModeJob } from "../../codemode/job.js"
import { CodeModeTool } from "../../codemode/tool.js"
import { Config } from "../../config.js"
import { Database } from "../../database/database.js"
import { Flag } from "../../flag.js"
import { Generate } from "../../generate.js"
import { Job } from "../../job.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { AbsolutePath } from "../../schema.js"
import { Session } from "../../session.js"
import { SessionBackground } from "../../session/background.js"
import { SessionContext } from "../../session/context.js"
import { SessionEvent } from "../../session/event.js"
import type { SessionMessage } from "../../session/message.js"
import { SessionSchema } from "../../session/schema.js"
import { SessionMessageTable } from "../../session/sql.js"
import { SubagentCompletion } from "../../session/subagent-completion.js"
import { SubagentDepth } from "../../session/subagent-depth.js"
import { SessionStore } from "../../session/store.js"
import { SessionStopTree } from "../../session/stop-tree.js"
import { SessionUsage } from "../../session/usage.js"
import { toSessionError } from "../../session/to-session-error.js"
import { Skill } from "../../skill.js"
import { CodeModeWorker } from "./codemode-worker.js"
import { resolveModelRef } from "./subagent.js"
import skillContent from "./codemode-agents.md" with { type: "text" }

/** The tool an agent() child with a schema returns its result through. Only those children see it. */
const OUTPUT_TOOL = CodeModeAgents.OUTPUT_TOOL

const DEFAULT_AGENT = "general"
const LLM_ATTEMPTS = 3
/** Rounds a resumed agent() wait allows its child to consume its own script notices before giving up. */
const BACKGROUND_ROUNDS = 100

const REMINDER_PROMPT = `You ended without calling ${OUTPUT_TOOL}. Call it now with your result, and do nothing else.`

const schemaMissError = (sessionID: SessionSchema.ID) =>
  new CodeModeAgents.CallError({
    message: `The agent finished without returning a result that matches the schema (session ${sessionID}).`,
    limit: false,
  })

const assistantCallError = (sessionID: SessionSchema.ID, error: { readonly message: string; readonly type: string }) =>
  new CodeModeAgents.CallError({ message: `${error.message} (session ${sessionID})`, limit: isLimit(error.type) })

const SkillDescription =
  "Optional advanced patterns for Code Mode scripts that call agent(), agent.start() or llm(): fan-out, verification, schemas, retries and worker lifetimes."

export const Plugin = {
  id: "opencode.tool.codemode-agents",
  effect: Effect.fn("CodeModeAgentsPlugin")(function* (ctx: Context) {
    if (!(yield* Flag.enabled("codemode_agents"))) return
    // Only full Code Mode resumes a script as a background job that outlives its session's turn.
    const fullCodemode = yield* Flag.enabled("full_codemode")
    const sessions = yield* Session.Service
    const context = yield* SessionContext.Service
    const ai = yield* AI.Service
    const bus = yield* Bus.Service
    const database = Option.getOrUndefined(yield* Effect.serviceOption(Database.Service))
    const store = Option.getOrUndefined(yield* Effect.serviceOption(SessionStore.Service))
    const flags = yield* Flag.Service
    const agents = yield* Agent.Service
    const config = yield* Config.Service
    const permission = yield* Permission.Service
    const models = yield* Model.Service
    const registry = yield* CodeModeAgents.Service
    const skills = yield* Skill.Service
    const jobs = yield* Job.Service
    const repl = yield* CodeModeRepl.Service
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

    const lastAssistant = (sessionID: SessionSchema.ID) =>
      sessions
        .messages({ sessionID, limit: 1, order: "desc", type: "assistant" })
        .pipe(Effect.map(([message]) => (message?.type === "assistant" ? message : undefined)))

    // The text of the latest answer: the last assistant message joined after the segments the runner continued past an
    // output token limit (finish `length`, followed by its synthetic continuation prompt), so a continued answer is
    // returned whole. Stops at `afterID`, so a later ask() never reads a prior turn's output.
    const answerText = (sessionID: SessionSchema.ID, afterID?: SessionMessage.ID) =>
      sessions.messages({ sessionID, order: "desc" }).pipe(
        Effect.map((messages) => {
          const segments: SessionMessage.Info[] = []
          for (const message of messages) {
            if (afterID !== undefined && message.id === afterID) break
            if (segments.length === 0) {
              if (message.type === "assistant") segments.push(message)
              continue
            }
            if (message.type === "synthetic") continue
            if (message.type !== "assistant" || message.finish !== "length") break
            segments.push(message)
          }
          return SubagentCompletion.texts(segments.reverse())
        }),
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
              if (context.codemode === true || (yield* CodeModeTool.Parent) !== undefined)
                return yield* new ToolFailure({
                  message: `${OUTPUT_TOOL} must be called directly, not inside execute.`,
                })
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

    const subagentJoin = () => flags.current().subagent_join.enabled

    const joinedText = (
      sessionID: SessionSchema.ID,
      cursor?: { readonly afterSeq?: number; readonly afterID?: SessionMessage.ID },
    ) =>
      store && (cursor === undefined || cursor.afterSeq !== undefined)
        ? store
            .turnFinalAssistantsAfter({
              sessionID,
              ...(cursor?.afterSeq === undefined ? {} : { afterSeq: cursor.afterSeq }),
            })
            .pipe(Effect.map((messages) => SubagentCompletion.texts(messages)))
        : sessions.messages({ sessionID, order: "asc" }).pipe(
            Effect.map((messages) => {
              const index =
                cursor?.afterID === undefined ? -1 : messages.findIndex((message) => message.id === cursor.afterID)
              if (cursor?.afterID !== undefined && index === -1) return SubagentCompletion.NO_TEXT
              return SubagentCompletion.texts(SubagentCompletion.turnFinalAssistants(messages.slice(index + 1)))
            }),
          )

    const lastAssistantAfter = (sessionID: SessionSchema.ID, afterID?: SessionMessage.ID) =>
      sessions.messages({ sessionID, order: "desc", type: "assistant" }).pipe(
        Effect.map((messages) => {
          for (const message of messages) {
            if (message.type !== "assistant") continue
            if (afterID !== undefined && message.id === afterID) return undefined
            return message
          }
          return undefined
        }),
      )

    const messageSeq = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, messageID: SessionMessage.ID) {
      if (!database) return undefined
      const row = yield* database.db
        .select({ seq: SessionMessageTable.seq })
        .from(SessionMessageTable)
        .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.id, messageID)))
        .get()
        .pipe(Effect.orDie)
      return row?.seq
    })

    // Joining a child run re-raises an external interrupt as this call's failure, never as interruption of the
    // parent fiber (which would skip closeAgent and take down every sibling agent() in the script).
    const resumeSession = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
      const exit = yield* Effect.exit(sessions.resume(sessionID))
      if (Exit.isFailure(exit) && Cause.hasInterruptsOnly(exit.cause))
        return yield* new CodeModeAgents.CallError({
          message: `The agent was interrupted (session ${sessionID})`,
          limit: false,
        })
      return yield* exit
    })

    // Holds a Code Mode child or worker until every non-persistent job, pending notice, and active descendant
    // in its subtree has settled. Uses the shared blocking read and acknowledged deferreds (no polling), and
    // has no round cap: a forgotten owned loop waits until it is cancelled. Persistent shells never block.
    const lookup: SessionBackground.Lookup = store ?? {
      get: (sessionID) => sessions.get(sessionID).pipe(Effect.orElseSucceed(() => undefined)),
    }

    const pendingInbox = (sessionID: SessionSchema.ID) =>
      database && store
        ? SessionBackground.pendingInbox(database.db, store, sessionID)
        : SessionBackground.pendingInboxTree(sessionID, {
            inbox: (id) => sessions.inbox(id).pipe(Effect.orElseSucceed(() => [])),
            children: (id) =>
              sessions.list({ parentID: id, limit: 1000 }).pipe(
                Effect.map((result) => result.data.map((child) => child.id)),
                Effect.orElseSucceed(() => []),
              ),
          })

    type QuiescenceCursor = { readonly afterID?: SessionMessage.ID; readonly afterSeq?: number }

    const awaitQuiescence = Effect.fnUntraced(function* (
      sessionID: SessionSchema.ID,
      cursor?: QuiescenceCursor,
    ): Effect.fn.Return<unknown, unknown> {
      const skippedDescendants = new Set<SessionSchema.ID>()
      while (true) {
        if (cursor !== undefined) {
          const latest = yield* lastAssistantAfter(sessionID, cursor.afterID)
          if (latest?.error !== undefined) return undefined
        }
        const active = yield* sessions.active
        if (active.has(sessionID) && !CodeModeAgents.isStopping(sessionID)) {
          const joined = yield* Effect.result(resumeSession(sessionID))
          if (Result.isFailure(joined)) return yield* Effect.fail(joined.failure)
          continue
        }
        const items = yield* SessionBackground.blocking(sessionID, {
          jobs,
          store: lookup,
          active: sessions.active,
          pending: pendingInbox,
        })
        if (items.length === 0) return undefined
        const jobItems = items.filter((item) => item.kind === "job")
        if (jobItems.length > 0) {
          const waits: Array<Effect.Effect<Result.Result<unknown, unknown>>> = []
          for (const item of jobItems) {
            if (item.id === undefined) continue
            waits.push(
              jobs.acknowledged(item.id).pipe(
                Effect.flatMap((acknowledged) => (acknowledged ? Deferred.await(acknowledged) : Effect.void)),
                Effect.result,
              ),
            )
          }
          const current = yield* sessions.active
          if (current.has(sessionID) && !CodeModeAgents.isStopping(sessionID))
            waits.push(resumeSession(sessionID).pipe(Effect.result))
          if (waits.length > 0) {
            const first = yield* Effect.raceAll(waits)
            if (Result.isFailure(first)) return yield* Effect.fail(first.failure)
          }
          continue
        }
        const inboxItems = items.filter((item) => item.kind === "inbox")
        let actionable = 0
        if (inboxItems.length > 0) {
          const ids = [...new Set(inboxItems.map((item) => item.sessionID))]
          for (const id of ids) {
            if (CodeModeAgents.isStopping(id)) continue
            if (id !== sessionID) {
              if (skippedDescendants.has(id)) continue
              const info = yield* sessions.get(id).pipe(Effect.orElseSucceed(() => undefined))
              if (
                info === undefined ||
                CodeModeAgents.isClosedWorker(info.id, info.metadata) ||
                CodeModeAgents.isOpenWorker(info.id) ||
                info.revert !== undefined
              )
                continue
              if ((yield* sessions.active).has(id)) {
                actionable++
                yield* sessions.wait(id).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
                continue
              }
              const exit = yield* Effect.exit(sessions.resume(id))
              if (Exit.isFailure(exit)) {
                skippedDescendants.add(id)
                continue
              }
              actionable++
              continue
            }
            actionable++
            if ((yield* sessions.active).has(sessionID)) {
              const joined = yield* Effect.result(resumeSession(sessionID))
              if (Result.isFailure(joined)) return yield* Effect.fail(joined.failure)
              continue
            }
            const pendingItems = yield* sessions.inbox(sessionID).pipe(Effect.orElseSucceed(() => []))
            if (!pendingItems.some((item) => item.type === "user" || item.type === "synthetic")) continue
            const next = yield* Effect.result(resumeSession(sessionID))
            if (Result.isFailure(next)) return yield* Effect.fail(next.failure)
          }
          if (actionable > 0) continue
        }
        const activeItems = items.filter((item) => item.kind === "active")
        if (activeItems.length > 0) {
          yield* Effect.forEach(
            activeItems,
            (item) => sessions.wait(item.sessionID).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void)),
            { concurrency: "unbounded", discard: true },
          )
          continue
        }
        return undefined
      }
    })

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
      const join = subagentJoin()
      yield* sessions.prompt({ sessionID: child.id, text: frame(input.prompt, output !== undefined, join) })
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
      const join = subagentJoin()
      const task = frame(input.prompt, output !== undefined, join)
      const taskVariants = [frame(input.prompt, output !== undefined, false), frame(input.prompt, output !== undefined, true)]
      const isTaskPrompt = (text: string) => taskVariants.some((variant) => variant === text)

      // Resuming joins the child's active run. When something else interrupts the child (e.g.
      // opencode.session.interrupt), that run ends interrupted, and re-raising it here would interrupt the whole Code
      // Mode run and every sibling agent() with it. Fail only this call instead.
      const resume = () => resumeSession(childID)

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
          const next = yield* Effect.result(resume().pipe(Effect.catchTag("Session.ClosedError", () => Effect.void)))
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
              (messages) => messages.filter((message) => message.type === "user" && isTaskPrompt(message.text)).length,
            ),
          )

      // A failed attempt retries the task in the same child while retries remain, counting attempts already recorded
      // in its history so a resume never starts the count over. A schema miss is a failed attempt too.
      const failed = (error: CodeModeAgents.CallError): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          if (error.limit || (yield* taskPrompts()) > retries) return yield* error
          yield* sessions.prompt({ sessionID: childID, text: task })
          return yield* attempt()
        })

      // An aborted turn was stopped on purpose (e.g. opencode.session.interrupt): retrying it would start the child
      // again right after it was told to stop, so reject this call instead.
      const failedTurn = (error: { readonly message: string; readonly type: string }) =>
        error.type === "aborted"
          ? Effect.fail(assistantCallError(childID, error))
          : failed(assistantCallError(childID, error))

      // Each attempt anchors to the latest task user prompt it sent, so a retry never reads an earlier attempt's
      // turns or structured output. The anchor lives in the child's durable history, so a resume finds it too.
      const attemptCursor = Effect.fnUntraced(function* (): Effect.fn.Return<QuiescenceCursor, unknown> {
        const users = yield* sessions.messages({ sessionID: childID, order: "desc", type: "user" })
        const anchor = users.find((message) => message.type === "user" && isTaskPrompt(message.text))
        if (anchor === undefined) return {}
        const seq = yield* messageSeq(childID, anchor.id)
        const messages = yield* sessions.messages({ sessionID: childID, order: "asc" })
        const index = messages.findIndex((message) => message.id === anchor.id)
        const prior =
          index > 0
            ? messages
                .slice(0, index)
                .reverse()
                .find((message) => message.type === "assistant")
            : undefined
        return {
          ...(seq === undefined ? {} : { afterSeq: seq }),
          ...(prior === undefined ? {} : { afterID: prior.id }),
        }
      })

      const attempt = (): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          // A failed turn both records the assistant error and fails resume; read the message either way, so retries
          // and limit detection use the child's durable outcome rather than the transient resume error.
          const resumed = yield* Effect.result(resume().pipe(Effect.catchTag("Session.ClosedError", () => Effect.void)))
          if (!join) {
            const background = fullCodemode ? yield* awaitScripts() : undefined
            const last = yield* lastAssistant(childID)
            if (last?.error !== undefined) return yield* failedTurn(last.error)
            if (Result.isFailure(resumed)) return yield* Effect.fail(resumed.failure)
            if (background !== undefined) return yield* Effect.fail(background)
            if (output === undefined) return yield* answerText(childID)
            const recorded = yield* recordedOutput(childID, output)
            if (recorded !== undefined) return recorded.value
            // One reminder per attempt: a model that answered in text usually calls the tool when told. A resumed wait
            // finds that reminder as the latest user turn already, and resume above waited for its answer to settle.
            const [lastUser] = yield* sessions.messages({ sessionID: childID, limit: 1, order: "desc", type: "user" })
            if (lastUser?.type === "user" && lastUser.text === REMINDER_PROMPT)
              return yield* failed(schemaMissError(childID))
            yield* sessions.prompt({ sessionID: childID, text: REMINDER_PROMPT })
            const reminder = yield* Effect.result(resume())
            const reminded = yield* recordedOutput(childID, output)
            if (reminded !== undefined) return reminded.value
            if (Result.isFailure(reminder)) {
              const lastReminder = yield* lastAssistant(childID)
              if (lastReminder?.error !== undefined) return yield* failedTurn(lastReminder.error)
              return yield* Effect.fail(reminder.failure)
            }
            return yield* failed(schemaMissError(childID))
          }
          const cursor = yield* attemptCursor()
          // Only success holds: a failed turn must reject before waiting on its running background work.
          const before = yield* lastAssistantAfter(childID, cursor.afterID)
          if (before?.error !== undefined) return yield* failedTurn(before.error)
          if (Result.isFailure(resumed)) return yield* Effect.fail(resumed.failure)
          const background = yield* Effect.result(awaitQuiescence(childID, cursor))
          // Read the child's durable outcome even when quiescence returned undefined: a fast background-woken
          // failure may have settled before we observed it as active.
          const after = yield* lastAssistantAfter(childID, cursor.afterID)
          if (after?.error !== undefined) return yield* failedTurn(after.error)
          if (Result.isFailure(background)) return yield* Effect.fail(background.failure)
          if (output === undefined) return yield* joinedText(childID, cursor)
          const recorded = yield* recordedOutput(childID, output, cursor.afterID)
          if (recorded !== undefined) return recorded.value
          // One reminder per attempt: a model that answered in text usually calls the tool when told. A resumed wait
          // finds that reminder as the latest user turn already, and resume above waited for its answer to settle.
          const [lastUser] = yield* sessions.messages({ sessionID: childID, limit: 1, order: "desc", type: "user" })
          if (lastUser?.type === "user" && lastUser.text === REMINDER_PROMPT)
            return yield* failed(schemaMissError(childID))
          const beforeReminder = (yield* lastAssistant(childID))?.id ?? cursor.afterID
          yield* sessions.prompt({ sessionID: childID, text: REMINDER_PROMPT })
          const reminder = yield* Effect.result(resume())
          const reminderFailed = yield* lastAssistantAfter(childID, beforeReminder)
          if (reminderFailed?.error !== undefined) return yield* failedTurn(reminderFailed.error)
          if (Result.isFailure(reminder)) return yield* Effect.fail(reminder.failure)
          const reminderJoin = yield* Effect.result(awaitQuiescence(childID, { afterID: beforeReminder }))
          const afterReminder = yield* lastAssistantAfter(childID, beforeReminder)
          if (afterReminder?.error !== undefined) return yield* failedTurn(afterReminder.error)
          const reminded = yield* recordedOutput(childID, output, cursor.afterID)
          if (reminded !== undefined) return reminded.value
          if (Result.isFailure(reminderJoin)) return yield* Effect.fail(reminderJoin.failure)
          return yield* failed(schemaMissError(childID))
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
              const before = yield* lastAssistant(child.id)
              yield* sessions.prompt({ sessionID: child.id, text, resume: false })
              yield* sessions
                .resume(child.id)
                .pipe(
                  Effect.onInterrupt(() =>
                    sessions.interrupt(child.id).pipe(Effect.andThen(sessions.wait(child.id).pipe(Effect.ignore))),
                  ),
                )
              const last = yield* lastAssistant(child.id)
              if (last === undefined || last.id === before?.id) return undefined
              if (last.error !== undefined) return yield* assistantCallError(child.id, last.error)
              return last
            }).pipe(Effect.mapError(callError))

          const runAsk = (
            askInput: CodeModeAgents.AskInput,
            isClosing: () => boolean,
          ): Effect.Effect<unknown, CodeModeAgents.CallError> =>
            Effect.gen(function* () {
              const output = askInput.output
              const join = subagentJoin()
              const joinCursor = join && database && store ? yield* Bus.latestSequence(database.db, child.id) : undefined
              const askAfterID = (yield* lastAssistant(child.id))?.id
              const firstTurn = (yield* sessions.messages({ sessionID: child.id, limit: 1, type: "user" })).length === 0
              const promptText = firstTurn
                ? frame(askInput.message, output !== undefined, join)
                : output === undefined
                  ? askInput.message
                  : followUpStructured(askInput.message)
              const joinedFailure = (failure: unknown) =>
                Effect.gen(function* () {
                  const last = yield* lastAssistantAfter(child.id, askAfterID)
                  if (last?.error !== undefined) return yield* assistantCallError(child.id, last.error)
                  return yield* Effect.fail(callError(failure))
                })
              const joinQuiescence = (afterID?: SessionMessage.ID) =>
                Effect.gen(function* () {
                  const background = yield* Effect.result(
                    awaitQuiescence(child.id, {
                      ...(joinCursor === undefined ? {} : { afterSeq: joinCursor }),
                      ...(afterID === undefined ? {} : { afterID }),
                    }),
                  )
                  const failed = yield* lastAssistantAfter(child.id, afterID)
                  if (failed?.error !== undefined) return yield* assistantCallError(child.id, failed.error)
                  if (Result.isFailure(background)) yield* joinedFailure(background.failure)
                  return undefined
                })
              return yield* Effect.gen(function* () {
                if (output === undefined) {
                  const last = yield* drainTurn(promptText)
                  if (join) {
                    yield* joinQuiescence(askAfterID)
                    return yield* joinedText(child.id, {
                      ...(joinCursor === undefined ? {} : { afterSeq: joinCursor }),
                      afterID: askAfterID,
                    })
                  }
                  return last === undefined || last.id === askAfterID ? "" : yield* answerText(child.id, askAfterID)
                }
                if (isClosing()) return yield* fail(`Worker ${child.id} is closed.`)
                yield* setMarker(output)
                yield* drainTurn(promptText)
                if (join) yield* joinQuiescence(askAfterID)
                const first = yield* recordedOutput(child.id, output, askAfterID)
                if (first !== undefined) return first.value
                // One reminder: a model that answered in text usually calls the tool when told.
                yield* drainTurn(REMINDER_PROMPT)
                if (join) yield* joinQuiescence(askAfterID)
                const second = yield* recordedOutput(child.id, output, askAfterID)
                if (second === undefined) return yield* schemaMissError(child.id)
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
            gate: input.gate,
            runAsk,
            listJobs,
            onStop: () =>
              Effect.gen(function* () {
                if (subagentJoin()) {
                  yield* stopTree(child.id)
                  return
                }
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
      const agent = parent.agent ?? Agent.defaultID
      const selected = yield* context.resolveModel(model === undefined ? parent : { ...parent, model }, {
        kind: "generate",
        agent,
      })
      const output = input.output
      const run = Effect.fnUntraced(function* (prompt: string) {
        const result = yield* Generate.text(ai, selected, {
          prompt,
          system: input.system,
          output: output?.json,
          // Providers need the parent ID for auth and routing. Keep it out of the stateless request headers.
          prepare: (request) =>
            context.request.provider(
              { sessionID: parent.id, agent, model: selected.ref, kind: "generate" },
              parent.projectID,
              request,
            ),
        })
        yield* bus.publish(SessionEvent.UsageRecorded, {
          sessionID: parent.id,
          source: "generate",
          ...SessionUsage.record(result.usage, selected.cost),
        })
        return result
      })
      if (output === undefined) return (yield* run(input.prompt)).text
      // Each attempt tells the model what was wrong with the last answer.
      const attempt = (issues: string | undefined, remaining: number): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          const result = yield* run(
            issues === undefined
              ? input.prompt
              : `${input.prompt}\n\nYour previous answer did not match the required schema:\n${issues}\nAnswer again, fixing these.`,
          )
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
  const session = toSessionError(error)
  return new CodeModeAgents.CallError({ message: session.message, limit: isLimit(session.type) })
}

const title = (prompt: string) => {
  const line = prompt.trim().split("\n", 1)[0] ?? ""
  return line.length > 60 ? `${line.slice(0, 59)}…` : line
}

const followUpStructured = (message: string) =>
  `${message}\n\nWhen you are done, call the \`${OUTPUT_TOOL}\` tool once with your result. Its input schema is the shape the script needs; your turn ends as soon as it is accepted. Do not put the result in a text reply.`

const frame = (prompt: string, structured: boolean, subagentJoin = false) =>
  [
    "You are a subagent started by a Code Mode script. The script reads your response as data as soon as you stop; no person reads it.",
    "- Do the task below, and only that task.",
    ...(subagentJoin
      ? []
      : [
          "- If a background script or shell command is running and your answer depends on it, wait for it before finishing instead of ending your turn early. Anything still running when the worker closes is stopped.",
        ]),
    structured
      ? `- When you are done, call the \`${OUTPUT_TOOL}\` tool once with your result. Its input schema is the shape the script needs; your turn ends as soon as it is accepted. Do not put the result in a text reply.`
      : "- End with the result itself as your final message: no greetings, confirmations or summary of what you did. If asked for JSON, reply with only the JSON, with no code fence.",
    "",
    "Task:",
    prompt,
  ].join("\n")
