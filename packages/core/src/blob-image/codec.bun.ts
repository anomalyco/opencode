export * as BlobImageCodec from "./codec.bun.js"

/** Whether this runtime can decode and encode image variants. */
export const supported: boolean = typeof Bun.Image !== "undefined"

/** Decodes `input`, fits it upright inside `width` by `height` without enlarging, and encodes WebP without metadata. */
export const toWebp = (
  input: string | Uint8Array,
  options: { readonly maxPixels: number; readonly width: number; readonly height: number; readonly quality: number },
): Promise<Uint8Array> =>
  new Bun.Image(input, { maxPixels: options.maxPixels })
    .resize(options.width, options.height, { fit: "inside", withoutEnlargement: true })
    .webp({ quality: options.quality })
    .bytes()
