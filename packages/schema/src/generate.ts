export * as Generate from "./generate.js"

import { Schema } from "effect"
import { BlobStore } from "./blob-store.js"
import { descending } from "./identifier.js"
import { FinishReason } from "./llm.js"
import { Model } from "./model.js"
import { Money } from "./money.js"
import { Base64 } from "./prompt.js"
import { PositiveInt, optional, statics } from "./schema.js"
import { TokenUsage } from "./token-usage.js"

const description = (text: string) => ({ description: text })

// ---------------------------------------------------------------------------
// Shared
// ---------------------------------------------------------------------------

export interface File extends Schema.Schema.Type<typeof File> {}
export const File = Schema.Struct({
  data: Base64,
  mime: Schema.String,
  name: Schema.String.pipe(optional),
}).annotate({ identifier: "Generate.File" })

export interface ImageFile extends Schema.Schema.Type<typeof ImageFile> {}
export const ImageFile = Schema.Struct({
  ...File.fields,
  mime: Schema.String.check(Schema.isPattern(/^image\//iu)),
}).annotate({ identifier: "Generate.ImageFile" })

export interface Usage extends Schema.Schema.Type<typeof Usage> {}
export const Usage = Schema.Struct({
  input: Schema.Finite.pipe(optional),
  output: Schema.Finite.pipe(optional),
}).annotate({ identifier: "Generate.Usage", description: "Token counts, when the provider reports them" })

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

export interface TextRequest extends Schema.Schema.Type<typeof TextRequest> {}
export const TextRequest = Schema.Struct({
  prompt: Schema.String,
  system: Schema.String.pipe(optional),
  schema: Schema.Record(Schema.String, Schema.Unknown).pipe(optional),
  model: Model.Ref.pipe(optional),
}).annotate({ identifier: "Generate.TextRequest" })

export interface TextResult extends Schema.Schema.Type<typeof TextResult> {}
export const TextResult = Schema.Struct({
  text: Schema.String,
  output: Schema.Unknown.pipe(optional),
  finish: FinishReason.pipe(optional),
  cost: Money.USD.pipe(optional),
  tokens: TokenUsage.Info.pipe(optional),
}).annotate({ identifier: "Generate.TextResult" })

export const Native = Schema.Record(Schema.String, Schema.Unknown).annotate({
  identifier: "Generate.Native",
  description: "Provider-specific data the shared fields do not cover",
})
export type Native = typeof Native.Type

// ---------------------------------------------------------------------------
// Image
// ---------------------------------------------------------------------------

export type ImageAspect = `${number}:${number}`
// The template literal gives clients the type; the pattern also rejects signs and exponents it would allow.
export const ImageAspect: Schema.Codec<ImageAspect> = Schema.TemplateLiteral([Schema.Number, ":", Schema.Number])
  .check(Schema.isPattern(/^\d+(?:\.\d+)?:\d+(?:\.\d+)?$/))
  .annotate({ identifier: "Generate.ImageAspect", description: "Aspect ratio as width:height, for example 16:9" })

/** Open-ended: providers add size tiers beyond these. */
export type ImageResolution = "1K" | "2K" | "4K" | (string & {})
export const ImageResolution: Schema.Codec<ImageResolution> = Schema.Union([
  Schema.Literals(["1K", "2K", "4K"]),
  Schema.String,
]).annotate({
  identifier: "Generate.ImageResolution",
  description: "Size tier such as 1K, 2K or 4K; 1K is about as many pixels as 1024x1024 at the requested aspect",
})

export interface ImageRequest extends Schema.Schema.Type<typeof ImageRequest> {}
export const ImageRequest = Schema.Struct({
  model: Model.Ref,
  prompt: Schema.String,
  images: Schema.Array(File)
    .pipe(optional)
    .annotate(description("Edit sources or style and subject references, in order")),
  n: PositiveInt.pipe(optional).annotate(description("Number of images to generate; defaults to 1")),
  aspect: ImageAspect.pipe(optional),
  resolution: ImageResolution.pipe(optional),
}).annotate({ identifier: "Generate.ImageRequest" })

export interface ImageOutput extends Schema.Schema.Type<typeof ImageOutput> {}
export const ImageOutput = Schema.Struct({
  type: Schema.Literal("image"),
  ...File.fields,
}).annotate({ identifier: "Generate.ImageOutput" })

export interface ImageResult extends Schema.Schema.Type<typeof ImageResult> {}
export const ImageResult = Schema.Struct({
  images: Schema.Array(ImageOutput),
  cost: Money.USD.pipe(optional),
  tokens: Usage.pipe(optional),
  native: Native.pipe(optional),
  /** What the caller should know about the result, such as images the provider withheld from a batch. */
  warnings: Schema.Array(Schema.String).pipe(optional),
}).annotate({ identifier: "Generate.ImageResult" })

// ---------------------------------------------------------------------------
// Video
// ---------------------------------------------------------------------------

// Strict, because the server names files after it.
export const VideoID = Schema.String.check(Schema.isPattern(/^video_[0-9a-f]{12}[0-9A-Za-z]{14}$/u)).pipe(
  Schema.brand("Generate.VideoID"),
  Schema.annotate({ identifier: "Generate.VideoID" }),
  statics((schema) => ({
    create: () => schema.make("video_" + descending()),
  })),
)
export type VideoID = typeof VideoID.Type

export type VideoAspect = `${number}:${number}` | "auto"
export const VideoAspect: Schema.Codec<VideoAspect> = Schema.Union([ImageAspect, Schema.Literal("auto")]).annotate({
  identifier: "Generate.VideoAspect",
  description: "Aspect ratio as width:height, or auto to follow the start image",
})

export type VideoResolution = "480p" | "720p" | "1080p" | "4k" | (string & {})
export const VideoResolution: Schema.Codec<VideoResolution> = Schema.Union([
  Schema.Literals(["480p", "720p", "1080p", "4k"]),
  Schema.String,
]).annotate({ identifier: "Generate.VideoResolution" })

export interface VideoRequest extends Schema.Schema.Type<typeof VideoRequest> {}
export const VideoRequest = Schema.Struct({
  model: Model.Ref,
  prompt: Schema.String,
  start: ImageFile.pipe(optional).annotate(description("Image the video starts on exactly")),
  end: ImageFile.pipe(optional).annotate(description("Image the video ends on exactly")),
  references: Schema.Array(File)
    .pipe(optional)
    .annotate(description("Images, videos or audio that guide the subject or style without pinning a frame")),
  duration: PositiveInt.pipe(optional).annotate(description("Length in seconds")),
  aspect: VideoAspect.pipe(optional),
  resolution: VideoResolution.pipe(optional),
  sound: Schema.Boolean.pipe(optional).annotate(
    description("Whether the video has a generated soundtrack; unset leaves the model's default"),
  ),
}).annotate({ identifier: "Generate.VideoRequest" })

export const VideoErrorReason = Schema.Literals(["failed", "cancelled", "expired", "unknown"]).annotate({
  identifier: "Generate.VideoErrorReason",
  description:
    "failed: the provider failed the job. cancelled: the provider cancelled it. expired: the provider expired it. unknown: the provider gave no result in time",
})
export type VideoErrorReason = typeof VideoErrorReason.Type

export interface VideoRunning extends Schema.Schema.Type<typeof VideoRunning> {}
export const VideoRunning = Schema.Struct({
  id: VideoID,
  status: Schema.Literal("running"),
}).annotate({ identifier: "Generate.VideoRunning" })

export interface VideoCompleted extends Schema.Schema.Type<typeof VideoCompleted> {}
export const VideoCompleted = Schema.Struct({
  id: VideoID,
  status: Schema.Literal("completed"),
  blobs: Schema.Array(BlobStore.Info).annotate(
    description("The finished videos, usually one. Read each with GET /api/experimental/blob/:blobID/content"),
  ),
}).annotate({ identifier: "Generate.VideoCompleted" })

export interface VideoError extends Schema.Schema.Type<typeof VideoError> {}
export const VideoError = Schema.Struct({
  id: VideoID,
  status: Schema.Literal("error"),
  error: Schema.String,
  reason: VideoErrorReason,
}).annotate({ identifier: "Generate.VideoError" })

export type VideoJob = VideoRunning | VideoCompleted | VideoError
export const VideoJob = Schema.Union([VideoRunning, VideoCompleted, VideoError]).annotate({
  identifier: "Generate.VideoJob",
})

// ---------------------------------------------------------------------------
// Transcription
// ---------------------------------------------------------------------------

export interface TranscriptionRequest extends Schema.Schema.Type<typeof TranscriptionRequest> {}
export const TranscriptionRequest = Schema.Struct({
  model: Model.Ref,
  audio: File,
  images: Schema.Array(ImageFile)
    .pipe(optional)
    .annotate(
      description(
        "Images that provide visual context for the transcript, in order. Fails on models without image input",
      ),
    ),
  language: Schema.String.pipe(optional).annotate(
    description("Language spoken in the audio, such as en; unset lets the model detect it"),
  ),
  prompt: Schema.String.pipe(optional).annotate(
    description("Context that guides the transcript, such as names and terms it contains"),
  ),
  timestamps: Schema.Literals(["segment", "word"])
    .pipe(optional)
    .annotate(
      description("Return segment or word times with the text; unset returns text only. Fails on models without them"),
    ),
}).annotate({ identifier: "Generate.TranscriptionRequest" })

export interface TranscriptionTiming extends Schema.Schema.Type<typeof TranscriptionTiming> {}
export const TranscriptionTiming = Schema.Struct({
  text: Schema.String,
  startSeconds: Schema.Finite,
  endSeconds: Schema.Finite,
}).annotate({ identifier: "Generate.TranscriptionTiming" })

export interface TranscriptionResult extends Schema.Schema.Type<typeof TranscriptionResult> {}
export const TranscriptionResult = Schema.Struct({
  text: Schema.String,
  language: Schema.String.pipe(optional).annotate(
    description("Language as the provider detected or echoed it, lowercased but not normalized (en, english)"),
  ),
  duration: Schema.Finite.pipe(optional).annotate(description("Length of the audio in seconds")),
  segments: Schema.Array(TranscriptionTiming)
    .pipe(optional)
    .annotate(description("Timed stretches of the transcript, when the model returns them")),
  words: Schema.Array(TranscriptionTiming)
    .pipe(optional)
    .annotate(description("Timed words of the transcript, when the model returns them")),
  cost: Money.USD.pipe(optional),
  tokens: Usage.pipe(optional),
  native: Native.pipe(optional),
}).annotate({ identifier: "Generate.TranscriptionResult" })
// Speech
// ---------------------------------------------------------------------------

export interface SpeechRequest extends Schema.Schema.Type<typeof SpeechRequest> {}
export const SpeechRequest = Schema.Struct({
  model: Model.Ref,
  text: Schema.String.check(Schema.isNonEmpty()).annotate(
    description("Text to speak; expressive models read inline tags such as [laughs]"),
  ),
  voice: Schema.String.pipe(optional).annotate(
    description("The provider's voice: a name such as alloy or eve, or an ID such as an ElevenLabs voice ID"),
  ),
  format: Schema.String.pipe(optional).annotate(
    description("Audio format such as mp3, wav, pcm or opus; the model's default, usually mp3, when unset"),
  ),
  speed: Schema.Finite.check(Schema.isGreaterThan(0))
    .pipe(optional)
    .annotate(description("Speaking rate, 1 for normal")),
  language: Schema.String.pipe(optional).annotate(description("Language to speak, such as en")),
  instructions: Schema.String.pipe(optional).annotate(
    description("How to speak, for models that take instructions such as a tone"),
  ),
}).annotate({ identifier: "Generate.SpeechRequest" })

// ---------------------------------------------------------------------------
// Decisions
// ---------------------------------------------------------------------------

export interface DecisionTextPart extends Schema.Schema.Type<typeof DecisionTextPart> {}
export const DecisionTextPart = Schema.Struct({ type: Schema.Literal("text"), text: Schema.String }).annotate({
  identifier: "Generate.DecisionTextPart",
})

export interface DecisionJsonPart extends Schema.Schema.Type<typeof DecisionJsonPart> {}
export const DecisionJsonPart = Schema.Struct({ type: Schema.Literal("json"), value: Schema.Json }).annotate({
  identifier: "Generate.DecisionJsonPart",
})

export interface DecisionFilePart extends Schema.Schema.Type<typeof DecisionFilePart> {}
export const DecisionFilePart = Schema.Struct({
  type: Schema.Literal("file"),
  ...File.fields,
}).annotate({ identifier: "Generate.DecisionFilePart" })

export type DecisionPart = DecisionTextPart | DecisionJsonPart | DecisionFilePart
export const DecisionPart = Schema.Union([DecisionTextPart, DecisionJsonPart, DecisionFilePart]).annotate({
  identifier: "Generate.DecisionPart",
})

export const ChoiceValue = Schema.Union([Schema.String, Schema.Boolean]).annotate({
  identifier: "Generate.ChoiceValue",
  description: 'Choice values are typed: true and "true" are different values',
})
export type ChoiceValue = typeof ChoiceValue.Type

const QuestionName = Schema.String.annotate(description("Unique within the request; echoed on the matching answer"))

export interface PredicateQuestion extends Schema.Schema.Type<typeof PredicateQuestion> {}
export const PredicateQuestion = Schema.Struct({
  type: Schema.Literal("predicate"),
  name: QuestionName,
  instructions: Schema.String,
  criteria: Schema.Struct({ true: Schema.String.pipe(optional), false: Schema.String.pipe(optional) })
    .pipe(optional)
    .annotate(description("What counts as true and as false, for statements the instructions alone leave ambiguous")),
}).annotate({ identifier: "Generate.PredicateQuestion", description: "The probability that a statement is true" })

export interface ChoiceQuestion extends Schema.Schema.Type<typeof ChoiceQuestion> {}
export const ChoiceQuestion = Schema.Struct({
  type: Schema.Literal("choice"),
  name: QuestionName,
  instructions: Schema.String,
  choices: Schema.Array(Schema.Struct({ value: ChoiceValue, description: Schema.String.pipe(optional) })).check(
    Schema.isMinLength(1),
  ),
}).annotate({ identifier: "Generate.ChoiceQuestion", description: "Pick one value from a fixed set" })

export interface ScoreQuestion extends Schema.Schema.Type<typeof ScoreQuestion> {}
export const ScoreQuestion = Schema.Struct({
  type: Schema.Literal("score"),
  name: QuestionName,
  instructions: Schema.String,
  levels: Schema.Array(Schema.Struct({ label: Schema.String, description: Schema.String.pipe(optional) })).check(
    Schema.isMinLength(1),
  ),
}).annotate({ identifier: "Generate.ScoreQuestion", description: "Place the input on ordered levels, lowest first" })

export type DecisionQuestion = PredicateQuestion | ChoiceQuestion | ScoreQuestion
export const DecisionQuestion = Schema.Union([PredicateQuestion, ChoiceQuestion, ScoreQuestion]).annotate({
  identifier: "Generate.DecisionQuestion",
})

export interface DecisionRequest extends Schema.Schema.Type<typeof DecisionRequest> {}
export const DecisionRequest = Schema.Struct({
  model: Model.Ref,
  input: Schema.Array(DecisionPart).annotate(description("The evidence every question is asked about, in order")),
  questions: Schema.Array(DecisionQuestion)
    .check(Schema.isMinLength(1))
    .annotate(description("Question names must be unique; duplicates fail with InvalidRequestError")),
}).annotate({ identifier: "Generate.DecisionRequest" })

const Probability = Schema.Finite.check(Schema.isBetween({ minimum: 0, maximum: 1 }))

export interface PredicateAnswer extends Schema.Schema.Type<typeof PredicateAnswer> {}
export const PredicateAnswer = Schema.Struct({
  type: Schema.Literal("predicate"),
  name: Schema.String,
  probability: Probability,
}).annotate({ identifier: "Generate.PredicateAnswer" })

export interface ChoiceAnswer extends Schema.Schema.Type<typeof ChoiceAnswer> {}
export const ChoiceAnswer = Schema.Struct({
  type: Schema.Literal("choice"),
  name: Schema.String,
  choice: ChoiceValue,
  probabilities: Schema.Array(Schema.Struct({ value: ChoiceValue, probability: Probability })),
  confidence: Probability,
}).annotate({ identifier: "Generate.ChoiceAnswer" })

export interface ScoreAnswer extends Schema.Schema.Type<typeof ScoreAnswer> {}
export const ScoreAnswer = Schema.Struct({
  type: Schema.Literal("score"),
  name: Schema.String,
  score: Schema.Finite.annotate(description("Probability-weighted level index, so it can fall between levels")),
  probabilities: Schema.Array(Schema.Struct({ value: Schema.Int, label: Schema.String, probability: Probability })),
  confidence: Probability,
}).annotate({ identifier: "Generate.ScoreAnswer" })

export interface ErrorAnswer extends Schema.Schema.Type<typeof ErrorAnswer> {}
export const ErrorAnswer = Schema.Struct({
  type: Schema.Literal("error"),
  name: Schema.String,
  reason: Schema.String.annotate(description("Why the question has no answer, for example refusal")),
  message: Schema.String.pipe(optional),
}).annotate({
  identifier: "Generate.ErrorAnswer",
  description: "This one question has no answer; the other answers still came back",
})

export type DecisionAnswer = PredicateAnswer | ChoiceAnswer | ScoreAnswer | ErrorAnswer
export const DecisionAnswer = Schema.Union([PredicateAnswer, ChoiceAnswer, ScoreAnswer, ErrorAnswer]).annotate({
  identifier: "Generate.DecisionAnswer",
})

export interface DecisionResult extends Schema.Schema.Type<typeof DecisionResult> {}
export const DecisionResult = Schema.Struct({
  answers: Schema.Array(DecisionAnswer).annotate(description("One answer per question, in question order")),
  cost: Money.USD.pipe(optional),
  tokens: Usage.pipe(optional),
  native: Native.pipe(optional),
}).annotate({ identifier: "Generate.DecisionResult" })
