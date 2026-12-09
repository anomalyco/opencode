import type { Design, DesignBoard, DesignNode, InstalledSystem } from './design'
import { removeBoardDetaching } from './design-components'
import { STYLE_PACK_CATALOG, stylePackIdOf, type StylePackEntry } from './design-style-pack-catalog'
import { uninstallRecord } from './design-system'
import { BENTO_GRID } from './style-packs/bento-grid'
import { CORPORATE_SAAS } from './style-packs/corporate-saas'
import { DARK_DEV_TOOL } from './style-packs/dark-dev-tool'
import { DATA_DENSE } from './style-packs/data-dense'
import { EDITORIAL } from './style-packs/editorial'
import { GLASSMORPHISM } from './style-packs/glassmorphism'
import { LUXURY_PREMIUM } from './style-packs/luxury-premium'
import { NEO_BRUTALISM } from './style-packs/neo-brutalism'
import { ORGANIC_WELLNESS } from './style-packs/organic-wellness'
import { PLAYFUL_GAMIFIED } from './style-packs/playful-gamified'
import { RETRO_Y2K } from './style-packs/retro-y2k'
import { SOFT_CLAY } from './style-packs/soft-clay'
import { SWISS_MINIMAL } from './style-packs/swiss-minimal'
import { VIBRANT_GRADIENT } from './style-packs/vibrant-gradient'

/** Every built-in style pack's design body, by pack id. Each publishes a system. */
export const STYLE_PACK_DESIGNS: Record<string, Design> = {
  'swiss-minimal': SWISS_MINIMAL,
  editorial: EDITORIAL,
  'corporate-saas': CORPORATE_SAAS,
  'dark-dev-tool': DARK_DEV_TOOL,
  'neo-brutalism': NEO_BRUTALISM,
  'playful-gamified': PLAYFUL_GAMIFIED,
  'soft-clay': SOFT_CLAY,
  'retro-y2k': RETRO_Y2K,
  glassmorphism: GLASSMORPHISM,
  'vibrant-gradient': VIBRANT_GRADIENT,
  'organic-wellness': ORGANIC_WELLNESS,
  'bento-grid': BENTO_GRID,
  'luxury-premium': LUXURY_PREMIUM,
  'data-dense': DATA_DENSE,
}

export type StylePack = StylePackEntry & { design: Design; version: number }

export function stylePack(id: string): StylePack | null {
  const entry = STYLE_PACK_CATALOG.find((item) => item.id === id)
  const design = STYLE_PACK_DESIGNS[id]
  if (!entry || !design) return null
  return { ...entry, design, version: design.system?.version ?? 1 }
}

/** The pack an installed system came from, when its artifact id is a pack's ("pack:<id>"). */
export function stylePackForArtifact(artifactId: string): StylePack | null {
  const id = stylePackIdOf(artifactId)
  return id ? stylePack(id) : null
}

/** The id prefix an installed system's copies carry ("sys-editorial" → "ds-editorial-"). */
export const copyPrefix = (entry: InstalledSystem) => `${entry.id.replace(/^sys-/, 'ds-')}-`

/** Keys whose string values are words or ids, never colour references. */
const PROSE_KEYS = new Set(['id', 'text', 'label', 'name', 'title', 'alt', 'placeholder', 'src', 'description', 'guidelines', 'linkTo', 'instanceOf', 'textStyle', 'fillStyle', 'page'])

/** Applies `fn` to every string that could name a colour token (prose and id keys aside), deeply. */
function mapColorStrings(value: unknown, fn: (text: string) => string, key?: string): unknown {
  if (typeof value === 'string') return key && PROSE_KEYS.has(key) ? value : fn(value)
  if (Array.isArray(value)) return value.map((item) => mapColorStrings(item, fn, key))
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, mapColorStrings(item, fn, name)]))
  return value
}

/** Which of `names` anything in the design names (nodes, styles, variables, notes), the board `skipBoard` aside. */
function tokensInUse(design: Design, names: Set<string>, skipBoard?: string): Set<string> {
  const used = new Set<string>()
  const see = (text: string) => {
    if (names.has(text)) used.add(text)
    return text
  }
  const { tokens: _tokens, installedSystems: _installed, system: _system, boards, ...rest } = design
  mapColorStrings(rest, see)
  for (const board of boards) if (board.id !== skipBoard) mapColorStrings(board, see)
  return used
}

/**
 * Frees the colour tokens only `from` brought: names it installed that `keep` (the incoming pack's) does not
 * declare and nothing outside its own board names leave tokens.colors and the dark theme. References on its
 * board (which is about to go) are pinned to the token's hex, so the design stays valid until then.
 */
function releasePackTokens(design: Design, from: InstalledSystem, keep: Set<string>): Design {
  const colors = design.tokens?.colors
  if (!colors) return design
  const candidates = new Set((from.tokens ?? []).filter((name) => !keep.has(name) && Object.hasOwn(colors, name)))
  if (!candidates.size) return design
  const used = tokensInUse(design, candidates, from.boardId)
  const freed = new Map([...candidates].filter((name) => !used.has(name)).map((name) => [name, colors[name]]))
  if (!freed.size) return design
  const tokens = { ...design.tokens!, colors: Object.fromEntries(Object.entries(colors).filter(([name]) => !freed.has(name))) }
  const dark = Object.fromEntries(Object.entries(tokens.themes?.dark ?? {}).filter(([name]) => !freed.has(name)))
  if (Object.keys(dark).length) tokens.themes = { dark }
  else delete tokens.themes
  const pin = (text: string) => freed.get(text) ?? text
  return { ...design, tokens, boards: design.boards.map((board) => (board.id === from.boardId ? (mapColorStrings(board, pin) as DesignBoard) : board)) }
}

/** What a pack about to replace `from` will install: its copy prefix, colour token names and style ids. */
export type IncomingPack = { prefix: string; tokens: string[]; textStyles: string[]; fillStyles: string[] }

/**
 * Makes room for a swap before the new pack is merged in, so swapping never hits the token or style caps:
 * `from`'s own colour tokens go (as in releasePackTokens), and each of its text and fill styles the new pack
 * also declares is renamed to the new pack's id for it (references follow), so the install replaces it in
 * place instead of adding beside it. Pure; swapStylePack finishes the swap after the install.
 */
export function prepareStylePackSwap(design: Design, from: InstalledSystem, to: IncomingPack): Design {
  let next = releasePackTokens(design, from, new Set(to.tokens))
  const fromPrefix = copyPrefix(from)
  const rename = (owned: string[] | undefined, incoming: string[], existing: Array<{ id: string }>) => {
    const wanted = new Set(incoming)
    const taken = new Set(existing.map((style) => style.id))
    const map = new Map<string, string>()
    for (const id of owned ?? []) {
      if (!id.startsWith(fromPrefix) || !taken.has(id)) continue
      const target = `${to.prefix}${id.slice(fromPrefix.length)}`.slice(0, 64)
      if (wanted.has(target) && !taken.has(target)) map.set(id, target)
    }
    return map
  }
  const text = rename(from.textStyles, to.textStyles, next.styles?.text ?? [])
  const fill = rename(from.fillStyles, to.fillStyles, next.styles?.fills ?? [])
  if (!text.size && !fill.size) return next
  const visit = (node: DesignNode): DesignNode => {
    const out: Record<string, unknown> = { ...node }
    if (node.type === 'text' && node.textStyle && text.has(node.textStyle)) out.textStyle = text.get(node.textStyle)
    if ((node.type === 'frame' || node.type === 'shape') && node.fillStyle && fill.has(node.fillStyle)) out.fillStyle = fill.get(node.fillStyle)
    if (node.type === 'frame') out.children = node.children.map(visit)
    return out as unknown as DesignNode
  }
  const styles = { ...next.styles }
  if (styles.text) styles.text = styles.text.map((style) => (text.has(style.id) ? { ...style, id: text.get(style.id)! } : style))
  if (styles.fills) styles.fills = styles.fills.map((style) => (fill.has(style.id) ? { ...style, id: fill.get(style.id)! } : style))
  next = { ...next, styles, boards: next.boards.map((board) => ({ ...board, root: visit(board.root) as typeof board.root })) }
  return next
}

/**
 * Switches a design from one installed pack to another that is already installed alongside it:
 * every instance, override, text style and fill style naming one of `from`'s copies is re-pointed
 * at `to`'s copy with the same contract id (every pack shares them), then `from`'s board, page,
 * styles and record go. The layout stays; the look becomes `to`'s. Pure.
 */
export function swapStylePack(design: Design, from: InstalledSystem, to: InstalledSystem, toDark?: Record<string, string>): Design {
  const fromPrefix = copyPrefix(from)
  const toPrefix = copyPrefix(to)
  const repoint = (id: string | undefined, known: Set<string>) => {
    if (!id?.startsWith(fromPrefix)) return id
    const next = `${toPrefix}${id.slice(fromPrefix.length)}`.slice(0, 64)
    return known.has(next) ? next : id
  }
  const toComponents = new Set(to.components ?? [])
  const toText = new Set(to.textStyles ?? [])
  const toFill = new Set(to.fillStyles ?? [])
  const toNodeIds = new Set<string>()
  const toBoard = design.boards.find((board) => board.id === to.boardId)
  const collect = (node: DesignNode) => {
    toNodeIds.add(node.id)
    if (node.type === 'frame') node.children.forEach(collect)
  }
  if (toBoard) collect(toBoard.root)
  const visit = (node: DesignNode): DesignNode => {
    const out: Record<string, unknown> = { ...node }
    // A prototype's variant switch names a main: follow it too, or pruneDangling drops the interaction.
    if (node.interactions?.some((entry) => entry.action === 'setVariant'))
      out.interactions = node.interactions.map((entry) =>
        entry.action === 'setVariant' && typeof entry.value === 'string' ? { ...entry, value: repoint(entry.value, toComponents) } : entry,
      )
    if (node.type === 'text' && node.textStyle) out.textStyle = repoint(node.textStyle, toText)
    if ((node.type === 'frame' || node.type === 'shape') && node.fillStyle) out.fillStyle = repoint(node.fillStyle, toFill)
    if (node.type === 'frame') {
      if (node.instanceOf) out.instanceOf = repoint(node.instanceOf, toComponents)
      if (node.overrides) out.overrides = Object.fromEntries(Object.entries(node.overrides).map(([id, value]) => [repoint(id, toNodeIds) ?? id, value]))
      out.children = node.children.map(visit)
    }
    return out as unknown as DesignNode
  }
  let next: Design = {
    ...design,
    boards: design.boards.map((board) => (board.id === from.boardId ? board : { ...board, root: visit(board.root) as typeof board.root })),
  }
  if (from.boardId && next.boards.some((board) => board.id === from.boardId)) next = removeBoardDetaching(next, from.boardId)
  // The old pack's own colours go unless something still names them, or they pile up to the token cap.
  const toTokens = new Set(to.tokens ?? [])
  next = releasePackTokens(next, from, toTokens)
  // The old pack's dark values go unless the new pack sets its own (mergeTokens keeps a base dark theme);
  // an old-only colour the design still uses keeps its dark value with it.
  const dark = next.tokens?.themes?.dark
  if (dark && next.tokens) {
    const stillUsed = (name: string) => !toTokens.has(name) && Object.hasOwn(next.tokens!.colors, name)
    const kept = Object.fromEntries(Object.entries(dark).filter(([name]) => !(from.tokens ?? []).includes(name) || toDark?.[name] !== undefined || stillUsed(name)))
    const tokens = { ...next.tokens }
    if (Object.keys(kept).length) tokens.themes = { dark: kept }
    else delete tokens.themes
    next = { ...next, tokens }
  }
  // Its page goes only when nothing else lives there (a board, note or link card).
  const pageInUse = (pageId: string) =>
    next.boards.some((board) => board.page === pageId) || (next.notes ?? []).some((note) => note.page === pageId) || (next.links ?? []).some((link) => link.page === pageId)
  if (from.pageId && next.pages && !pageInUse(from.pageId)) {
    const pages = next.pages.filter((page) => page.id !== from.pageId)
    next = { ...next, pages: pages.length ? pages : undefined }
    if (!next.pages) delete next.pages
  }
  const dropText = new Set(from.textStyles ?? [])
  const dropFill = new Set(from.fillStyles ?? [])
  if (next.styles) {
    const text = (next.styles.text ?? []).filter((style) => !dropText.has(style.id))
    const fills = (next.styles.fills ?? []).filter((style) => !dropFill.has(style.id))
    next = { ...next, styles: { ...next.styles, text: text.length ? text : undefined, fills: fills.length ? fills : undefined } }
    if (!next.styles!.text) delete next.styles!.text
    if (!next.styles!.fills) delete next.styles!.fills
  }
  return uninstallRecord(next, from.id)
}
