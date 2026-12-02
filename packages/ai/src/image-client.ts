import { Effect, Schema } from "effect"
import { MediaClient } from "./media-client.js"
import type { MediaRoute } from "./route/media.js"
import { AIError, UnsupportedOperationError } from "./schema/index.js"
import type { ImageEvent, ImageJob, ImageModel, ImageRequest, ImageResponse, ImageStatus } from "./image.js"
import { ModelHost } from "./model-host.js"

/** `start`, `status`, `result` and `cancel` fail with `UnsupportedOperation` on inline and stream routes. */
export interface Interface
  extends Pick<MediaClient.Interface<ImageRequest, ImageEvent, ImageResponse>, "generate" | "stream"> {
  readonly start: (request: ImageRequest) => Effect.Effect<ImageJob, AIError>
  readonly status: (model: ImageModel, id: string) => Effect.Effect<ImageStatus, AIError>
  readonly result: (model: ImageModel, id: string) => Effect.Effect<ImageResponse, AIError>
  readonly cancel: (model: ImageModel, id: string) => Effect.Effect<void, AIError>
}

const responseEvents = (response: ImageResponse) => [
  ...response.images.map((image, index) => ({ type: "image" as const, index, image })),
  { type: "finish" as const, usage: response.usage, providerMetadata: response.providerMetadata },
]

// A queued image route whose token isn't a string is a programmer defect, not a provider error.
const decodeID = (token: unknown) => Schema.decodeUnknownEffect(Schema.String)(token).pipe(Effect.orDie)

export const make = (execute: MediaRoute.Execute): Interface => {
  const media = MediaClient.operations<ImageRequest, ImageEvent, ImageResponse>(execute, {
    modality: "image",
    responseEvents,
  })
  const attach = (model: ImageModel, id: string, operation: string) => {
    if (model.route.kind !== "queued") return Effect.fail(MediaClient.notQueued("image", model.route, operation))
    return model.route.attach(model, id, execute)
  }
  return {
    generate: media.generate,
    stream: media.stream,
    start: (request) =>
      media.start(request).pipe(
        // The token, not the snapshot id, is what `status` and `result` decode; `ImageModel.fromRoute` makes it a string.
        Effect.flatMap((generation) => decodeID(generation.token)),
        Effect.map((id) => ({ id })),
      ),
    status: (model, id) =>
      attach(model, id, "status").pipe(
        Effect.flatMap((route) => route.status),
        Effect.map((snapshot) => ({ status: snapshot.status, reason: snapshot.reason, progress: snapshot.progress })),
      ),
    result: (model, id) => attach(model, id, "result").pipe(Effect.flatMap((route) => route.result)),
    cancel: (model, id) =>
      attach(model, id, "cancel").pipe(
        Effect.flatMap(
          (route) =>
            route.cancel ??
            Effect.fail(
              new AIError({
                reason: new UnsupportedOperationError({
                  operation: "image.cancel",
                  provider: model.provider,
                  route: ModelHost.diagnosticID(model),
                  message: `${model.provider}/${ModelHost.diagnosticID(model)} has no way to cancel an image generation`,
                }),
              }),
            ),
        ),
      ),
  }
}

export * as ImageClient from "./image-client.js"
