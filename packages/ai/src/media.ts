export * as Media from "./media.js"

import { Result, Schema, SchemaGetter } from "effect"
import { Base64 } from "effect/encoding"
import { ProviderID } from "./schema/ids.js"
import { AIError } from "./schema/errors.js"
import { NativeMetadata } from "./schema/options.js"
import { assetState, stateOf } from "./media-state.js"
import type { Model } from "./model.js"
import type { HttpMiddleware } from "./route/executor.js"
import { detectMediaType } from "./utils/media-type.js"

export { detectMediaType } from "./utils/media-type.js"

const OCTET_STREAM = "application/octet-stream"

// ---------------------------------------------------------------------------
// Source — the serializable wire/persistence form of a media asset
// ---------------------------------------------------------------------------

const BytesSource = Schema.Struct({
  type: Schema.Literal("bytes"),
  data: Schema.Uint8Array,
  mediaType: Schema.String,
})

const Base64Source = Schema.Struct({
  type: Schema.Literal("base64"),
  data: Schema.String,
  mediaType: Schema.String,
})

const UrlSource = Schema.Struct({
  type: Schema.Literal("url"),
  url: Schema.String,
  mediaType: Schema.optional(Schema.String),
  /** Epoch milliseconds after which the provider no longer serves the URL. */
  expiresAt: Schema.optional(Schema.Number),
})

/** A provider-side handle: OpenAI `file_id`, Gemini file URI, `gs://`, or a prior generation id. */
const RefSource = Schema.Struct({
  type: Schema.Literal("ref"),
  provider: ProviderID,
  id: Schema.String,
  mediaType: Schema.optional(Schema.String),
})

export const Source = Schema.Union([BytesSource, Base64Source, UrlSource, RefSource])
  .pipe(Schema.toTaggedUnion("type"))
  .annotate({ identifier: "Media.Source" })
export type Source = Schema.Schema.Type<typeof Source>

// ---------------------------------------------------------------------------
// Kind, Info
// ---------------------------------------------------------------------------

export type AspectRatio = `${number}:${number}`
export const AspectRatio = Schema.declare<AspectRatio>(
  (value): value is AspectRatio => typeof value === "string" && /^\d+(?:\.\d+)?:\d+(?:\.\d+)?$/.test(value),
  { title: "Media.AspectRatio" },
)

export const Kind = Schema.Literals(["image", "video", "audio", "document", "other"])
export type Kind = Schema.Schema.Type<typeof Kind>

export const kindOf = (mediaType: string): Kind => {
  const lower = mediaType.toLowerCase()
  if (lower.startsWith("image/")) return "image"
  if (lower.startsWith("video/")) return "video"
  if (lower.startsWith("audio/")) return "audio"
  if (lower === "application/pdf" || lower.startsWith("text/")) return "document"
  return "other"
}

/** Media input kinds a language API can declare in `Support`. */
export type SupportKind = Exclude<Kind, "other">

/**
 * Per-kind media input support on a language API: `true` for any subtype, or an exact lowercase MIME allowlist.
 * Omitted kinds are unsupported.
 */
export type Support = Readonly<Partial<Record<SupportKind, true | ReadonlyArray<string>>>>

/** Metadata passed to the formatter in `Media.replaceUnsupported`. */
export interface UnsupportedMedia {
  readonly mediaType: string
  readonly filename?: string
}

const MIME_ALIASES = new Map<string, string>([
  ["image/jpg", "image/jpeg"],
  ["audio/x-wav", "audio/wav"],
  ["audio/wave", "audio/wav"],
  ["audio/vnd.wave", "audio/wav"],
  ["audio/mp3", "audio/mpeg"],
  ["audio/mpga", "audio/mpeg"],
  ["audio/x-aac", "audio/aac"],
  ["audio/x-flac", "audio/flac"],
  ["audio/m4a", "audio/mp4"],
  ["audio/x-m4a", "audio/mp4"],
  ["audio/x-aiff", "audio/aiff"],
  ["video/mov", "video/quicktime"],
  ["video/avi", "video/x-msvideo"],
  ["video/wmv", "video/x-ms-wmv"],
  ["video/mpg", "video/mpeg"],
  ["video/mpegs", "video/mpeg"],
])

const mimeEssence = (value: string) => value.split(";", 1)[0].trim().toLowerCase()
const canonicalMime = (essence: string) => MIME_ALIASES.get(essence) ?? essence

const supportKind = (essence: string): SupportKind => {
  const kind = kindOf(essence)
  return kind === "other" ? "document" : kind
}

/**
 * Whether `model` (its API's declared `media` support and its `modalities.input`, when present) accepts `mediaType`.
 * Undeclared `api.media` or `modalities.input` are treated as permissive so custom APIs and unknown models are not
 * rejected.
 */
export const supports = (model: Pick<Model, "api" | "modalities">, mediaType: string): boolean => {
  const essence = mimeEssence(mediaType)
  if (!essence.includes("/")) return false
  const kind = supportKind(essence)
  const declared = model.api.media
  if (declared !== undefined) {
    const rule = declared[kind]
    if (rule === undefined) return false
    // Protocol allowlists match exact MIME keys as each encoder looks them up (e.g. Bedrock rejects `video/mov`).
    if (rule !== true && !rule.includes(essence)) return false
  }
  const input = model.modalities?.input
  if (input === undefined) return true
  if (input.length === 0) return false
  if (kind === "document") {
    if (essence === "application/pdf")
      return input.some((entry) => {
        const normalized = mimeEssence(entry)
        return normalized === "application/pdf" || normalized === "pdf" || normalized === "document"
      })
    if (essence.startsWith("text/"))
      return input.some((entry) => {
        const normalized = mimeEssence(entry)
        return normalized === essence || normalized === "text" || normalized === "document"
      })
    // Catalogs only enumerate text, PDF, and image/audio/video modalities; other documents (e.g. Office files) are
    // governed by `api.media.document`.
    return true
  }
  const canonical = canonicalMime(essence)
  return input.some((entry) => {
    const normalized = canonicalMime(mimeEssence(entry))
    return normalized === kind || normalized === canonical
  })
}

/** Container-independent facts about the payload; raw PCM audio relies on these because it has no header. */
export const Info = Schema.Struct({
  width: Schema.optional(Schema.Number),
  height: Schema.optional(Schema.Number),
  durationSeconds: Schema.optional(Schema.Number),
  sampleRate: Schema.optional(Schema.Number),
  channels: Schema.optional(Schema.Number),
  encoding: Schema.optional(Schema.String),
  format: Schema.optional(Schema.String),
}).annotate({ identifier: "Media.Info" })
export type Info = Schema.Schema.Type<typeof Info>

// ---------------------------------------------------------------------------
// Asset
// ---------------------------------------------------------------------------

const invalid = (message: string, cause?: unknown) =>
  new AIError({ reason: new AIError.InvalidRequest({ message, cause }) })

/** Synchronous view of an inline payload; `undefined` for `url` and `ref` sources, which carry no local bytes. */
export interface Inline {
  /** `Asset.mediaType`, lowercased. */
  readonly mediaType: string
  readonly base64: string
  readonly dataUrl: string
}

/**
 * Media as plain data: a serializable `source` and caller metadata. Read its payload with `ai.media.bytes`,
 * `ai.media.base64`, `ai.media.dataUrl`, `ai.media.chunks` and `ai.media.materialize`.
 */
export class Asset {
  readonly source: Source
  /** Derived from the source: declared type, sniffed magic bytes, then `application/octet-stream`. */
  readonly mediaType: string
  readonly info?: Info
  readonly native?: NativeMetadata

  constructor(input: Asset.Input) {
    this.source = input.source
    this.mediaType =
      input.source.mediaType ??
      (input.source.type === "bytes" ? detectMediaType(input.source.data) : undefined) ??
      OCTET_STREAM
    this.info = input.info
    this.native = input.native
    if (input.source.type === "url") assetState.set(this, { headers: input.headers, middleware: input.middleware })
  }

  get kind(): Kind {
    return kindOf(this.mediaType)
  }

  /** Epoch milliseconds after which a `url` source stops resolving. */
  get expiresAt() {
    return this.source.type === "url" ? this.source.expiresAt : undefined
  }

  /** Inline payload without effects, for protocols that embed base64 or data URLs directly. */
  inline(): Inline | undefined {
    const source = this.source
    if (source.type !== "bytes" && source.type !== "base64") return undefined
    const base64 = source.type === "base64" ? source.data : (stateOf(this).base64 ??= Base64.encode(source.data))
    const mediaType = this.mediaType.toLowerCase()
    return { mediaType, base64, dataUrl: `data:${mediaType};base64,${base64}` }
  }

  /**
   * The `AssetEncoded` JSON form with `bytes` sources as base64, matching `Schema.toCodecJson(AssetSchema)`, so a
   * plain `JSON.stringify` of messages or events stays lossless and decodes back through the JSON codec.
   */
  toJSON() {
    const source = this.source
    return {
      source: source.type === "bytes" ? { ...source, data: Base64.encode(source.data) } : source,
      info: this.info,
      native: this.native,
    }
  }
}

export namespace Asset {
  export interface Input {
    readonly source: Source
    readonly info?: Info
    readonly native?: NativeMetadata
    /**
     * Headers required to download a `url` source, such as a provider API key.
     * They are runtime-only: never part of `source`, `toJSON()`, or `AssetSchema`, so a persisted asset cannot leak
     * credentials and cannot be downloaded again after a round-trip. Call `ai.media.materialize(asset)` before persisting.
     */
    readonly headers?: Record<string, string>
    /**
     * Middleware for downloading a `url` source, runtime-only like `headers`. A download never uses the caller's
     * scoped middleware (`AI.withMiddleware`), so hooks that add provider credentials can't reach another
     * host. Routes set this to that middleware only for result URLs on the provider's origin.
     */
    readonly middleware?: HttpMiddleware
  }
}

/** JSON form of an asset: the serializable `Source` plus caller-supplied metadata. `bytes` sources encode as base64. */
export const AssetEncoded = Schema.Struct({
  source: Source,
  info: Schema.optional(Info),
  native: Schema.optional(NativeMetadata),
}).annotate({ identifier: "Media.AssetEncoded" })

const encodeAsset = (asset: Asset): typeof AssetEncoded.Type => ({
  source: asset.source,
  info: asset.info,
  native: asset.native,
})

const AssetInstance = Schema.declare((value): value is Asset => value instanceof Asset, {
  expected: "Media.Asset",
})

/** `Asset` in the type domain and `AssetEncoded` on the wire, so messages and events holding assets serialize. */
export const AssetSchema = AssetEncoded.pipe(
  Schema.decodeTo(AssetInstance, {
    decode: SchemaGetter.transform((encoded) => new Asset(encoded)),
    encode: SchemaGetter.transform(encodeAsset),
  }),
)

/**
 * An image, or a URL or provider file reference whose type it doesn't state, which the provider checks itself. Build one with
 * `Media.image`; an asset known to be a video, audio or document is rejected.
 */
export type ImageAsset = Asset & { readonly "~brand": "Media.ImageAsset" }
export const ImageAssetSchema: Schema.Codec<ImageAsset, Asset> = AssetInstance.check(
  Schema.makeFilter(
    (asset) =>
      asset.kind === "image" ||
      ((asset.source.type === "url" || asset.source.type === "ref") && asset.source.mediaType === undefined) ||
      `expected an image, got ${asset.mediaType}`,
  ),
) as unknown as Schema.Codec<ImageAsset, Asset>

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

export type AssetOptions = Omit<Asset.Input, "source">

export const from = (source: Source, options?: AssetOptions) => new Asset({ ...options, source })

export const bytes = (data: Uint8Array, mediaType?: string, options?: AssetOptions) =>
  from({ type: "bytes", data, mediaType: mediaType ?? detectMediaType(data) ?? OCTET_STREAM }, options)

export const base64 = (data: string, mediaType: string, options?: AssetOptions) =>
  from({ type: "base64", data, mediaType }, options)

export const url = (
  value: string,
  options?: AssetOptions & Omit<Extract<Source, { readonly type: "url" }>, "type" | "url">,
) => {
  const { mediaType, expiresAt, ...rest } = options ?? {}
  return from({ type: "url", url: value, mediaType, expiresAt }, rest)
}

export const ref = (provider: string | ProviderID, id: string, mediaType?: string, options?: AssetOptions) =>
  from({ type: "ref", provider: ProviderID.make(provider), id, mediaType }, options)

const DATA_URL = /^data:([^;,]+)(?:;[^,]*)*;base64,(.*)$/is

/** Parse a `data:<mime>;base64,<data>` URL, or `undefined` when the value is not a base64 data URL. */
export const parseDataUrl = (value: string, options?: AssetOptions) => {
  const match = DATA_URL.exec(value)
  return match === null ? undefined : base64(match[2], match[1], options)
}

/**
 * The asset a tool-result file names: `uri` holds a data URL, a URL or bare base64, and the declared `mime` wins over a
 * data URL's own type.
 */
export const fromToolFile = (file: { readonly uri: string; readonly mime: string }) => {
  const parsed = parseDataUrl(file.uri)
  if (parsed) return from({ ...parsed.source, mediaType: file.mime })
  if (file.uri.includes("://")) return url(file.uri, { mediaType: file.mime })
  return base64(file.uri, file.mime)
}

/** Parse a `data:<mime>;base64,<data>` URL. Malformed input throws a typed `AIError` because constructors are sync. */
export const fromDataUrl = (dataUrl: string, options?: AssetOptions) => {
  const asset = parseDataUrl(dataUrl, options)
  if (asset === undefined) throw invalid("Media data URLs must contain a MIME type and base64 data")
  return asset
}

/** Plain file data: bytes, a URL, or a string holding a data URL, an http(s) URL or base64. */
export type Data = Uint8Array | ArrayBuffer | URL | string

/** What file inputs accept: an `Asset` or plain `Data`. */
export type Input = Asset | Data

/** Normalize input into an `ImageAsset`; throws when it's known not to be an image. */
export const image = (input: Input, mediaType?: string): ImageAsset => {
  const asset = make(input, mediaType)
  if (!Schema.is(ImageAssetSchema)(asset)) throw invalid(`expected an image, got ${asset.mediaType}`)
  return asset
}

/**
 * Normalize file input into an `Asset`. Data URLs carry their media type and bytes or base64 are sniffed from magic
 * bytes; `mediaType` is required when sniffing fails. Assets pass through unchanged.
 */
export const make = (input: Input, mediaType?: string): Asset => {
  if (input instanceof Asset) return input
  if (input instanceof ArrayBuffer) return make(new Uint8Array(input), mediaType)
  if (input instanceof Uint8Array) return bytes(input, mediaType ?? requireMediaType(detectMediaType(input)))
  const value = input instanceof URL ? input.href : input
  if (/^data:/i.test(value)) {
    const match = DATA_URL.exec(value)
    if (match === null) throw invalid("Media data URLs must contain a MIME type and base64 data")
    return base64(match[2], mediaType ?? match[1])
  }
  if (input instanceof URL || /^https?:\/\//i.test(value)) return url(value, { mediaType })
  if (!BASE64.test(value))
    throw invalid("Media strings must be base64, a data URL or an http(s) URL; read files with ai.media.file")
  return base64(value, mediaType ?? requireMediaType(sniffBase64(value)))
}

const BASE64 = /^[A-Za-z0-9+/\-_\s]*={0,2}\s*$/

// 88 characters decode to 66 bytes, covering the full 64-byte EBML scan in `detectMediaType`.
const sniffBase64 = (value: string) => {
  const sample = /\s/.test(value.slice(0, 88)) ? value.slice(0, 256).replace(/\s+/g, "") : value
  const prefix = sample.slice(0, 88)
  const head = Result.getOrUndefined(Base64.decode(prefix.slice(0, prefix.length - (prefix.length % 4))))
  return head === undefined ? undefined : detectMediaType(head)
}

const requireMediaType = (detected: string | undefined) => {
  if (detected === undefined) throw invalid("Media data needs a mediaType because its type cannot be detected")
  return detected
}
