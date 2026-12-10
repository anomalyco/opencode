import { Effect, Schema } from "effect"
import type { HttpClientResponse } from "effect/http"
import { ImageModel, ImageResponse, type ImageRequest } from "../image.js"
import { Media } from "../media.js"
import { MediaProtocol } from "../route/media-protocol.js"
import { MediaRoute } from "../route/media.js"
import { mergeJsonRecords } from "../schema/index.js"
import { encodeJson } from "../utils/json.js"
import { ProviderShared, optionalNull } from "./shared.js"

const route = MediaProtocol.identity({ id: "modelscope-images", name: "ModelScope Images", provider: "modelscope" })
export const DEFAULT_BASE_URL = "https://api-inference.modelscope.cn/v1"
export const PATH = "/images/generations"
export const STATUS_PATH = "/tasks"

/** ModelScope requires these on every call: async submit mode and image-generation task routing. */
export const REQUIRED_HEADERS: Record<string, string> = {
  "X-ModelScope-Async-Mode": "true",
  "X-ModelScope-Task-Type": "image_generation",
}

// ---------------------------------------------------------------------------
// 1. Public model input
// ---------------------------------------------------------------------------

/** Provider-native options pass through to the submit body unchanged (`size`, `seed`, `negative_prompt`, ...). */
export type ModelScopeImageOptions = Record<string, unknown>

export type Request = ImageRequest<ImageModel<ModelScopeImageOptions>>

// ---------------------------------------------------------------------------
// 2. Token and response schemas
// ---------------------------------------------------------------------------

/** The provider's job ID; it is all a later status or result call needs. */
export const Token = Schema.String
export type Token = Schema.Schema.Type<typeof Token>

// A submit failure answers HTTP 200 with `errors` (and sometimes `message`) instead of a `task_id`.
const StartResponse = Schema.Struct({
  task_id: optionalNull(Schema.String),
  errors: optionalNull(Schema.Unknown),
  message: optionalNull(Schema.String),
  request_id: optionalNull(Schema.String),
})

const TaskResponse = Schema.Struct({
  task_status: optionalNull(Schema.String),
  output_images: optionalNull(Schema.Array(Schema.String)),
  errors: optionalNull(Schema.Unknown),
  message: optionalNull(Schema.String),
})

const STATUS = {
  PENDING: "running",
  RUNNING: "running",
  PROCESSING: "running",
  SUCCEED: "completed",
  FAILED: "failed",
  CANCELED: "cancelled",
  CANCELLED: "cancelled",
} as const satisfies Record<string, MediaProtocol.State>

// ---------------------------------------------------------------------------
// 3. Reference images
// ---------------------------------------------------------------------------

// The edit API takes 1-16 references; the tool caps at 8, so 4 keeps the submit body sane.
const MAX_REFERENCE_IMAGES = 4
const MAX_REFERENCE_BASE64_CHARS = 8 * 1024 * 1024

const describe = (value: unknown): string => {
  // Absent values, falsy placeholders and empty containers mean "no error"; only real content surfaces.
  if (value == null || value === false || value === 0 || value === "") return ""
  if (typeof value === "string") return value
  if (Array.isArray(value)) return value.length === 0 ? "" : encodeJson(value)
  if (typeof value === "object") return Object.keys(value).length === 0 ? "" : encodeJson(value)
  return String(value)
}

// ---------------------------------------------------------------------------
// 4. Request body construction
// ---------------------------------------------------------------------------

const fromRequest = Effect.fn("ModelScopeImages.fromRequest")(function* (request: Request) {
  const images = request.images ?? []
  if (images.length > MAX_REFERENCE_IMAGES)
    return yield* ProviderShared.invalidRequest(
      `${route.name} takes at most ${MAX_REFERENCE_IMAGES} reference images`,
    )
  const references = yield* Effect.forEach(images, (asset) =>
    ProviderShared.mediaReference(asset, undefined, `${route.name} input`),
  )
  const bytes = references.reduce(
    (total, reference) => (reference.type === "dataUrl" ? total + reference.value.length : total),
    0,
  )
  if (bytes > MAX_REFERENCE_BASE64_CHARS)
    return yield* ProviderShared.invalidRequest(
      `${route.name} reference images exceed ${MAX_REFERENCE_BASE64_CHARS} base64 characters`,
    )
  // The edit API spells references `image_url`: one image as a string, several as an array (verify with the
  // pre-implementation probes before relying on the array form).
  const imageUrl =
    references.length === 0 ? undefined : references.length === 1 ? references[0].value : references.map((reference) => reference.value)
  // `n` stays unset: ModelScope has no such parameter and ignores it, and core always sends 1.
  return MediaProtocol.json(
    mergeJsonRecords(
      { model: request.model.id, prompt: request.prompt, image_url: imageUrl },
      request.providerOptions,
      request.http?.body,
    ) ?? {},
  )
})

// ---------------------------------------------------------------------------
// 5. Response decoding
// ---------------------------------------------------------------------------

const decodeStart = Effect.fn("ModelScopeImages.decodeStart")(function* (
  response: HttpClientResponse.HttpClientResponse,
) {
  const output = yield* route.decodeJson(StartResponse)(response)
  const failure = describe(output.value.errors) || output.value.message || ""
  if (failure !== "")
    return yield* output.ended("failed", `${route.name} submit failed: ${failure}`)
  const taskID = output.value.task_id ?? ""
  if (taskID === "") return yield* output.invalid(`${route.name} returned no task_id`)
  return { token: taskID, snapshot: { id: taskID, status: "running" as const } }
})

const decodeTask = route.decodeJson(TaskResponse)

const decodeStatus = Effect.fn("ModelScopeImages.decodeStatus")(function* (
  response: HttpClientResponse.HttpClientResponse,
  context: MediaProtocol.PollContext<Token>,
) {
  const output = yield* decodeTask(response)
  // ModelScope deletes the task record within a second of SUCCEED, so reads around completion are inconsistent:
  // a read can carry the finished images with no task_status (or with a spurious FAILED from the deletion).
  // Images (with a non-RUNNING label, or no label at all) mean the work is done — declare it completed so the
  // route reuses this exact response as the result instead of re-GETting after the deletion.
  const hasImages = (output.value.output_images?.length ?? 0) > 0
  const status = output.value.task_status ?? ""
  if (hasImages && status !== "RUNNING") return { id: context.token, status: "completed" as const }
  // A deletion survivor: the record is gone (500 + "task not found"), no images came with it. Fail fast instead
  // of spinning until the poll timeout.
  const failure = describe(output.value.errors) || output.value.message || ""
  if (failure !== "" && status === "" && !hasImages)
    return yield* output.ended("failed", `${route.name} task failed: ${failure}`)
  return { id: context.token, ...MediaProtocol.status(STATUS, status) }
})

const decodeResult = Effect.fn("ModelScopeImages.decodeResult")(function* (
  response: HttpClientResponse.HttpClientResponse,
  context: MediaProtocol.PollContext<Token>,
) {
  const output = yield* decodeTask(response)
  const status = MediaProtocol.state(STATUS, output.value.task_status ?? "")
  // Output wins over status: a read can carry the finished images alongside no task_status, or even alongside a
  // spurious FAILED from the record deletion that follows SUCCEED.
  const images = (output.value.output_images ?? []).map((url) => Media.url(url))
  if (images.length > 0)
    return new ImageResponse({
      images,
      providerMetadata: { modelscope: { taskId: context.token } },
    })
  if (status === "running") return yield* output.pending(context.token)
  if (status === "failed") {
    const detail = describe(output.value.errors) || output.value.message || "unknown error"
    return yield* output.ended("failed", `${route.name} task failed: ${detail}`)
  }
  if (status !== "completed")
    return yield* output.ended("cancelled", `${route.name} task ${context.token} was cancelled`)
  return yield* output.invalid(`${route.name} completed without images`)
})

// ---------------------------------------------------------------------------
// 6. Protocol and route
// ---------------------------------------------------------------------------

export const protocol = MediaProtocol.queued<Request, ImageResponse, Token>(route, {
  token: Token,
  // ModelScope deletes the task record within a second of SUCCEED: the route must not re-GET for the result.
  reuseTerminalStatusForResult: true,
  start: { body: { from: fromRequest }, decode: decodeStart },
  status: { path: (token) => `${STATUS_PATH}/${encodeURIComponent(token)}`, decode: decodeStatus },
  result: { path: (token) => `${STATUS_PATH}/${encodeURIComponent(token)}`, decode: decodeResult },
})

export const model = (input: MediaRoute.ModelInput) =>
  ImageModel.fromRoute<ModelScopeImageOptions>(
    { protocol, baseURL: DEFAULT_BASE_URL, path: PATH, headers: { ...REQUIRED_HEADERS } },
    input,
  )

export const ModelScopeImages = {
  protocol,
  model,
} as const
