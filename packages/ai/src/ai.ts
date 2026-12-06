import { Context, Effect, Layer } from "effect"
import { DecisionClient } from "./decision-client.js"
import { EmbeddingClient } from "./embedding-client.js"
import { collectImageResponse, type ImageEvent, type ImageRequest, type ImageResponse } from "./image.js"
import { MediaClient } from "./media-client.js"
import { textOperations, type TextOperations } from "./route/client.js"
import { RequestExecutor } from "./route/executor.js"
import { collectSpeechResponse, type SpeechEvent, type SpeechRequest, type SpeechResponse } from "./speech.js"
import {
  collectTranscriptionResponse,
  type TranscriptionEvent,
  type TranscriptionRequest,
  type TranscriptionResponse,
} from "./transcription.js"
import type { VideoEvent, VideoRequest, VideoResponse } from "./video.js"

/** Every operation: text (`stream`, `generate`, `compact`) at the top, media grouped by modality. */
export interface Interface extends TextOperations {
  readonly image: MediaClient.Interface<ImageRequest, ImageEvent, ImageResponse>
  readonly video: MediaClient.Interface<VideoRequest, VideoEvent, VideoResponse>
  readonly speech: MediaClient.Interface<SpeechRequest, SpeechEvent, SpeechResponse>
  readonly transcription: MediaClient.Interface<TranscriptionRequest, TranscriptionEvent, TranscriptionResponse>
  readonly decision: DecisionClient.Interface
  readonly embedding: EmbeddingClient.Interface
}

export class AIService extends Context.Service<AIService, Interface>()("@opencode/AI") {}
export const Service = AIService
export type Service = AIService

export const layer: Layer.Layer<Service, never, RequestExecutor.Service> = Layer.effect(
  Service,
  Effect.gen(function* () {
    const executor = yield* RequestExecutor.Service
    return Service.of({
      ...textOperations(executor),
      image: MediaClient.operations<ImageRequest, ImageEvent, ImageResponse>(executor.execute, {
        modality: "image",
        collect: collectImageResponse,
        responseEvents: (response) => [
          ...response.images.map((image, index) => ({ type: "image" as const, index, image })),
          { type: "finish" as const, usage: response.usage, native: response.native },
        ],
      }),
      video: MediaClient.operations<VideoRequest, VideoEvent, VideoResponse>(executor.execute, {
        modality: "video",
        // Every video API is queued, so no stream is ever collected.
        collect: () => Effect.die(new Error("Video APIs do not stream")),
        responseEvents: (response) => [
          ...response.videos.map((video, index) => ({ type: "video" as const, index, video })),
          { type: "finish" as const, usage: response.usage, native: response.native },
        ],
      }),
      speech: MediaClient.operations<SpeechRequest, SpeechEvent, SpeechResponse>(executor.execute, {
        modality: "speech",
        collect: collectSpeechResponse,
        responseEvents: (response) => [
          ...(response.timestamps === undefined ? [] : [{ type: "timestamps" as const, items: response.timestamps }]),
          {
            type: "finish" as const,
            audio: response.audio,
            usage: response.usage,
            native: response.native,
          },
        ],
      }),
      transcription: MediaClient.operations<TranscriptionRequest, TranscriptionEvent, TranscriptionResponse>(
        executor.execute,
        {
          modality: "transcription",
          collect: collectTranscriptionResponse,
          responseEvents: (response) => [{ type: "finish" as const, ...response }],
        },
      ),
      decision: DecisionClient.make(executor.execute),
      embedding: EmbeddingClient.make(executor.execute),
    })
  }),
)

/** `AI` over `executor`, which stays in the output so `asset.bytes()` and `Media.write` resolve. */
export const layerWith = <E, R>(executor: Layer.Layer<RequestExecutor.Service, E, R>) =>
  layer.pipe(Layer.provideMerge(executor))

/** `layerWith(RequestExecutor.fetchLayer)`: the one layer most programs need. */
export const fetchLayer = layerWith(RequestExecutor.fetchLayer)

export type Services = Layer.Success<typeof fetchLayer>

export { UnknownOptions } from "./schema/options.js"

export * as AI from "./ai.js"
