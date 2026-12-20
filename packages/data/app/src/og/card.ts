// The Open Graph card for model, lab and comparison pages, as a Satori element tree. Satori takes React-shaped
// elements; el() builds them as plain objects so Solid's JSX transform never sees them.
//
// The design is option A ("Headline"): the lab, the name set large, and one or two numbers on the banner's dot
// grid. Swapping the design means replacing modelCard() and labCard(); OgCard already carries the daily token series
// a chart design needs. A comparison sets both names smaller under the same header and puts the two models' numbers
// head to head as mirrored bars.

import { formatPrice, formatTokens } from "../lib/format"

export const width = 1200
export const height = 630

// Satori keeps one face per family name and weight, so each of the font's two files has a family name of its own
// and the card names both: the Latin file first, the rest for the characters it lacks.
export const ogFontFamilies = { latin: "OpenMono", rest: "OpenMono Rest" } as const

export type OgCard =
  | {
      kind: "model"
      path: string
      name: string
      // null for models without a known lab, such as stealth models.
      lab: { name: string; icon: string | null } | null
      // Last week's rank; null when the model wasn't ranked.
      rank: number | null
      // The page's two-month total; 0 before the model has any usage.
      tokens: number
      days: OgDay[]
      updatedAt: string | null
    }
  | {
      kind: "lab"
      path: string
      name: string
      icon: string | null
      tokens: number
      models: number
      days: OgDay[]
      updatedAt: string | null
    }
  | {
      kind: "compare"
      path: string
      models: [OgCompareModel, OgCompareModel]
      updatedAt: string | null
    }

export type OgCompareModel = {
  name: string
  lab: { name: string; icon: string | null } | null
  rank: number | null
  tokens: number
  // USD per million tokens; null when the catalog has no price.
  input: number | null
  output: number | null
}

export type OgDay = { date: string; tokens: number }

export type SatoriElement = { type: string; props: Record<string, unknown> }

export function ogCardElement(card: OgCard, sprite: string) {
  if (card.kind === "compare") return compareCard(card, sprite)
  return card.kind === "model" ? modelCard(card, sprite) : labCard(card, sprite)
}

function modelCard(card: Extract<OgCard, { kind: "model" }>, sprite: string) {
  const lab = card.lab
  return frame(
    row(
      lab
        ? el(
            "div",
            { display: "flex", alignItems: "center", gap: 20, minWidth: 0, marginRight: 48 },
            ...(lab.icon ? [labAvatar(sprite, lab.icon)] : []),
            el(
              "div",
              { fontSize: 32, color: colors.faint, overflow: "hidden", whiteSpace: "nowrap", textOverflow: "ellipsis" },
              lab.name,
            ),
          )
        : el("div", {}),
      brand(),
    ),
    title(card.name),
    stats([
      ...(card.tokens > 0 && card.rank ? [stat(`#${card.rank}`, "Rank, last week")] : []),
      ...(card.tokens > 0 ? [stat(formatTokens(card.tokens), "Tokens, last 2 months")] : []),
    ]),
  )
}

function labCard(card: Extract<OgCard, { kind: "lab" }>, sprite: string) {
  return frame(
    row(card.icon ? labAvatar(sprite, card.icon) : el("div", {}), brand()),
    title(card.name),
    stats([
      ...(card.tokens > 0 ? [stat(formatTokens(card.tokens), "Tokens, last 2 months")] : []),
      stat(String(card.models), card.models === 1 ? "Model" : "Models"),
    ]),
  )
}

// The two names between their labs' avatars, then rank, tokens and prices as mirrored bars, each shown when both
// models have it. A bar's length is its model's share of the better value, so the better model's bar is full.
function compareCard(card: Extract<OgCard, { kind: "compare" }>, sprite: string) {
  const [first, second] = card.models
  const size = Math.min(compareNameSize(first.name), compareNameSize(second.name))
  const ranked = first.rank !== null && second.rank !== null && first.tokens > 0 && second.tokens > 0
  const priced = (key: "input" | "output") => first[key] !== null && second[key] !== null
  return frame(
    row(el("div", { fontSize: 28, color: colors.faint, letterSpacing: 2 }, "COMPARE"), brand()),
    el(
      "div",
      // As tall as the avatars, so a name on two lines grows above and below it and the list never moves.
      {
        display: "flex",
        justifyContent: "space-between",
        alignItems: "center",
        height: 48,
        marginTop: compareNameGap,
      },
      compareName(first, size, colors.first, "left", sprite),
      compareName(second, size, colors.second, "right", sprite),
    ),
    el(
      "div",
      { display: "flex", flexDirection: "column", marginTop: compareListGap, gap: 6 },
      ...(ranked ? [compareRow("RANK", first.rank!, second.rank!, (value) => `#${value}`, "lower")] : []),
      ...(first.tokens > 0 || second.tokens > 0
        ? [compareRow("TOKENS", first.tokens, second.tokens, formatTokens, "higher")]
        : []),
      ...(priced("input") ? [compareRow("INPUT", first.input!, second.input!, formatUnitPrice, "lower")] : []),
      ...(priced("output") ? [compareRow("OUTPUT", first.output!, second.output!, formatUnitPrice, "lower")] : []),
    ),
  )
}

// The names' row starts as far below the header as the model card's title does.
const compareNameGap = 77
// The list hangs from the names' row, so a card with fewer rows ends higher instead of leaving a gap above them. Four
// rows end at the frame's bottom inset.
const compareListGap = 37
const compareNameWidth = 412
const compareBarWidth = 280

// Both names set at the size the longer one needs: one line up to 40px, or two at up to 28px.
function compareNameSize(text: string) {
  const one = fitSize(text, compareNameWidth, 40, 1, 0)
  return one >= 30 ? one : fitSize(text, compareNameWidth, 28, 2, 20)
}

function compareName(model: OgCompareModel, size: number, color: string, side: "left" | "right", sprite: string) {
  const avatar = model.lab?.icon
    ? labAvatar(sprite, model.lab.icon, color)
    : el("div", { display: "flex", width: 48, height: 48, backgroundColor: color, flexShrink: 0 })
  const name = el(
    "div",
    {
      fontSize: size,
      lineHeight: 1.08,
      letterSpacing: -size * 0.02,
      maxWidth: compareNameWidth,
      textAlign: side,
    },
    model.name,
  )
  return el(
    "div",
    {
      display: "flex",
      alignItems: "center",
      gap: 20,
      width: (width - pad * 2) / 2 - 20,
      justifyContent: side === "left" ? "flex-start" : "flex-end",
    },
    ...(side === "left" ? [avatar, name] : [name, avatar]),
  )
}

function compareRow(
  label: string,
  first: number,
  second: number,
  format: (value: number) => string,
  better: "higher" | "lower",
) {
  const bar = (value: number, color: string, side: "left" | "right") =>
    el(
      "div",
      { display: "flex", width: compareBarWidth, justifyContent: side === "left" ? "flex-end" : "flex-start" },
      el("div", {
        display: "flex",
        width: Math.max(6, Math.round(barShare(value, first, second, better) * compareBarWidth)),
        height: 14,
        backgroundColor: color,
      }),
    )
  return el(
    "div",
    { display: "flex", alignItems: "center", justifyContent: "space-between", height: 46 },
    el("div", { display: "flex", width: 150, fontSize: 36, letterSpacing: -1 }, format(first)),
    bar(first, colors.first, "left"),
    el("div", { display: "flex", width: 140, justifyContent: "center", fontSize: 22, color: colors.faint }, label),
    bar(second, colors.second, "right"),
    el(
      "div",
      { display: "flex", width: 150, justifyContent: "flex-end", fontSize: 36, letterSpacing: -1 },
      format(second),
    ),
  )
}

// A value's share of the better of the two: 1 for the better one. A free model's $0 is the best price there is.
export function barShare(value: number, first: number, second: number, better: "higher" | "lower") {
  if (better === "higher") {
    const best = Math.max(first, second)
    return best > 0 ? value / best : 0
  }
  const best = Math.min(first, second)
  if (value === best) return 1
  return best > 0 ? best / value : 0
}

// Whole dollars without cents: $4, $0.15, $2.50.
function formatUnitPrice(value: number) {
  return Number.isInteger(value) ? `$${value}` : formatPrice(value)
}

// The Data site's dark palette (src/routes/index.css, [data-stats-theme="dark"]).
const colors = {
  background: "#161616",
  text: "#ffffff",
  faint: "#a3a3a3",
  accent: "#8190ff",
  dot: "#292929",
  // The two models of a comparison, as the comparison page's radar colours them (src/share/card.ts).
  first: "#6b8fff",
  second: "#3fbf7f",
}
const pad = 80

function frame(...children: SatoriElement[]) {
  return el(
    "div",
    {
      display: "flex",
      position: "relative",
      width,
      height,
      backgroundColor: colors.background,
      fontFamily: Object.values(ogFontFamilies).join(", "),
      color: colors.text,
    },
    dots(),
    el(
      "div",
      // The bottom inset clears the title X overlays on the card's bottom-left corner.
      { display: "flex", flexDirection: "column", position: "absolute", left: pad, top: 72, right: pad, bottom: 146 },
      ...children,
    ),
  )
}

// As tall as the lab avatar, so the header sits the same with or without one.
function row(...children: SatoriElement[]) {
  return el("div", { display: "flex", alignItems: "center", justifyContent: "space-between", height: 48 }, ...children)
}

function title(text: string) {
  // One line up to 104px; a name that would set smaller than 76px takes two lines at up to 72px, which leaves room
  // above and below it.
  const one = fitSize(text, width - pad * 2, 104, 1, 0)
  const size = one >= 76 ? one : fitSize(text, width - pad * 2, 72, 2, 40)
  return el(
    "div",
    { display: "flex", flexGrow: 1, alignItems: "center" },
    el("div", { fontSize: size, lineHeight: 1.08, letterSpacing: -size * 0.02, maxWidth: width - pad * 2 }, text),
  )
}

function stats(items: SatoriElement[]) {
  return el("div", { display: "flex", gap: 120 }, ...items)
}

function stat(value: string, label: string) {
  return el(
    "div",
    { display: "flex", flexDirection: "column", gap: 8, flexShrink: 0, whiteSpace: "nowrap" },
    el("div", { fontSize: 76, lineHeight: 1, letterSpacing: -2 }, value),
    el("div", { fontSize: 32, lineHeight: 1, color: colors.faint }, label),
  )
}

// The OpenCode mark and DATA, the Data site's header lockup, its mark as tall as the lab avatar.
function brand() {
  const size = 40
  return el(
    "div",
    { display: "flex", alignItems: "center", gap: size * 0.62 },
    img(
      size * 1.2 * 0.8,
      size * 1.2,
      `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 300"><path d="M180 240H60V120H180V240Z" fill="#4b4b4b"/><path fill-rule="evenodd" d="M180 60H60V240H180V60ZM240 300H0V0H240V300Z" fill="#ffffff"/></svg>`,
    ),
    el("div", { fontSize: size, fontWeight: 700, letterSpacing: size * 0.08, lineHeight: 1 }, "DATA"),
  )
}

// The lab avatar from the lab and model page heroes: the lab's icon in white on the accent square, or on a comparison
// model's colour.
function labAvatar(sprite: string, icon: string, background: string = colors.accent) {
  const size = 48
  const inner = size * (42 / 64)
  return el(
    "div",
    {
      display: "flex",
      alignItems: "center",
      justifyContent: "center",
      width: size,
      height: size,
      backgroundColor: background,
      flexShrink: 0,
    },
    img(inner, inner, iconSvg(sprite, icon, colors.text)),
  )
}

// The banner's dot grid: 8px squares on a 24px pitch, fading out down the card.
function dots() {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}"><defs><pattern id="p" x="-4" y="1" width="24" height="24" patternUnits="userSpaceOnUse"><rect width="8" height="8" fill="${colors.dot}"/></pattern><linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity="1"/><stop offset="0.6" stop-color="#fff" stop-opacity="0"/></linearGradient><mask id="m"><rect width="${width}" height="${height}" fill="url(#g)"/></mask></defs><rect width="${width}" height="${height}" fill="url(#p)" mask="url(#m)"/></svg>`
  return { type: "img", props: { width, height, src: svgUri(svg), style: { position: "absolute", left: 0, top: 0 } } }
}

// A standalone SVG for one icon of @opencode/ui's provider sprite, drawn in one colour.
export function iconSvg(sprite: string, id: string, color: string) {
  const match = sprite.match(new RegExp(`<symbol([^>]*)id="${id}"([^>]*)>([\\s\\S]*?)</symbol>`))
  if (!match) return ""
  const attrs = `${match[1]} ${match[2]}`
  const viewBox = attrs.match(/viewBox="([^"]+)"/)?.[1] ?? "0 0 24 24"
  const fill = attrs.match(/fill="([^"]+)"/)?.[1]
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${viewBox}"${fill ? ` fill="${fill}"` : ""}>${match[3].replaceAll("currentColor", color)}</svg>`
}

// The largest size up to `max` that sets `text` on `lines` lines within `width`.
function fitSize(text: string, width: number, max: number, lines: number, min: number) {
  // Lines break at spaces and after a hyphen that a letter follows, as Satori breaks them, so a slug such as
  // deepseek-r1-distill can wrap.
  const words = text
    .split(" ")
    .flatMap((word) => word.split(/(?<=-)(?=\p{L})/u).map((part, index) => ({ part, space: index === 0 })))
  const sizes = Array.from({ length: Math.ceil((max - min) / 2) }, (_, index) => max - index * 2)
  // OpenMono advances 0.6em per character.
  return sizes.find((size) => lineCount(words, Math.floor(width / (size * 0.6))) <= lines) ?? min
}

function lineCount(words: { part: string; space: boolean }[], perLine: number) {
  if (words.some((word) => word.part.length > perLine)) return Infinity
  return words.reduce(
    (state, word) => {
      const next = state.current + (word.space ? 1 : 0) + word.part.length
      return next > perLine
        ? { lines: state.lines + 1, current: word.part.length }
        : { lines: state.lines, current: next }
    },
    { lines: 1, current: -1 },
  ).lines
}

function el(type: string, style: Record<string, unknown>, ...children: (SatoriElement | string)[]): SatoriElement {
  return { type, props: { style, children: children.length === 1 ? children[0] : children } }
}

function img(w: number, h: number, svg: string): SatoriElement {
  return { type: "img", props: { width: w, height: h, src: svgUri(svg), style: { flexShrink: 0 } } }
}

function svgUri(svg: string) {
  return `data:image/svg+xml;base64,${btoa(Array.from(new TextEncoder().encode(svg), (byte) => String.fromCharCode(byte)).join(""))}`
}
