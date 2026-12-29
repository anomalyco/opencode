import { Effect, Schema } from "effect"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { lenient, ProviderShared } from "../protocols/shared.js"
import { Provider } from "../provider.js"
import { Protocol } from "../route/protocol.js"
import type { TextRequest } from "../schema/index.js"
import catalog from "./catalog/groq.json" with { type: "json" }
import type { OpenAINativeOptionsInput } from "./openai-options.js"

const Options = Schema.Struct({
  /** Controls visible reasoning on GPT-OSS; other reasoning models use parsed reasoning. */
  includeReasoning: Schema.optional(Schema.Boolean),
  user: Schema.optional(Schema.String),
  // Chat Completions sends it; Groq names its own tiers.
  serviceTier: lenient(ProviderShared.knownString<"on_demand" | "flex" | "auto" | "performance">()),
})

// Chat Completions reads the effort and parallel tool calls itself.
export type NativeOptions = typeof Options.Encoded &
  Pick<OpenAINativeOptionsInput, "reasoningEffort" | "parallelToolCalls">

const protocol = Protocol.extend(OpenAIChat.protocol, {
  id: "groq-chat",
  nativeKeys: Object.keys(Options.fields),
  from: Effect.fn("Groq.fromRequest")(function* (request: TextRequest, base) {
    const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))(request.native ?? {})
    const gptOSS = request.model.id.startsWith("openai/gpt-oss-")
    // Fallback for callers without catalog capabilities (Groq has no bundled catalog).
    const reasoning =
      request.model.capabilities?.reasoning?.supported ??
      (!request.model.id.startsWith("allam-2-") && !request.model.id.startsWith("meta-llama/llama-prompt-guard-"))
    return {
      ...(yield* base(request)),
      reasoning_format: !gptOSS && reasoning ? ("parsed" as const) : undefined,
      include_reasoning: gptOSS ? options.includeReasoning : undefined,
      user: options.user,
    }
  }),
})

const api = { ...OpenAIChat.api, protocol }.with<NativeOptions>({
  compatibility: { maxTokensField: "max_completion_tokens", reasoningField: "reasoning", requireReasoning: false },
  capabilities: { tools: { strict: false } },
})

export const groq = Provider.make({
  id: "groq",
  baseURL: "https://api.groq.com/openai/v1",
  auth: Provider.apiKey("GROQ_API_KEY"),
  catalog,
  apis: { language: api },
})

export type Settings = Provider.SettingsOf<typeof groq>

export const model = Provider.entrypoint(groq)

export * as Groq from "./groq.js"
