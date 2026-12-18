export * as SessionGenerate from "./generate.js"

import type { FileSystem } from "../filesystem.js"
import { AI, AIError, Message, SystemPart } from "@opencode/ai/effect"
import { Effect, type JsonSchema } from "effect"
import { Agent } from "../agent.js"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { Instance } from "../instance/service.js"
import { Plugin } from "../plugin/service.js"
import type { Instructions } from "../instructions/index.js"
import { SessionContext } from "./context.js"
import { SessionEvent } from "./event.js"
import type { PromptInput } from "@opencode/schema/prompt-input"
import type { Skill } from "../skill.js"
import { SessionPrompt } from "./prompt.js"
import { canInline, userContent } from "./runner/to-llm-message.js"
import { type AgentNotFoundError, AttachmentError, type SkillNotFoundError } from "./error.js"
import { SessionHistory } from "./history.js"
import { SessionModelRequest } from "./model-request.js"
import { ModelRetry } from "../model-retry.js"
import type { Model } from "../model.js"
import { Tool } from "@opencode/schema/tool"
import type { Snapshot } from "../tool.js"
import type { SessionRunnerModel } from "./runner/model.js"
import type { SessionSchema } from "./schema.js"
import { SessionUsage } from "./usage.js"

export type Error =
  | AttachmentError
  | SkillNotFoundError
  | Skill.LoadError
  | AgentNotFoundError
  | Instructions.InitializationBlocked
  | SessionRunnerModel.Error
  | AIError
  | FileSystem.DirectoryNotFoundError

export type Result = SessionUsage.Recorded & {
  readonly text: string
  /** With `output`, the arguments the model passed to the forced output tool, not yet checked against the schema. */
  readonly output?: unknown
}

/** The forced tool a request with `output` answers through. */
export const OUTPUT_TOOL = "respond"

export interface Input {
  readonly session: SessionSchema.Info
  readonly prompt: string
  readonly files?: PromptInput.Prompt["files"]
  readonly skills?: PromptInput.Prompt["skills"]
  /** Without history, the request carries only `system` and `prompt`, not the Session's instructions or messages. */
  readonly history?: boolean
  readonly system?: string
  /** Serve this request with another model than the Session's. */
  readonly model?: Model.Ref
  /** A JSON Schema with an object root. The model must answer by calling {@link OUTPUT_TOOL} with matching arguments. */
  readonly output?: JsonSchema.JsonSchema
  /**
   * Resend the Session's latest primary request as it was sent, with `prompt` appended, so it reads that request's
   * prompt cache. Hooks don't run again and the other options don't apply. Without a recorded request, the request is
   * built from history as usual.
   */
  readonly turn?: boolean
}

const userMessage = Effect.fnUntraced(function* (input: Input) {
  if (!input.files?.length && !input.skills?.length) return Message.user(input.prompt)
  const prompt = yield* SessionPrompt.materialize(
    { text: input.prompt, files: input.files, skills: input.skills },
    { stage: false },
  )
  // Transient requests have no follow-up tool calls to read opaque binaries from disk.
  for (const file of prompt.files ?? []) {
    if (!canInline(file))
      return yield* new AttachmentError({
        uri: file.name ?? "attachment",
        message: `Cannot include ${file.name ?? "this attachment"} in a one-shot answer (${file.mime}).`,
      })
  }
  return Message.user(userContent(prompt))
})

/**
 * Generates text from current Session context without mutating history.
 * Usage is reported like a step's and added to the Session's totals.
 */
export const generate = Effect.fn("SessionGenerate.generate")(function* (input: Input) {
  const instances = yield* Instance.Service
  const database = yield* Database.Service
  const llm = yield* AI.Service
  const bus = yield* Bus.Service

  return yield* Effect.gen(function* () {
    yield* Plugin.awaitActivation
    const context = yield* SessionContext.Service
    const message = yield* userMessage(input)
    // Without history, skip context.select() (MCP flush, tool snapshot, and instruction loading) so parallel llm() calls
    // don't pay full session-preflight overhead only to discard the result.
    const prepared = yield* input.history === false
      ? Effect.gen(function* () {
          const agent = input.session.agent ?? Agent.defaultID
          const model = yield* context.resolveModel(
            input.model === undefined ? input.session : { ...input.session, model: input.model },
            { kind: "generate", agent },
          )
          const req = yield* context.request.generate({
            session: input.session,
            agent,
            model,
            tools: input.output === undefined ? undefined : outputTools(input.output),
            system: input.system === undefined ? [] : [SystemPart.make(input.system)],
            messages: [message],
            ...(input.output === undefined ? {} : { toolChoice: { type: "tool", name: OUTPUT_TOOL } }),
          })
          return { session: input.session, model, prepared: req }
        })
      : Effect.gen(function* () {
          const turn = input.turn ? yield* context.request.turn(input.session.id) : undefined
          if (turn) {
            const request = { ...turn.request, messages: [...turn.request.messages, message] }
            return { session: input.session, model: turn.model, prepared: { request, options: turn.options } }
          }
          const selection = yield* context.select(input.session.id)
          const model = yield* context.resolveModel(
            input.model === undefined ? selection.session : { ...selection.session, model: input.model },
            { kind: "generate", agent: selection.agent.id },
          )
          const history = yield* SessionHistory.preview(
            database.db,
            selection.session.id,
            selection.instructions,
            model,
          )
          const transcript = SessionModelRequest.baseTranscript({
            agent: selection.agent.info,
            model,
            tools: selection.tools,
            initial: history.initial,
            messages: history.messages,
            attachmentPaths: yield* context.attachmentPaths(history.messages),
          })
          const req = yield* context.request.generate({
            session: selection.session,
            agent: selection.agent.id,
            model,
            tools: input.output === undefined ? selection.tools : outputTools(input.output),
            system: [...transcript.system, ...(input.system === undefined ? [] : [SystemPart.make(input.system)])],
            messages: [
              ...transcript.messages,
              ...(history.instructionUpdate ? [Message.system(history.instructionUpdate)] : []),
              message,
            ],
            ...(input.output === undefined ? {} : { toolChoice: { type: "tool", name: OUTPUT_TOOL } }),
          })
          return { session: selection.session, model, prepared: req }
        })
    yield* Effect.logInfo("sending session generation request", {
      sessionID: prepared.session.id,
      providerID: prepared.model.ref.providerID,
      modelID: prepared.model.ref.id,
    })
    const send = llm.generate(prepared.prepared.request, prepared.prepared.options).pipe(ModelRetry.retry)
    // Providers or gateways that only accept tool_choice: "auto" reject named toolChoice (#45953). Fall back once to
    // "auto" with only the output tool offered, nudging the model to call it.
    const response = yield* input.output === undefined
      ? send
      : send.pipe(
          Effect.catchIf(isToolChoiceRejected, () =>
            llm
              .generate(
                {
                  ...prepared.prepared.request,
                  toolChoice: { type: "auto" },
                  system: [
                    ...prepared.prepared.request.system,
                    SystemPart.make(`Return your answer by calling the \`${OUTPUT_TOOL}\` tool.`),
                  ],
                },
                prepared.prepared.options,
              )
              .pipe(ModelRetry.retry),
          ),
        )
    const usage = SessionUsage.record(response.usage, prepared.model.cost)
    yield* bus.publish(SessionEvent.UsageRecorded, { sessionID: prepared.session.id, source: "generate", ...usage })
    const call =
      input.output === undefined
        ? undefined
        : Message.toolCalls(response.message).find((item) => item.name === OUTPUT_TOOL)
    return { text: Message.text(response.message), ...(call === undefined ? {} : { output: call.input }), ...usage }
  }).pipe(instances.provide(input.session))
})

const isToolChoiceRejected = (error: unknown): error is AIError => {
  if (!(error instanceof AIError)) return false
  if (error.reason._tag === "Unsupported") return true
  if (error.reason._tag !== "InvalidRequest") return false
  if (error.reason.parameter === "tool_choice" || error.reason.parameter === "toolChoice") return true
  return /tool[_ ]?choice/i.test(`${error.reason.message}\n${error.reason.body ?? ""}`)
}

// Only the output tool, so the model has nothing else to call; the forced choice makes it answer through it.
const outputTools = (schema: JsonSchema.JsonSchema): Snapshot => ({
  definitions: [
    { type: "tool", name: OUTPUT_TOOL, description: "Return your answer by calling this tool.", inputSchema: schema },
  ],
  execute: () => new Tool.Error({ message: `${OUTPUT_TOOL} only carries the answer; it does not run.` }),
})
