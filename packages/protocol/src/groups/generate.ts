import { Generate } from "@opencode/schema/generate"
import { Model } from "@opencode/schema/model"
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiGroup, HttpApiSchema, OpenApi } from "effect/http-api"
import {
  VideoNotFoundError,
  InvalidRequestError,
  LocationNotFoundError,
  ModelNotFoundError,
  ProviderNotFoundError,
  ProviderRequestError,
  ServiceUnavailableError,
  UnsupportedModelError,
} from "../errors.js"

const errors = [
  InvalidRequestError,
  ProviderNotFoundError,
  ModelNotFoundError,
  UnsupportedModelError,
  ProviderRequestError,
  ServiceUnavailableError,
  LocationNotFoundError,
]

const textContract = {
  payload: Generate.TextRequest,
  success: Schema.Struct({ data: Generate.TextResult }).annotate({ identifier: "GenerateTextResponse" }),
  error: errors,
}

// Preserves the prior `Schema.optional` encoding (which accepts `model: null`) on deprecated aliases.
const legacyTextContract = {
  ...textContract,
  payload: Schema.Struct({
    ...Generate.TextRequest.fields,
    model: Model.Ref.pipe(Schema.optional),
  }),
}

export const GenerateGroup = HttpApiGroup.make("server.generate")
  .add(
    HttpApiEndpoint.post("generate.text", "/api/generate/text", textContract).annotateMerge(
      OpenApi.annotations({
        identifier: "generate.text",
        summary: "Generate text",
        description:
          "Run one stateless model generation using the server's base configuration and return the result. Uses the base configuration's default model when none is specified.",
      }),
    ),
  )
  // Kept for one minor after graduating to /api/generate/text; omitted from generated clients (aliased instead).
  .add(
    HttpApiEndpoint.post("generate.textExperimental", "/api/experimental/generate/text", legacyTextContract).annotateMerge(
      OpenApi.annotations({
        identifier: "experimental.generate.text",
        summary: "Generate text (deprecated path)",
        description: "Deprecated alias of POST /api/generate/text. Removed in the next minor.",
        deprecated: true,
      }),
    ),
  )
  // Kept so clients built before the move to /generate/text keep working; omitted from generated clients.
  .add(
    HttpApiEndpoint.post("generate.textLegacy", "/api/experimental/generate", legacyTextContract).annotateMerge(
      OpenApi.annotations({
        identifier: "experimental.generate.textLegacy",
        summary: "Generate text (deprecated path)",
        description: "Deprecated alias of POST /api/generate/text. Removed in the next minor.",
        deprecated: true,
      }),
    ),
  )
  .add(
    HttpApiEndpoint.post("generate.image", "/api/experimental/generate/image", {
      payload: Generate.ImageRequest,
      success: Schema.Struct({ data: Generate.ImageResult }).annotate({ identifier: "GenerateImageResponse" }),
      error: errors,
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "experimental.generate.image",
        summary: "Generate images",
        description:
          "Generate or edit images with an image model using the server's base configuration and return them as base64. Stateless: nothing is stored.",
      }),
    ),
  )
  // Its success is the audio's bytes, streamed with the format's media type as the provider makes them.
  .add(
    HttpApiEndpoint.post("generate.speech", "/api/experimental/generate/speech", {
      payload: Generate.SpeechRequest,
      success: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
      error: errors,
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "experimental.generate.speech",
        summary: "Generate speech",
        description:
          "Speak text with a speech model using the server's base configuration and stream the audio back as the provider makes it, with the format's media type, such as audio/mpeg for mp3. Stateless: nothing is stored.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.post("generate.transcription", "/api/experimental/generate/transcription", {
      payload: Generate.TranscriptionRequest,
      success: Schema.Struct({ data: Generate.TranscriptionResult }).annotate({
        identifier: "GenerateTranscriptionResponse",
      }),
      error: errors,
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "experimental.generate.transcription",
        summary: "Transcribe audio",
        description:
          "Transcribe base64 audio, such as audio/wav, audio/mpeg or audio/webm, with a transcription model or an audio-capable chat model using the server's base configuration and return the text. Dedicated transcription models also accept timestamps; chat-based models do not. Optional images are accepted by audio-capable chat models that also support image input. Stateless: nothing is stored. Experimental: may change without compatibility guarantees.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.post("generate.video.create", "/api/experimental/generate/video", {
      payload: Generate.VideoRequest,
      success: Schema.Struct({ data: Generate.VideoRunning }).annotate({ identifier: "GenerateVideoCreateResponse" }),
      error: errors,
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "experimental.generate.video.create",
        summary: "Create a video generation",
        description:
          "Submit a video job to a video model using the server's base configuration and return its ID once the provider accepted it. The server polls the job and stores the finished videos as blobs; read the job with GET /api/experimental/generate/video/:id and the video with GET /api/experimental/blob/:blobID/content. Experimental: may change without compatibility guarantees.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.get("generate.video.get", "/api/experimental/generate/video/:id", {
      params: { id: Generate.VideoID },
      success: Schema.Struct({ data: Generate.VideoJob }).annotate({ identifier: "GenerateVideoGetResponse" }),
      error: [VideoNotFoundError, LocationNotFoundError],
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "experimental.generate.video.get",
        summary: "Read a video generation",
        description:
          "Read a video job: running, completed with its videos' blobs, or error with a reason. Jobs survive a server restart, which resumes polling running ones. A job is not found 24 hours after it finished, or once none of its blobs remain. Experimental: may change without compatibility guarantees.",
      }),
    ),
  )
  .add(
    HttpApiEndpoint.post("generate.decisions", "/api/experimental/generate/decisions", {
      payload: Generate.DecisionRequest,
      success: Schema.Struct({ data: Generate.DecisionResult }).annotate({ identifier: "GenerateDecisionsResponse" }),
      error: errors,
    }).annotateMerge(
      OpenApi.annotations({
        identifier: "experimental.generate.decisions",
        summary: "Generate decisions",
        description:
          "Ask a decision model typed predicate, choice and score questions about the input and return one probability-bearing answer per question, in question order. Stateless: nothing is stored.",
      }),
    ),
  )
  .annotateMerge(
    OpenApi.annotations({
      title: "generate",
      description: "Experimental one-shot generation routes.",
    }),
  )
