export * as Zstd from "./zstd.bun.js"

// Bun's own zstd runs on its native pool. Its `node:zlib` async zstd still blocks the main thread (220 ms decompressing
// 26 MB), so Bun doesn't use `zstd.ts`.

export const compress = (bytes: Uint8Array, level: number) => Bun.zstdCompress(bytes, { level })

export const decompress = (bytes: Uint8Array) => Bun.zstdDecompress(bytes)
