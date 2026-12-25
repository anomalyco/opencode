import {
  CliRenderEvents,
  RGBA,
  type BufferAccess,
  type CliRenderer,
  type CliRendererExternalOutputEvent,
  type OptimizedBuffer,
} from "@opentui/core"
import { octantGlyph } from "./subcell"

const BLOCKS = [
  [0x0f, "▀"],
  [0xf0, "▄"],
  [0x55, "▌"],
  [0xaa, "▐"],
  [0xff, "█"],
] as const

function countBits(value: number) {
  let count = 0
  let rest = value
  while (rest) {
    rest &= rest - 1
    count++
  }
  return count
}

function closestBlock(mask: number) {
  return BLOCKS.reduce(
    (best, [bits, glyph]) => {
      const distance = countBits(mask ^ bits)
      return distance < best.distance ? { glyph, distance } : best
    },
    { glyph: "█", distance: 9 },
  ).glyph
}

function createGlyphs() {
  const glyphs = new Map<number, string>()
  for (let mask = 1; mask < 256; mask++) {
    const glyph = octantGlyph(mask)
    const point = glyph.codePointAt(0)!
    const block = closestBlock(mask)
    if (block.codePointAt(0) !== point) glyphs.set(point, block)
  }
  for (let point = 0x2800; point <= 0x28ff; point++) {
    const filled = countBits(point - 0x2800)
    glyphs.set(point, filled >= 5 ? "●" : filled >= 3 ? "•" : filled > 0 ? "·" : " ")
  }
  const spinner = [0x280b, 0x2819, 0x2839, 0x2838, 0x283c, 0x2834, 0x2826, 0x2827, 0x2807, 0x280f]
  spinner.forEach((point, index) => glyphs.set(point, ["|", "/", "-", "\\"][index % 4]!))
  for (const [point, glyph] of [
    [0x21b3, "→"],
    [0x21b5, "→"],
    [0x21bb, "↔"],
    [0x21c6, "↔"],
    [0x21e7, "^"],
    [0x2299, "●"],
    [0x22ef, "…"],
    [0x2315, "?"],
    [0x2387, "@"],
    [0x23f8, "║"],
    [0x2581, "░"],
    [0x2583, "▒"],
    [0x2585, "▓"],
    [0x2587, "█"],
    [0x2596, "▌"],
    [0x2597, "▄"],
    [0x2598, "▀"],
    [0x259d, "▐"],
    [0x25a3, "▪"],
    [0x25a7, "■"],
    [0x25a8, "▪"],
    [0x25a9, "□"],
    [0x25b3, "▲"],
    [0x25b6, "►"],
    [0x25c6, "♦"],
    [0x25c7, "◊"],
    [0x25c8, "♦"],
    [0x25c9, "●"],
    [0x25cd, "×"],
    [0x25ce, "●"],
    [0x25d4, "•"],
    [0x25dc, "|"],
    [0x25dd, "/"],
    [0x25de, "-"],
    [0x25df, "\\"],
    [0x25e7, "▌"],
    [0x25e8, "▐"],
    [0x25f0, "▀"],
    [0x25f1, "▐"],
    [0x25f2, "▄"],
    [0x25f3, "▌"],
    [0x25f4, "●"],
    [0x25f5, "•"],
    [0x25f6, "○"],
    [0x25f7, "•"],
    [0x2699, "*"],
    [0x26a0, "▲"],
    [0x2713, "√"],
    [0x2715, "×"],
    [0x2716, "×"],
    [0x2717, "×"],
    [0x2731, "*"],
    [0x27f3, "↔"],
    [0x283f, "≡"],
    [0x2922, "↔"],
    [0x29bf, "•"],
    [0x2b12, "█"],
    [0x2b13, "█"],
    [0x2b16, "♦"],
    [0x2b1d, "·"],
    [0x2b25, "●"],
    [0x2b29, "▪"],
    [0x2b2a, "·"],
  ] as [number, string][]) {
    glyphs.set(point, glyph)
  }
  return glyphs
}

const GLYPHS = createGlyphs()

export function shouldFallbackGlyphs(
  env: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
) {
  const override = env.OPENCODE_GLYPHS?.trim().toLowerCase()
  if (override === "unicode") return false
  if (override === "fallback") return true
  if (platform !== "win32") return false
  const termProgram = env.TERM_PROGRAM?.toLowerCase()
  if (env.WT_SESSION || env.WT_PROFILE_ID) return false
  if (env.VSCODE_INJECTION || termProgram === "vscode" || termProgram === "cursor") return false
  if (env.ConEmuANSI || env.ConEmuPID || env.ConEmuBuild) return false
  if (env.WEZTERM_EXECUTABLE || env.WEZTERM_PANE || termProgram === "wezterm") return false
  if (termProgram === "mintty") return false
  return true
}

export function fallbackGlyph(point: number) {
  return GLYPHS.get(point)
}

export function shortcutLabel(value: string, fallback = shouldFallbackGlyphs()) {
  return fallback ? value.replaceAll("⇧", "Shift+") : value
}

type ResolvedBuffer = {
  withResolvedChars<T>(
    options: { addLineBreaks: boolean; cellLengths: boolean },
    callback: (bytes: Uint8Array, cells: BufferAccess, lengths: Uint8Array) => T,
  ): T
}

const decoder = new TextDecoder("utf-8", { ignoreBOM: true })

// OpenTUI keeps per-cell grapheme resolution private; getSpanLines merges cells and loses their boundaries.
function rewriteBuffer(buffer: OptimizedBuffer) {
  const edits: {
    x: number
    y: number
    glyph: string
    fg: RGBA
    bg: RGBA
    attributes: number
  }[] = []
  const reader = buffer as unknown as ResolvedBuffer
  reader.withResolvedChars({ addLineBreaks: false, cellLengths: true }, (bytes, cells, lengths) => {
    let offset = 0
    for (let index = 0; index < cells.width * cells.height; index++) {
      const length = lengths[index]!
      const end = offset + length
      if (length === 0 || (length === 1 && bytes[offset]! <= 0x7f)) {
        offset = end
        continue
      }
      const symbol = decoder.decode(bytes.subarray(offset, end))
      offset = end
      const point = symbol.codePointAt(0)
      if (point === undefined || [...symbol].length !== 1) continue
      const glyph = fallbackGlyph(point)
      if (!glyph) continue
      const color = index * 4
      edits.push({
        x: index % cells.width,
        y: Math.floor(index / cells.width),
        glyph,
        fg: RGBA.fromArray(cells.fg.subarray(color, color + 4)),
        bg: RGBA.fromArray(cells.bg.subarray(color, color + 4)),
        attributes: cells.attributes[index]!,
      })
    }
  })
  for (const edit of edits) buffer.setCell(edit.x, edit.y, edit.glyph, edit.fg, edit.bg, edit.attributes)
}

export function installGlyphFallback(renderer: CliRenderer) {
  if (!shouldFallbackGlyphs()) return () => {}
  const postProcess = (buffer: OptimizedBuffer) => rewriteBuffer(buffer)
  const external = (event: CliRendererExternalOutputEvent) => rewriteBuffer(event.snapshot)
  const dispose = () => {
    renderer.removePostProcessFn(postProcess)
    renderer.off(CliRenderEvents.EXTERNAL_OUTPUT, external)
  }
  renderer.addPostProcessFn(postProcess)
  renderer.on(CliRenderEvents.EXTERNAL_OUTPUT, external)
  renderer.once(CliRenderEvents.DESTROY, dispose)
  return dispose
}
