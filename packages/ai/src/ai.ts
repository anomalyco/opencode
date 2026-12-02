import { Context, Effect, Layer, Stream } from "effect"
import { DecisionClient } from "./decision-client.js"
import { EmbeddingClient } from "./embedding-client.js"
import { ImageClient } from "./image-client.js"
import { MediaClient } from "./media-client.js"
import { textOperations, type StreamOptions, type TextOperations } from "./route/client.js"
import { RequestExecutor } from "./route/executor.js"
import type { AIError, StreamEvent, LLMRequest, TextResponse } from "./schema/index.js"
import type { SpeechEvent, SpeechRequest, SpeechResponse } from "./speech.js"
import type { TranscriptionEvent, TranscriptionRequest, TranscriptionResponse } from "./transcription.js"
import { VideoClient } from "./video-client.js"

/** Every operation: text (`stream`, `generate`, `compact`) at the top, media grouped by modality. */
export interface Interface extends TextOperations {
  readonly image: ImageClient.Interface
  readonly video: VideoClient.Interface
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
      image: ImageClient.make(executor.execute),
      video: VideoClient.make(executor.execute),
      speech: MediaClient.operations<SpeechRequest, SpeechEvent, SpeechResponse>(executor.execute, {
        modality: "speech",
        responseEvents: (response) => [
          ...(response.timestamps === undefined ? [] : [{ type: "timestamps" as const, items: response.timestamps }]),
          {
            type: "finish" as const,
            audio: response.audio,
            usage: response.usage,
            providerMetadata: response.providerMetadata,
          },
        ],
      }),
      transcription: MediaClient.operations<TranscriptionRequest, TranscriptionEvent, TranscriptionResponse>(
        executor.execute,
        {
          modality: "transcription",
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

/** Stream a prepared `LLMRequest` through the `AI` service. */
export const stream = (request: LLMRequest, options?: StreamOptions): Stream.Stream<StreamEvent, AIError, Service> =>
  Stream.unwrap(Service.useSync((ai) => ai.stream(request, options)))

/** Generate a prepared `LLMRequest` through the `AI` service. */
export const generate = (request: LLMRequest, options?: StreamOptions): Effect.Effect<TextResponse, AIError, Service> =>
  Service.use((ai) => ai.generate(request, options))

export * as AI from "./ai.js"
