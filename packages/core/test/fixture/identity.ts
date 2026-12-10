import { Identity } from "@opencode/core/identity"
import { Effect, Layer } from "effect"

/** No identities configured, as with the identities flag off: headers pass through unchanged. */
export const noIdentities = Layer.mock(Identity.Service, {
  get: () => Effect.succeed(undefined),
  headers: (headers) => Effect.succeed(headers && { ...headers }),
})
