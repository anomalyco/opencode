import { createHash } from 'node:crypto'

/**
 * Static asset limits of a Sites deployment. A deploy names its files by
 * SHA-256 and size; only the files hosting lacks are uploaded, in requests of
 * at most SITE_UPLOAD_CHUNK_BYTES, before the deploy itself
 * (docs/freebuff-sites-backend.md, "Deployment payload").
 *
 * The count and per-file size are Cloudflare's own limits for one Worker
 * version's static assets on Workers Free (20,000 files, 25 MiB each).
 */
export const SITE_MAX_ASSETS = 20_000
export const SITE_MAX_ASSET_BYTES = 25 * 1024 * 1024
/** Worker modules, private cache records and inline files, decoded, in one deploy body. */
export const SITE_MAX_INLINE_BYTES = 32 * 1024 * 1024
/** Worker modules after gzip: Cloudflare's Worker size limit. */
export const SITE_MAX_COMPRESSED_MODULE_BYTES = 10 * 1024 * 1024
/** Decoded bytes in one upload request; one file of SITE_MAX_ASSET_BYTES always fits. */
export const SITE_UPLOAD_CHUNK_BYTES = SITE_MAX_ASSET_BYTES
/** What a client packs into one request; a larger file goes alone. */
export const SITE_UPLOAD_TARGET_BYTES = 16 * 1024 * 1024
export const SITE_UPLOAD_CHUNK_FILES = 1_000
/**
 * UTF-8 bytes of paths in one upload request. Cloud reads a request's files
 * with one VM command that carries their paths, and Linux caps one argument
 * at 128 KiB.
 */
export const SITE_UPLOAD_CHUNK_PATH_BYTES = 32 * 1024

export const SITE_TOO_MANY_FILES_MESSAGE =
  'A site may contain at most 20,000 files.'
export const SITE_FILE_TOO_LARGE_MESSAGE =
  'Each site file may be at most 25 MiB.'
export const siteFileTooLargeMessage = (path: string) =>
  `Each site file may be at most 25 MiB: ${path}`
export const SITE_INLINE_TOO_LARGE_MESSAGE =
  'Worker code and Next.js cache files may total at most 32 MiB.'
export const SITE_WORKER_TOO_LARGE_MESSAGE =
  'Worker code may be at most 10 MiB compressed.'
export const SITE_FILE_CHANGED_MESSAGE =
  'Site file changed during upload. Rebuild and retry.'

/** One static file of a deployment, by content. */
export type SiteAssetEntry = { path: string; hash: string; size: number }

export const sha256Hex = (bytes: Uint8Array) =>
  createHash('sha256').update(bytes).digest('hex')

/**
 * Asset rules Cloudflare reads as configuration, never as served files. They
 * always travel inline with the deploy.
 */
export const SITE_ASSET_CONFIG_PATHS = ['/_headers', '/_redirects'] as const
export const isSiteAssetConfig = (path: string) =>
  (SITE_ASSET_CONFIG_PATHS as readonly string[]).includes(path)

/**
 * Groups files into upload requests in their order: each request holds at
 * most SITE_UPLOAD_CHUNK_FILES files and SITE_UPLOAD_CHUNK_PATH_BYTES of
 * paths, and SITE_UPLOAD_TARGET_BYTES decoded unless one file alone is larger.
 */
export function siteUploadChunks<T extends { path: string; size: number }>(
  files: readonly T[],
): T[][] {
  const chunks: T[][] = []
  let chunk: T[] = []
  let bytes = 0
  let pathBytes = 0
  for (const file of files) {
    const length = Buffer.byteLength(file.path, 'utf8')
    if (
      chunk.length &&
      (chunk.length >= SITE_UPLOAD_CHUNK_FILES ||
        bytes + file.size > SITE_UPLOAD_TARGET_BYTES ||
        pathBytes + length > SITE_UPLOAD_CHUNK_PATH_BYTES)
    ) {
      chunks.push(chunk)
      chunk = []
      bytes = 0
      pathBytes = 0
    }
    chunk.push(file)
    bytes += file.size
    pathBytes += length
  }
  if (chunk.length) chunks.push(chunk)
  return chunks
}
