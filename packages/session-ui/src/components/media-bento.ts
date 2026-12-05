export type MediaBentoFrame = {
  readonly x: number
  readonly y: number
  readonly width: number
  readonly height: number
}

export type MediaBentoArrangement = "single" | "pair" | "stack" | "hero-leading" | "hero-top" | "rows"

export type MediaBento = {
  readonly arrangement: MediaBentoArrangement
  /** One frame per aspect, in order. */
  readonly frames: readonly MediaBentoFrame[]
  readonly height: number
}

type Options = {
  /** The gap between tiles. */
  readonly spacing?: number
  /** The tallest a lone file stands. */
  readonly loneMaxHeight?: number
}

/** Shapes are laid out within this range; a stranger one shows whole in its tile. */
const MIN_ASPECT = 0.2

const MAX_ASPECT = 8

/** A tile cropping more than this shows its file whole instead. */
const MAX_CROP = 0.3

/** How tall a bento of this many files likes to stand, as a share of its width. */
const COMFORTABLE_HEIGHT = new Map([
  [2, 0.7],
  [3, 0.85],
  [4, 0.95],
])

const EMPTY: MediaBento = Object.freeze({ arrangement: "single", frames: Object.freeze([]), height: 0 })

/**
 * Arranges the media of a reply by their shapes (width over height), as the mobile app does: one file full width up to
 * `loneMaxHeight`; two side by side, or stacked when both are wide; three or four as a hero beside or above the rest;
 * more as justified rows of two or three. Each candidate is solved for the shapes, and the one that crops least and
 * stands closest to a comfortable height wins, ties to the first. It depends only on the shapes and the width.
 */
export function layoutMediaBento(ratios: readonly number[], width: number, options: Options = {}): MediaBento {
  if (ratios.length === 0 || !(width > 0)) return EMPTY
  const spacing = options.spacing ?? 4

  const aspects = ratios.map((ratio) =>
    Number.isFinite(ratio) && ratio > 0 ? Math.min(Math.max(ratio, MIN_ASPECT), MAX_ASPECT) : 1,
  )

  const count = aspects.length

  // The tallest a bento of several files stands.
  const maxHeight = Math.min(width * 1.2, 600)
  // No tile's short side under this.
  const minTile = Math.max(56, width * 0.2)

  const range = (start: number, end: number) => Array.from({ length: end - start }, (_, index) => start + index)

  const bottom = (frames: readonly MediaBentoFrame[]) =>
    frames.reduce((max, frame) => Math.max(max, frame.y + frame.height), 0)

  // Full width up to the lone height. A tall file that would stand much narrower keeps its shape, leading; one only a
  // little narrower fills the width, cropping gently.
  const single = (): MediaBentoFrame[] => {
    const lone = options.loneMaxHeight ?? 360
    const natural = width / aspects[0]

    if (natural <= lone) return [{ x: 0, y: 0, width, height: natural }]
    const narrow = lone * aspects[0]

    return [{ x: 0, y: 0, width: narrow >= width * 0.8 ? width : narrow, height: lone }]
  }

  // Tiles side by side across `across`, sharing one height: their own, kept between a third of the width and the
  // tallest allowed, with no tile narrower than `minTile`.
  const row = (indices: readonly number[], y: number, across = width): MediaBentoFrame[] => {
    const room = across - spacing * (indices.length - 1)

    const widths = rowWidths(
      indices.map((index) => aspects[index]),
      room,
      Math.min(minTile, room / indices.length),
    )

    const heights = widths.map((tile, n) => tile / aspects[indices[n]])
    const natural = Math.sqrt(Math.min(...heights) * Math.max(...heights))
    const height = Math.min(Math.max(natural, width * 0.3, minTile), maxHeight)
    const lefts = widths.map((_, n) => widths.slice(0, n).reduce((sum, tile) => sum + tile + spacing, 0))

    // The last tile takes what's left, so the row ends exactly at its edge.
    return widths.map((tile, n) => ({
      x: lefts[n],
      y,
      width: n === widths.length - 1 ? across - lefts[n] : tile,
      height,
    }))
  }

  // Tiles stacked, each full width at its own height.
  const column = (indices: readonly number[]) =>
    indices.reduce<MediaBentoFrame[]>((frames, index) => {
      const last = frames.at(-1)

      frames.push({ x: 0, y: last ? last.y + last.height + spacing : 0, width, height: width / aspects[index] })

      return frames
    }, [])

  // The first file on the leading side, the rest stacked beside it, both sides the same height. Solved exactly for
  // the shapes when the hero takes 45–72% of the width; otherwise it keeps that share and the stack crops.
  const heroLeading = (): MediaBentoFrame[] => {
    const rest = range(1, count)
    const gaps = spacing * (rest.length - 1)
    const inverse = rest.reduce((sum, index) => sum + 1 / aspects[index], 0)
    // hero width = hero · (stack width · inverse + gaps); both widths fill the row.
    const solved = (width - spacing - aspects[0] * gaps) / (1 + aspects[0] * inverse)
    const share = (width - spacing - solved) / width
    const exact = share >= 0.45 && share <= 0.72 && solved > 0
    const lead = exact ? width - spacing - solved : width * Math.min(Math.max(share, 0.45), 0.72)
    const stack = width - spacing - lead
    const height = lead / aspects[0]

    // The stack fills the hero's height, each tile by its own shape.
    const tiles = rest.reduce<MediaBentoFrame[]>((frames, index, n) => {
      const last = frames.at(-1)
      const y = last ? last.y + last.height + spacing : 0
      const tall = n === rest.length - 1 ? height - y : ((height - gaps) * (1 / aspects[index])) / inverse

      frames.push({ x: lead + spacing, y, width: stack, height: tall })

      return frames
    }, [])

    return [{ x: 0, y: 0, width: lead, height }, ...tiles]
  }

  // The first file full width (at most three quarters of the width tall), the rest in one row under it.
  const heroTop = (): MediaBentoFrame[] => {
    const height = Math.min(width / aspects[0], width * 0.75)

    return [{ x: 0, y: 0, width, height }, ...row(range(1, count), height + spacing)]
  }

  const rowCost = (indices: readonly number[]) => {
    const frames = row(indices, 0)
    const target = (width / indices.length) * (indices.length === 1 ? 0.5 : 0.95)

    return frames.reduce(
      (cost, frame, n) => cost + 4 * mediaBentoCrop(frame, aspects[indices[n]]) ** 2,
      ((frames[0].height - target) / width) ** 2,
    )
  }

  // Justified rows of two or three (one alone only when it is wide), the breaks chosen to keep tiles near square.
  const rows = (): MediaBentoFrame[] => {
    const best = range(1, count + 1).reduce<{ cost: number; from: number }[]>(
      (best, end) => {
        best.push(
          [1, 2, 3]
            .flatMap((size) =>
              end - size >= 0 && (size > 1 || aspects[end - 1] >= 1.7)
                ? [{ cost: best[end - size].cost + rowCost(range(end - size, end)), from: end - size }]
                : [],
            )
            .reduce((a, b) => (b.cost < a.cost ? b : a), { cost: Infinity, from: 0 }),
        )

        return best
      },
      [{ cost: 0, from: 0 }],
    )

    if (best[count].cost === Infinity) return row(range(0, count), 0)

    const breaks = (end: number): number[][] =>
      end === 0 ? [] : [...breaks(best[end].from), range(best[end].from, end)]

    return breaks(count).reduce<MediaBentoFrame[]>((frames, indices) => {
      frames.push(...row(indices, frames.length ? bottom(frames) + spacing : 0))

      return frames
    }, [])
  }

  // Shrunk to the tallest allowed: heights scale and widths stay, so tiles crop rather than leave a ragged edge.
  const capped = (frames: MediaBentoFrame[]) => {
    const height = bottom(frames)

    if (height <= maxHeight) return frames
    const scale = maxHeight / height

    // Gaps keep their size; only the tiles shrink.
    return frames.map((frame) => {
      const gap = frame.y > 0.5 ? spacing * (1 - scale) : 0

      return {
        ...frame,
        y: frame.y * scale + gap,
        height: Math.max(1, frame.height * scale - gap),
      }
    })
  }

  // Lower is better: crops (the worst counts most), distance from a comfortable height for the count, and any tile
  // too small to read.
  const cost = (frames: readonly MediaBentoFrame[], arrangement: MediaBentoArrangement) => {
    const crops = frames.map((frame, index) => mediaBentoCrop(frame, aspects[index]))
    const height = bottom(frames)
    const target = count === 1 ? height / width : (COMFORTABLE_HEIGHT.get(count) ?? 1.05)

    const small = frames.reduce((sum, frame) => {
      const short = minTile - Math.min(frame.width, frame.height)

      return short > 1e-6 ? sum + 40 * (short / width) ** 2 + 1 : sum
    }, 0)

    // Two wide files read best stacked; otherwise side by side.
    const stacked = arrangement === "stack" && !aspects.every((aspect) => aspect >= 1.6) ? 0.25 : 0

    return (
      4 * Math.max(...crops) ** 2 +
      (2 * crops.reduce((sum, crop) => sum + crop, 0)) / count +
      (height / width - target) ** 2 +
      small +
      stacked
    )
  }

  const candidates: [MediaBentoArrangement, MediaBentoFrame[]][] =
    count === 1
      ? [["single", single()]]
      : count === 2
        ? [
            ["pair", capped(row([0, 1], 0))],
            ["stack", capped(column([0, 1]))],
          ]
        : count <= 4
          ? [
              ["hero-leading", capped(heroLeading())],
              ["hero-top", capped(heroTop())],
              ...(count === 4 ? [["rows", capped(rows())] satisfies [MediaBentoArrangement, MediaBentoFrame[]]] : []),
            ]
          : [
              ["rows", capped(rows())],
              ["hero-top", capped(heroTop())],
            ]

  const [arrangement, frames] = candidates.reduce((best, candidate) =>
    cost(candidate[1], candidate[0]) < cost(best[1], best[0]) - 1e-9 ? candidate : best,
  )

  return { arrangement, frames, height: bottom(frames) }
}

/** How much of a file of shape `aspect` a tile cuts away when the file fills it (0 when it keeps its shape). */
export function mediaBentoCrop(tile: { readonly width: number; readonly height: number }, aspect: number) {
  if (!(tile.width > 0 && tile.height > 0 && aspect > 0)) return 0
  const ratio = tile.width / tile.height / aspect

  return 1 - Math.min(ratio, 1 / ratio)
}

/** Whether a file of shape `aspect` shows whole in its tile, letterboxed, rather than filling it. */
export function mediaBentoFits(tile: { readonly width: number; readonly height: number }, aspect: number) {
  return aspect < MIN_ASPECT || aspect > MAX_ASPECT || mediaBentoCrop(tile, aspect) > MAX_CROP
}

// Widths that share `room` by shape; a tile that would be narrower than `floor` takes `floor` and the rest share again.
function rowWidths(
  aspects: readonly number[],
  room: number,
  floor: number,
  locked: ReadonlySet<number> = new Set(),
): number[] {
  const open = aspects.reduce((sum, aspect, index) => (locked.has(index) ? sum : sum + aspect), 0)
  const remaining = Math.max(0, room - floor * locked.size)
  const widths = aspects.map((aspect, index) => (locked.has(index) ? floor : (remaining * aspect) / open))
  const narrow = widths.flatMap((tile, index) => (!locked.has(index) && tile < floor - 1e-6 ? [index] : []))

  if (narrow.length === 0) return widths

  return rowWidths(aspects, room, floor, new Set([...locked, ...narrow]))
}
