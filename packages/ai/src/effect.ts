import { withStatics } from "@opencode/schema/schema"
import { Decision } from "./decision.js"
import { Embedding } from "./embedding.js"
import { Image } from "./image.js"
import { MediaIO } from "./media-io.js"
import { StreamEvent } from "./schema/index.js"
import { Speech } from "./speech.js"
import { Text } from "./text.js"
import { Transcription } from "./transcription.js"
import { Video } from "./video.js"

/** The Effect API: the same shape as `ai` from `@opencode/ai`, returning `Effect` and `Stream`. */
export const ai = {
  media: {
    bytes: MediaIO.bytes,
    base64: MediaIO.base64,
    dataUrl: MediaIO.dataUrl,
    chunks: MediaIO.chunks,
    materialize: MediaIO.materialize,
    file: MediaIO.file,
    write: MediaIO.write,
  },
  request: Text.request,
  generate: Text.generate,
  text: Text.text,
  stream: Text.stream,
  loop: Text.loop,
  compact: Text.compact,
  canCompact: Text.canCompact,
  decide: Decision.generate,
  embed: Embedding.generate,
  image: Image,
  video: Video,
  speech: Speech,
  transcription: Transcription,
} as const

// Cloned here instead of mutating `schema/events.ts` to avoid a cycle with `loop.ts` and keep the Promise `StreamEvent` untouched at runtime.
const EffectStreamEvent = withStatics(
  Object.create(
    Object.getPrototypeOf(StreamEvent),
    Object.getOwnPropertyDescriptors(StreamEvent),
  ) as typeof StreamEvent,
  { collect: Text.collect },
)
type EffectStreamEvent = StreamEvent
export { EffectStreamEvent as StreamEvent }

export { AI } from "./ai.js"
export { WebSocket } from "./websocket.js"
export { Media } from "./media.js"
export { Api } from "./effect-api.js"
export { Provider } from "./provider.js"
// Use `AI.Service`. Declaration emit can't name it through the `AI` namespace, so other packages' inferred types need this.
export type { AIService } from "./ai-service.js"
export type { AwaitOptions, PollOptions } from "./generation.js"
export { ToolFailure, tool } from "./tool.js"
export type { ExecutableTool, Tool, ToolExecute, ToolOptions } from "./tool.js"
export { ToolRuntime } from "./tool-runtime.js"
export type { HttpHandler, HttpMiddleware } from "./route/executor-service.js"
export type { StreamOptions } from "./route/client.js"
export type { Continuation, ContinuationAttempt } from "./route/transport/continuation.js"
// `DeprecatedNative` stays exported here so downstream declaration emit can name `Message` schema `Encoded` types.
export type { DeprecatedNative, GenerationOptionsFields } from "./schema/index.js"
export * from "./public.js"
