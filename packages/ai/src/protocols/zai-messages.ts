import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { Protocol } from "../route/protocol.js"
import type { LLMRequest } from "../schema/index.js"
import { AnthropicMessages } from "./anthropic-messages.js"
import { ProviderShared } from "./shared.js"
import { OpenResponsesOptions } from "./utils/open-responses-options.js"

const Options = Schema.Struct({
  effort: Schema.optional(OpenResponsesOptions.ReasoningEffort),
  thinking: Schema.optional(Schema.Struct({ type: ProviderShared.knownString<"enabled" | "adaptive" | "disabled">() })),
})
export type OptionsInput = typeof Options.Type

const fromRequest = Effect.fn("ZAIMessages.fromRequest")(function* (request: LLMRequest) {
  const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))(request.native ?? {})
  // Z.AI accepts enabled thinking without Anthropic's mandatory token budget.
  const body = yield* AnthropicMessages.protocol.body.from({
    ...request,
    native: { ...request.native, thinking: undefined },
  })
  return { ...body, thinking: options.thinking }
})

export const protocol = Protocol.make({
  id: "zai-messages",
  body: { from: fromRequest },
  nativeKeys: [...AnthropicMessages.nativeKeys, ...Object.keys(Options.fields)],
  stream: AnthropicMessages.protocol.stream,
  supportsEffortUpdates: AnthropicMessages.protocol.supportsEffortUpdates,
  toolUpdates: AnthropicMessages.protocol.toolUpdates,
  structuredOutput: AnthropicMessages.protocol.structuredOutput,
})

/** Anthropic Messages with Z.AI's thinking options. */
export const api = Api.http({
  name: "messages",
  kind: "language",
  protocol,
  path: AnthropicMessages.PATH,
  framing: AnthropicMessages.framing,
  headers: () => ({ "anthropic-version": "2023-06-01" }),
  capabilities: { cache: { explicit: true } },
})

export * as ZAIMessages from "./zai-messages.js"
