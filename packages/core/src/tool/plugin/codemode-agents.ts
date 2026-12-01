/// <reference path="../../markdown.d.ts" />

export * as CodeModeAgentsPlugin from "./codemode-agents.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Effect, type JsonSchema, Result, type Schema } from "effect"
import { Agent } from "../../agent.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { extractJson } from "../../codemode/json-extract.js"
import { Config } from "../../config.js"
import { Flag } from "../../flag.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { AbsolutePath } from "../../schema.js"
import { Session } from "../../session.js"
import type { SessionGenerate } from "../../session/generate.js"
import type { SessionMessage } from "../../session/message.js"
import { SessionSchema } from "../../session/schema.js"
import { SubagentCompletion } from "../../session/subagent-completion.js"
import { SubagentDepth } from "../../session/subagent-depth.js"
import { toSessionError } from "../../session/to-session-error.js"
import { Skill } from "../../skill.js"
import { resolveModelRef } from "./subagent.js"
import skillContent from "./codemode-agents.md" with { type: "text" }

/** The tool an agent() child with a schema returns its result through. Only those children see it. */
export const OUTPUT_TOOL = CodeModeAgents.OUTPUT_TOOL

const DEFAULT_AGENT = "general"
const LLM_ATTEMPTS = 3
const AGENT_JSON_REPAIRS = 2

export const SkillDescription =
  "Read before writing a Code Mode script that calls agent() or llm(): the full API, schemas, and patterns for fanning work out, verifying it and combining the results."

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

    const sessionMarkerFor = (sessionID: SessionSchema.ID) =>
      sessions.get(sessionID).pipe(
        Effect.map((session) => CodeModeAgents.sessionMarker(session.id, session.metadata)),
        Effect.orElseSucceed(() => undefined),
      )

    const expectedOutput = (sessionID: SessionSchema.ID) =>
      sessionMarkerFor(sessionID).pipe(
        Effect.map((marker) => {
          if (!marker?.structured || marker.schema === undefined) return undefined
          return { schema: marker.schema, wrapped: marker.wrapped === true }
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
        if (Object.keys(event.tools).length === 0) return
        const marker = yield* sessionMarkerFor(event.sessionID)
        if (marker?.tools === false) {
          for (const name of Object.keys(event.tools)) delete event.tools[name]
          return
        }
        const tool = event.tools[OUTPUT_TOOL]
        if (tool === undefined) return
        if (!marker?.structured || marker.schema === undefined) {
          delete event.tools[OUTPUT_TOOL]
          return
        }
        tool.input = marker.schema
      })
    yield* ctx.session.hook("context", shape)
    yield* ctx.session.hook("compaction", shape)
    yield* ctx.session.hook("generate", shape)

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

    type Execution = Parameters<CodeModeAgents.Implementation["llm"]>[1]

    // Creates the child and wakes it, then returns the handle a resumed wait reconnects to.
    const startAgent = Effect.fn("CodeModeAgents.agent.start")(function* (
      input: CodeModeAgents.AgentInput,
      execution: Execution,
    ): Effect.fn.Return<CodeModeAgents.AgentData, unknown> {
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
      const workerInfo = yield* resolveModelInfo(models, model)
      const supportsTools = workerInfo?.capabilities.tools !== false
      const output = input.output
      const useToolOutput = output !== undefined && supportsTools
      const id = SessionSchema.ID.create()
      // Stored durably on the child so schema validation and restart handling never depend on process memory.
      const marker: Record<string, Schema.Json> = useToolOutput
        ? { childID: id, structured: true, schema: output.json as Schema.Json, wrapped: output.wrapped }
        : { childID: id, structured: false, ...(supportsTools ? {} : { tools: false }) }
      const child = yield* sessions.create({
        id,
        parentID: parent.id,
        title: input.label ?? title(input.prompt),
        agent: info.id,
        model,
        metadata: { ...(parent.metadata ?? {}), [CodeModeAgents.METADATA_KEY]: marker },
        // Deny-by-default subagents such as `explore` strip tools outside their allowlist; let them return their answer.
        ...(useToolOutput
          ? { permissions: [...(parent.permissions ?? []), { action: OUTPUT_TOOL, resource: "*", effect: "allow" }] }
          : {}),
      })
      // Wake it now, so it keeps running while the script waits, and across a suspend.
      yield* sessions.prompt({ sessionID: child.id, text: taskPrompt(input.prompt, output, supportsTools) })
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
      const marker = yield* sessionMarkerFor(childID)
      const supportsTools = marker?.tools !== false
      const task = taskPrompt(input.prompt, output, supportsTools)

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

      // Counts repair turns already sent since the latest task prompt so a resumed wait does not exceed the budget.
      const repairsInAttempt = () =>
        sessions.messages({ sessionID: childID, type: "user" }).pipe(
          Effect.map((messages) => {
            const lastTask = messages.findLastIndex((message) => message.type === "user" && message.text === task)
            return lastTask === -1 ? messages.length : messages.length - 1 - lastTask
          }),
        )

      const reminderText = `You ended without calling ${OUTPUT_TOOL}. Call it now with your result, and do nothing else.`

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
          yield* sessions.prompt({ sessionID: childID, text: task })
          return yield* attempt()
        })

      // A schema miss is a failed attempt too: run the task again while retries remain.
      const schemaMiss = (details?: string): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          if ((yield* taskPrompts()) > retries)
            return yield* fail(
              details === undefined
                ? `The agent finished without returning a result that matches the schema (session ${childID}).`
                : `The agent finished without returning a result that matches the schema (session ${childID}):\n${details}`,
            )
          yield* sessions.prompt({ sessionID: childID, text: task })
          return yield* attempt()
        })

      const attempt = (): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          // A failed turn both records the assistant error and fails resume; read the message either way, so retries
          // and limit detection use the child's durable outcome rather than the transient resume error.
          const resumed = yield* Effect.result(sessions.resume(childID))
          const [last] = yield* sessions.messages({ sessionID: childID, limit: 1, order: "desc", type: "assistant" })
          if (last?.type === "assistant" && last.error !== undefined) return yield* failed(callError(last.error))
          if (Result.isFailure(resumed)) return yield* Effect.fail(resumed.failure)
          if (output === undefined) return SubagentCompletion.text(last)
          if (!supportsTools) {
            const checked = checkAssistantText(last, output, true)
            if (Result.isSuccess(checked)) return checked.success
            if ((yield* repairsInAttempt()) < AGENT_JSON_REPAIRS) {
              yield* sessions.prompt({ sessionID: childID, text: repairPrompt(checked.failure, true) })
              return yield* attempt()
            }
            return yield* schemaMiss(checked.failure)
          }
          const recorded = yield* recordedOutput(childID, output)
          if (recorded !== undefined) return recorded.value
          // One reminder per attempt: a model that answered in prose usually calls the tool when told. A resumed wait
          // finds that reminder as the latest user turn already, and resume above waited for its answer to settle.
          const [lastUser] = yield* sessions.messages({ sessionID: childID, limit: 1, order: "desc", type: "user" })
          if (lastUser?.type === "user" && lastUser.text === reminderText) {
            const remindedText = checkAssistantText(last, output, false, true)
            if (Result.isSuccess(remindedText)) return remindedText.success
            return yield* schemaMiss()
          }
          // Smart text fallback: before reminding, only accept direct raw JSON or a fenced JSON block so stray
          // code snippets inside a prose answer don't skip the reminder turn.
          const firstText = checkAssistantText(last, output, false, false)
          if (Result.isSuccess(firstText)) return firstText.success
          yield* sessions.prompt({ sessionID: childID, text: reminderText })
          const reminder = yield* Effect.result(sessions.resume(childID))
          const reminded = yield* recordedOutput(childID, output)
          if (reminded !== undefined) return reminded.value
          const [lastReminder] = yield* sessions.messages({
            sessionID: childID,
            limit: 1,
            order: "desc",
            type: "assistant",
          })
          if (lastReminder?.type === "assistant" && lastReminder.error !== undefined)
            return yield* failed(callError(lastReminder.error))
          if (Result.isFailure(reminder)) return yield* Effect.fail(reminder.failure)
          const secondText = checkAssistantText(lastReminder, output, false, true)
          if (Result.isSuccess(secondText)) return secondText.success
          return yield* schemaMiss()
        })
      return yield* attempt()
    })

    // Only a real abort reaches here; a suspend detaches the wait and leaves the child running.
    const cancelAgent = Effect.fn("CodeModeAgents.agent.cancel")(function* (
      data: CodeModeAgents.AgentData,
      _execution: Execution,
    ) {
      yield* sessions.interrupt(SessionSchema.ID.make(data.childSessionID))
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
      const rawOutput = CodeModeAgents.rawSchema(output)
      // Conversational repair: pass previous bad output as an assistant turn plus a user repair turn with exact errors.
      const attempt = (
        turns: ReadonlyArray<SessionGenerate.Turn>,
        prompt: string,
        remaining: number,
      ): Effect.Effect<unknown, unknown> =>
        Effect.gen(function* () {
          const result = yield* sessions.generate({
            ...request,
            output: output.json,
            rawOutput,
            prompt,
            ...(turns.length > 0 ? { turns } : {}),
          })
          const checked = checkGenerateResult(output, result)
          if (Result.isSuccess(checked)) return checked.success
          if (remaining > 1) {
            const nextTurns: ReadonlyArray<SessionGenerate.Turn> = [
              ...turns,
              { role: "user", text: prompt },
              { role: "assistant", text: previousAnswer(result) },
            ]
            return yield* attempt(nextTurns, repairPrompt(checked.failure, result.promptJson === true), remaining - 1)
          }
          return yield* fail(
            `llm() did not return a value that matches the schema after ${LLM_ATTEMPTS} attempts:\n${checked.failure}`,
          )
        })
      return yield* attempt([], input.prompt, LLM_ATTEMPTS)
    })

    yield* registry.register({
      agent: {
        start: (input, execution) => startAgent(input, execution).pipe(Effect.mapError(callError)),
        wait: (data, input, execution) => waitAgent(data, input, execution).pipe(Effect.mapError(callError)),
        cancel: (data, execution) => cancelAgent(data, execution),
      },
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

const resolveModelInfo = Effect.fn("CodeModeAgents.resolveModelInfo")(function* (
  models: Model.Interface,
  ref: Model.Ref | undefined,
) {
  if (ref !== undefined) return yield* models.get(ref.providerID, ref.id)
  const fallback = yield* models.default()
  if (fallback !== undefined) return fallback
  return (yield* models.available())[0]
})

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

const checkGenerateResult = (output: CodeModeAgents.Output, result: SessionGenerate.Result) => {
  if (result.output !== undefined) return CodeModeAgents.check(output, result.output)
  const extracted = extractJson(result.text)
  if (Result.isFailure(extracted))
    return Result.fail(
      result.promptJson
        ? `- invalid JSON: ${extracted.failure}`
        : `- the answer did not use the required output tool and was not valid JSON (${extracted.failure})`,
    )
  return CodeModeAgents.checkValue(output, extracted.success, result.promptJson === true)
}

const assistantText = (message: SessionMessage.Info | undefined) => {
  if (message?.type !== "assistant") return ""
  return message.content
    .filter((part) => part.type === "text")
    .map((part) => part.text)
    .filter((text) => text.length > 0)
    .join("\n\n")
}

const checkAssistantText = (
  message: SessionMessage.Info | undefined,
  output: CodeModeAgents.Output,
  unwrapped: boolean,
  balanced = true,
) => {
  const extracted = extractJson(assistantText(message), { balanced })
  if (Result.isFailure(extracted)) return Result.fail(`- invalid JSON: ${extracted.failure}`)
  return CodeModeAgents.checkValue(output, extracted.success, unwrapped)
}

const previousAnswer = (result: SessionGenerate.Result) => {
  if (result.output !== undefined) return JSON.stringify(result.output)
  const trimmed = result.text.trim()
  return trimmed.length > 0 ? trimmed : "(empty response)"
}

const repairPrompt = (issues: string, promptJson: boolean) =>
  promptJson
    ? `Your previous answer did not match the required schema:\n${issues}\nRespond ONLY with a single corrected raw JSON value matching the schema. No markdown fences, no commentary.`
    : `Your previous answer did not match the required schema:\n${issues}\nAnswer again, fixing these.`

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

const taskPrompt = (prompt: string, output: CodeModeAgents.Output | undefined, supportsTools: boolean) => {
  if (output === undefined) return frame(prompt, false)
  if (!supportsTools) return frameJson(prompt, CodeModeAgents.rawSchema(output))
  return frame(prompt, true)
}

const frame = (prompt: string, structured: boolean) =>
  [
    "You are a subagent started by a Code Mode script. The script reads your result as data; no person reads it.",
    "- Do the task below, and only that task.",
    structured
      ? `- When you are done, call the \`${OUTPUT_TOOL}\` tool once with your result. Its input schema is the shape the script needs; your turn ends as soon as it is accepted. Do not put the result in a text reply.`
      : "- End with the result itself as your final message: no greetings, confirmations or summary of what you did. If asked for JSON, reply with only the JSON, with no code fence.",
    "",
    "Task:",
    prompt,
  ].join("\n")

const frameJson = (prompt: string, schema: JsonSchema.JsonSchema) =>
  [
    "You are a subagent started by a Code Mode script. The script reads your result as data; no person reads it.",
    "- Do the task below, and only that task.",
    "- End with ONLY a single raw JSON value matching this JSON Schema. No markdown fences, no commentary.",
    JSON.stringify(schema),
    "",
    "Task:",
    prompt,
  ].join("\n")
