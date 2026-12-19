import { Effect, Layer } from "effect"
import { AIService } from "./ai-service.js"
import { DecisionClient } from "./decision-client.js"
import { EmbeddingClient } from "./embedding-client.js"
import { collectImageResponse, type ImageEvent, type ImageRequest, type ImageResponse } from "./image.js"
import { MediaClient } from "./media-client.js"
import { ProviderShared } from "./protocols/shared.js"
import { textOperations } from "./route/client.js"
import { RequestExecutor, type HttpMiddleware } from "./route/executor.js"
import { collectSpeechResponse, type SpeechEvent, type SpeechRequest, type SpeechResponse } from "./speech.js"
import {
  collectTranscriptionResponse,
  type TranscriptionEvent,
  type TranscriptionRequest,
  type TranscriptionResponse,
} from "./transcription.js"
import type { VideoEvent, VideoRequest, VideoResponse } from "./video.js"

export type { Interface } from "./ai-service.js"
export const Service = AIService
export type Service = AIService

/** `AI` over the `HttpClient` in context. `url` asset downloads and Realtime use that client too. */
export const layer: Layer.Layer<Service, never, RequestExecutor.Http> = Layer.effect(
  Service,
  Effect.gen(function* () {
    const executor = yield* RequestExecutor.current
    const http = yield* RequestExecutor.httpContext
    return Service.of({
      ...textOperations(executor),
      image: MediaClient.operations<ImageRequest, ImageEvent, ImageResponse>(executor.execute, {
        modality: "image",
        collect: collectImageResponse,
        responseEvents: (response) => [
          ...response.images.map((image, index) => ({ type: "image" as const, index, image })),
          { type: "finish" as const, usage: response.usage, native: response.native, warnings: response.warnings },
        ],
      }),
      video: MediaClient.operations<VideoRequest, VideoEvent, VideoResponse>(executor.execute, {
        modality: "video",
        // Video APIs are queued, so a streamed one can't be collected.
        collect: () =>
          Effect.fail(
            ProviderShared.unsupportedOperation({ operation: "video.generate", message: "Video APIs do not stream" }),
          ),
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
      decision: DecisionClient.make(executor.execute, http),
      embedding: EmbeddingClient.make(executor.execute),
    })
  }),
)

/** `AI` over `http`, which stays in the output so `ai.bytes`, `ai.write` and Realtime resolve. */
export const layerWith = <E, R>(http: Layer.Layer<RequestExecutor.Http, E, R>) => layer.pipe(Layer.provideMerge(http))

/** `AI` over `fetch`: the one layer most programs need. */
export const layerFetch = layerWith(RequestExecutor.fetchHttp)

export type Services = Layer.Success<typeof layerFetch>

/**
 * Runs `fn` on every request `base` sends: provider requests and `url` asset downloads. It sees the raw response
 * before status classification, outside scoped ({@link withMiddleware}) and per-call middleware, and inside
 * middleware already on `base`.
 */
export function layerMiddleware(fn: HttpMiddleware, base?: undefined): Layer.Layer<Services>
export function layerMiddleware<L extends Layer.Layer<Services, unknown, unknown>>(fn: HttpMiddleware, base: L): L
export function layerMiddleware(
  fn: HttpMiddleware,
  base: Layer.Layer<Services, unknown, unknown> = layerFetch,
): Layer.Layer<Services, unknown, unknown> {
  return Layer.effect(
    RequestExecutor.ClientMiddleware,
    Effect.gen(function* () {
      return RequestExecutor.composeMiddleware(yield* RequestExecutor.ClientMiddleware, fn)
    }),
  ).pipe(Layer.provideMerge(base))
}

/** Runs `fn` on every provider request `self` makes, an Effect or a Stream. */
export const withMiddleware = RequestExecutor.withMiddleware

/**
 * The client certificate (`http.tls`) of the request being sent. An `HttpClient` that presents client certificates
 * reads it; the default fetch client ignores it.
 */
export const CurrentTls = RequestExecutor.CurrentTls

/**
 * The proxy URL (`http.proxy`) of the request being sent. An `HttpClient` that routes through a provider's proxy
 * reads it; the default fetch client ignores it.
 */
export const CurrentProxy = RequestExecutor.CurrentProxy

export * as AI from "./ai.js"
