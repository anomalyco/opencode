import { realpath, readdir, open } from 'node:fs/promises'
import { isAbsolute, relative, resolve, dirname, extname, sep } from 'node:path'
import { z } from 'zod/v4'
import {
  isSiteAssetConfig,
  sha256Hex,
  SITE_FILE_CHANGED_MESSAGE,
  SITE_INLINE_TOO_LARGE_MESSAGE,
  SITE_MAX_ASSET_BYTES,
  SITE_MAX_ASSETS,
  SITE_MAX_INLINE_BYTES,
  SITE_TOO_MANY_FILES_MESSAGE,
  siteFileTooLargeMessage,
} from './assets'
import { SitesClientError } from './errors'

const ENTRYPOINT =
  'entrypoint must match an ESM module name in modules (the module name, not its local path)'
const manifestSchema = z
  .object({
    runtime: z.literal('opennext').optional(),
    realtime: z.literal(true).optional(),
    entrypoint: z.string(),
    compatibilityDate: z.string().regex(/^\d{4}-\d{2}-\d{2}$/),
    compatibilityFlags: z.array(z.string()).optional(),
    modules: z
      .array(
        z.object({
          name: z.string(),
          type: z.enum(['esm', 'text', 'wasm']),
          path: z.string(),
        }),
      )
      .min(1)
      .max(100),
    assetsDirectory: z.string().optional(),
    cache: z
      .array(
        z
          .object({
            key: z
              .string()
              .regex(
                /^incremental-cache\/[A-Za-z0-9_-]{1,200}\/[a-f0-9]{64}\.(?:cache|fetch)$/,
              ),
            path: z.string(),
          })
          .strict(),
      )
      .max(1000)
      .optional(),
    spa: z.boolean().optional(),
  })
  .strict()
  .refine(
    (manifest) =>
      manifest.cache === undefined || manifest.runtime === 'opennext',
    {
      message: 'Only OpenNext deployments contain private build cache entries.',
    },
  )
  .refine(
    (manifest) =>
      manifest.modules.some(
        (module) =>
          module.name === manifest.entrypoint && module.type === 'esm',
      ),
    { message: ENTRYPOINT },
  )

/**
 * Say what is wrong with a deploy manifest from its Zod issues: the field and
 * what it must be. Names only field names (a key the author chose, cut to 64
 * characters) and the schema's own allowed values, never a value from the
 * file. One fixed message for every failure blamed the entrypoint for an
 * extra top-level `name` key, so people and agents kept rewriting a correct
 * entrypoint while their site stayed down (2026-11-09).
 */
export function manifestProblem(error: z.ZodError, input: unknown): string {
  // One problem per field: Zod keeps checking a field after its first failure
  // (a non-date compatibilityDate also fails "today or earlier").
  const fields = new Set<string>()
  const problems = [
    ...new Set(
      error.issues
        .filter((issue) => {
          const key = field(issue.path)
          if (!key) return true
          if (fields.has(key)) return false
          fields.add(key)
          return true
        })
        .map((issue) => describe(issue, input)),
    ),
  ]
  const shown = problems.slice(0, 3).join('; ')
  const more = problems.length > 3 ? ` (and ${problems.length - 3} more)` : ''
  return `Invalid deploy manifest: ${shown}${more}.`
}

const MANIFEST_FIELDS = [
  'entrypoint',
  'compatibilityDate',
  'modules',
  'compatibilityFlags',
  'assetsDirectory',
  'spa',
  'runtime',
  'realtime',
  'cache',
]
const EXPECTED: Record<string, string> = {
  string: 'a string',
  array: 'an array',
  object: 'an object',
  boolean: 'true or false',
  number: 'a number',
}
const field = (path: PropertyKey[]) =>
  path
    .map((part, i) =>
      typeof part === 'number' ? `[${part}]` : `${i ? '.' : ''}${String(part)}`,
    )
    .join('')
const at = (input: unknown, path: PropertyKey[]) =>
  path.reduce<unknown>(
    (value, part) =>
      value !== null && typeof value === 'object'
        ? (value as Record<PropertyKey, unknown>)[part]
        : undefined,
    input,
  )
function describe(issue: z.core.$ZodIssue, input: unknown): string {
  const name = issue.path.length ? `"${field(issue.path)}"` : 'the manifest'
  switch (issue.code) {
    case 'unrecognized_keys': {
      const keys = issue.keys.map((key) => `"${key.slice(0, 64)}"`).join(', ')
      return issue.path.length
        ? `unknown field ${keys} in ${name}`
        : `unknown field ${keys} (allowed: ${MANIFEST_FIELDS.join(', ')})`
    }
    case 'invalid_type': {
      const expected = EXPECTED[issue.expected] ?? issue.expected
      return at(input, issue.path) === undefined
        ? `${name} is missing (expected ${expected})`
        : `${name} must be ${expected}`
    }
    case 'invalid_value':
      return `${name} must be ${issue.values.map((value) => (typeof value === 'string' ? `"${value}"` : String(value))).join(' or ')}`
    case 'too_small':
      return issue.origin === 'array'
        ? `${name} must list at least ${issue.minimum} entr${issue.minimum === 1 ? 'y' : 'ies'}`
        : `${name} is too short`
    case 'too_big':
      return issue.origin === 'array'
        ? `${name} must list at most ${issue.maximum} entries`
        : `${name} is too long`
    case 'invalid_format':
      return field(issue.path) === 'compatibilityDate'
        ? `${name} must be a YYYY-MM-DD date`
        : `${name} is not in the expected format`
    case 'custom':
      // Our own refinements carry a message written for the author; a bare
      // refinement says "Invalid input", so name its field instead.
      return issue.message && issue.message !== 'Invalid input'
        ? issue.message
        : `${name} is invalid`
    default:
      return `${name} is invalid`
  }
}
const invalid = (message: string) =>
  new SitesClientError(400, 'invalid_site_request', message)

const outside = (rel: string) =>
  !rel || rel === '..' || rel.startsWith('..' + sep) || isAbsolute(rel)
const missing = (error: unknown) =>
  (error as NodeJS.ErrnoException)?.code === 'ENOENT' ||
  (error as NodeJS.ErrnoException)?.code === 'ENOTDIR'

async function localPath(root: string, path: string) {
  const requested = resolve(root, path)
  const absolute = await realpath(requested).catch((error: unknown) => {
    // realpath fails before containment can be checked. Name only a path
    // inside the workspace, relative, so the agent can fix it.
    const rel = relative(root, requested)
    if (!missing(error)) throw error
    if (outside(rel))
      throw invalid('Site files must be inside this thread’s workspace.')
    throw invalid(
      `Site file not found in this chat’s workspace: ${rel.split(sep).join('/')}`,
    )
  })
  if (outside(relative(root, absolute)))
    throw invalid('Site files must be inside this thread’s workspace.')
  return absolute
}
async function readBounded(
  path: string,
  limit: number,
  /** Says which limit an oversized file is over. */
  tooLarge = 'Site file exceeds the upload limit or is not a regular file.',
): Promise<Buffer> {
  const file = await open(path, 'r')
  try {
    const stat = await file.stat()
    if (!stat.isFile())
      throw invalid(
        'Site file exceeds the upload limit or is not a regular file.',
      )
    if (stat.size > limit) throw invalid(tooLarge)
    const buffer = Buffer.alloc(Math.min(stat.size + 1, limit + 1))
    let used = 0
    while (used < buffer.length) {
      const { bytesRead } = await file.read(
        buffer,
        used,
        buffer.length - used,
        null,
      )
      if (!bytesRead) break
      used += bytesRead
    }
    if (used > limit || used > stat.size)
      throw invalid(SITE_FILE_CHANGED_MESSAGE)
    return buffer.subarray(0, used)
  } finally {
    await file.close()
  }
}
const unsafeAsset = (part: string) =>
  part.startsWith('.') ||
  /\.(?:pem|key|p12|pfx|map)$/i.test(part) ||
  part === 'node_modules'

/** A deployment's bundle: inline Worker code and cache, and its static files by hash. */
export type SiteBundle = {
  deployment: {
    runtime?: 'opennext'
    realtime?: true
    entrypoint: string
    compatibilityDate: string
    compatibilityFlags: string[]
    modules: {
      name: string
      type: 'esm' | 'text' | 'wasm'
      contentBase64: string
    }[]
    /** Asset rules inline; every other file by SHA-256 and size. */
    assets?: {
      path: string
      contentBase64?: string
      hash?: string
      size?: number
    }[]
    cache?: { key: string; contentBase64: string }[]
    spa: boolean
  }
  /** The static files' directory, relative to the workspace, for readSiteFiles. */
  assetsDirectory?: string
}

const relativeSlash = (root: string, path: string) =>
  relative(root, path).split(sep).join('/')

/**
 * Reads a deploy manifest and hashes its static files. Worker modules and
 * private cache records are read inline (SITE_MAX_INLINE_BYTES together);
 * each static file may be up to SITE_MAX_ASSET_BYTES, and there may be up to
 * SITE_MAX_ASSETS of them. Their bytes are read again, only where hosting
 * lacks them, by readSiteFiles.
 */
export async function bundleSiteFiles(
  cwd: string,
  manifestPath: string,
): Promise<SiteBundle> {
  const root = await realpath(cwd)
  const path = await localPath(root, manifestPath)
  let input: unknown
  try {
    input = JSON.parse((await readBounded(path, 512 * 1024)).toString('utf8'))
  } catch (error) {
    if (!(error instanceof SyntaxError)) throw error
    // The parser's message quotes the file; say only that it is not JSON.
    throw invalid('Invalid deploy manifest: the file is not valid JSON.')
  }
  const parsed = manifestSchema.safeParse(input)
  if (!parsed.success) throw invalid(manifestProblem(parsed.error, input))
  const manifest = parsed.data
  let remaining = SITE_MAX_INLINE_BYTES
  const read = async (file: string) => {
    const data = await readBounded(
      file,
      remaining,
      SITE_INLINE_TOO_LARGE_MESSAGE,
    )
    remaining -= data.length
    return data.toString('base64')
  }
  const modules = []
  for (const module of manifest.modules) {
    const file = await localPath(root, resolve(dirname(path), module.path))
    if (
      relative(root, file).split(/[\\/]/).some(unsafeAsset) ||
      !['.js', '.mjs', '.txt', '.json', '.html', '.wasm'].includes(
        extname(file),
      )
    )
      throw invalid(
        'Only built JS, text, JSON and WASM modules may be uploaded.',
      )
    modules.push({
      name: module.name,
      type: module.type,
      contentBase64: await read(file),
    })
  }
  let assets: SiteBundle['deployment']['assets']
  let assetsDirectory: string | undefined
  if (manifest.assetsDirectory !== undefined) {
    const directory = await localPath(
      root,
      resolve(dirname(path), manifest.assetsDirectory),
    )
    if (relative(root, directory).split(/[\\/]/).some(unsafeAsset))
      throw invalid(
        'Use a dedicated public build directory, not a hidden or private directory.',
      )
    assetsDirectory = relativeSlash(root, directory)
    const found: NonNullable<SiteBundle['deployment']['assets']> = []
    const walk = async (
      folder: string,
      prefix: string,
      depth = 0,
    ): Promise<void> => {
      if (depth > 20) throw invalid('Static assets are nested too deeply.')
      // Name order, like Cloud's bundler (`sorted(os.listdir())` in
      // web/src/server/desktop-cloud/sites-files.ts): readdir's order is the
      // filesystem's, so the same build could otherwise bundle differently.
      const entries = (await readdir(folder, { withFileTypes: true })).sort(
        (a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0),
      )
      for (const entry of entries) {
        if (unsafeAsset(entry.name) || entry.isSymbolicLink())
          throw invalid(
            'Assets must contain only public build output: no hidden files, source maps, private keys, dependencies, or symlinks.',
          )
        const file = await localPath(root, resolve(folder, entry.name))
        const assetPath = `${prefix}/${entry.name}`
        if (entry.isDirectory()) await walk(file, assetPath, depth + 1)
        else {
          if (found.length >= SITE_MAX_ASSETS)
            throw invalid(SITE_TOO_MANY_FILES_MESSAGE)
          if (isSiteAssetConfig(assetPath)) {
            found.push({ path: assetPath, contentBase64: await read(file) })
            continue
          }
          const data = await readBounded(
            file,
            SITE_MAX_ASSET_BYTES,
            siteFileTooLargeMessage(relativeSlash(root, file)),
          )
          found.push({
            path: assetPath,
            hash: sha256Hex(data),
            size: data.length,
          })
        }
      }
    }
    await walk(directory, '')
    assets = found
  }
  const cache = manifest.cache
    ? ([] as { key: string; contentBase64: string }[])
    : undefined
  for (const entry of manifest.cache ?? []) {
    const file = await localPath(root, resolve(dirname(path), entry.path))
    if (
      relative(root, file).split(/[\\/]/).some(unsafeAsset) ||
      extname(file) !== '.json'
    )
      throw invalid(
        'OpenNext cache entries must be dedicated private build JSON files.',
      )
    cache!.push({ key: entry.key, contentBase64: await read(file) })
  }
  return {
    deployment: {
      ...(manifest.runtime ? { runtime: manifest.runtime } : {}),
      ...(manifest.realtime ? { realtime: true as const } : {}),
      entrypoint: manifest.entrypoint,
      compatibilityDate: manifest.compatibilityDate,
      compatibilityFlags: manifest.compatibilityFlags ?? [],
      modules,
      ...(assets !== undefined ? { assets } : {}),
      ...(cache !== undefined ? { cache } : {}),
      spa: manifest.spa ?? false,
    },
    ...(assetsDirectory !== undefined ? { assetsDirectory } : {}),
  }
}

/**
 * The bytes of static files bundleSiteFiles listed, by their asset paths,
 * with the same refusals as its walk.
 */
export async function readSiteFiles(
  cwd: string,
  assetsDirectory: string,
  paths: readonly string[],
): Promise<{ path: string; contentBase64: string }[]> {
  const root = await realpath(cwd)
  const directory = await localPath(root, assetsDirectory)
  const files = []
  for (const assetPath of paths) {
    const parts = assetPath.split('/').slice(1)
    if (
      !assetPath.startsWith('/') ||
      parts.some((part) => !part || part === '..' || unsafeAsset(part))
    )
      throw invalid(
        'Assets must contain only public build output: no hidden files, source maps, private keys, dependencies, or symlinks.',
      )
    const expected = resolve(directory, ...parts)
    const file = await localPath(root, expected)
    // realpath resolves links; any difference means a link along the way.
    if (file !== expected)
      throw invalid(
        'Assets must contain only public build output: no hidden files, source maps, private keys, dependencies, or symlinks.',
      )
    const data = await readBounded(
      file,
      SITE_MAX_ASSET_BYTES,
      siteFileTooLargeMessage(relativeSlash(root, file)),
    )
    files.push({ path: assetPath, contentBase64: data.toString('base64') })
  }
  return files
}

/**
 * The whole deployment inline, as one request body: the form every Sites
 * backend accepts. Clients upload large sites in parts instead
 * (SitesClient); this remains for scripts and fixtures.
 */
export async function bundleSite(
  cwd: string,
  manifestPath: string,
): Promise<
  Omit<SiteBundle['deployment'], 'assets'> & {
    assets?: { path: string; contentBase64: string }[]
  }
> {
  const { deployment, assetsDirectory } = await bundleSiteFiles(
    cwd,
    manifestPath,
  )
  if (!deployment.assets || assetsDirectory === undefined) {
    const { assets: _none, ...code } = deployment
    return code
  }
  const files = new Map(
    (
      await readSiteFiles(
        cwd,
        assetsDirectory,
        deployment.assets.flatMap((asset) =>
          asset.hash !== undefined ? [asset.path] : [],
        ),
      )
    ).map((file) => [file.path, file.contentBase64]),
  )
  return {
    ...deployment,
    assets: deployment.assets.map((asset) => {
      if (asset.hash === undefined)
        return { path: asset.path, contentBase64: asset.contentBase64! }
      const contentBase64 = files.get(asset.path)!
      if (sha256Hex(Buffer.from(contentBase64, 'base64')) !== asset.hash)
        throw invalid(SITE_FILE_CHANGED_MESSAGE)
      return { path: asset.path, contentBase64 }
    }),
  }
}

export async function readSiteSecret(cwd: string, path: string) {
  const root = await realpath(cwd)
  const file = await localPath(root, path)
  const value = (await readBounded(file, 5120))
    .toString('utf8')
    .replace(/\r?\n$/, '')
  if (!value) throw invalid('Secret file is empty.')
  return value
}
