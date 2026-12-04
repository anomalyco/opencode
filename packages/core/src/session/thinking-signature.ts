export * as ThinkingSignature from "./thinking-signature.js"

import { LanguageModel } from "@opencode/ai/effect"
import { Api } from "@opencode/ai/internal"
import { Clock, Effect, Option, Schema } from "effect"
import { KV } from "../kv.js"
import type { SessionRunnerModel } from "./runner/model.js"

// A gateway may be fixed, so a route that rejected empty signatures gets another chance after this long.
const TTL_MS = 30 * 24 * 60 * 60 * 1000

const decodeEntry = Schema.decodeUnknownOption(Schema.Struct({ updated: Schema.Number }))

const key = (resolved: SessionRunnerModel.Resolved) => {
  const baseURL = Api.record(resolved.model.api).baseURL
  return `thinking-signature/${resolved.ref.providerID}/${resolved.ref.id}/${typeof baseURL === "string" ? baseURL : ""}`
}

/** Requires thinking signatures on a route that rejected an empty one, unless the model's config already decides. */
export const apply = Effect.fn("ThinkingSignature.apply")(function* (
  kv: KV.Interface,
  resolved: SessionRunnerModel.Resolved,
) {
  if (resolved.model.compatibility?.requireSignature !== undefined) return resolved
  const entry = decodeEntry(yield* kv.get(key(resolved)))
  if (Option.isNone(entry) || (yield* Clock.currentTimeMillis) - entry.value.updated > TTL_MS) return resolved
  return {
    ...resolved,
    model: LanguageModel.update(resolved.model, {
      compatibility: { ...resolved.model.compatibility, requireSignature: true },
    }),
  }
})

/** Records that this route rejected a thinking block sent back with an empty signature. */
export const reject = (kv: KV.Interface, resolved: SessionRunnerModel.Resolved) =>
  Clock.currentTimeMillis.pipe(Effect.flatMap((updated) => kv.set(key(resolved), { updated })))
