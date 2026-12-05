import { Effect } from "effect"
import { Base64 } from "effect/encoding"
import type { MediaPart } from "../../schema/index.js"
import { ProviderShared } from "../shared.js"

// Bedrock Converse accepts image `format` as the file extension and
// `source.bytes` as base64 in the JSON wire format.
export type ImageFormat = "png" | "jpeg" | "gif" | "webp"

export type ImageBlock = {
  readonly image: { readonly format: ImageFormat; readonly source: { readonly bytes: string } }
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

const IMAGE_FORMATS = {
  "image/png": "png",
  "image/jpeg": "jpeg",
  "image/jpg": "jpeg",
  "image/gif": "gif",
  "image/webp": "webp",
} as const satisfies Record<string, ImageFormat>

const DOCUMENT_FORMATS = {
  "application/pdf": "pdf",
  "text/csv": "csv",
  "application/msword": "doc",
  "application/vnd.openxmlformats-officedocument.wordprocessingml.document": "docx",
  "application/vnd.ms-excel": "xls",
  "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet": "xlsx",
  "text/html": "html",
  "text/plain": "txt",
  "text/markdown": "md",
} as const satisfies Record<string, DocumentFormat>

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

// Route by MIME. Known image/document formats lower into a typed block; anything
// else fails with a clear error instead of silently degrading to a malformed
// document block. Image MIME types not in `IMAGE_FORMATS` (e.g. `image/svg+xml`)
// get an image-specific error so the caller knows it's a format-support issue,
// not a kind-detection issue.
export const lower = Effect.fnUntraced(function* (part: MediaPart, documentNames: Set<string>) {
  const mime = part.media.mediaType.toLowerCase()
  const imageFormat = IMAGE_FORMATS[mime as keyof typeof IMAGE_FORMATS]
  if (imageFormat) {
    return [{ image: { format: imageFormat, source: { bytes: yield* mediaBase64(part) } } } satisfies ImageBlock]
  }
  if (mime.startsWith("image/"))
    return yield* ProviderShared.invalidRequest(
      `Bedrock Converse does not support image media type ${part.media.mediaType}`,
    )
  const documentFormat = DOCUMENT_FORMATS[mime as keyof typeof DOCUMENT_FORMATS]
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
