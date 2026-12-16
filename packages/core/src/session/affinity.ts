export * as SessionAffinity from "./affinity.js"

import { Hash } from "@opencode/util/hash"
import type { SessionSchema } from "./schema.js"

// TODO: Should the `model.request` hook expose affinity so plugins stop deriving it from `ctx.session.get`?
/** The Session ID that groups model requests for provider cache routing: children share the parent's, forks the fork source's. */
export const get = (session: Pick<SessionSchema.Info, "id" | "parentID" | "fork">) =>
  session.parentID ?? session.fork?.sessionID ?? session.id

/**
 * The provider prompt cache key. Subagents of one parent and agent share a key apart from the parent's: their requests
 * start alike, and concurrent subagents on the parent's key can cost the parent its cache. Hashed to stay within
 * OpenAI's 64-character limit, where truncation would cut the suffix and land on the parent's key.
 */
export const cacheKey = (session: Pick<SessionSchema.Info, "id" | "parentID" | "fork">, agent: string) =>
  session.parentID ? `sub_${Hash.sha256(`${session.parentID}:${agent}`).slice(0, 32)}` : get(session)
