import type { Effect } from "effect"
import type { ChannelCheckpoint } from "./websocket-channel.js"

/**
 * Server-side conversation state a route can continue over HTTP, such as Anthropic message threads, so a request
 * sends only what is new since the previous response. The caller owns one per conversation and keeps it in memory;
 * a route that cannot continue ignores it.
 */
export interface Continuation {
  /** Starts one request. Takes the committed checkpoint, so each one is continued at most once. */
  readonly start: Effect.Effect<ContinuationAttempt>
}

export interface ContinuationAttempt {
  /** The checkpoint the previous accepted response left, if any. */
  readonly checkpoint?: ChannelCheckpoint
  /** The route proved earlier that this conversation cannot be continued. */
  readonly disabled: boolean
  /** Records the checkpoint this response leaves. It replaces the committed one only on `complete`. */
  readonly stage: (checkpoint: ChannelCheckpoint) => Effect.Effect<void>
  /** Stops continuing this conversation. */
  readonly disable: Effect.Effect<void>
  /** Commits the staged checkpoint once the response was read to its end. A newer attempt makes this a no-op. */
  readonly complete: Effect.Effect<void>
}
