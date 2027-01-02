export * as ProjectIcon from "./icon.js"

import path from "path"
import { Context, Effect, Option, Schema } from "effect"
import type { PlatformError } from "effect/PlatformError"
import { and, asc, desc, eq, isNull, ne } from "drizzle-orm"
import { FSUtil } from "@opencode/util/fs-util"
import type { EffectDrizzleSqlite } from "../database/drizzle.js"
import type { Photon } from "../image/photon.js"
import type { KV } from "../kv.js"
import { ProjectTable, visibleProject } from "./sql.js"
import { ProjectSchema } from "./schema.js"
import { WorktreeTable } from "../worktree/sql.js"

export const DISCOVERY_VERSION = 2

export type RasterResizer = Effect.Success<typeof Photon.make>

export interface DiscoveredIcon {
  readonly path: string
  readonly url: string
}

const defaultResizer = Effect.runSync(
  Effect.cached(
    Effect.tryPromise(async () => {
      const { Photon } = await import("../image/photon.js")
      return Photon.make
    }).pipe(
      Effect.flatten,
      Effect.orElseSucceed(() => undefined),
    ),
  ),
)

export const Resizer = Context.Reference<Effect.Effect<RasterResizer | undefined>>("@opencode/ProjectIcon/Resizer", {
  defaultValue: () => defaultResizer,
})

const DISCOVERY_VERSION_KEY = "project.icon.discovery_version"
const MAX_DATA_URL_BYTES = 64 * 1024
const MAX_MANIFEST_BYTES = 64 * 1024
const MAX_SVG_BYTES = 64 * 1024
const MAX_RASTER_BYTES = 8 * 1024 * 1024
const MAX_RASTER_SIDE = 4096
const MAX_WALK_DEPTH = 4
const MAX_WALK_DIRS = 400
const MAX_WALK_ENTRIES = 8000
const MAX_DIR_ENTRIES = 128
const MAX_COMPOSER_LAYERS = 32
const COMPOSER_CANVAS = 128
const COMPOSER_SOURCE_CANVAS = 1024
const SVG_DATA_PREFIX = "data:image/svg+xml;base64,"
const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])

const IMAGES = new Set([".svg", ".png", ".ico", ".jpg", ".jpeg", ".webp"])
const RASTERS = new Set([".png", ".jpg", ".jpeg", ".webp"])
const COMPOSER_ASSETS = new Set([".svg", ".png", ".jpg", ".jpeg"])
const ICNS_ORDER = ["ic07", "ic13", "ic08", "ic12", "ic14", "ic09", "ic11", "ic10"] as const

const SKIP_DIRS = new Set([
  "node_modules",
  "target",
  "dist",
  "out",
  "build",
  "DerivedData",
  "Pods",
  "vendor",
  "third_party",
  "artifacts",
  "examples",
  "fixtures",
  "test",
  "tests",
  "coverage",
  "tmp",
  "research",
  "tools",
])

const APP_ICON_DIRS = new Set(["src-tauri/icons", "resources", "icons", "extension/icons", "packaging"])

const ASSET_PARENTS = new Set([
  "",
  "public",
  "static",
  "assets",
  "icons",
  "packaging",
  "resources",
  "art",
  "app",
  "site",
  "web",
  "website",
])

type CandidateKind = "appiconset" | "composer" | "icns" | "windows" | "file"

interface Candidate {
  readonly rel: string
  readonly kind: CandidateKind
  readonly tier: number
  readonly subtier: number
  readonly depth: number
  readonly named: boolean
}

interface ScanState {
  complete: boolean
}

interface ScanResult {
  readonly image?: DiscoveredIcon
  readonly complete: boolean
}

// Direct probes for paths the walk skips (`build/`), non-standard names, or standard iOS/macOS catalogs that a busy tree shouldn't hide.
const FIXED_PROBES: ReadonlyArray<{
  readonly rel: string
  readonly kind: CandidateKind
  readonly tier: number
  readonly subtier: number
}> = [
  { rel: "Assets.xcassets/AppIcon.appiconset", kind: "appiconset", tier: 0, subtier: 0 },
  { rel: "ios/App/Assets.xcassets/AppIcon.appiconset", kind: "appiconset", tier: 0, subtier: 0 },
  { rel: "build/icon.icns", kind: "icns", tier: 0, subtier: 2 },
  { rel: "build/icon.svg", kind: "file", tier: 0, subtier: 3 },
  { rel: "build/icon.png", kind: "file", tier: 0, subtier: 4 },
  { rel: "src-tauri/icons/128x128@2x.png", kind: "file", tier: 0, subtier: 4 },
  { rel: "resources/windows", kind: "windows", tier: 0, subtier: 5 },
]

const ComposerOrientation = Schema.Struct({
  start: Schema.optional(Schema.Struct({ x: Schema.optional(Schema.Number), y: Schema.optional(Schema.Number) })),
  stop: Schema.optional(Schema.Struct({ x: Schema.optional(Schema.Number), y: Schema.optional(Schema.Number) })),
})

const ComposerFill = Schema.Struct({
  solid: Schema.optional(Schema.String),
  "automatic-gradient": Schema.optional(Schema.String),
  "linear-gradient": Schema.optional(Schema.Array(Schema.String)),
  orientation: Schema.optional(ComposerOrientation),
})

type ComposerFillObject = typeof ComposerFill.Type

// Icon Composer manifests also use keyword strings like "automatic", "none", "system-light", "system-dark".
const ComposerFillValue = Schema.Union([ComposerFill, Schema.String])
type ComposerFillValueType = typeof ComposerFillValue.Type

const ComposerFillSpec = Schema.Struct({
  appearance: Schema.optional(Schema.String),
  value: Schema.optional(ComposerFillValue),
})

const ComposerStringSpec = Schema.Struct({
  appearance: Schema.optional(Schema.String),
  value: Schema.optional(Schema.String),
})

const ComposerBoolSpec = Schema.Struct({
  appearance: Schema.optional(Schema.String),
  value: Schema.optional(Schema.Boolean),
})

const ComposerLayer = Schema.Struct({
  "image-name": Schema.optional(Schema.String),
  "image-name-specializations": Schema.optional(Schema.Array(ComposerStringSpec)),
  hidden: Schema.optional(Schema.Boolean),
  "hidden-specializations": Schema.optional(Schema.Array(ComposerBoolSpec)),
  fill: Schema.optional(ComposerFillValue),
  "fill-specializations": Schema.optional(Schema.Array(ComposerFillSpec)),
  position: Schema.optional(
    Schema.Struct({
      scale: Schema.optional(Schema.Number),
      "translation-in-points": Schema.optional(Schema.Array(Schema.Number)),
    }),
  ),
})

const composerManifest = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      groups: Schema.Array(
        Schema.Struct({
          hidden: Schema.optional(Schema.Boolean),
          "hidden-specializations": Schema.optional(Schema.Array(ComposerBoolSpec)),
          layers: Schema.optional(Schema.Array(ComposerLayer)),
        }),
      ),
      fill: Schema.optional(ComposerFillValue),
      "fill-specializations": Schema.optional(Schema.Array(ComposerFillSpec)),
    }),
  ),
)

export const refresh = Effect.fn("ProjectIcon.refresh")(function* (
  fs: FSUtil.Interface,
  db: EffectDrizzleSqlite.EffectSQLiteDatabase,
  id: ProjectSchema.ID,
  directory?: string,
) {
  const project = yield* db.select().from(ProjectTable).where(eq(ProjectTable.id, id)).get()
  if (!project || id === ProjectSchema.ID.global) return
  // Probe canonical first so concurrent sessions in linked worktrees never ping-pong icon_url.
  // When canonical has no icon, fall back to the project's other known checkouts in a stable
  // order (oldest first), so loading a checkout without an icon never clears one another
  // checkout provides. The active directory joins the list even before it is recorded.
  const primary = yield* scan(fs, project.worktree)
  let image = primary.image
  let complete = primary.complete
  if (!image) {
    const known = yield* db
      .select({ directory: WorktreeTable.directory })
      .from(WorktreeTable)
      .where(eq(WorktreeTable.project_id, id))
      .orderBy(asc(WorktreeTable.time_created), asc(WorktreeTable.directory))
      .all()
    const candidates = [...known.map((row) => row.directory), ...(directory ? [directory] : [])].filter(
      (candidate, index, all) => candidate !== project.worktree && all.indexOf(candidate) === index,
    )
    for (const candidate of candidates) {
      // Without a stored icon only the active checkout is probed, as before; scanning every
      // known checkout on each resolve would tax projects that simply have no icon.
      if (!project.icon_url && candidate !== directory) continue
      // A checkout that is gone cannot provide an icon and must not block clearing a stale one.
      if (!(yield* fs.exists(candidate).pipe(Effect.orElseSucceed(() => true)))) continue
      const result = yield* scan(fs, candidate)
      complete = complete && result.complete
      if (result.image) {
        image = result.image
        break
      }
    }
  }
  if (!image) {
    if (!project.icon_url || project.icon_url_override) return
    if (!complete) return
    return yield* db.update(ProjectTable).set({ icon_url: null }).where(eq(ProjectTable.id, id)).returning().get()
  }
  if (project.icon_url === image.url) return
  return yield* db.update(ProjectTable).set({ icon_url: image.url }).where(eq(ProjectTable.id, id)).returning().get()
})

// ProjectTable does not store a local-host flag; non-local/remote worktree paths fail realPath
// with `complete: false`, so refreshStale skips them without clearing their stored icon_url.
export const refreshStale = Effect.fn("ProjectIcon.refreshStale")(function* (
  fs: FSUtil.Interface,
  db: EffectDrizzleSqlite.EffectSQLiteDatabase,
  kv: KV.Interface,
  onUpdated: (row: typeof ProjectTable.$inferSelect) => Effect.Effect<void>,
) {
  if ((yield* kv.get(DISCOVERY_VERSION_KEY)) === DISCOVERY_VERSION) return false
  const rows = yield* db
    .select({ id: ProjectTable.id })
    .from(ProjectTable)
    .where(and(visibleProject, isNull(ProjectTable.time_archived), ne(ProjectTable.id, ProjectSchema.ID.global)))
    .orderBy(desc(ProjectTable.time_active), asc(ProjectTable.id))
    .all()
    .pipe(Effect.orDie)
  yield* Effect.forEach(
    rows,
    (item) =>
      refresh(fs, db, item.id).pipe(
        Effect.flatMap((row) => (row ? onUpdated(row) : Effect.void)),
        Effect.ignoreCause,
      ),
    { concurrency: 4, discard: true },
  )
  yield* kv.set(DISCOVERY_VERSION_KEY, DISCOVERY_VERSION)
  return true
})

export const discover = (fs: FSUtil.Interface, directory: string) =>
  scan(fs, directory).pipe(Effect.map((result) => result.image))

const scan = Effect.fn("ProjectIcon.discover")(function* (fs: FSUtil.Interface, directory: string) {
  const root = yield* fs.realPath(directory).pipe(Effect.orElseSucceed(() => undefined))
  if (!root) return { complete: false } satisfies ScanResult
  const rootEntries = yield* fs.readDirectoryEntries(root).pipe(Effect.orElseSucceed(() => undefined))
  if (!rootEntries) return { complete: false } satisfies ScanResult
  const state: ScanState = { complete: true }
  const candidates = yield* collectCandidates(fs, root, rootEntries, path.basename(root).toLowerCase(), state)
  for (const item of candidates) {
    const target = yield* resolveContained(fs, root, path.join(root, item.rel), state)
    if (!target) continue
    if (item.kind === "composer") {
      const rendered = yield* loadComposer(fs, root, target, state)
      if (rendered) return { image: rendered, complete: state.complete } satisfies ScanResult
      continue
    }
    if (item.kind === "icns") {
      const rendered = yield* loadIcns(fs, root, target, state)
      if (rendered) return { image: rendered, complete: state.complete } satisfies ScanResult
      continue
    }
    if (item.kind === "appiconset" || item.kind === "windows") {
      const rendered = yield* loadDirectoryIcons(fs, root, target, item.kind === "windows", state)
      if (rendered) return { image: rendered, complete: state.complete } satisfies ScanResult
      continue
    }
    const rendered = yield* loadResolvedImage(fs, target, IMAGES, MAX_DATA_URL_BYTES, state)
    if (rendered) return { image: { path: path.relative(root, target), url: rendered }, complete: state.complete }
  }
  return { complete: state.complete } satisfies ScanResult
})

const markIncomplete = (state: ScanState) => () => {
  state.complete = false
  return undefined
}

const isNotFound = (error: PlatformError) => error.reason._tag === "NotFound"

const resolveContained = Effect.fnUntraced(function* (
  fs: FSUtil.Interface,
  container: string,
  target: string,
  state: ScanState,
) {
  const resolved = yield* fs.realPath(target).pipe(
    Effect.catch((error) => {
      if (!isNotFound(error)) state.complete = false
      return Effect.succeed(undefined)
    }),
  )
  if (!resolved || resolved === container || !FSUtil.contains(container, resolved)) return undefined
  return resolved
})

const collectCandidates = Effect.fnUntraced(function* (
  fs: FSUtil.Interface,
  root: string,
  rootEntries: ReadonlyArray<{ readonly name: string; readonly type: string }>,
  repoName: string,
  state: ScanState,
) {
  const byRel = new Map<string, Candidate>()
  const add = (rel: string, kind: CandidateKind, tier: number, subtier: number) => {
    const normalized = rel.split(path.sep).join("/")
    const depth = normalized.split("/").length
    const next: Candidate = { rel: normalized, kind, tier, subtier, depth, named: isNamed(normalized, repoName) }
    const existing = byRel.get(normalized)
    if (!existing || compareCandidate(next, existing) < 0) byRel.set(normalized, next)
  }

  for (const probe of FIXED_PROBES) {
    const exists = yield* fs.exists(path.join(root, probe.rel)).pipe(
      Effect.catch(() => {
        state.complete = false
        return Effect.succeed(false)
      }),
    )
    if (exists) add(probe.rel, probe.kind, probe.tier, probe.subtier)
  }

  // Breadth-first traversal bounded by both opened directories and total entries scanned.
  // Any truncation marks `state.complete = false` so `refresh` never clears a stored `icon_url`.
  const queue: Array<{
    readonly dir: string
    readonly rel: string
    readonly depth: number
    readonly entries?: ReadonlyArray<{ readonly name: string; readonly type: string }>
  }> = [{ dir: root, rel: "", depth: 0, entries: rootEntries }]
  let dirsVisited = 0
  let entriesVisited = 0
  let head = 0
  for (; head < queue.length; head++) {
    if (dirsVisited >= MAX_WALK_DIRS || entriesVisited >= MAX_WALK_ENTRIES) {
      state.complete = false
      break
    }
    dirsVisited++
    const current = queue[head]
    const entries =
      current.entries ?? (yield* fs.readDirectoryEntries(current.dir).pipe(Effect.orElseSucceed(markIncomplete(state))))
    if (!entries) continue
    // A nested repository (or worktree, whose `.git` is a file) is a separate project: its icons are not ours.
    if (current.depth > 0 && entries.some((entry) => entry.name === ".git")) continue
    const sorted = entries.toSorted((a, b) => a.name.localeCompare(b.name))
    const relDir = current.rel.toLowerCase()
    const parentName = relDir ? path.posix.basename(relDir) : ""
    for (const entry of sorted) {
      if (entriesVisited >= MAX_WALK_ENTRIES) {
        state.complete = false
        break
      }
      entriesVisited++
      if (entry.name.startsWith(".")) continue
      const rel = current.rel ? `${current.rel}/${entry.name}` : entry.name
      const childDepth = current.depth + 1
      const lower = entry.name.toLowerCase()
      if (entry.type === "Directory") {
        if (lower.endsWith(".appiconset")) {
          add(rel, "appiconset", 0, 0)
          continue
        }
        if (lower.endsWith(".icon")) {
          add(rel, "composer", 0, 1)
          continue
        }
        if (childDepth < MAX_WALK_DEPTH && !SKIP_DIRS.has(entry.name)) {
          queue.push({ dir: path.join(current.dir, entry.name), rel, depth: childDepth })
        }
        continue
      }
      if (entry.type !== "File" && entry.type !== "SymbolicLink") continue
      const classified = classifyWalkedFile(lower, relDir, parentName)
      if (classified) add(rel, classified.kind, classified.tier, classified.subtier)
    }
  }

  return Array.from(byRel.values()).toSorted(compareCandidate)
})

function classifyWalkedFile(
  lower: string,
  relDir: string,
  parentName: string,
): { readonly kind: CandidateKind; readonly tier: number; readonly subtier: number } | undefined {
  if (lower.endsWith(".icns")) return { kind: "icns", tier: 0, subtier: 2 }
  if (lower === "app-icon.svg") return { kind: "file", tier: 0, subtier: 3 }
  if (lower === "app-icon.png") return { kind: "file", tier: 0, subtier: 4 }
  if (APP_ICON_DIRS.has(relDir)) {
    if (lower === "icon.svg") return { kind: "file", tier: 0, subtier: 3 }
    if (lower === "icon.png") return { kind: "file", tier: 0, subtier: 4 }
  }
  if (lower === "apple-touch-icon.png") return { kind: "file", tier: 1, subtier: 0 }
  if (lower === "favicon.svg") return { kind: "file", tier: 2, subtier: 0 }
  if (lower === "favicon.png") return { kind: "file", tier: 3, subtier: 0 }
  if (lower === "favicon.ico") return { kind: "file", tier: 3, subtier: 2 }
  if (!ASSET_PARENTS.has(parentName)) return undefined
  if (lower === "icon.svg") return { kind: "file", tier: 2, subtier: 1 }
  if (lower === "icon.png") return { kind: "file", tier: 3, subtier: 1 }
  if (lower === "logo.svg") return { kind: "file", tier: 4, subtier: 0 }
  if (lower === "logo.png") return { kind: "file", tier: 4, subtier: 1 }
  return undefined
}

function compareCandidate(a: Candidate, b: Candidate) {
  const aGroup = a.tier === 0 ? 0 : 1
  const bGroup = b.tier === 0 ? 0 : 1
  if (aGroup !== bGroup) return aGroup - bGroup
  // Depth beats tier within web icons (so root favicon.svg beats nested site/public/apple-touch-icon.png),
  // while apple-touch-icon still wins within the same depth.
  if (a.depth !== b.depth) return a.depth - b.depth
  if (a.tier !== b.tier) return a.tier - b.tier
  if (a.named !== b.named) return a.named ? -1 : 1
  if (a.subtier !== b.subtier) return a.subtier - b.subtier
  return a.rel.localeCompare(b.rel)
}

function isNamed(rel: string, repoName: string) {
  if (repoName.length < 2) return false
  return rel
    .toLowerCase()
    .split("/")
    .slice(-3)
    .some((segment) => segment.includes(repoName))
}

const loadDirectoryIcons = Effect.fnUntraced(function* (
  fs: FSUtil.Interface,
  root: string,
  dir: string,
  windows: boolean,
  state: ScanState,
) {
  const entries = yield* fs.readDirectoryEntries(dir).pipe(Effect.orElseSucceed(markIncomplete(state)))
  if (!entries) return undefined
  const rank = (file: string) => {
    if (windows) return Math.abs(Number(file.match(/^icon-(\d+)\.png$/i)?.[1]) - 128)
    if (/128|256/.test(file)) return 0
    if (/512|64/.test(file)) return 1
    return 2
  }
  const files = entries
    .flatMap((entry) => {
      if (entry.type !== "File" && entry.type !== "SymbolicLink") return []
      const ok = windows ? /^icon-\d+\.png$/i.test(entry.name) : IMAGES.has(path.extname(entry.name).toLowerCase())
      return ok ? [entry.name] : []
    })
    .toSorted()
    .toSorted((a, b) => rank(a) - rank(b))
    .slice(0, MAX_DIR_ENTRIES)
  for (const name of files) {
    const resolved = yield* resolveContained(fs, dir, path.join(dir, name), state)
    if (!resolved) continue
    const rendered = yield* loadResolvedImage(fs, resolved, IMAGES, MAX_DATA_URL_BYTES, state)
    if (rendered) return { path: path.relative(root, resolved), url: rendered }
  }
  return undefined
})

const loadIcns = Effect.fnUntraced(function* (fs: FSUtil.Interface, root: string, file: string, state: ScanState) {
  const raw = yield* readResolvedFile(fs, file, MAX_RASTER_BYTES, state)
  if (!raw) return undefined
  const extracted = extractIcnsPng(raw, MAX_DATA_URL_BYTES)
  if (!extracted) return undefined
  const url = yield* fitImageBytes(file, ".png", "image/png", extracted, MAX_DATA_URL_BYTES, state)
  return url ? { path: path.relative(root, file), url } : undefined
})

function extractIcnsPng(bytes: Buffer, maxDataUrlBytes: number): Buffer | undefined {
  if (bytes.byteLength < 8 || bytes.subarray(0, 4).toString("ascii") !== "icns") return undefined
  const declared = bytes.readUInt32BE(4)
  if (declared < 8) return undefined
  const end = Math.min(bytes.byteLength, declared)
  const chunks = new Map<string, Buffer>()
  let offset = 8
  while (offset + 8 <= end) {
    const type = bytes.subarray(offset, offset + 4).toString("ascii")
    const length = bytes.readUInt32BE(offset + 4)
    if (length < 8 || offset + length > end) break
    const payload = bytes.subarray(offset + 8, offset + length)
    const dims = pngDimensions(payload)
    if (dims && dims.width <= MAX_RASTER_SIDE && dims.height <= MAX_RASTER_SIDE && !chunks.has(type)) {
      chunks.set(type, payload)
    }
    offset += length
  }
  if (!chunks.size) return undefined
  const maxRawBytes = Math.floor(((maxDataUrlBytes - "data:image/png;base64,".length) * 3) / 4)
  const ordered = ICNS_ORDER.map((tag) => chunks.get(tag)).filter((payload): payload is Buffer => payload !== undefined)
  return ordered.find((payload) => payload.byteLength <= maxRawBytes) ?? ordered[0] ?? chunks.values().next().value
}

interface ParsedFill {
  readonly colors: ReadonlyArray<string>
  readonly x1: number
  readonly y1: number
  readonly x2: number
  readonly y2: number
}

interface Dimensions {
  readonly width: number
  readonly height: number
}

interface ComposerLayerGeometry {
  readonly file: string
  readonly origDims?: Dimensions
  readonly scale: number
  readonly tx: number
  readonly ty: number
  readonly fill?: ParsedFill
}

interface LoadedComposerLayer extends ComposerLayerGeometry {
  readonly ext: string
  readonly mime: string
  readonly bytes: Buffer
}

interface PreparedComposerLayer extends ComposerLayerGeometry {
  readonly url: string
}

const loadComposer = Effect.fnUntraced(function* (
  fs: FSUtil.Interface,
  root: string,
  bundle: string,
  state: ScanState,
) {
  const manifestPath = yield* resolveContained(fs, bundle, path.join(bundle, "icon.json"), state)
  if (!manifestPath || path.extname(manifestPath).toLowerCase() !== ".json") return undefined
  const manifest = yield* readResolvedFile(fs, manifestPath, MAX_MANIFEST_BYTES, state)
  if (!manifest) return undefined
  const config = Option.getOrUndefined(composerManifest(manifest.toString("utf8")))
  if (!config) return undefined

  const rawLayers = config.groups.flatMap((group) => {
    if (isHidden(group.hidden, group["hidden-specializations"])) return []
    return (group.layers ?? []).flatMap((layer) => {
      if (isHidden(layer.hidden, layer["hidden-specializations"])) return []
      const imageName = pickSpecialization(layer["image-name"], layer["image-name-specializations"])
      if (!imageName || imageName.includes("\u0000")) return []
      return [{ imageName, layer }]
    })
  })
  if (!rawLayers.length || rawLayers.length > MAX_COMPOSER_LAYERS) return undefined

  const rootFill = parseComposerFill(pickFill(config.fill, config["fill-specializations"]))
  const loaded: LoadedComposerLayer[] = []
  for (const { imageName, layer } of rawLayers) {
    const resolved = yield* resolveContained(fs, bundle, path.join(bundle, "Assets", imageName), state)
    if (!resolved) return undefined
    const ext = path.extname(resolved).toLowerCase()
    if (!COMPOSER_ASSETS.has(ext)) return undefined
    const bytes = yield* readResolvedFile(fs, resolved, ext === ".svg" ? MAX_SVG_BYTES : MAX_RASTER_BYTES, state)
    if (!bytes) return undefined
    const mime = mimeFor(resolved)
    const rawScale = layer.position?.scale
    const rawTranslation = layer.position?.["translation-in-points"]
    loaded.push({
      file: resolved,
      ext,
      mime,
      bytes,
      origDims: mime === "image/png" ? pngDimensions(bytes) : undefined,
      scale: typeof rawScale === "number" && Number.isFinite(rawScale) ? clamp(rawScale, 0.01, 16) : 1,
      tx:
        typeof rawTranslation?.[0] === "number" && Number.isFinite(rawTranslation[0])
          ? clamp(rawTranslation[0], -2048, 2048)
          : 0,
      ty:
        typeof rawTranslation?.[1] === "number" && Number.isFinite(rawTranslation[1])
          ? clamp(rawTranslation[1], -2048, 2048)
          : 0,
      fill: parseComposerFill(pickFill(layer.fill, layer["fill-specializations"])),
    })
  }

  const primaryPath = path.relative(root, loaded[0].file)
  const firstRect = composerLayerRect(loaded[0].origDims, loaded[0].scale, loaded[0].tx, loaded[0].ty)
  if (loaded.length === 1 && !rootFill && !loaded[0].fill && isDefaultComposerRect(firstRect)) {
    const only = loaded[0]
    const fitted = yield* fitImageBytes(only.file, only.ext, only.mime, only.bytes, MAX_DATA_URL_BYTES, state)
    return fitted ? { path: primaryPath, url: fitted } : undefined
  }

  // Reserve outer SVG budget before resizing rasters so multi-layer wrappers fit under MAX_DATA_URL_BYTES.
  const maxInnerSvgBytes = Math.floor(((MAX_DATA_URL_BYTES - SVG_DATA_PREFIX.length) * 3) / 4)
  const gradientOverhead = (fill: ParsedFill | undefined) =>
    fill && fill.colors.length > 1 ? 80 + fill.colors.length * 64 : 0
  const overhead =
    160 + gradientOverhead(rootFill) + loaded.reduce((sum, item) => sum + 320 + gradientOverhead(item.fill), 0)
  const svgLayerUrlBytes = loaded.reduce(
    (sum, item) => (item.ext === ".svg" ? sum + SVG_DATA_PREFIX.length + base64Length(item.bytes.byteLength) : sum),
    0,
  )
  const rasterCount = loaded.filter((item) => item.ext !== ".svg").length
  const rasterBudget = rasterCount > 0 ? Math.floor((maxInnerSvgBytes - overhead - svgLayerUrlBytes) / rasterCount) : 0

  const prepared: PreparedComposerLayer[] = []
  for (const item of loaded) {
    const url =
      item.ext === ".svg"
        ? dataURL(item.mime, item.bytes)
        : yield* fitImageBytes(item.file, item.ext, item.mime, item.bytes, rasterBudget, state)
    if (!url) return undefined
    prepared.push({
      file: item.file,
      origDims: item.origDims,
      scale: item.scale,
      tx: item.tx,
      ty: item.ty,
      fill: item.fill,
      url,
    })
  }

  const wrapped = renderComposerSvg(prepared, rootFill)
  if (wrapped.length <= MAX_DATA_URL_BYTES) return { path: primaryPath, url: wrapped }
  return undefined
})

function pickSpecialization<T>(
  direct: T | undefined,
  specs: ReadonlyArray<{ readonly appearance?: string; readonly value?: T }> | undefined,
): T | undefined {
  if (direct !== undefined) return direct
  if (!specs?.length) return undefined
  return (
    specs.find((entry) => entry.appearance === undefined && entry.value !== undefined) ??
    specs.find((entry) => entry.value !== undefined)
  )?.value
}

function isHidden(
  direct: boolean | undefined,
  specs: ReadonlyArray<{ readonly appearance?: string; readonly value?: boolean }> | undefined,
) {
  if (direct !== undefined) return direct
  return specs?.find((entry) => entry.appearance === undefined)?.value === true
}

function pickFill(
  direct: ComposerFillValueType | undefined,
  specs: ReadonlyArray<{ readonly appearance?: string; readonly value?: ComposerFillValueType }> | undefined,
): ComposerFillObject | undefined {
  if (direct !== undefined) return typeof direct === "string" ? undefined : direct
  if (!specs?.length) return undefined
  const objects = specs.filter(
    (entry): entry is { readonly appearance?: string; readonly value: ComposerFillObject } =>
      entry.value !== undefined && typeof entry.value !== "string",
  )
  return (objects.find((entry) => entry.appearance === undefined) ?? objects[0])?.value
}

function parseComposerColor(raw: string): string | undefined {
  const match = /^(gray|extended-gray|srgb|extended-srgb|display-p3):([^:]+)$/.exec(raw.trim())
  if (!match) return undefined
  const space = match[1]
  const parts = match[2].split(",").map((part) => part.trim())
  if (parts.some((part) => !part)) return undefined
  const values = parts.map(Number)
  const isGray = space === "gray" || space === "extended-gray"
  const expected = isGray ? 2 : 4
  if (values.length !== expected || values.some((n) => !Number.isFinite(n) || n < -2 || n > 4)) return undefined
  const rgb = (isGray ? [values[0], values[0], values[0]] : values.slice(0, 3)).map((n) => fmtNum(clamp(n, 0, 1)))
  const alpha = fmtNum(clamp(values[expected - 1], 0, 1))
  const cssSpace = space === "display-p3" ? "display-p3" : "srgb"
  return `color(${cssSpace} ${rgb.join(" ")} / ${alpha})`
}

function parseComposerFill(fill: ComposerFillObject | undefined): ParsedFill | undefined {
  if (!fill) return undefined
  const single = fill.solid ?? fill["automatic-gradient"]
  const raw = single ? [single] : (fill["linear-gradient"] ?? [])
  if (!raw.length) return undefined
  const colors = raw.map(parseComposerColor)
  if (colors.some((color): color is undefined => color === undefined)) return undefined
  const start = fill.orientation?.start
  const stop = fill.orientation?.stop
  const coord = (value: number | undefined, fallback: number) =>
    typeof value === "number" && Number.isFinite(value) ? clamp(value, -4, 4) : fallback
  return {
    colors: colors as string[],
    x1: coord(start?.x, 0.5),
    y1: coord(start?.y, 0),
    x2: coord(stop?.x, 0.5),
    y2: coord(stop?.y, 1),
  }
}

// Icon Composer uses a 1024-pt top-down canvas (+x right, +y down). Rasters authored at >=256 px use their
// natural pixel dimensions directly; smaller rasters fit proportionally to 1024 so tiny images remain visible.
function composerLayerRect(origDims: Dimensions | undefined, scale: number, tx: number, ty: number) {
  const fit = origDims
    ? Math.max(origDims.width, origDims.height) >= 256
      ? 1
      : COMPOSER_SOURCE_CANVAS / Math.max(origDims.width, origDims.height)
    : 1
  const baseW = origDims ? origDims.width * fit : COMPOSER_SOURCE_CANVAS
  const baseH = origDims ? origDims.height * fit : COMPOSER_SOURCE_CANVAS
  const k = COMPOSER_CANVAS / COMPOSER_SOURCE_CANVAS
  const w = clamp(baseW * scale * k, 1, COMPOSER_CANVAS * 4)
  const h = clamp(baseH * scale * k, 1, COMPOSER_CANVAS * 4)
  return {
    x: (COMPOSER_CANVAS - w) / 2 + tx * k,
    y: (COMPOSER_CANVAS - h) / 2 + ty * k,
    w,
    h,
  }
}

function isDefaultComposerRect(rect: {
  readonly x: number
  readonly y: number
  readonly w: number
  readonly h: number
}) {
  return (
    Math.abs(rect.x) < 1e-3 &&
    Math.abs(rect.y) < 1e-3 &&
    Math.abs(rect.w - COMPOSER_CANVAS) < 1e-3 &&
    Math.abs(rect.h - COMPOSER_CANVAS) < 1e-3
  )
}

function gradientMarkup(id: string, fill: ParsedFill) {
  const stops = fill.colors
    .map(
      (color, index) =>
        `<stop offset="${fmtNum(index / (fill.colors.length - 1))}" stop-color="${escapeXmlAttr(color)}"/>`,
    )
    .join("")
  const vertical =
    Math.abs(fill.x1 - 0.5) < 1e-4 &&
    Math.abs(fill.y1) < 1e-4 &&
    Math.abs(fill.x2 - 0.5) < 1e-4 &&
    Math.abs(fill.y2 - 1) < 1e-4
  const coords = vertical
    ? `x2="0" y2="1"`
    : `x1="${fmtNum(fill.x1)}" y1="${fmtNum(fill.y1)}" x2="${fmtNum(fill.x2)}" y2="${fmtNum(fill.y2)}"`
  return `<linearGradient id="${escapeXmlAttr(id)}" ${coords}>${stops}</linearGradient>`
}

function renderComposerSvg(layers: ReadonlyArray<PreparedComposerLayer>, rootFill: ParsedFill | undefined) {
  const defs: string[] = []
  const body: string[] = []
  if (rootFill) {
    // Intentionally omit rx="28" so every client clips the square icon to its own native corner curve.
    if (rootFill.colors.length > 1) {
      defs.push(gradientMarkup("bg", rootFill))
      body.push(`<rect width="128" height="128" fill="url(#bg)"/>`)
    } else {
      body.push(`<rect width="128" height="128" fill="${escapeXmlAttr(rootFill.colors[0])}"/>`)
    }
  }
  // Icon Composer lists groups/layers front-to-back (topmost first); SVG paints back-to-front.
  // Embed each layer as an <image> so its content remains in an inert image document.
  layers.toReversed().forEach((layer, index) => {
    const rect = composerLayerRect(layer.origDims, layer.scale, layer.tx, layer.ty)
    const pos = isDefaultComposerRect(rect)
      ? `width="128" height="128"`
      : `x="${fmtNum(rect.x)}" y="${fmtNum(rect.y)}" width="${fmtNum(rect.w)}" height="${fmtNum(rect.h)}"`
    const image = `<image ${pos} href="${escapeXmlAttr(layer.url)}"/>`
    if (!layer.fill) {
      body.push(image)
      return
    }
    const maskId = `m${index}`
    defs.push(
      `<mask id="${maskId}" maskUnits="userSpaceOnUse" x="0" y="0" width="128" height="128" mask-type="alpha" style="mask-type:alpha">${image}</mask>`,
    )
    if (layer.fill.colors.length > 1) {
      const gradId = `f${index}`
      defs.push(gradientMarkup(gradId, layer.fill))
      body.push(`<rect width="128" height="128" fill="url(#${gradId})" mask="url(#${maskId})"/>`)
      return
    }
    body.push(`<rect width="128" height="128" fill="${escapeXmlAttr(layer.fill.colors[0])}" mask="url(#${maskId})"/>`)
  })
  const defsTag = defs.length ? `<defs>${defs.join("")}</defs>` : ""
  return dataURL(
    "image/svg+xml",
    Buffer.from(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">${defsTag}${body.join("")}</svg>`),
  )
}

const loadResolvedImage = Effect.fnUntraced(function* (
  fs: FSUtil.Interface,
  file: string,
  extensions: ReadonlySet<string>,
  maxUrlBytes: number,
  state: ScanState,
) {
  const ext = path.extname(file).toLowerCase()
  if (!extensions.has(ext)) return undefined
  const bytes = yield* readResolvedFile(fs, file, RASTERS.has(ext) ? MAX_RASTER_BYTES : MAX_SVG_BYTES, state)
  if (!bytes) return undefined
  return yield* fitImageBytes(file, ext, mimeFor(file), bytes, maxUrlBytes, state)
})

const fitImageBytes = Effect.fnUntraced(function* (
  file: string,
  ext: string,
  mime: string,
  bytes: Buffer,
  maxUrlBytes: number,
  state: ScanState,
) {
  const direct = dataURL(mime, bytes)
  if (direct.length <= maxUrlBytes) return direct
  if (!RASTERS.has(ext)) return undefined
  const prefix = `data:${mime};base64,`
  const resized = yield* resizeRaster(file, mime, bytes, maxUrlBytes - prefix.length)
  if (resized._tag === "Unavailable") {
    state.complete = false
    return undefined
  }
  if (resized._tag === "Rejected") return undefined
  const url = `data:${resized.mime};base64,${resized.base64}`
  return url.length <= maxUrlBytes ? url : undefined
})

const readResolvedFile = Effect.fnUntraced(function* (
  fs: FSUtil.Interface,
  file: string,
  maxBytes: number,
  state: ScanState,
) {
  const info = yield* fs.stat(file).pipe(Effect.orElseSucceed(markIncomplete(state)))
  if (!info || info.type !== "File" || !Number(info.size) || Number(info.size) > maxBytes) return undefined
  const bytes = yield* fs.readFile(file).pipe(Effect.orElseSucceed(markIncomplete(state)))
  if (!bytes || !bytes.byteLength || bytes.byteLength > maxBytes) return undefined
  return Buffer.from(bytes)
})

type ResizeOutcome =
  | { readonly _tag: "Ok"; readonly mime: string; readonly base64: string }
  | { readonly _tag: "Rejected" }
  | { readonly _tag: "Unavailable" }

const resizeRaster = Effect.fnUntraced(function* (file: string, mime: string, bytes: Buffer, maxBase64Bytes: number) {
  if (maxBase64Bytes < 128) return { _tag: "Rejected" } satisfies ResizeOutcome
  if (mime === "image/png") {
    const dims = pngDimensions(bytes)
    if (!dims || dims.width > MAX_RASTER_SIDE || dims.height > MAX_RASTER_SIDE) {
      return { _tag: "Rejected" } satisfies ResizeOutcome
    }
  }
  const load = yield* Resizer
  const normalize = yield* load
  if (!normalize) return { _tag: "Unavailable" } satisfies ResizeOutcome
  const input = {
    uri: `file://${file}`,
    content: bytes.toString("base64"),
    encoding: "base64" as const,
    mime,
  }
  // Keep PNG/WebP transparency intact by shrinking dimensions before ever accepting a JPEG fallback.
  const sides = mime === "image/jpeg" ? [128] : [128, 96, 64, 48]
  for (const side of sides) {
    const outcome = yield* normalize(file, input, {
      autoResize: true,
      maxWidth: side,
      maxHeight: side,
      maxBase64Bytes,
    }).pipe(
      Effect.map((content): ResizeOutcome => ({ _tag: "Ok", mime: content.mime, base64: content.content })),
      Effect.catchTag("Image.DecodeError", () => Effect.succeed<ResizeOutcome>({ _tag: "Rejected" })),
      Effect.catchTag("Image.SizeError", () => Effect.succeed<ResizeOutcome>({ _tag: "Rejected" })),
      Effect.catchTag("Image.ResizerUnavailableError", () => Effect.succeed<ResizeOutcome>({ _tag: "Unavailable" })),
      Effect.catchCause(() => Effect.succeed<ResizeOutcome>({ _tag: "Unavailable" })),
    )
    if (outcome._tag !== "Ok") return outcome
    if (mime !== "image/jpeg" && outcome.mime === "image/jpeg") continue
    if (outcome.base64.length <= maxBase64Bytes) return outcome
  }
  return { _tag: "Rejected" } satisfies ResizeOutcome
})

function pngDimensions(bytes: Buffer): Dimensions | undefined {
  if (bytes.byteLength < 24 || !bytes.subarray(0, 8).equals(PNG_SIGNATURE)) return undefined
  if (bytes.subarray(12, 16).toString("ascii") !== "IHDR") return undefined
  const width = bytes.readUInt32BE(16)
  const height = bytes.readUInt32BE(20)
  return width > 0 && height > 0 ? { width, height } : undefined
}

function mimeFor(file: string) {
  const ext = path.extname(file).toLowerCase()
  if (ext === ".ico") return "image/x-icon"
  if (ext === ".jpg" || ext === ".jpeg") return "image/jpeg"
  if (ext === ".webp") return "image/webp"
  return FSUtil.mimeType(file)
}

function dataURL(mime: string, bytes: Buffer) {
  return `data:${mime};base64,${bytes.toString("base64")}`
}

function base64Length(byteLength: number) {
  return Math.ceil(byteLength / 3) * 4
}

function clamp(value: number, min: number, max: number) {
  return Math.min(max, Math.max(min, value))
}

function fmtNum(value: number) {
  if (Math.abs(value) < 1e-5) return "0"
  return Number(value.toFixed(5)).toString()
}

function escapeXmlAttr(value: string) {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
}
