import { Effect } from "effect"
import { Base64 } from "effect/encoding"
import type { Media } from "../../media.js"
import type { MediaPart } from "../../schema/index.js"
import { mimeEssence } from "../../utils/media-type.js"
import { ProviderShared } from "../shared.js"

// Bedrock Converse accepts image `format` as the file extension and
// `source.bytes` as base64 in the JSON wire format.
export type ImageFormat = "png" | "jpeg" | "gif" | "webp"

export type ImageBlock = {
  readonly image: { readonly format: ImageFormat; readonly source: { readonly bytes: string } }
}

type VideoFormat = "mkv" | "mov" | "mp4" | "webm" | "flv" | "mpeg" | "mpg" | "wmv" | "three_gp"

type AudioFormat =
  | "mp3"
  | "opus"
  | "wav"
  | "aac"
  | "flac"
  | "mp4"
  | "ogg"
  | "mkv"
  | "mka"
  | "x-aac"
  | "m4a"
  | "mpga"
  | "pcm"
  | "webm"

type MediaSource = { readonly bytes: string } | { readonly s3Location: { readonly uri: string } }

export type AudioBlock = {
  readonly audio: { readonly format: AudioFormat; readonly source: MediaSource }
}

export type VideoBlock = {
  readonly video: { readonly format: VideoFormat; readonly source: MediaSource }
}

// Bedrock document blocks require a user-facing name so the model can refer to
// the uploaded document.
export type DocumentFormat = "pdf" | "csv" | "doc" | "docx" | "xls" | "xlsx" | "html" | "txt" | "md"

export type DocumentBlock = {
  readonly document: {
    readonly format: DocumentFormat
    readonly name: string
    readonly source: { readonly bytes: string }
  }
}

const IMAGE_FORMATS = new Map<string, ImageFormat>([
  ["image/png", "png"],
  ["image/jpeg", "jpeg"],
  ["image/jpg", "jpeg"],
  ["image/gif", "gif"],
  ["image/webp", "webp"],
])

const AUDIO_FORMATS = new Map<string, AudioFormat>([
  // Voxtral accepts MP3 as "mp3" but rejects Converse's "mpeg" format.
  ["audio/mpeg", "mp3"],
  ["audio/mp3", "mp3"],
  ["audio/wav", "wav"],
  ["audio/x-wav", "wav"],
  ["audio/wave", "wav"],
  ["audio/vnd.wave", "wav"],
  ["audio/opus", "opus"],
  ["audio/aac", "aac"],
  ["audio/x-aac", "x-aac"],
  ["audio/flac", "flac"],
  ["audio/x-flac", "flac"],
  ["audio/mp4", "mp4"],
  ["audio/ogg", "ogg"],
  ["audio/mkv", "mkv"],
  ["audio/mka", "mka"],
  ["audio/x-matroska", "mka"],
  ["audio/m4a", "m4a"],
  ["audio/x-m4a", "m4a"],
  ["audio/mpga", "mpga"],
  ["audio/pcm", "pcm"],
  ["audio/webm", "webm"],
])

const VIDEO_FORMATS = new Map<string, VideoFormat>([
  ["video/x-matroska", "mkv"],
  ["video/quicktime", "mov"],
  ["video/mp4", "mp4"],
  ["video/webm", "webm"],
  ["video/x-flv", "flv"],
  ["video/mpeg", "mpeg"],
  ["video/mpg", "mpg"],
  ["video/x-ms-wmv", "wmv"],
  ["video/3gpp", "three_gp"],
])

const DOCUMENT_FORMATS = new Map<string, DocumentFormat>([
  ["application/pdf", "pdf"],
  ["text/csv", "csv"],
  ["application/msword", "doc"],
  ["application/vnd.openxmlformats-officedocument.wordprocessingml.document", "docx"],
  ["application/vnd.ms-excel", "xls"],
  ["application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "xlsx"],
  ["text/html", "html"],
  ["text/plain", "txt"],
  ["text/markdown", "md"],
])

/** Media input support derived directly from Bedrock Converse's format tables. */
export const support: Media.Support = {
  image: [...IMAGE_FORMATS.keys()],
  document: [...DOCUMENT_FORMATS.keys()],
  audio: [...AUDIO_FORMATS.keys()],
  video: [...VIDEO_FORMATS.keys()],
}

const documentBlock = (name: string, format: DocumentFormat, bytes: string): DocumentBlock => ({
  document: {
    format,
    name,
    source: { bytes },
  },
})

function documentName(filename: string | undefined, names: Set<string>) {
  const base =
    (filename ?? "")
      .replace(/\.[^.]*$/, "")
      .replace(/[^a-zA-Z0-9 ()[\]-]/g, " ")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 200)
      .trim() || "document"
  let name = base
  // Converse requires labels to be unique across the entire request, including tool results.
  for (let index = 2; names.has(name); index++) {
    const suffix = ` ${index}`
    name = `${base.slice(0, 200 - suffix.length).trimEnd()}${suffix}`
  }
  names.add(name)
  return name
}

const mediaBase64 = Effect.fnUntraced(function* (part: MediaPart) {
  const media = yield* ProviderShared.requireInlineMedia("Bedrock Converse", part.media)
  const bytes = yield* Effect.fromResult(Base64.decode(media.base64)).pipe(
    Effect.mapError((cause) =>
      ProviderShared.invalidRequest("Bedrock Converse media data must be valid base64", cause),
    ),
  )
  return Base64.encode(bytes)
})

const mediaSource = Effect.fnUntraced(function* (part: MediaPart) {
  const uri = ProviderShared.mediaUrl(part.media)
  return uri?.startsWith("s3://") ? { s3Location: { uri } } : { bytes: yield* mediaBase64(part) }
})

// Route by MIME. Known formats lower into a typed block; anything
// else fails with a clear error instead of silently degrading to a malformed
// document block. Image MIME types not in `IMAGE_FORMATS` (e.g. `image/svg+xml`)
// get an image-specific error so the caller knows it's a format-support issue,
// not a kind-detection issue.
export const lower = Effect.fnUntraced(function* (part: MediaPart, documentNames: Set<string>) {
  const mime = mimeEssence(part.media.mediaType)
  const imageFormat = IMAGE_FORMATS.get(mime)
  if (imageFormat) {
    return [{ image: { format: imageFormat, source: { bytes: yield* mediaBase64(part) } } } satisfies ImageBlock]
  }
  if (mime.startsWith("image/"))
    return yield* ProviderShared.invalidRequest(
      `Bedrock Converse does not support image media type ${part.media.mediaType}`,
    )
  const audioFormat = AUDIO_FORMATS.get(mime)
  if (audioFormat) return [{ audio: { format: audioFormat, source: yield* mediaSource(part) } } satisfies AudioBlock]
  const videoFormat = VIDEO_FORMATS.get(mime)
  if (videoFormat) return [{ video: { format: videoFormat, source: yield* mediaSource(part) } } satisfies VideoBlock]
  const documentFormat = DOCUMENT_FORMATS.get(mime)
  if (documentFormat) {
    const name = documentName(part.filename, documentNames)
    const block = documentBlock(name, documentFormat, yield* mediaBase64(part))
    return part.filename !== undefined && part.filename !== name
      ? [
          {
            text: `Attached file ${ProviderShared.encodeJson(part.filename)} has document label ${ProviderShared.encodeJson(name)}.`,
          },
          block,
        ]
      : [block]
  }
  return yield* ProviderShared.invalidRequest(`Bedrock Converse does not support media type ${part.media.mediaType}`)
})

export * as BedrockMedia from "./bedrock-media.js"
