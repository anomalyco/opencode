export * as TokenUsage from "./token-usage.js"

import { Schema } from "effect"
import { optional } from "./schema.js"

export interface Info extends Schema.Schema.Type<typeof Info> {}
export const Info = Schema.Struct({
  input: Schema.Finite,
  output: Schema.Finite,
  reasoning: Schema.Finite,
  cache: Schema.Struct({
    read: Schema.Finite,
    write: Schema.Finite,
  }),
  /** Inclusive prompt size of the final attempt when it differs from or is reported separately from summed input/cache tokens. */
  context: Schema.Finite.pipe(optional),
}).annotate({ identifier: "TokenUsage.Info" })

export function total(tokens: Info) {
  return tokens.input + tokens.output + tokens.reasoning + tokens.cache.read + tokens.cache.write
}
