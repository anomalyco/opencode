export * as Zstd from "./zstd.js"

import zlib from "node:zlib"

// Async zstd for REPL snapshots, kept off the main thread where the runtime allows it. Node's async `node:zlib` zstd
// runs on the libuv pool. Cloudflare workerd has the same callback API but still compresses synchronously inside it,
// as it did before. Runtimes without async zstd use the sync API. Bun gets its own native zstd from `zstd.bun.ts`.
// Every variant writes standard zstd frames, so each one reads the others' output.

export function compress(bytes: Uint8Array, level: number): Promise<Buffer> {
  const params = { [zlib.constants.ZSTD_c_compressionLevel]: level }
  if (typeof zlib.zstdCompress !== "function")
    return new Promise((resolve) => resolve(zlib.zstdCompressSync(bytes, { params })))
  // Node's async zstd leaves the content size out of the frame header unless it's pledged. @types/node doesn't declare
  // pledgedSrcSize yet, hence the options variable instead of an inline literal.
  const options = { params, pledgedSrcSize: bytes.byteLength }
  return new Promise((resolve, reject) =>
    zlib.zstdCompress(bytes, options, (error, result) => (error ? reject(error) : resolve(result))),
  )
}

export function decompress(bytes: Uint8Array): Promise<Buffer> {
  if (typeof zlib.zstdDecompress !== "function")
    return new Promise((resolve) => resolve(zlib.zstdDecompressSync(bytes)))
  return new Promise((resolve, reject) =>
    zlib.zstdDecompress(bytes, (error, result) => (error ? reject(error) : resolve(result))),
  )
}
