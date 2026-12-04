import { Effect, Schema } from "effect"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { MiniMaxImages, type MiniMaxImageOptions } from "../protocols/minimax-images.js"
import { MiniMaxVideo, type MiniMaxVideoOptions } from "../protocols/minimax-video.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { ProviderShared } from "../protocols/shared.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { Protocol } from "../route/protocol.js"
import { HttpTransport } from "../route/transport/index.js"
import type { LLMRequest } from "../schema/index.js"

export type MessagesOptionsInput = {
  /** M3 defaults to disabled; M2.x always thinks. */
  readonly thinking?: { readonly type: "adaptive" | "disabled" }
  readonly metadata?: AnthropicMessages.OptionsInput["metadata"]
}

export type ChatOptionsInput = {
  /** M3 defaults to adaptive; M2.x always thinks. */
  readonly thinking?: { readonly type: "adaptive" | "disabled" | (string & {}) }
  /** Separates reasoning from text. Defaults to true. */
  readonly reasoningSplit?: boolean
}

export type ResponsesOptionsInput = {
  /** M3 defaults to none. Other supported values enable thinking without changing its depth. */
  readonly reasoningEffort?: "none" | "minimal" | "low" | "medium" | "high" | (string & {})
}

export type ProviderOptionsInput = MessagesOptionsInput | ChatOptionsInput | ResponsesOptionsInput

export type Settings<Options = MessagesOptionsInput> = ProviderPackage.Settings &
  Options & {
    readonly apiKey?: string | false
    /** Overrides the selected API's base URL, including its version prefix. */
    readonly baseURL?: string
  }

export type { MiniMaxImageOptions, MiniMaxVideoOptions }

const ChatOptions = Schema.Struct({
  thinking: Schema.optional(Schema.Struct({ type: Schema.String })),
  reasoningSplit: Schema.optional(Schema.Boolean),
})

const chatProtocol = Protocol.make({
  id: "minimax-chat",
  body: {
    schema: Schema.Struct({
      ...OpenAIChat.bodyFields,
      thinking: ChatOptions.fields.thinking,
      reasoning_split: Schema.Boolean,
    }),
    from: Effect.fn("MiniMax.chatFromRequest")(function* (request: LLMRequest) {
      const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(ChatOptions))(
        request.providerOptions ?? {},
      )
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
export const minimax = ({ baseURL, ...settings }: Settings<Readonly<Record<string, unknown>>> = {}) =>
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

export const model: ProviderPackage.Model<Settings<MessagesOptionsInput>, MessagesOptionsInput> = Provider.entrypoint(
  minimax,
)

export * as MiniMax from "./minimax.js"
