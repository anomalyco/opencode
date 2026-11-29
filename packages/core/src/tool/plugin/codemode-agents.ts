/// <reference path="../../markdown.d.ts" />

export * as CodeModeAgentsPlugin from "./codemode-agents.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { isRecord } from "@opencode/util/record"
import { Effect, Exit, Result, Schema } from "effect"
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
import { ShellTool } from "./shell.js"
import { resolveModelRef } from "./subagent.js"
import skillContent from "./codemode-agents.md" with { type: "text" }

/** The tool an agent() child with a schema returns its result through. Only those children see it. */
export const OUTPUT_TOOL = CodeModeAgents.OUTPUT_TOOL

/** The tool an agent() worker calls to wait for its background commands before finishing. Only workers see it. */
export const WAIT_TOOL = CodeModeAgents.WAIT_TOOL

const DEFAULT_WAIT_TIMEOUT_MS = 120_000
const MAX_WAIT_TIMEOUT_MS = 600_000

const WaitInput = Schema.Struct({
  ids: Schema.optionalKey(Schema.Array(Schema.String)).annotate({
    description: "Background command IDs to wait for. Omit to wait for all background commands started by this session.",
  }),
  timeout: Schema.optionalKey(
    Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: MAX_WAIT_TIMEOUT_MS })),
  ).annotate({
    description: `Optional timeout in milliseconds (default ${DEFAULT_WAIT_TIMEOUT_MS}, max ${MAX_WAIT_TIMEOUT_MS}). Commands still running at timeout are returned with status "running" without acknowledging them, so you can inspect, stop, or wait on them again.`,
  }),
})

const WaitResultEntry = Schema.Struct({
  id: Schema.String,
  command: Schema.String,
  status: Schema.Literals(["running", "completed", "error", "cancelled"]),
  output: Schema.optionalKey(Schema.String),
  error: Schema.optionalKey(Schema.String),
})

const WaitOutput = Schema.Struct({
  results: Schema.Array(WaitResultEntry),
})

const DEFAULT_AGENT = "general"
const LLM_ATTEMPTS = 3

export const SkillDescription =
  "Read before writing a Code Mode script that calls agent() or llm(): the full API, schemas, limits, and patterns for fanning work out, verifying it and combining the results."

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
    const inFlightWaits = new Map<SessionMessage.ID, InFlightWait>()
    const stepWaitCaches = new Map<SessionSchema.ID, StepWaitCache>()

    const stepWaitCache = (sessionID: SessionSchema.ID, messageID: SessionMessage.ID) => {
      const current = stepWaitCaches.get(sessionID)
      if (current !== undefined && current.messageID === messageID) return current
      const fresh: StepWaitCache = { messageID, byNotification: new Map(), byID: new Map() }
      stepWaitCaches.set(sessionID, fresh)
      return fresh
    }

    const workerMarker = (sessionID: SessionSchema.ID) =>
      sessions.get(sessionID).pipe(
        Effect.map((session) => CodeModeAgents.sessionMarker(session.id, session.metadata)),
        Effect.orElseSucceed(() => undefined),
      )

    const expectedOutput = (sessionID: SessionSchema.ID) =>
      workerMarker(sessionID).pipe(
        Effect.map((marker) => {
          if (!marker?.structured || marker.schema === undefined) return undefined
          return { schema: marker.schema, wrapped: marker.wrapped === true }
        }),
      )

    yield* ctx.tool
      .transform((editor) => {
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
        })
        editor.add({
          name: WAIT_TOOL,
          options: { codemode: false },
          description:
            "Wait for background commands started by this session to finish and return their results. Holds your turn open until the requested commands (or all of this session's background commands when ids is omitted) complete.",
          input: WaitInput,
          output: WaitOutput,
          execute: (input, context) =>
            Effect.gen(function* () {
              const marker = yield* workerMarker(context.sessionID)
              if (marker === undefined)
                return yield* new ToolFailure({
                  message: `${WAIT_TOOL} only works in an agent started by a Code Mode script.`,
                })
              const cache = stepWaitCache(context.sessionID, context.messageID)
              const pending = (yield* jobs.pendingBackground).flatMap((row): ReadonlyArray<OwnedShellTarget> =>
                row.recovery.kind === "shell" && row.recovery.sessionID === context.sessionID
                  ? [
                      {
                        kind: "pending",
                        id: row.id,
                        command: row.recovery.command,
                        notificationID: row.notificationID,
                        row,
                      },
                    ]
                  : [],
              )
              const pendingIDs = new Set(pending.map((item) => item.id))
              const collected = [...cache.byID.entries()].flatMap(([id, entry]): ReadonlyArray<OwnedShellTarget> =>
                pendingIDs.has(id) ? [] : [{ kind: "collected", id, entry }],
              )
              const targets = yield* Effect.fromResult(selectWaitTargets([...pending, ...collected], input.ids))
              if (targets.length === 0)
                return {
                  output: { results: [] },
                  content:
                    input.ids === undefined
                      ? "No background commands are running or pending."
                      : "No background commands specified.",
                }
              const timeout = input.timeout ?? DEFAULT_WAIT_TIMEOUT_MS
              const results = yield* Effect.acquireUseRelease(
                Effect.sync(() =>
                  targets.map((target) =>
                    target.kind === "collected"
                      ? { target, slot: undefined, collected: undefined as WaitEntry | undefined }
                      : {
                          target,
                          slot: acquireWaitSlot(inFlightWaits, target.notificationID),
                          collected: undefined as WaitEntry | undefined,
                        },
                  ),
                ),
                (items) =>
                  Effect.forEach(
                    items,
                    (item) => {
                      if (item.target.kind === "collected") return Effect.succeed(item.target.entry)
                      return waitForOwnedJob({
                        jobs,
                        cache,
                        sessionID: context.sessionID,
                        target: item.target,
                        timeout,
                      }).pipe(
                        Effect.map((outcome) => {
                          if (outcome.collected) item.collected = outcome.entry
                          return outcome.entry
                        }),
                      )
                    },
                    { concurrency: "unbounded" },
                  ),
                (items, exit) =>
                  Effect.forEach(
                    items,
                    (item) => {
                      if (item.target.kind === "collected" || item.slot === undefined) return Effect.void
                      if (Exit.isSuccess(exit) && item.collected !== undefined) {
                        recordCollected(cache, item.target.notificationID, item.collected)
                        item.slot.ackPending = true
                      }
                      return releaseWaitSlot(inFlightWaits, jobs, item.target.notificationID, item.slot)
                    },
                    { discard: true },
                  ),
              )
              return {
                output: { results },
                content: formatWaitResults(results),
              }
            }),
        })
      })
      .pipe(Effect.orDie)

    const shape = (event: SessionHooks["context"]) =>
      Effect.gen(function* () {
        const hasWait = event.tools[WAIT_TOOL] !== undefined
        const outputTool = event.tools[OUTPUT_TOOL]
        const shellTool = event.tools[ShellTool.name]
        const hasShellCatalogNotice = event.system.some((part) => part.text.includes(ShellTool.SHELL_ID_OUTPUT_NOTICE))
        if (!hasWait && outputTool === undefined && shellTool === undefined && !hasShellCatalogNotice) return
        const marker = yield* workerMarker(event.sessionID)
        if (hasWait && marker === undefined) delete event.tools[WAIT_TOOL]
        if (marker !== undefined) {
          if (shellTool !== undefined) rewriteShellToolForWorker(shellTool)
          if (hasShellCatalogNotice) {
            event.system = event.system.map((part) =>
              part.text.includes(ShellTool.SHELL_ID_OUTPUT_NOTICE)
                ? {
                    ...part,
                    text: part.text.replaceAll(
                      ShellTool.SHELL_ID_OUTPUT_NOTICE,
                      `Call the \`${WAIT_TOOL}\` tool when your answer depends on its result.`,
                    ),
                  }
                : part,
            )
          }
        }
        if (outputTool === undefined) return
        if (!marker?.structured || marker.schema === undefined) {
          delete event.tools[OUTPUT_TOOL]
          return
        }
        outputTool.input = marker.schema
      })
    yield* ctx.session.hook("context", shape)
    yield* ctx.session.hook("compaction", shape)
    yield* ctx.session.hook("generate", shape)

    // Runs the child until it goes idle. A script that stops waiting interrupts it in `stop`, not here: an interrupt
    // before `stop` has marked the child as stopping lets a late report wake it for one more turn.
    const drain = (childID: SessionSchema.ID, text: string): Effect.Effect<SessionMessage.Info | undefined, unknown> =>
      Effect.gen(function* () {
        yield* sessions.prompt({ sessionID: childID, text, resume: false })
        yield* sessions.resume(childID)
        const [last] = yield* sessions.messages({ sessionID: childID, limit: 1, order: "desc", type: "assistant" })
        if (last?.type === "assistant" && last.error !== undefined)
          return yield* new CodeModeAgents.CallError({
            message: `${last.error.message} (session ${childID})`,
            limit: isLimit(last.error.type),
          })
        return last
      })

    // The script has the child's result, or has stopped waiting for it, so nothing the child left running has anyone
    // to report to: its background commands and its own subagents stop with the call. Jobs are cancelled before the
    // interrupt so none finishes in between and wakes the child, and after awaiting idle for any the dying step started.
    const stop = (sessionID: SessionSchema.ID): Effect.Effect<void> =>
      CodeModeAgents.whileStopping(
        sessionID,
        Effect.gen(function* () {
          yield* jobs.cancelSession(sessionID)
          yield* sessions.interrupt(sessionID)
          yield* sessions.wait(sessionID).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.void))
          yield* jobs.cancelSession(sessionID)
          stepWaitCaches.delete(sessionID)
          const children = yield* sessions.list({ parentID: sessionID, limit: 1000 }).pipe(Effect.orDie)
          yield* Effect.forEach(children.data, (child) => stop(child.id), { discard: true })
        }),
      )

    const recordedOutput = (childID: SessionSchema.ID, output: CodeModeAgents.Output) =>
      sessions.messages({ sessionID: childID, order: "desc", type: "assistant" }).pipe(
        Effect.map((messages) => {
          for (const message of messages) {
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

    const agent = Effect.fn("CodeModeAgents.agent")(function* (
      input: CodeModeAgents.AgentInput,
      execution: Parameters<CodeModeAgents.Implementation["agent"]>[1],
    ): Effect.fn.Return<unknown, unknown> {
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
        // Deny-by-default subagents such as `explore` strip tools outside their allowlist; let workers wait on their
        // own background commands and return structured answers.
        permissions: [
          ...(parent.permissions ?? []),
          { action: WAIT_TOOL, resource: "*", effect: "allow" },
          ...(output === undefined ? [] : [{ action: OUTPUT_TOOL, resource: "*", effect: "allow" as const }]),
        ],
      })
      return yield* Effect.gen(function* () {
        if (output === undefined) return SubagentCompletion.text(yield* drain(child.id, frame(input.prompt, false)))
        yield* drain(child.id, frame(input.prompt, true))
        const first = yield* recordedOutput(child.id, output)
        if (first !== undefined) return first.value
        // One reminder: a model that answered in text usually calls the tool when told.
        yield* drain(
          child.id,
          `You ended without calling ${OUTPUT_TOOL}. Call it now with your result, and do nothing else.`,
        )
        const second = yield* recordedOutput(child.id, output)
        if (second === undefined)
          return yield* fail(
            `The agent finished without returning a result that matches the schema (session ${child.id}).`,
          )
        return second.value
      }).pipe(Effect.ensuring(stop(child.id)))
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

    yield* registry.register({
      agent: (input, execution) => agent(input, execution).pipe(Effect.mapError(callError)),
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

const rewriteShellToolForWorker = (tool: { description: string; input: unknown }) => {
  tool.description = tool.description.replaceAll(
    ShellTool.BACKGROUND_DESCRIPTION,
    `Background commands return immediately; call the \`${WAIT_TOOL}\` tool when your answer depends on their result.`,
  )
  if (!isRecord(tool.input) || !isRecord(tool.input.properties) || !isRecord(tool.input.properties.background)) return
  const background = tool.input.properties.background
  if (typeof background.description !== "string") return
  background.description = background.description.replaceAll(
    ShellTool.BACKGROUND_PARAM_NOTICE,
    `Call the \`${WAIT_TOOL}\` tool when your answer depends on its result.`,
  )
}

type WaitEntry = typeof WaitResultEntry.Type

type InFlightWait = {
  waiters: number
  ackPending: boolean
}

type StepWaitCache = {
  readonly messageID: SessionMessage.ID
  readonly byNotification: Map<SessionMessage.ID, WaitEntry>
  readonly byID: Map<string, WaitEntry>
}

type OwnedShellTarget =
  | {
      readonly kind: "pending"
      readonly id: string
      readonly command: string
      readonly notificationID: SessionMessage.ID
      readonly row: Job.Background
    }
  | {
      readonly kind: "collected"
      readonly id: string
      readonly entry: WaitEntry
    }

const isOwnedLiveJob = (
  info: Job.Info | undefined,
  notificationID: SessionMessage.ID,
  sessionID: SessionSchema.ID,
): info is Job.Info =>
  info !== undefined &&
  info.notificationID === notificationID &&
  (info.metadata?.sessionID === undefined || info.metadata.sessionID === sessionID)

const acquireWaitSlot = (inFlight: Map<SessionMessage.ID, InFlightWait>, notificationID: SessionMessage.ID) => {
  const existing = inFlight.get(notificationID)
  if (existing !== undefined) {
    existing.waiters += 1
    return existing
  }
  const slot: InFlightWait = { waiters: 1, ackPending: false }
  inFlight.set(notificationID, slot)
  return slot
}

const releaseWaitSlot = (
  inFlight: Map<SessionMessage.ID, InFlightWait>,
  jobs: Job.Interface,
  notificationID: SessionMessage.ID,
  slot: InFlightWait,
) =>
  Effect.suspend(() => {
    slot.waiters -= 1
    if (slot.waiters > 0) return Effect.void
    if (inFlight.get(notificationID) === slot) inFlight.delete(notificationID)
    return slot.ackPending ? jobs.completeBackground(notificationID) : Effect.void
  })

const recordCollected = (cache: StepWaitCache, notificationID: SessionMessage.ID, entry: WaitEntry) => {
  cache.byNotification.set(notificationID, entry)
  cache.byID.set(entry.id, entry)
}

const waitForOwnedJob = Effect.fnUntraced(function* (input: {
  readonly jobs: Job.Interface
  readonly cache: StepWaitCache
  readonly sessionID: SessionSchema.ID
  readonly target: Extract<OwnedShellTarget, { readonly kind: "pending" }>
  readonly timeout: number
}): Effect.fn.Return<{ readonly entry: WaitEntry; readonly collected: boolean }> {
  const cached = input.cache.byNotification.get(input.target.notificationID)
  if (cached !== undefined) return { entry: cached, collected: false }

  const live = yield* input.jobs.get(input.target.id)
  if (isOwnedLiveJob(live, input.target.notificationID, input.sessionID)) {
    const waited = yield* input.jobs.wait({ id: input.target.id, timeout: input.timeout })
    if (isOwnedLiveJob(waited.info, input.target.notificationID, input.sessionID)) {
      if (waited.timedOut || waited.info.status === "running") {
        return {
          entry: {
            id: input.target.id,
            command: input.target.command,
            status: "running" as const,
          },
          collected: false,
        }
      }
      return {
        entry: {
          id: input.target.id,
          command: input.target.command,
          status: waited.info.status,
          ...(waited.info.output !== undefined ? { output: waited.info.output } : {}),
          ...(waited.info.error !== undefined ? { error: waited.info.error } : {}),
        },
        collected: true,
      }
    }
  }

  // A concurrent waiter may have collected this generation while we inspected the live job.
  const cachedAfterWait = input.cache.byNotification.get(input.target.notificationID)
  if (cachedAfterWait !== undefined) return { entry: cachedAfterWait, collected: false }

  // Stale DB-only job row with no matching live in-memory entry: acknowledge it and return its persisted outcome.
  const latest = (yield* input.jobs.pendingBackground).find(
    (row) =>
      row.notificationID === input.target.notificationID &&
      row.recovery.kind === "shell" &&
      row.recovery.sessionID === input.sessionID,
  )
  const row = latest ?? input.target.row
  const status = row.status !== "running" ? row.status : ("cancelled" as const)
  return {
    entry: {
      id: input.target.id,
      command: input.target.command,
      status,
      ...(row.output !== undefined ? { output: row.output } : {}),
      ...(row.error !== undefined ? { error: row.error } : {}),
    },
    collected: true,
  }
})

const selectWaitTargets = (
  owned: ReadonlyArray<OwnedShellTarget>,
  ids: ReadonlyArray<string> | undefined,
): Result.Result<ReadonlyArray<OwnedShellTarget>, ToolFailure> => {
  if (ids === undefined) return Result.succeed(owned)
  const requested = [...new Set(ids)]
  const byID = Map.groupBy(owned, (item) => item.id)
  const missing = requested.find((id) => !byID.has(id))
  if (missing !== undefined)
    return Result.fail(new ToolFailure({ message: `Unknown background command ID: ${missing}` }))
  return Result.succeed(requested.flatMap((id) => byID.get(id)!))
}

const formatWaitResults = (results: ReadonlyArray<typeof WaitResultEntry.Type>) =>
  results
    .map((entry) =>
      [
        `Command ${entry.id} (${entry.command}): ${entry.status}`,
        ...(entry.output ? [entry.output] : []),
        ...(entry.error ? [entry.error] : []),
      ].join("\n"),
    )
    .join("\n\n")

const frame = (prompt: string, structured: boolean) =>
  [
    "You are a subagent started by a Code Mode script. The script reads your result as data; no person reads it.",
    "- Do the task below, and only that task.",
    `- Collect or stop every command you started before you finish: call the \`${WAIT_TOOL}\` tool to wait for background commands your answer depends on, and stop commands that no longer matter. Anything still running in the background when you finish is stopped.`,
    structured
      ? `- When you are done, call the \`${OUTPUT_TOOL}\` tool once with your result. Its input schema is the shape the script needs; your turn ends as soon as it is accepted. Do not put the result in a text reply.`
      : "- End with the result itself as your final message: no greetings, confirmations or summary of what you did. If asked for JSON, reply with only the JSON, with no code fence.",
    "",
    "Task:",
    prompt,
  ].join("\n")
