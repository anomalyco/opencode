import { Schema } from "effect"

export const FinishReason = Schema.Literals(["stop", "length", "tool-calls", "content-filter", "error", "unknown"])
export type FinishReason = Schema.Schema.Type<typeof FinishReason>

/** Why a model call stopped: the normalized `reason`, a human-readable `detail`, and the provider's `raw` finish reason. */
export const FinishDetails = Schema.Struct({
  reason: FinishReason,
  /** The provider's human-readable explanation, such as why a content filter stopped the response. */
  detail: Schema.optional(Schema.String),
  raw: Schema.optional(Schema.String),
}).annotate({ identifier: "AI.FinishDetails" })
export type FinishDetails = Schema.Schema.Type<typeof FinishDetails>

/**
 * What arrived before a call failed, on `AIError.partial`: the answer's `text` so far. How the model stopped, when it
 * did, is the `incomplete` error's `finish`.
 */
export const PartialResponse = Schema.Struct({ text: Schema.String }).annotate({ identifier: "AI.PartialResponse" })
export type PartialResponse = Schema.Schema.Type<typeof PartialResponse>
