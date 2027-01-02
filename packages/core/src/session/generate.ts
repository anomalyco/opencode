export * as SessionGenerate from "./generate.js"

import type { FileSystem } from "../filesystem.js"
import { AI, AIError, Message } from "@opencode/ai/effect"
import { Effect } from "effect"
import { Bus } from "../bus.js"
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
import { Token } from "../util/token.js"
import { SessionCompaction } from "./compaction.js"
import { SessionModelRequest } from "./model-request.js"
import { ModelRetry } from "../model-retry.js"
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

export type Result = SessionUsage.Recorded & { readonly text: string }

export interface Input {
  readonly session: SessionSchema.Info
  readonly prompt: string
  readonly files?: PromptInput.Prompt["files"]
  readonly skills?: PromptInput.Prompt["skills"]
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
  const llm = yield* AI.Service
  const bus = yield* Bus.Service

  return yield* Effect.gen(function* () {
    yield* Plugin.awaitActivation
    const context = yield* SessionContext.Service
    const message = yield* userMessage(input)
    const selection = yield* context.select(input.session.id)
    const { loaded, instructionUpdate } = yield* context.preview(selection, "generate")
    const session = loaded.session
    const model = loaded.model
    const transcript = SessionModelRequest.baseTranscript({
      agent: loaded.agent.info,
      model,
      initial: loaded.initial,
      messages: loaded.messages,
      attachmentPaths: loaded.attachmentPaths,
    })
    const added = [...(instructionUpdate ? [Message.system(instructionUpdate)] : []), message]
    const estimate = SessionCompaction.estimatePrompt(loaded)
    const prepared = yield* context.request.generate({
      session,
      agent: loaded.agent.id,
      model,
      tools: loaded.tools,
      system: transcript.system,
      messages: [...transcript.messages, ...added],
      messageSeqs: loaded.messageSeqs,
      inputTokens: {
        measured: estimate.measured,
        estimated:
          estimate.estimated +
          added.reduce(
            (sum, item) =>
              sum +
              item.content.reduce((total, part) => total + SessionCompaction.estimatePart(part, Token.scale(model)), 0),
            0,
          ),
      },
    })
    yield* Effect.logInfo("sending session generation request", {
      sessionID: session.id,
      providerID: model.ref.providerID,
      modelID: model.ref.id,
    })
    const response = yield* llm.generate(prepared.request, { ...prepared.options, retry: false }).pipe(ModelRetry.retry)
    const usage = SessionUsage.record(response.usage, model.cost)
    yield* bus.publish(SessionEvent.UsageRecorded, { sessionID: session.id, source: "generate", ...usage })
    return { text: Message.text(response.message), ...usage }
  }).pipe(instances.provide(input.session))
})
