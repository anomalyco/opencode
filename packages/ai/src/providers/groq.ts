import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { ProviderShared } from "../protocols/shared.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { Protocol } from "../route/protocol.js"
import type { LLMRequest } from "../schema/index.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export type ProviderOptions = Pick<OpenAIProviderOptionsInput, "reasoningEffort"> & {
  /** Controls visible reasoning on GPT-OSS; other models always use parsed reasoning. */
  readonly includeReasoning?: boolean
  readonly parallelToolCalls?: boolean
  readonly serviceTier?: "on_demand" | "flex" | "auto" | "performance" | (string & {})
  readonly user?: string
}

export type Settings = ProviderPackage.Settings &
  ProviderOptions & {
    readonly apiKey?: string | false
    readonly baseURL?: string
  }

const Options = Schema.Struct({
  includeReasoning: Schema.optional(Schema.Boolean),
  user: Schema.optional(Schema.String),
})

export const protocol = Protocol.make({
  id: "groq-chat",
  body: {
    schema: Schema.Struct({
      ...OpenAIChat.bodyFields,
      reasoning_format: Schema.optional(Schema.Literal("parsed")),
      include_reasoning: Schema.optional(Schema.Boolean),
      user: Schema.optional(Schema.String),
    }),
    from: Effect.fn("Groq.fromRequest")(function* (request: LLMRequest) {
      const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))(
        request.providerOptions ?? {},
      )
      const gptOSS = request.model.id.startsWith("openai/gpt-oss-")
      return {
        ...(yield* OpenAIChat.fromRequest(request)),
        reasoning_format: gptOSS ? undefined : ("parsed" as const),
        include_reasoning: gptOSS ? options.includeReasoning : undefined,
        user: options.user,
      }
    }),
  },
  stream: OpenAIChat.protocol.stream,
})

export const api = Api.http({
  name: "chat-completions",
  kind: "language",
  protocol,
  path: OpenAIChat.PATH,
  framing: OpenAIChat.framing,
}).with<ProviderOptions>({
  compatibility: { maxTokensField: "max_completion_tokens", reasoningField: "reasoning", requireReasoning: false },
  capabilities: { tools: { strict: false } },
})

export const groq = Provider.make({
  id: "groq",
  baseURL: "https://api.groq.com/openai/v1",
  auth: Provider.apiKey("GROQ_API_KEY"),
  apis: { language: api },
})

export const model: ProviderPackage.Model<Settings, ProviderOptions> = Provider.entrypoint(groq)

export * as Groq from "./groq.js"
