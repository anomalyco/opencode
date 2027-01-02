import { Effect } from "effect"
import type { MediaProtocol } from "../../route/media-protocol.js"

export interface Size {
  readonly width: number
  readonly height: number
}

/** The shared `aspect` and `resolution` fields of an image request. */
export interface Shape {
  readonly aspect?: string
  readonly resolution?: string
}

/** What a provider accepts for free width and height. */
export interface Limits {
  readonly multiple: number
  readonly minEdge?: number
  readonly maxEdge?: number
  readonly minPixels?: number
  readonly maxPixels?: number
  /** Long edge over short edge. */
  readonly maxRatio?: number
}

const ASPECT = /^(\d+(?:\.\d+)?):(\d+(?:\.\d+)?)$/
const SEARCH_RADIUS = 256

export const isRequested = (shape: Shape) => shape.aspect !== undefined || shape.resolution !== undefined

/** Parse a strictly positive, finite `W:H` aspect ratio; anything else is `undefined`. */
export const parseAspect = (aspect: string): number | undefined => {
  const match = ASPECT.exec(aspect)
  if (match === null) return undefined
  const width = Number(match[1])
  const height = Number(match[2])
  if (width <= 0 || height <= 0) return undefined
  const ratio = width / height
  return Number.isFinite(ratio) && ratio > 0 ? ratio : undefined
}

/** `1K` is 1, `2K` is 2, `0.5K` is 0.5; anything else is not a tier. */
export const tier = (resolution: string) => {
  const match = /^(\d+(?:\.\d+)?)k$/i.exec(resolution)
  if (match === null) return undefined
  const value = Number(match[1])
  if (!Number.isFinite(value) || value <= 0) return undefined
  const pixels = (value * 1024) ** 2
  return Number.isFinite(pixels) && pixels > 0 ? value : undefined
}

/** Free width and height: the tier sets the pixel count (`1K` is about 1024²), the aspect sets the proportions. */
export const fit = (shape: Shape, limits: Limits): Size => {
  const multiple = Number.isFinite(limits.multiple) && limits.multiple >= 1 ? Math.floor(limits.multiple) : 1
  const maxRatio =
    limits.maxRatio !== undefined && Number.isFinite(limits.maxRatio) && limits.maxRatio >= 1
      ? limits.maxRatio
      : Infinity
  const ratio = Math.min(maxRatio, Math.max(1 / maxRatio, aspectRatio(shape)))
  const side = (shape.resolution !== undefined ? (tier(shape.resolution) ?? 1) : 1) * 1024
  const area = side * side
  const sqrtRatio = Math.sqrt(ratio)
  const width = side * sqrtRatio
  const height = side / sqrtRatio
  const up = Math.max(
    limits.minEdge !== undefined && Number.isFinite(limits.minEdge) && limits.minEdge > 0
      ? limits.minEdge / Math.min(width, height)
      : 0,
    limits.minPixels !== undefined && Number.isFinite(limits.minPixels) && limits.minPixels > 0
      ? Math.sqrt(limits.minPixels / area)
      : 0,
  )
  const scaled = Math.max(1, up)
  const cap = Math.min(
    limits.maxEdge !== undefined && Number.isFinite(limits.maxEdge)
      ? Math.max(0, limits.maxEdge) / Math.max(width, height)
      : Infinity,
    limits.maxPixels !== undefined && Number.isFinite(limits.maxPixels)
      ? Math.sqrt(Math.max(0, limits.maxPixels) / area)
      : Infinity,
  )
  const factor = Math.min(scaled, cap)
  const targetWidth = width * factor
  const targetHeight = height * factor
  // Round away from a limit the size reached, including one it lands on exactly, so it never crosses it.
  const round = cap <= scaled ? Math.floor : up >= 1 ? Math.ceil : Math.round
  const snap = (edge: number) => Math.max(multiple, round(Number((edge / multiple).toFixed(6))) * multiple)
  const size = { width: snap(targetWidth), height: snap(targetHeight) }
  if (Number.isFinite(maxRatio) && Math.max(size.width, size.height) / Math.min(size.width, size.height) > maxRatio) {
    return repairRatio(targetWidth, targetHeight, limits, multiple, maxRatio) ?? size
  }
  return size
}

const repairRatio = (
  targetWidth: number,
  targetHeight: number,
  limits: Limits,
  multiple: number,
  maxRatio: number,
): Size | undefined => {
  const landscape = targetWidth >= targetHeight
  const ts = Math.min(targetWidth, targetHeight) / multiple
  const tl = Math.max(targetWidth, targetHeight) / multiple
  if (!Number.isFinite(ts) || !Number.isFinite(tl)) return undefined

  const multipleSq = multiple * multiple
  const minEdgeUnits =
    limits.minEdge !== undefined && Number.isFinite(limits.minEdge) && limits.minEdge > 0
      ? Math.ceil(limits.minEdge / multiple)
      : 1
  const maxEdgeUnits =
    limits.maxEdge !== undefined && Number.isFinite(limits.maxEdge) ? Math.floor(limits.maxEdge / multiple) : undefined
  const minAreaUnits =
    limits.minPixels !== undefined && Number.isFinite(limits.minPixels) && limits.minPixels > 0
      ? Math.ceil(limits.minPixels / multipleSq)
      : undefined
  const maxAreaUnits =
    limits.maxPixels !== undefined && Number.isFinite(limits.maxPixels)
      ? Math.floor(limits.maxPixels / multipleSq)
      : undefined

  let uLo = Math.max(1, minEdgeUnits)
  if (minAreaUnits !== undefined) {
    uLo = Math.max(uLo, Math.floor(Math.sqrt(minAreaUnits / maxRatio)))
    if (maxEdgeUnits !== undefined && maxEdgeUnits > 0) {
      uLo = Math.max(uLo, Math.ceil(minAreaUnits / maxEdgeUnits))
    }
  }

  let uHi = Number.MAX_SAFE_INTEGER
  if (maxEdgeUnits !== undefined) uHi = Math.min(uHi, maxEdgeUnits)
  if (maxAreaUnits !== undefined) {
    if (maxAreaUnits < 1) return undefined
    let maxU = Math.floor(Math.sqrt(maxAreaUnits))
    while (maxU + 1 > maxU && (maxU + 1) * (maxU + 1) <= maxAreaUnits) maxU += 1
    while (maxU * maxU > maxAreaUnits) maxU -= 1
    uHi = Math.min(uHi, maxU)
  }
  if (uLo > uHi) return undefined

  const u0 = Math.min(uHi, Math.max(uLo, Math.round(ts)))
  let bestU = 0
  let bestV = 0
  let bestDist = Infinity

  const evaluate = (u: number) => {
    let vLo = u
    if (minAreaUnits !== undefined) {
      vLo = Math.max(vLo, Math.ceil(minAreaUnits / u))
      while (limits.minPixels !== undefined && u * multiple * (vLo * multiple) < limits.minPixels && vLo + 1 > vLo) {
        vLo += 1
      }
    }

    let vHi = Math.floor(u * maxRatio)
    while (vHi + 1 > vHi && ((vHi + 1) * multiple) / (u * multiple) <= maxRatio) vHi += 1
    while (vHi > 0 && vHi - 1 < vHi && (vHi * multiple) / (u * multiple) > maxRatio) vHi -= 1
    if (maxEdgeUnits !== undefined) vHi = Math.min(vHi, maxEdgeUnits)
    if (maxAreaUnits !== undefined) {
      vHi = Math.min(vHi, Math.floor(maxAreaUnits / u))
      while (vHi > 0 && limits.maxPixels !== undefined && u * multiple * (vHi * multiple) > limits.maxPixels) vHi -= 1
    }
    if (vLo > vHi) return

    const v = Math.min(vHi, Math.max(vLo, Math.round(tl)))
    const dist = Math.abs(u - ts) + Math.abs(v - tl)
    if (dist < bestDist) {
      bestU = u
      bestV = v
      bestDist = dist
    }
  }

  for (let delta = 0; delta <= SEARCH_RADIUS; delta += 1) {
    if (delta === 0) {
      evaluate(u0)
      continue
    }
    const lo = u0 - delta >= uLo ? u0 - delta : undefined
    const hi = u0 + delta <= uHi ? u0 + delta : undefined
    if (lo === undefined && hi === undefined) break
    const floorDist = Math.min(
      lo !== undefined ? Math.abs(lo - ts) : Infinity,
      hi !== undefined ? Math.abs(hi - ts) : Infinity,
    )
    if (floorDist >= bestDist) break
    if (lo !== undefined) evaluate(lo)
    if (hi !== undefined) evaluate(hi)
  }

  if (!Number.isFinite(bestDist)) return undefined
  const short = bestU * multiple
  const long = bestV * multiple
  return landscape ? { width: long, height: short } : { width: short, height: long }
}

/** The listed size closest to the shape: nearest aspect ratio first, then nearest pixel count. */
export const nearest = (shape: Shape, sizes: ReadonlyArray<Size>): Size => {
  const ratio = Math.log(aspectRatio(shape))
  const area = Math.log(targetPixels(shape))
  const distance = (size: Size) => [
    Math.abs(Math.log(size.width / size.height) - ratio),
    Math.abs(Math.log(size.width * size.height) - area),
  ]
  return sizes.reduce((best, size) => {
    const [sizeRatio, sizeArea] = distance(size)
    const [bestRatio, bestArea] = distance(best)
    if (Math.abs(sizeRatio - bestRatio) > 1e-9) return sizeRatio < bestRatio ? size : best
    return sizeArea < bestArea ? size : best
  })
}

/** Free width and height that must honor the shape; a size that misses it fails. */
export const exact = (route: MediaProtocol.Identity, shape: Shape, limits: Limits) => {
  if (!isRequested(shape)) return Effect.succeed(undefined)
  const size = fit(shape, limits)
  const requested = missed(shape, size)
  if (requested === undefined) return Effect.succeed(size)
  return Effect.fail(
    route.unsupported(
      shape.resolution === undefined ? "media.aspect" : "media.resolution",
      `${route.name} can't render ${requested}; the closest size it takes is ${describe(size)}. Change aspect or resolution, or set the size in native`,
    ),
  )
}

/** A size more than 2% off the requested aspect or more than √2 per edge off the requested tier. */
const missed = (shape: Shape, size: Size) => {
  const requestedAspect = shape.aspect === undefined ? undefined : parseAspect(shape.aspect)
  const aspectMissed =
    shape.aspect !== undefined &&
    (requestedAspect === undefined || Math.abs(Math.log(size.width / size.height / requestedAspect)) > 0.02)
  const requestedTier = shape.resolution === undefined ? undefined : tier(shape.resolution)
  const resolutionMissed =
    shape.resolution !== undefined &&
    (requestedTier === undefined ||
      Math.abs(Math.log2(Math.sqrt(size.width * size.height) / (requestedTier * 1024))) > 0.5)
  if (!aspectMissed && !resolutionMissed) return undefined
  return [shape.aspect, shape.resolution].filter((value) => value !== undefined).join(" at ")
}

const aspectRatio = (shape: Shape) => (shape.aspect !== undefined ? (parseAspect(shape.aspect) ?? 1) : 1)

const targetPixels = (shape: Shape) => ((tier(shape.resolution ?? "1K") ?? 1) * 1024) ** 2

const describe = (size: Size) => {
  const divisor = gcd(size.width, size.height)
  const width = size.width / divisor
  const height = size.height / divisor
  const ratio = width <= 32 && height <= 32 ? `${width}:${height}` : `${(size.width / size.height).toFixed(2)}:1`
  return `${size.width}x${size.height} (${ratio})`
}

const gcd = (a: number, b: number): number => (b === 0 ? a : gcd(b, a % b))

export * as ImageSizing from "./image-sizing.js"
