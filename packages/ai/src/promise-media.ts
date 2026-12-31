export * as Media from "./promise-media.js"

import { type HttpMiddleware, fromFetch } from "./fetch-middleware.js"
import { Media } from "./media.js"

// `Media` for the Promise API: the Effect constructors with download `middleware` typed like `RunOptions.middleware`,
// and Effect Schema objects exported as types only where callers need the type.

export { replaceUnsupported } from "./effect-media.js"
export { detectMediaType, fromToolFile, image, kindOf, make, supports } from "./media.js"
export type {
  AspectRatio,
  Data,
  ImageAsset,
  Info,
  Inline,
  Input,
  Kind,
  Source,
  Support,
  SupportKind,
  UnsupportedMedia,
} from "./media.js"

/**
 * `Media.Asset`, constructed without download `middleware`: pass fetch-typed `middleware` to `from`, `url` and the
 * other constructors.
 */
export const Asset: new (input: Asset.Input) => Asset = Media.Asset
export type Asset = Media.Asset
export declare namespace Asset {
  export type Input = Omit<Media.Asset.Input, "middleware">
}

export type AssetOptions = Omit<Media.AssetOptions, "middleware"> & {
  /** Middleware for downloading a `url` source, with fetch types. */
  readonly middleware?: HttpMiddleware
}

export const from = (source: Media.Source, options?: AssetOptions) => Media.from(source, effectOptions(options))

export const bytes = (data: Uint8Array, mediaType?: string, options?: AssetOptions) =>
  Media.bytes(data, mediaType, effectOptions(options))

export const base64 = (data: string, mediaType: string, options?: AssetOptions) =>
  Media.base64(data, mediaType, effectOptions(options))

export const url = (
  value: string,
  options?: AssetOptions & Omit<Extract<Media.Source, { readonly type: "url" }>, "type" | "url">,
) => Media.url(value, effectOptions(options))

export const ref = (
  provider: Parameters<typeof Media.ref>[0],
  id: string,
  mediaType?: string,
  options?: AssetOptions,
) => Media.ref(provider, id, mediaType, effectOptions(options))

/** Parse a `data:<mime>;base64,<data>` URL, or `undefined` when the value is not a base64 data URL. */
export const parseDataUrl = (value: string, options?: AssetOptions) => Media.parseDataUrl(value, effectOptions(options))

/** Parse a `data:<mime>;base64,<data>` URL. Malformed input throws a typed `AIError`. */
export const fromDataUrl = (dataUrl: string, options?: AssetOptions) =>
  Media.fromDataUrl(dataUrl, effectOptions(options))

const effectOptions = <Options extends AssetOptions>(options: Options | undefined) =>
  options === undefined ? undefined : { ...options, middleware: options.middleware && fromFetch(options.middleware) }
