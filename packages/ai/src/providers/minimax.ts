import { Effect, Schema } from "effect"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { MiniMaxImages, type MiniMaxImageOptions } from "../protocols/minimax-images.js"
import { MiniMaxVideo, type MiniMaxVideoOptions } from "../protocols/minimax-video.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { ProviderShared } from "../protocols/shared.js"
import { Provider } from "../provider.js"
import { Protocol } from "../route/protocol.js"
import { HttpTransport } from "../route/transport/http.js"
import type { LLMRequest, OpenString } from "../schema/index.js"

export type MessagesOptionsInput = {
  /** M3 defaults to disabled; M2.x always thinks. */
  readonly thinking?: { readonly type: "adaptive" | "disabled" }
  readonly metadata?: AnthropicMessages.OptionsInput["metadata"]
}

export type ResponsesOptionsInput = {
  /** M3 defaults to none. Other supported values enable thinking without changing its depth. */
  readonly reasoningEffort?: "none" | "minimal" | "low" | "medium" | "high" | (string & {})
}

export type NativeOptionsInput = MessagesOptionsInput | ChatOptionsInput | ResponsesOptionsInput

export type { MiniMaxImageOptions, MiniMaxVideoOptions }

const ChatOptions = Schema.Struct({
  /** M3 defaults to adaptive; M2.x always thinks. */
  thinking: Schema.optional(Schema.Struct({ type: ProviderShared.knownString<"adaptive" | "disabled">() })),
  /** Separates reasoning from text. Defaults to true. */
  reasoningSplit: Schema.optional(Schema.Boolean),
})

export type ChatOptionsInput = {
  /** M3 defaults to adaptive; M2.x always thinks. */
  readonly thinking?: { readonly type: OpenString<"adaptive" | "disabled"> } | undefined
  /** Separates reasoning from text. Defaults to true. */
  readonly reasoningSplit?: boolean | undefined
}

const chatProtocol = Protocol.make({
  id: "minimax-chat",
  nativeKeys: [...OpenAIChat.nativeKeys, ...Object.keys(ChatOptions.fields)],
  body: {
    from: Effect.fn("MiniMax.chatFromRequest")(function* (request: LLMRequest) {
      const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(ChatOptions))(request.native ?? {})
      return {
        ...(yield* OpenAIChat.protocol.body.from(request)),
        thinking: options.thinking,
        // MiniMax otherwise embeds <think> tags in ordinary assistant text.
        reasoning_split: options.reasoningSplit ?? true,
      }
    }),
  },
  stream: OpenAIChat.protocol.stream,
})

/** `baseURL` replaces every API's; video paths carry their own `/v2`, so video drops the version it carries. */
export const minimax = ({ baseURL, ...settings }: Provider.Settings<MessagesOptionsInput> = {}) =>
  Provider.make({
    id: "minimax",
    baseURL: baseURL ?? "https://api.minimax.io/v1",
    auth: Provider.apiKey("MINIMAX_API_KEY"),
    apis: {
      language: [
        {
          ...AnthropicMessages.api,
          transport: HttpTransport.httpJson({ framing: AnthropicMessages.framing }),
        }.with<MessagesOptionsInput>({
          baseURL: baseURL ?? "https://api.minimax.io/anthropic/v1",
          compatibility: { requireSignature: false },
        }),
        { ...OpenAIChat.api, protocol: chatProtocol }.with<ChatOptionsInput>({
          capabilities: { tools: { strict: false } },
        }),
        OpenResponses.api.with<ResponsesOptionsInput>({}),
      ],
      image: MiniMaxImages.api,
      video: MiniMaxVideo.api.with({ baseURL: baseURL?.replace(/(\/v1)?\/*$/, "") ?? "https://api.minimax.io" }),
    },
  })(settings)

export type Settings = Provider.SettingsOf<typeof minimax>

export const model = Provider.entrypoint(minimax)

export * as MiniMax from "./minimax.js"
