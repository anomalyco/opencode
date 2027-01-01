import { Effect, Schema } from "effect"
import { Protocol } from "../route/protocol.js"
import type { TextRequest } from "../schema/index.js"
import { AnthropicMessages } from "./anthropic-messages.js"
import { ProviderShared } from "./shared.js"
import { OpenResponsesOptions } from "./utils/open-responses-options.js"

const Options = Schema.Struct({
  effort: Schema.optional(OpenResponsesOptions.ReasoningEffort),
  thinking: Schema.optional(Schema.Struct({ type: ProviderShared.knownString<"enabled" | "adaptive" | "disabled">() })),
})
export type OptionsInput = typeof Options.Type

export const protocol = Protocol.extend(AnthropicMessages.protocol, {
  id: "zai-messages",
  nativeKeys: Object.keys(Options.fields),
  from: Effect.fn("ZAIMessages.fromRequest")(function* (request: TextRequest, base) {
    const options = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(Options))(request.native ?? {})
    // Z.AI accepts enabled thinking without Anthropic's mandatory token budget.
    const body = yield* base({ ...request, native: { ...request.native, thinking: undefined } })
    return { ...body, thinking: options.thinking }
  }),
})

/** Anthropic Messages with Z.AI's thinking options. */
export const api = AnthropicMessages.compatibleApi({ protocol })

export * as ZAIMessages from "./zai-messages.js"
