import { Effect, Schema } from "effect"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { ProviderShared } from "../protocols/shared.js"
import { Provider } from "../provider.js"
import { Protocol } from "../route/protocol.js"
import { HttpTransport } from "../route/transport/http.js"
import type { LLMRequest, OpenString } from "../schema/index.js"

export type ReasoningEffort = "low" | "high" | "max" | (string & {})

export type MessagesOptionsInput = {
  readonly effort?: ReasoningEffort
  readonly metadata?: AnthropicMessages.OptionsInput["metadata"]
}

export type ResponsesOptionsInput = {
  readonly reasoningEffort?: ReasoningEffort
  readonly safetyIdentifier?: string
}

const ChatOptions = Schema.Struct({
  /** K3 always reasons; omitted effort uses the model's default. */
  reasoningEffort: Schema.optional(Schema.String),
  /** K2.6 supports disabling thinking; K2.7 Code always thinks and preserves reasoning. */
  thinking: Schema.optional(
    Schema.Struct({
      type: ProviderShared.knownString<"enabled" | "disabled">(),
      keep: Schema.optional(Schema.NullOr(Schema.String)),
    }),
  ),
})

export type ChatOptionsInput = {
  /** K3 always reasons; omitted effort uses the model's default. */
  readonly reasoningEffort?: string | undefined
  /** K2.6 supports disabling thinking; K2.7 Code always thinks and preserves reasoning. */
  readonly thinking?:
    | {
        readonly type: OpenString<"enabled" | "disabled">
        readonly keep?: string | null | undefined
      }
    | undefined
}

const chatProtocol = Protocol.make({
  id: "moonshot-chat",
  nativeKeys: [...OpenAIChat.nativeKeys, ...Object.keys(ChatOptions.fields)],
  body: {
    from: Effect.fn("Moonshot.chatFromRequest")(function* (request: LLMRequest) {
      const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(ChatOptions))(request.native ?? {})
      return { ...(yield* OpenAIChat.protocol.body.from(request)), thinking: options.thinking }
    }),
  },
  stream: OpenAIChat.protocol.stream,
})

export const moonshot = Provider.make({
  id: "moonshotai",
  metadataKey: "moonshot",
  baseURL: "https://api.moonshot.ai/v1",
  auth: Provider.apiKey(["MOONSHOT_API_KEY", "MOONSHOTAI_API_KEY"]),
  apis: {
    language: [
      { ...OpenAIChat.api, protocol: chatProtocol }.with<ChatOptionsInput>({
        compatibility: { maxTokensField: "max_tokens", sanitizer: "moonshot", reasoningField: "reasoning_content" },
        capabilities: { tools: { strict: false }, cache: { affinity: true } },
      }),
      {
        ...AnthropicMessages.api,
        headers: undefined,
        transport: HttpTransport.httpJson({ framing: AnthropicMessages.framing }),
      }.with<MessagesOptionsInput>({
        baseURL: "https://api.moonshot.ai/anthropic/v1",
        compatibility: { requireSignature: false, sanitizer: "moonshot" },
      }),
      OpenResponses.api.with<ResponsesOptionsInput>({ compatibility: { sanitizer: "moonshot" } }),
    ],
  },
})

export type Settings = Provider.SettingsOf<typeof moonshot>

export const model = Provider.entrypoint(moonshot)

export * as Moonshot from "./moonshot.js"
