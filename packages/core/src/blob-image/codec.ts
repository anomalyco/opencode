export * as BlobImageCodec from "./codec.js"

/** Non-Bun runtimes (Node, workerd) make no image variants. */
export const supported: boolean = false

export const toWebp = (
  _input: string | Uint8Array,
  _options: { readonly maxPixels: number; readonly width: number; readonly height: number; readonly quality: number },
): Promise<Uint8Array> => Promise.reject(new Error("Image variants require Bun"))
