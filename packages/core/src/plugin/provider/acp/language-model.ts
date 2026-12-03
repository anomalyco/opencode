export * as AcpLanguageModel from "./language-model.js"

import type { SessionUpdate } from "@agentclientprotocol/sdk"
import type {
  LanguageModelV3,
  LanguageModelV3CallOptions,
  LanguageModelV3Prompt,
  LanguageModelV3StreamPart,
  LanguageModelV3StreamResult,
} from "@ai-sdk/provider"
import { HiveTouch } from "../../../hive/touch.js"
import { AcpCarryover } from "./carryover.js"
import { AcpConvert } from "./convert.js"
import type { AcpSessions } from "./sessions.js"

export const KIND_HEADER = "x-opencode-acp-kind"
export const SESSION_HEADER = "x-opencode-session-id"
export const AGENT_HEADER = "x-opencode-acp-agent"

export interface Call {
  readonly modelID: string
  /** The opencode session, for the chat's own requests. Titles and other utility requests have none. */
  readonly sessionID: string | undefined
  readonly agentID: string | undefined
  readonly system: string
  readonly text: string
  /** The history before `text`, when the opencode session has any: see `AcpSessions.Request.carryover`. */
  readonly carryover?: string
  readonly emit: (update: SessionUpdate) => void
}

export interface Dependencies {
  readonly run: (call: Call, signal: AbortSignal) => Promise<AcpSessions.Result>
}

export class Model implements LanguageModelV3 {
  readonly specificationVersion = "v3"
  readonly supportedUrls = {}

  constructor(
    readonly provider: string,
    readonly modelId: string,
    readonly dependencies: Dependencies,
  ) {}

  async doGenerate(_options: LanguageModelV3CallOptions): Promise<never> {
    throw new Error("ACP models only support streaming")
  }

  async doStream(options: LanguageModelV3CallOptions): Promise<LanguageModelV3StreamResult> {
    const abort = new AbortController()
    const signal = options.abortSignal ? AbortSignal.any([abort.signal, options.abortSignal]) : abort.signal
    const headers = options.headers ?? {}
    const primary = headers[KIND_HEADER] === "primary"
    const convert = AcpConvert.make()
    const sessionID = primary ? headers[SESSION_HEADER] : undefined
    const state = { cancelled: false, task: undefined as Promise<void> | undefined }
    const stream = new ReadableStream<LanguageModelV3StreamPart>({
      start: (controller) => {
        controller.enqueue({ type: "stream-start", warnings: [] })
        state.task = this.dependencies
          .run(
            {
              modelID: this.modelId,
              sessionID,
              agentID: headers[AGENT_HEADER],
              system: system(options.prompt),
              text: primary ? newest(options.prompt) : everything(options.prompt),
              carryover: primary && sessionID ? AcpCarryover.build(options.prompt) : undefined,
              emit: (update) => {
                if (sessionID) HiveTouch.record(sessionID, convert.touched(update))
                if (state.cancelled) return
                convert.update(update).forEach((part) => controller.enqueue(part))
              },
            },
            signal,
          )
          .then(
            (result) => {
              if (state.cancelled) return
              convert.finish(result.stopReason, result.usage).forEach((part) => controller.enqueue(part))
              controller.close()
            },
            (error: unknown) => {
              if (state.cancelled) return
              controller.enqueue({ type: "error", error })
              controller.close()
            },
          )
      },
      cancel: () => {
        state.cancelled = true
        abort.abort()
        return state.task
      },
    })
    return { stream }
  }
}

const textOf = AcpCarryover.textOf

const system = (prompt: LanguageModelV3Prompt) =>
  prompt
    .filter((message) => message.role === "system")
    .map(textOf)
    .join("\n\n")

function newest(prompt: LanguageModelV3Prompt) {
  const message = prompt.findLast((item) => item.role === "user")
  return message ? textOf(message) : ""
}

const everything = (prompt: LanguageModelV3Prompt) =>
  prompt
    .filter((message) => message.role === "user")
    .map(textOf)
    .join("\n\n")
