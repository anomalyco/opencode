export * as SessionAffinity from "./affinity.js"

import { Hash } from "@opencode/util/hash"
import type { SessionSchema } from "./schema.js"

// TODO: Should the `model.request` hook expose affinity so plugins stop deriving it from `ctx.session.get`?
/**
 * The key that groups model requests for provider cache routing. Forks share their source's. Subagents of one parent
 * share a key apart from the parent's: concurrent subagents on the parent's key can cost the parent its cache. Hashed
 * to stay within OpenAI's 64-character limit, where truncation could land on the parent's key.
 */
export const get = (session: Pick<SessionSchema.Info, "id" | "parentID" | "fork">) =>
  session.parentID ? `sub_${Hash.sha256(session.parentID).slice(0, 32)}` : (session.fork?.sessionID ?? session.id)
