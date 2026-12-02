import { Effect, Schema } from "effect"
import type { MediaRoute } from "./route/media.js"
import { AIError, UnsupportedOperationError } from "./schema/index.js"
import type { VideoJob, VideoModel, VideoRequest, VideoResponse, VideoStatus } from "./video.js"
import { ModelHost } from "./model-host.js"

export interface Interface {
  readonly start: (request: VideoRequest) => Effect.Effect<VideoJob, AIError>
  readonly status: (model: VideoModel, id: string) => Effect.Effect<VideoStatus, AIError>
  readonly result: (model: VideoModel, id: string) => Effect.Effect<VideoResponse, AIError>
  readonly cancel: (model: VideoModel, id: string) => Effect.Effect<void, AIError>
}

// A video route whose token isn't a string is a programmer defect, not a provider error.
const decodeID = (token: unknown) => Schema.decodeUnknownEffect(Schema.String)(token).pipe(Effect.orDie)

export const make = (execute: MediaRoute.Execute): Interface => {
  const attach = (model: VideoModel, id: string) => model.route.attach(model, id, execute)
  return {
    start: (request) =>
      request.model.route.start(request, execute).pipe(
        // The token, not the snapshot id, is what `status` and `result` decode; `VideoModel.fromRoute` makes it a string.
        Effect.flatMap((generation) => decodeID(generation.token)),
        Effect.map((id) => ({ id })),
      ),
    status: (model, id) =>
      attach(model, id).pipe(
        Effect.flatMap((route) => route.status),
        Effect.map((snapshot) => ({ status: snapshot.status, reason: snapshot.reason, progress: snapshot.progress })),
      ),
    result: (model, id) => attach(model, id).pipe(Effect.flatMap((route) => route.result)),
    cancel: (model, id) =>
      attach(model, id).pipe(
        Effect.flatMap(
          (route) =>
            route.cancel ??
            Effect.fail(
              new AIError({
                reason: new UnsupportedOperationError({
                  operation: "video.cancel",
                  provider: model.provider,
                  route: ModelHost.diagnosticID(model),
                  message: `${model.provider}/${ModelHost.diagnosticID(model)} has no way to cancel a video generation`,
                }),
              }),
            ),
        ),
      ),
  }
}

export * as VideoClient from "./video-client.js"
