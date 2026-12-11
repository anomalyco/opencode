import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { lenient, ProviderShared } from "../protocols/shared.js"
import { Provider } from "../provider.js"
import { Protocol } from "../route/protocol.js"
import type { LLMRequest, OpenString } from "../schema/index.js"
import type { OpenAINativeOptionsInput } from "./openai-options.js"

const Options = Schema.Struct({
  /** Controls visible reasoning on GPT-OSS; other models always use parsed reasoning. */
  includeReasoning: Schema.optional(Schema.Boolean),
  user: Schema.optional(Schema.String),
  // Chat Completions sends it; Groq names its own tiers.
  serviceTier: lenient(ProviderShared.knownString<"on_demand" | "flex" | "auto" | "performance">()),
})

// Chat Completions reads the effort and parallel tool calls itself.
export type NativeOptions = {
  /** Controls visible reasoning on GPT-OSS; other models always use parsed reasoning. */
  readonly includeReasoning?: boolean | undefined
  readonly user?: string | undefined
  readonly serviceTier?: OpenString<"on_demand" | "flex" | "auto" | "performance"> | undefined
} & Pick<OpenAINativeOptionsInput, "reasoningEffort" | "parallelToolCalls">

const protocol = Protocol.make({
  id: "groq-chat",
  nativeKeys: [...OpenAIChat.nativeKeys, ...Object.keys(Options.fields)],
  body: {
    from: Effect.fn("Groq.fromRequest")(function* (request: LLMRequest) {
      const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))(request.native ?? {})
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

const api = Api.http({
  name: "chat-completions",
  kind: "language",
  protocol,
  path: OpenAIChat.PATH,
  framing: OpenAIChat.framing,
}).with<NativeOptions>({
  compatibility: { maxTokensField: "max_completion_tokens", reasoningField: "reasoning", requireReasoning: false },
  capabilities: { tools: { strict: false } },
})

export const groq = Provider.make({
  id: "groq",
  baseURL: "https://api.groq.com/openai/v1",
  auth: Provider.apiKey("GROQ_API_KEY"),
  apis: { language: api },
})

export type Settings = Provider.SettingsOf<typeof groq>

export const model = Provider.entrypoint(groq)

export * as Groq from "./groq.js"
