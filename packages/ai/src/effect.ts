import { Decision } from "./decision.js"
import { Embedding } from "./embedding.js"
import { Image } from "./image.js"
import { Speech } from "./speech.js"
import { Text } from "./text.js"
import { Transcription } from "./transcription.js"
import { Video } from "./video.js"

/** The Effect API: the same shape as `ai` from `@opencode/ai`, returning `Effect` and `Stream`. */
export const ai = {
  request: Text.request,
  generate: Text.generate,
  text: Text.text,
  object: Text.object,
  stream: Text.stream,
  loop: Text.loop,
  collect: Text.collect,
  compact: Text.compact,
  canCompact: Text.canCompact,
  image: Image,
  decision: Decision,
  embedding: Embedding,
  video: Video,
  /** Experimental: may change without compatibility guarantees. */
  experimental: {
    speech: Speech,
    transcription: Transcription,
  },
} as const

export { AI } from "./ai.js"
export { Api } from "./effect-api.js"
export { Provider } from "./provider.js"
export type { AIService } from "./ai.js"
export { Generation } from "./generation.js"
export type { AwaitOptions as GenerationAwaitOptions, Poll } from "./generation.js"
export { ToolFailure, tool } from "./tool.js"
export type { ToolExecute } from "./tool.js"
export { ToolRuntime } from "./tool-runtime.js"
export type { ToolSettlement } from "./tool-runtime.js"
export type { HttpHandler, HttpMiddleware } from "./route/executor-service.js"
export * from "./public.js"
