import {
  DECK_SPACING_SCALE,
  DESIGN_SIZE,
  TEXT_SIZE_SCALE,
  type Deck,
  type DeckFontId,
  type Slide,
  type SlideElement,
  type TextElement,
} from './slides'

/**
 * Slide overflow, one vocabulary for the editor and the agent. The editor measures its drawn
 * slide (freebuff/web SlideElements.tsx `overflowRegions`, the on-stage flag); the agent, with no
 * DOM, gets `slidesOverflowIssues`, an estimate from the same boxes. Both name a region with
 * `overflowRegionLabel`, so "text box \"callout\"" or "left column" means the same thing in a
 * warning the person sees and in the issue read_artifact returns. Pure and deterministic.
 */

/** Where a slide's text does not fit: the layout's body or a column, a free text element, or the slide. */
export type OverflowRegion =
  | { kind: 'body' }
  | { kind: 'column'; index: number }
  | { kind: 'element'; id: string }
  | { kind: 'slide' }

/** The one name of an overflow region, in the editor's warning and the agent's issue alike. */
export function overflowRegionLabel(region: OverflowRegion): string {
  switch (region.kind) {
    case 'body':
      return 'body'
    case 'column':
      return region.index === 0 ? 'left column' : 'right column'
    case 'element':
      return `text box "${region.id}"`
    case 'slide':
      return 'slide'
  }
}

/** A free element's default text size (px), as the editor draws it. */
export const ELEMENT_DEFAULT_TEXT_SIZE = 24

/**
 * One text region of a slide as the estimate sees it: how much text it holds against the room
 * its box has (the layout report, slides-layout-report.ts, lists these).
 */
export type SlideTextRegion = {
  slideId: string
  slideNumber: number
  region: string
  /** Characters a reader sees (Markdown markers and URLs left out). */
  chars: number
  /** About how many characters the box holds at this size (when the text is like this one). */
  capacity: number
  /** Height needed over height available: above 1 does not fit. */
  fill: number
}

export type SlideOverflowIssue = {
  slideId: string
  slideNumber: number
  /** The layout text it concerns (a free text box reports `body`; `region` names the box). */
  element: TextElement
  /** The region, named as the editor's on-stage warning names it (`overflowRegionLabel`). */
  region: string
  message: string
}

/*
 * The renderer's boxes, from freebuff/web components/workspace/slides/slides-canvas.css: the
 * canvas pads 52 at the top and 64 each side, a footer takes 44 at the bottom (a cover pads 52
 * there instead), a title is 34px at line-height 1.15 with 24 below it, body text 21px at 1.45.
 * Text does not shrink to fit: what does not fit is cut off at the slide's edge.
 */
const PAD_TOP_BASE = 52
const PAD_INLINE_BASE = 64
const FOOTER = 44
/**
 * Average glyph width as a share of the font size, per deck font (DA-024: one 0.55 for every
 * face made a body the editor draws in 10 lines read as 13). Measured on prose at 400 weight
 * (macOS faces, rounded up for Segoe UI and Roboto); headings are semibold, so wider.
 */
const GLYPH_WIDTH: Record<DeckFontId, number> = {
  system: 0.47,
  humanist: 0.47,
  geometric: 0.49,
  rounded: 0.52,
  serif: 0.47,
  didone: 0.48,
  mono: 0.6,
  'google-sans': 0.47,
  inter: 0.49,
  'jetbrains-mono': 0.6,
}
/** The app's own font, when the deck names none (Inter-like). */
const APP_GLYPH_WIDTH = 0.49
const HEADING_EXTRA = 0.03
const glyphWidth = (font: DeckFontId | undefined, heading = false) => {
  const width = font ? GLYPH_WIDTH[font] : APP_GLYPH_WIDTH
  return heading && width < 0.6 ? width + HEADING_EXTRA : width
}
/** A table's minimum width is judged at the old, wider glyph (DA-014 tables must still be flagged). */
const TABLE_MIN_CHAR_WIDTH = 0.55
/** Flag only clear overflow: the estimate must exceed the room by this factor. */
const SLACK = 1.15
/** A title over this many lines crowds out the slide even when the body still fits. */
const MAX_TITLE_LINES = 3

/** A text size, its line height and its average glyph width (a share of `px`). */
type Font = { px: number; lineHeight: number; char: number }

/** Markdown down to the characters a reader sees: link and image text, no markers or URLs. */
function visibleText(line: string): string {
  return line
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/<https?:[^>]*>/g, 'link')
    .replace(/[*_`~]/g, '')
}

/** Lines a run of `text` wraps to in a box `width` wide. */
function wrappedLines(text: string, width: number, font: Font): number {
  const perLine = Math.max(1, Math.floor(width / (font.px * font.char)))
  return Math.max(1, Math.ceil(text.length / perLine))
}

function plainHeight(text: string, width: number, font: Font): number {
  const lines = text.split('\n').reduce((sum, line) => sum + wrappedLines(line, width, font), 0)
  return lines * font.px * font.lineHeight
}

/** A table cell's glyph width as a share of its size (0.81em tabular figures run narrower than prose). */
const TABLE_CHAR_WIDTH = 0.5
/** The header row: 13px uppercase with 0.04em tracking, so wider glyphs. */
const TABLE_HEAD_CHAR_WIDTH = 0.66
const TABLE_HEAD: Font = { px: 13, lineHeight: 1.45, char: TABLE_HEAD_CHAR_WIDTH }
/** Each cell pads 16 on its right; a body row 12 above and below plus a 1px rule, the header 10 below plus 1.5. */
const CELL_PAD = 16

const isTableRule = (line: string) => /^\|[\s:|-]+\|?$/.test(line)
const tableCells = (line: string) => line.replace(/^\||(?<!\\)\|$/g, '').split(/(?<!\\)\|/).map((cell) => visibleText(cell).trim())

/** Lines `text` wraps to between words in `width` px (a word longer than the line takes its own lines). */
function wordLines(text: string, width: number, charPx: number): number {
  const perLine = Math.max(1, Math.floor(width / charPx))
  let lines = 1
  let used = 0
  for (const word of text.split(/\s+/).filter(Boolean)) {
    const need = used ? used + 1 + word.length : word.length
    if (need <= perLine) used = need
    else {
      lines += used ? 1 : 0
      lines += Math.ceil(word.length / perLine) - 1
      used = word.length % perLine || perLine
    }
  }
  return lines
}

/**
 * The height a pipe table takes in a box `width` wide, laid out as the browser's auto table
 * does: each column between its longest word and its longest cell, the room past the minimums
 * shared in proportion, so long cells wrap and their row grows (DA-014: counting every row as
 * one line let a wrapped 7-row table run into the footer unflagged).
 */
function tableHeight(lines: string[], width: number, font: Font): number {
  const header = lines.length > 1 && isTableRule(lines[1]!)
  const rows = lines.filter((line) => !isTableRule(line)).map(tableCells)
  if (!rows.length) return 0
  const body = { px: font.px * 0.81, char: font.px * 0.81 * TABLE_CHAR_WIDTH }
  const head = { px: TABLE_HEAD.px, char: TABLE_HEAD.px * TABLE_HEAD_CHAR_WIDTH }
  const glyph = (row: number) => (header && row === 0 ? head.char : body.char)
  const min: number[] = []
  const max: number[] = []
  rows.forEach((cells, r) =>
    cells.forEach((cell, c) => {
      const longest = Math.max(0, ...cell.split(/\s+/).map((word) => word.length))
      min[c] = Math.max(min[c] ?? 0, longest * glyph(r) + CELL_PAD)
      max[c] = Math.max(max[c] ?? 0, cell.length * glyph(r) + CELL_PAD)
    }),
  )
  const sumMin = min.reduce((sum, w) => sum + w, 0)
  const sumMax = max.reduce((sum, w) => sum + w, 0)
  const share = sumMax <= width ? 1 : sumMin >= width ? 0 : (width - sumMin) / (sumMax - sumMin)
  const columns = min.map((w, c) => w + ((max[c] ?? w) - w) * share)
  return rows.reduce((sum, cells, r) => {
    const tall = Math.max(1, ...cells.map((cell, c) => wordLines(cell, Math.max(1, (columns[c] ?? width) - CELL_PAD), glyph(r))))
    return sum + (header && r === 0 ? tall * head.px * TABLE_HEAD.lineHeight + 11.5 : tall * body.px * font.lineHeight + 25)
  }, 0)
}

/** A Markdown body's height, and how much of it is pipe tables (measured from fixed padding, so judged without slack). */
type BodyHeight = { height: number; table: number }

/**
 * The height a Markdown body takes in a box `width` wide: paragraphs (14 below), list items
 * (indented 1.4em, 10 below; nested ones at 0.88em), pipe tables (4 above, 14 below; `tableHeight`).
 */
function markdownMeasure(markdown: string, width: number, font: Font): BodyHeight {
  let height = 0
  let table = 0
  let gap = 0
  let inParagraph = false
  let tableLines: string[] = []
  const endTable = () => {
    if (!tableLines.length) return
    const rows = tableHeight(tableLines, width, font)
    table += rows
    height += (height ? gap + 4 : 0) + rows
    gap = 14
    tableLines = []
  }
  for (const raw of markdown.split('\n')) {
    const indent = raw.length - raw.trimStart().length
    const line = raw.trim()
    if (line.startsWith('|')) {
      tableLines.push(line)
      inParagraph = false
      continue
    }
    endTable()
    if (line === '') {
      inParagraph = false
      continue
    }
    const item = /^([-*+]|\d+[.)])\s+(.*)$/.exec(line)
    const heading = /^#{1,6}\s+(.*)$/.exec(line)
    if (item) {
      const nested = indent >= 2
      const px = nested ? font.px * 0.88 : font.px
      const inset = font.px * 1.4 * (nested ? 2 : 1)
      height += gap + wrappedLines(visibleText(item[2] ?? ''), width - inset, { ...font, px }) * px * font.lineHeight
      gap = 10
      inParagraph = false
    } else {
      // A line straight after a paragraph line continues that paragraph (a soft break).
      const px = heading ? font.px * 1.2 : font.px
      height += (inParagraph ? 0 : gap) + wrappedLines(visibleText(heading ? (heading[1] ?? '') : line), width, { ...font, px }) * px * font.lineHeight
      gap = 14
      inParagraph = !heading
    }
  }
  endTable()
  return { height, table }
}

/**
 * How wide a pipe table's narrowest layout is: each column at least as wide as its longest word
 * (cells wrap between words, never inside one; 0.81em text, 24px of cell padding). Zero without a table.
 */
function tableMinWidth(markdown: string, font: Font): number {
  const rows = markdown
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line.startsWith('|') && !/^\|[\s:|-]+\|?$/.test(line))
  if (!rows.length) return 0
  const px = font.px * 0.81
  const widths: number[] = []
  for (const row of rows) {
    row
      .replace(/^\||\|$/g, '')
      .split('|')
      .forEach((cell, i) => {
        const longest = Math.max(0, ...visibleText(cell).split(/\s+/).map((word) => word.length))
        widths[i] = Math.max(widths[i] ?? 0, longest * px * TABLE_MIN_CHAR_WIDTH + 24)
      })
  }
  return widths.reduce((sum, width) => sum + width, 0)
}

const visibleLength = (markdown: string) =>
  markdown
    .split('\n')
    .map((line) => visibleText(line.replace(/^\s*(?:[-*+]|\d+[.)]|#{1,6}|>)\s+/, '')).replace(/\|/g, ' ').trim())
    .join(' ')
    .trim().length

const scaled = (font: Font, slide: Slide, element: TextElement): Font => ({
  ...font,
  px: font.px * TEXT_SIZE_SCALE[slide.style?.[element]?.size ?? 'md'],
})

/**
 * Text likely to overflow its slide, judged from the deck's canvas (960x540 or 720x540), each
 * layout's boxes and the text sizes: a title too long, a body (columns, quote, takeaway, caption)
 * with more lines than its box holds. An estimate, conservative by design: it flags clear
 * overflow only, and never speaker notes.
 */
export function slidesOverflowIssues(deck: Deck): SlideOverflowIssue[] {
  return scanDeck(deck).issues
}

/** Every text region the estimate measures, with its text length against its room. */
export function slidesTextRegions(deck: Deck): SlideTextRegion[] {
  return scanDeck(deck).regions
}

function scanDeck(deck: Deck): { issues: SlideOverflowIssue[]; regions: SlideTextRegion[] } {
  const canvas = DESIGN_SIZE[deck.aspect]
  // The deck's spacing token scales the canvas padding (slides-canvas.css `--fb-slide-pad-*`).
  const pad = DECK_SPACING_SCALE[deck.tokens?.spacing ?? 'normal']
  const PAD_TOP = PAD_TOP_BASE * pad
  const PAD_INLINE = PAD_INLINE_BASE * pad
  const contentWidth = canvas.width - PAD_INLINE * 2
  const noFooter = deck.footer === '' && deck.slideNumbers === false
  const issues: SlideOverflowIssue[] = []
  const regions: SlideTextRegion[] = []
  const bodyChar = glyphWidth(deck.fonts?.body)
  const headingChar = glyphWidth(deck.fonts?.heading, true)
  const TITLE: Font = { px: 34, lineHeight: 1.15, char: headingChar }
  const BODY: Font = { px: 21, lineHeight: 1.45, char: bodyChar }

  deck.slides.forEach((slide, index) => {
    const slideNumber = index + 1
    const report = (element: TextElement, message: string, region?: OverflowRegion) =>
      issues.push({
        slideId: slide.id,
        slideNumber,
        element,
        region: overflowRegionLabel(region ?? (element === 'body' ? { kind: 'body' } : { kind: 'slide' })),
        message,
      })
    // Only the cover pads its bottom; other layouts end at the footer, or at the edge without one.
    const bottom = slide.layout === 'title' ? PAD_TOP : noFooter ? 0 : FOOTER
    const room = canvas.height - PAD_TOP - bottom
    // The slack covers the guess in prose wrapping; a table's rows are fixed padding and rules, so
    // its share of the height gets none (the editor flags a table 1px past the footer).
    const over = (need: number, have: number, firm = 0) => need > have + (SLACK - 1) * Math.min(have, Math.max(0, need - firm))
    const lines = (px: number, font: Font) => Math.round(px / (font.px * font.lineHeight))
    // Capacity: the lines the box holds times the characters a line holds (with the box's width
    // and font), else in proportion to how much of the box this text fills.
    const measured = (region: string, text: string | undefined, need: number, have: number, box?: { width: number; font: Font }) => {
      if (!text?.trim() || need <= 0) return
      const chars = visibleLength(text)
      const fill = have > 0 ? need / have : 99
      const capacity = box
        ? Math.floor(Math.max(0, have) / (box.font.px * box.font.lineHeight)) * Math.max(1, Math.floor(box.width / (box.font.px * box.font.char)))
        : Math.floor(chars / fill)
      regions.push({ slideId: slide.id, slideNumber, region, chars, capacity: Math.max(0, capacity), fill: Math.round(fill * 100) / 100 })
    }
    const wide = (element: TextElement, markdown: string | undefined, width: number, font: Font, region?: OverflowRegion) => {
      if (!markdown) return
      const need = tableMinWidth(markdown, font)
      if (need > width * SLACK)
        report(
          element,
          `the table in the ${overflowRegionLabel(region ?? { kind: 'body' })} needs about ${Math.round(need)}px across but its box is ${Math.round(width)}px wide, so its right side is cut off. Use fewer columns or shorter words, or split the table.`,
          region,
        )
    }
    const tooMuch = (element: TextElement, body: BodyHeight, have: number, font: Font, cut: string, text?: string, width = contentWidth) => {
      const need = body.height
      measured(element, text, need, have, { width, font })
      if (!over(need, have, body.table)) return
      const fits = Math.max(1, lines(have, font))
      report(
        element,
        `the ${element} runs to about ${lines(need, font)} lines; its box holds about ${fits} at this size, and text past it is cut off. ${cut}`,
      )
    }

    // A title on top of the slide (every layout but the cover, section, quote and blank).
    let titleHeight = 0
    if (slide.title && ['title-body', 'two-column', 'image', 'chart'].includes(slide.layout)) {
      const font = scaled(TITLE, slide, 'title')
      const titleLines = slide.title.split('\n').reduce((sum, line) => sum + wrappedLines(line, contentWidth, font), 0)
      titleHeight = titleLines * font.px * font.lineHeight + 24
      measured('title', slide.title, titleLines, MAX_TITLE_LINES)
      if (titleLines > MAX_TITLE_LINES)
        report('title', `the title wraps to about ${titleLines} lines and crowds out the slide; keep it to one or two lines and move the rest into the body.`)
    }
    const below = room - titleHeight
    const shorten = 'Cut or split it over two slides (or move detail into notes), or set a smaller style size.'

    switch (slide.layout) {
      case 'title-body': {
        const font = scaled(BODY, slide, 'body')
        if (slide.body) tooMuch('body', markdownMeasure(slide.body, contentWidth, font), below, font, shorten, slide.body)
        wide('body', slide.body, contentWidth, font)
        break
      }
      case 'two-column': {
        const font = scaled({ ...BODY, px: 19 }, slide, 'body')
        const width = (contentWidth - 48) / 2
        const measures = (slide.columns ?? []).map((column) => markdownMeasure(column, width, font))
        const heights = measures.map((m) => m.height)
        const tallest = Math.max(...heights, 0)
        const index = heights.indexOf(tallest)
        ;(slide.columns ?? []).forEach((column, i) => {
          measured(overflowRegionLabel({ kind: 'column', index: i }), column, heights[i] ?? 0, below, { width, font })
          wide('body', column, width, font, { kind: 'column', index: i })
        })
        if (over(tallest, below, measures[index]?.table)) {
          const fits = Math.max(1, lines(below, font))
          report(
            'body',
            `the ${overflowRegionLabel({ kind: 'column', index })} runs to about ${lines(tallest, font)} lines; its box holds about ${fits} at this size, and text past it is cut off. ${shorten}`,
            { kind: 'column', index },
          )
        }
        break
      }
      case 'image':
      case 'chart': {
        // The picture or chart shrinks to what is left; leave it at least a third of the slide.
        const element: TextElement = slide.layout === 'image' ? 'subtitle' : 'body'
        const text = slide.layout === 'image' ? slide.subtitle : slide.body
        const font = scaled({ ...BODY, px: slide.layout === 'image' ? 15 : 18 }, slide, element)
        if (text) tooMuch(element, markdownMeasure(text, contentWidth, font), below - room / 3, font, 'Keep it to a line or two.', text)
        break
      }
      case 'title':
      case 'section': {
        const cover = slide.layout === 'title'
        const width = Math.min(cover ? 720 : 680, contentWidth)
        const font = scaled({ px: cover ? 54 : 46, lineHeight: cover ? 1.06 : 1.15, char: headingChar }, slide, 'title')
        const title = slide.title ? plainHeight(slide.title, width, font) : 0
        const sub = scaled({ px: 22, lineHeight: 1.4, char: bodyChar }, slide, 'subtitle')
        const subtitle = slide.subtitle ? plainHeight(slide.subtitle, width, sub) : 0
        const chrome = cover ? 20 + 6 + (subtitle ? 20 : 0) : 4 + 16 + (subtitle ? 16 : 0)
        measured('title', [slide.title, slide.subtitle].filter(Boolean).join(' '), title + subtitle + chrome, room)
        if (over(title + subtitle + chrome, room)) {
          const element: TextElement = title >= subtitle ? 'title' : 'subtitle'
          report(element, `the ${cover ? 'cover' : 'section'} text is taller than the slide (about ${Math.round(title + subtitle + chrome)}px of ${room}px); shorten the ${element}.`)
        }
        break
      }
      case 'quote': {
        const width = Math.min(760, contentWidth)
        // The quotation is set in the heading font at regular weight.
        const font = scaled({ px: 36, lineHeight: 1.25, char: glyphWidth(deck.fonts?.heading) }, slide, 'body')
        const by = slide.subtitle ? 18 * TEXT_SIZE_SCALE[slide.style?.subtitle?.size ?? 'md'] * BODY.lineHeight + 16 : 0
        if (slide.body) tooMuch('body', markdownMeasure(slide.body, width, font), room - by, font, 'Quote less, or set a smaller style size.', slide.body, width)
        break
      }
      case 'blank': {
        const font = scaled({ px: 30, lineHeight: 1.3, char: bodyChar }, slide, 'body')
        if (slide.body) tooMuch('body', markdownMeasure(slide.body, contentWidth, font), room, font, shorten, slide.body)
        break
      }
    }

    for (const element of slide.elements ?? []) {
      elementOverflow(element, report, deck.fonts?.body)
      const text = 'text' in element && typeof element.text === 'string' ? element.text.trim() : ''
      if (text && (element.type === 'text' || element.type === 'rect' || element.type === 'ellipse')) {
        const shape = element.type !== 'text'
        const font = elementFont(element, deck.fonts?.body)
        const width = Math.max(1, element.w - (shape ? 24 : 0))
        measured(overflowRegionLabel({ kind: 'element', id: element.id }), text, plainHeight(text, width, font), element.h - (shape ? 16 : 0), { width, font })
      }
    }
  })
  return { issues, regions }
}

/**
 * A free element whose text is taller than its box (text boxes at 1.25 line height; rect and
 * ellipse labels inside 8/12 padding), as the editor's on-stage flag measures it.
 */
function elementOverflow(
  element: SlideElement,
  report: (element: TextElement, message: string, region: OverflowRegion) => void,
  deckBody?: DeckFontId,
): void {
  if (element.type !== 'text' && element.type !== 'rect' && element.type !== 'ellipse') return
  const text = element.text?.trim()
  if (!text) return
  const shape = element.type !== 'text'
  const font = elementFont(element, deckBody)
  const width = element.w - (shape ? 24 : 0)
  const height = element.h - (shape ? 16 : 0)
  const need = plainHeight(text, Math.max(1, width), font)
  if (need <= height * SLACK) return
  const region: OverflowRegion = { kind: 'element', id: element.id }
  report(
    'body',
    `the ${overflowRegionLabel(region)} needs about ${Math.round(need)}px of its ${Math.round(height)}px height; text past it is cut off. Shorten it, make the box taller, or set a smaller size.`,
    region,
  )
}

/** A free element's text at its size, in its own font or the deck's body font (bold is wider). */
function elementFont(element: Extract<SlideElement, { type: 'text' | 'rect' | 'ellipse' }>, deckBody?: DeckFontId): Font {
  return { px: element.size ?? ELEMENT_DEFAULT_TEXT_SIZE, lineHeight: 1.25, char: glyphWidth(element.font ?? deckBody, element.bold === true) }
}
