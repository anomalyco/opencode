import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { Framing } from "../route/framing.js"
import { Protocol } from "../route/protocol.js"
import type { LanguageModelCompatibility, Capabilities } from "../schema/index.js"
import { OpenAIChat } from "./openai-chat.js"
import { JsonObject, ProviderShared } from "./shared.js"
import { cacheControl } from "./utils/cache.js"
import { QWEN } from "../cache-policy.js"
import { OpenResponsesOptions } from "./utils/open-responses-options.js"

export type ReasoningEffort = OpenResponsesOptions.ReasoningEffort

const Options = Schema.Struct({
  reasoningEffort: Schema.optional(OpenResponsesOptions.ReasoningEffort),
  enableThinking: Schema.optional(Schema.Boolean),
  thinkingBudget: Schema.optional(Schema.Int),
  preserveThinking: Schema.optional(Schema.Boolean),
  clearThinking: Schema.optional(Schema.Boolean),
  thinking: Schema.optional(
    Schema.Struct({
      type: ProviderShared.knownString<"adaptive" | "disabled">(),
    }),
  ),
  toolStream: Schema.optional(Schema.Boolean),
  parallelToolCalls: Schema.optional(Schema.Boolean),
  repetitionPenalty: Schema.optional(Schema.Number),
  responseFormat: Schema.optional(
    Schema.Struct({
      type: ProviderShared.knownString<"text" | "json_object" | "json_schema">(),
      json_schema: Schema.optional(JsonObject),
    }),
  ),
  enableSearch: Schema.optional(Schema.Boolean),
  searchOptions: Schema.optional(
    Schema.Struct({
      forced_search: Schema.optional(Schema.Boolean),
      search_strategy: Schema.optional(ProviderShared.knownString<"turbo" | "max" | "agent" | "agent_max">()),
      enable_search_extension: Schema.optional(Schema.Boolean),
    }),
  ),
})
export type OptionsInput = typeof Options.Type

export const compatibility = {
  maxTokensField: "max_completion_tokens",
  reasoningField: "reasoning_content",
  zaiToolStream: false,
} satisfies LanguageModelCompatibility

export const capabilities = { tools: { strict: false } } satisfies Capabilities

export const protocol = Protocol.make({
  id: "alibaba-chat",
  nativeKeys: [...OpenAIChat.nativeKeys, ...Object.keys(Options.fields)],
  body: {
    from: Effect.fn("AlibabaChat.fromRequest")(function* (req) {
      const opts = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))(req.native ?? {})
      return {
        ...(yield* OpenAIChat.fromRequest(req, { cacheControl: cacheControl() })),
        enable_thinking: opts.enableThinking,
        // Alibaba also rejects an explicit budget that is not below `max_completion_tokens`.
        thinking_budget:
          opts.thinkingBudget === undefined
            ? undefined
            : ProviderShared.fitThinkingBudget(opts.thinkingBudget, req.maxTokens),
        preserve_thinking: opts.preserveThinking,
        clear_thinking: opts.clearThinking,
        thinking: opts.thinking,
        tool_stream: opts.toolStream,
        parallel_tool_calls:
          opts.parallelToolCalls ??
          (req.toolChoice?.disableParallelToolUse === undefined ? undefined : !req.toolChoice.disableParallelToolUse),
        repetition_penalty: opts.repetitionPenalty,
        top_k: req.topK,
        ...(opts.responseFormat === undefined ? {} : { response_format: opts.responseFormat }),
        enable_search: opts.enableSearch,
        search_options: opts.searchOptions,
      }
    }),
  },
  stream: OpenAIChat.protocol.stream,
  structuredOutput: OpenAIChat.protocol.structuredOutput,
})

/** Alibaba's Chat Completions dialect. */
export const api = Api.http({
  name: "chat-completions",
  kind: "language",
  protocol,
  path: OpenAIChat.PATH,
  framing: Framing.sse,
  capabilities: (modelID) =>
    modelID.toLowerCase().startsWith("qwen") ? { ...capabilities, cache: { explicit: QWEN } } : capabilities,
})

export * as AlibabaChat from "./alibaba-chat.js"
