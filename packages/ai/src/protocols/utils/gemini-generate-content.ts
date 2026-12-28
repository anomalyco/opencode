import { Effect, Option, Schema, type Stream } from "effect"
import type { Tool } from "@opencode/schema/tool"
import { Media } from "../../media.js"
import { Framing } from "../../route/framing.js"
import type { MediaProtocol } from "../../route/media-protocol.js"
import { AIError, ProviderID, Usage, type NativeMetadata } from "../../schema/index.js"
import { knownString, lenient, optionalNull, ProviderShared } from "../shared.js"
import { MediaInput } from "./media-input.js"
import { reportedCode } from "../../utils/provider-codes.js"

const PROVIDER = ProviderID.make("google")

export const SafetySetting = Schema.Struct({
  category: knownString<
    | "HARM_CATEGORY_UNSPECIFIED"
    | "HARM_CATEGORY_HATE_SPEECH"
    | "HARM_CATEGORY_DANGEROUS_CONTENT"
    | "HARM_CATEGORY_HARASSMENT"
    | "HARM_CATEGORY_SEXUALLY_EXPLICIT"
    | "HARM_CATEGORY_CIVIC_INTEGRITY"
  >(),
  threshold: knownString<
    | "HARM_BLOCK_THRESHOLD_UNSPECIFIED"
    | "BLOCK_LOW_AND_ABOVE"
    | "BLOCK_MEDIUM_AND_ABOVE"
    | "BLOCK_ONLY_HIGH"
    | "BLOCK_NONE"
    | "OFF"
  >(),
})

export const NativeTool = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("google_search"),
    search_types: Schema.optional(Schema.Array(Schema.String)),
  }),
  Schema.Struct({ type: Schema.Literal("url_context") }),
  Schema.Struct({ type: Schema.Literal("code_execution") }),
])
export type NativeTool = typeof NativeTool.Type
const decodeNativeTool = Schema.decodeUnknownOption(NativeTool)

export const nativeTool = (label: string, name: string, native: Readonly<Record<string, unknown>>) => {
  const decoded = decodeNativeTool(native.google)
  if (Option.isSome(decoded)) return Effect.succeed(decoded.value)
  return Effect.fail(ProviderShared.invalidRequest(`${label} does not support hosted tool "${name}"`))
}

/** Gemini's per-modality token counts (`promptTokensDetails`, `candidatesTokensDetails`); malformed ones decode as absent. */
export const ModalityTokenCounts = lenient(
  Schema.Array(Schema.Struct({ modality: Schema.String, tokenCount: Schema.optional(Schema.Number) })),
)

const UsageMetadata = Schema.StructWithRest(
  Schema.Struct({
    promptTokenCount: optionalNull(Schema.Number),
    cachedContentTokenCount: optionalNull(Schema.Number),
    toolUsePromptTokenCount: optionalNull(Schema.Number),
    candidatesTokenCount: optionalNull(Schema.Number),
    thoughtsTokenCount: optionalNull(Schema.Number),
    totalTokenCount: optionalNull(Schema.Number),
    ...ProviderShared.ReportedBilling.fields,
    promptTokensDetails: ModalityTokenCounts,
    candidatesTokensDetails: ModalityTokenCounts,
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)
type UsageMetadata = Schema.Schema.Type<typeof UsageMetadata>

export const chunk = <const Part extends Schema.Top>(part: Part) =>
  Schema.Struct({
    candidates: Schema.optional(
      Schema.Array(
        Schema.Struct({
          content: Schema.optional(Schema.Struct({ parts: Schema.optional(Schema.Array(part)) })),
          finishReason: Schema.optional(Schema.String),
        }),
      ),
    ),
    promptFeedback: Schema.optional(
      Schema.Struct({
        blockReason: Schema.optional(Schema.String),
        blockReasonMessage: Schema.optional(Schema.String),
      }),
    ),
    usageMetadata: Schema.optional(UsageMetadata),
    modelVersion: Schema.optional(Schema.String),
    responseId: Schema.optional(Schema.String),
  })

interface Chunk {
  readonly candidates?: ReadonlyArray<{ readonly finishReason?: string }>
  readonly promptFeedback?: { readonly blockReason?: string; readonly blockReasonMessage?: string }
  readonly usageMetadata?: UsageMetadata
  readonly modelVersion?: string
  readonly responseId?: string
}

export interface Metadata {
  readonly usage?: UsageMetadata
  readonly finishReason?: string
  readonly modelVersion?: string
  readonly responseId?: string
}

export const track = <State extends Metadata>(state: State, chunk: Chunk): State => ({
  ...state,
  usage: chunk.usageMetadata ?? state.usage,
  finishReason: chunk.candidates?.[0]?.finishReason ?? state.finishReason,
  modelVersion: chunk.modelVersion ?? state.modelVersion,
  responseId: chunk.responseId ?? state.responseId,
})

export const blocked = (name: string, chunk: Chunk, frame: string) => {
  const feedback = chunk.promptFeedback
  if (feedback?.blockReason === undefined) return undefined
  return new AIError({
    reason: new AIError.ContentFilter({
      message: `${name} blocked the request (${feedback.blockReason})${
        feedback.blockReasonMessage === undefined ? "" : `: ${feedback.blockReasonMessage}`
      }`,
      body: frame,
      code: reportedCode(frame, undefined),
    }),
  })
}

const CONTENT_FILTER_REASONS = new Set([
  "IMAGE_SAFETY",
  "RECITATION",
  "SAFETY",
  "BLOCKLIST",
  "PROHIBITED_CONTENT",
  "SPII",
  "MODEL_ARMOR",
  "IMAGE_PROHIBITED_CONTENT",
  "IMAGE_RECITATION",
  "LANGUAGE",
])

/** Finish reasons for which Gemini stops output on safety or policy grounds. */
export const contentFiltered = (finishReason: string | undefined) =>
  finishReason !== undefined && CONTENT_FILTER_REASONS.has(finishReason)

/**
 * A media answer that stopped before finishing, at a safety or policy filter or at the output token limit, even when
 * part of it already arrived: a cut-off transcript or clip is not a complete result. A transcript's text so far is
 * the error's `partial`; audio has none.
 */
export const stopped = (name: string, chunk: Chunk, frame: string, partial: string) => {
  const finishReason = chunk.candidates?.[0]?.finishReason
  if (contentFiltered(finishReason))
    return new AIError({
      reason: new AIError.ContentFilter({
        message: `${name} withheld its output (${finishReason})`,
        body: frame,
        code: reportedCode(frame, undefined),
      }),
    })
  if (finishReason === "MAX_TOKENS")
    return new AIError({
      reason: new AIError.Incomplete({
        message: `${name} stopped at its output token limit (${finishReason})`,
        body: frame,
        finish: { reason: "length", raw: finishReason },
      }),
      partial: { text: partial },
    })
  return undefined
}

export const usage = (usage: UsageMetadata | undefined) => {
  if (usage === undefined) return undefined
  const promptTokens = ProviderShared.sumTokens(
    usage.promptTokenCount ?? undefined,
    usage.toolUsePromptTokenCount ?? undefined,
  )
  const cached = usage.cachedContentTokenCount ?? undefined
  const thoughts = usage.thoughtsTokenCount ?? undefined
  const visible = usage.candidatesTokenCount ?? undefined
  const nonCached = ProviderShared.subtractTokens(promptTokens, cached)
  const outputTokens = visible !== undefined ? visible + (thoughts ?? 0) : undefined
  return new Usage({
    inputTokens: promptTokens,
    outputTokens,
    nonCachedInputTokens: nonCached,
    cacheReadInputTokens: cached,
    reasoningTokens: thoughts,
    totalTokens: ProviderShared.totalTokens(promptTokens, outputTokens, usage.totalTokenCount ?? undefined),
    cost: usage.cost == null ? undefined : ProviderShared.charged(usage.cost),
    ...modalityUsage(usage.promptTokensDetails, usage.candidatesTokensDetails),
    native: { google: usage },
  })
}

type ModalityTokenCount = { readonly modality: string; readonly tokenCount?: number }

/** Image, audio and video token meters from Gemini's per-modality prompt and candidate counts. */
export const modalityUsage = (
  prompt: ReadonlyArray<ModalityTokenCount> | undefined,
  candidates: ReadonlyArray<ModalityTokenCount> | undefined,
) =>
  ProviderShared.modalityUsage(
    prompt?.map((item) => ({ modality: item.modality, tokens: item.tokenCount })),
    candidates?.map((item) => ({ modality: item.modality, tokens: item.tokenCount })),
  )

export const nativeMetadata = (state: Metadata): NativeMetadata => ({
  google: { finishReason: state.finishReason, modelVersion: state.modelVersion, responseId: state.responseId },
})

export const path = (model: string, mode: MediaProtocol.Mode) =>
  mode === "stream" ? `/models/${model}:streamGenerateContent?alt=sse` : `/models/${model}:generateContent`

// `generateContent` answers with one document shaped exactly like a streamed chunk, so it is a single frame.
export const frames = (bytes: Stream.Stream<Uint8Array, AIError>, mode: MediaProtocol.Mode) =>
  mode === "stream" ? Framing.sse.frame(bytes) : Framing.document.frame(bytes)

export const toolMedia = (item: Tool.FileContent) =>
  item.mime.startsWith("video/") && item.uri.startsWith("gs://")
    ? Media.ref(PROVIDER, item.uri, item.mime)
    : ProviderShared.toolFileMedia(item).media

export const mediaPart = (
  route: string,
  asset: Media.Asset,
): Effect.Effect<
  | { readonly fileData: { readonly mimeType: string; readonly fileUri: string } }
  | { readonly inlineData: { readonly mimeType: string; readonly data: string } },
  AIError
> => {
  const fileUri =
    asset.kind === "video" && asset.source.type === "url" && /^https?:\/\//i.test(asset.source.url)
      ? asset.source.url
      : MediaInput.refID(asset, PROVIDER)
  if (fileUri !== undefined) return Effect.succeed({ fileData: { mimeType: asset.mediaType, fileUri } })
  return ProviderShared.requireInlineMedia(route, asset).pipe(
    Effect.map((media) => ({ inlineData: { mimeType: media.mediaType, data: media.base64 } })),
  )
}

export * as GeminiGenerateContent from "./gemini-generate-content.js"
