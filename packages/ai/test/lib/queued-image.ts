import { Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { Api } from "../../src/api.js"
import { custom } from "../../src/auth-source.js"
import { ImageResponse, Media, ModelID, ProviderID, type ImageModel, type ImageRequest } from "../../src/effect.js"
import { Auth } from "../../src/route/auth.js"
import { MediaProtocol } from "../../src/route/media-protocol.js"

// No shipped image protocol is queued, so this test-only one exercises the job calls over the real route machinery.
const route = MediaProtocol.identity({ id: "test-queued-image", name: "Queued Image", provider: "test" })

const STATUS = { pending: "running", done: "completed", failed: "failed" } as const satisfies Record<
  string,
  MediaProtocol.State
>

const decodeJob = route.decodeJson(
  Schema.Struct({
    status: Schema.String,
    progress: Schema.optional(Schema.Number),
    url: Schema.optional(Schema.String),
  }),
)

const jobStatus = (output: Effect.Success<ReturnType<typeof decodeJob>>) =>
  output.status(STATUS, output.value.status, () => output.failed(`${route.name} generation failed`))

const decodeStatus = Effect.fn("QueuedImage.decodeStatus")(function* (response: HttpClientResponse.HttpClientResponse) {
  const output = yield* decodeJob(response)
  const status = yield* jobStatus(output)
  return status.status === "running" ? { ...status, progress: output.value.progress } : status
})

const decodeResult = Effect.fn("QueuedImage.decodeResult")(function* (
  response: HttpClientResponse.HttpClientResponse,
  context: MediaProtocol.PollContext<string>,
) {
  const output = yield* decodeJob(response)
  const status = yield* jobStatus(output)
  if (status.status !== "completed") return yield* output.unfinished(status, context.token)
  if (output.value.url === undefined) return yield* output.invalid(`${route.name} completed without an image URL`)
  return new ImageResponse({ images: [Media.url(output.value.url, { mediaType: "image/png" })] })
})

const jobPath = (id: string) => `/jobs/${encodeURIComponent(id)}`

const protocol = (cancel: boolean) =>
  MediaProtocol.queued<ImageRequest, ImageResponse, string>(route, {
    token: Schema.String,
    start: {
      body: { from: (request) => Effect.succeed(MediaProtocol.json({ prompt: request.prompt })) },
      decode: route.decodeStarted(Schema.Struct({ id: Schema.String }), (value) => ({
        token: value.id,
        status: { status: "running" },
      })),
    },
    status: { path: jobPath, decode: decodeStatus },
    result: { path: jobPath, decode: decodeResult },
    cancel: cancel ? { method: "DELETE", path: jobPath } : undefined,
  })

export const queued = (cancel = true): ImageModel => ({
  kind: "image",
  id: ModelID.make("queued-image"),
  provider: ProviderID.make("test"),
  auth: custom(Auth.bearer("test")),
  api: Api.http({ name: "test-queued-image", kind: "image", protocol: protocol(cancel), path: "/jobs" }).with({
    baseURL: "https://queued.test",
  }),
})
