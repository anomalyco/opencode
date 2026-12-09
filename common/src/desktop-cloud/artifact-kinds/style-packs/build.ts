import type { Design, DesignNode, DesignTokens, FrameNode, FrameShadow, Gradient, IconName, Radius, TextStyleDef } from '../design'
import { STYLE_PACK_COMPONENTS, STYLE_PACK_TEXT_STYLES } from '../design-style-pack-catalog'

/**
 * Builds a style pack's design body from its tokens, type scale, a few look knobs and sample copy,
 * so every pack has exactly the contract's components (same ids, names and inner layer ids) and
 * only its look differs. The body publishes a `system`; installStylePack installs it like any
 * other design system.
 */

type TextSpec = Pick<TextStyleDef, 'fontSize' | 'weight' | 'lineHeight' | 'letterSpacing' | 'color'>
type ButtonVariant = 'primary' | 'secondary' | 'ghost'

export type StylePackSpec = {
  id: string
  name: string
  version: number
  description: string
  guidelines: string
  tokens: DesignTokens & { fonts: NonNullable<DesignTokens['fonts']> }
  text: Record<(typeof STYLE_PACK_TEXT_STYLES)[number], TextSpec>
  look: {
    /** Corner radius of cards and panels (buttons and inputs take tokens.radius). */
    cardRadius: Radius
    /** A preset or custom layers (a hard offset is blur 0). */
    cardShadow: FrameShadow
    cardStroke: boolean
    /** The card outline's colour and width (default border, 1). */
    cardStrokeColor?: string
    cardStrokeWidth?: number
    cardFill: string
    cardPadding: number
    /** Frosted glass: backdrop blur (px) on the card, nav and tab bar; pair it with translucent fill tokens. */
    backdropBlur?: number
    badgeRadius: number
    badgeFill: string
    badgeText: string
    /** A 1px badge outline in this colour. */
    badgeStroke?: string
    /** Tilt (degrees) of the example's hero badge only: a sticker. The badge main stays straight. */
    stickerRotate?: number
    navFill: string
    navShadow?: FrameShadow
    tabActive: string
    /** The tab bar's shape: a floating pill or a sheet (per-corner radius), its outline and the active tab's pill. */
    tabBar?: { radius?: Radius; shadow?: FrameShadow; stroke?: 'top' | 'all' | 'none'; activeFill?: string }
    /** Shadows on the button mains (button nodes have none); the main takes tokens.radius so the shadow fits. */
    buttonShadow?: Partial<Record<ButtonVariant, FrameShadow>>
    /** Hairline between list rows. */
    rowDividers: boolean
    buttonSize: 'sm' | 'md' | 'lg'
    /** Example board background. */
    canvas: string
    /** A gradient over the example's canvas (glass needs colour behind it). */
    canvasGradient?: Gradient
    /** The example's hero as a panel: its own fill or gradient, radius and padding. */
    hero?: { fill?: string; gradient?: Gradient; radius?: Radius; padding?: number }
    /** Colour of the card's kicker line (caption). */
    kicker: string
    /**
     * The example's body: a 3-up card grid (default), a bento grid of mixed spans, or a dashboard
     * (KPI cards, a path-drawn chart panel, a table).
     */
    layout?: 'cards' | 'bento' | 'dashboard'
    /** bento: the loud tile's gradient and text colour. */
    loudTile?: { gradient: Gradient; color: string }
    /** dashboard: the chart's line and area colours. */
    chart?: { line: string; area: string; grid: string }
  }
  copy: {
    product: string
    navLinks: [string, string, string]
    primary: string
    secondary: string
    ghost: string
    inputLabel: string
    inputPlaceholder: string
    badge: string
    cardTitle: string
    cardBody: string
    cardMeta: string
    rowTitle: string
    rowMeta: string
    rowValue: string
    rowIcon: IconName
    tabs: [[string, IconName], [string, IconName], [string, IconName], [string, IconName]]
    heroBadge: string
    heroTitle: string
    heroLede: string
    rows: Array<[string, string, string]>
    /** bento: the loud tile's big number and its label; dashboard: the chart title and caption. */
    stat?: [string, string]
  }
}

const TEXT_NAMES: Record<(typeof STYLE_PACK_TEXT_STYLES)[number], string> = {
  display: 'Display',
  h1: 'Heading 1',
  h2: 'Heading 2',
  h3: 'Heading 3',
  body: 'Body',
  small: 'Small',
  caption: 'Caption',
  mono: 'Mono',
}

const nameOf = (id: string) => STYLE_PACK_COMPONENTS.find((entry) => entry.id === id)!.name

function main(id: string, frame: Omit<FrameNode, 'type' | 'id' | 'name' | 'component'>): FrameNode {
  return { type: 'frame', id, name: nameOf(id), component: true, ...frame } as FrameNode
}

function components(spec: StylePackSpec): FrameNode[] {
  const { look, copy } = spec
  const glass = look.backdropBlur ? { backdropBlur: look.backdropBlur } : {}
  const button = (id: string, variant: ButtonVariant, label: string): FrameNode => {
    const shadow = look.buttonShadow?.[variant]
    return main(id, {
      layout: 'stack-h',
      ...(shadow && shadow !== 'none' ? { radius: spec.tokens.radius ?? 8, shadow } : {}),
      children: [{ type: 'button', id: `${id}-button`, label, variant, size: look.buttonSize }],
    })
  }
  const card = main('card', {
    layout: 'stack-v',
    gap: 12,
    padding: look.cardPadding,
    w: 360,
    fill: look.cardFill,
    radius: look.cardRadius,
    ...(look.cardStroke ? { stroke: look.cardStrokeColor ?? 'border', strokeWidth: look.cardStrokeWidth ?? 1 } : {}),
    ...(look.cardShadow !== 'none' && !(Array.isArray(look.cardShadow) && look.cardShadow.length === 0) ? { shadow: look.cardShadow } : {}),
    ...glass,
    children: [
      { type: 'text', id: 'card-meta', text: copy.cardMeta, style: 'caption', textStyle: 'caption', color: look.kicker },
      { type: 'text', id: 'card-title', text: copy.cardTitle, style: 'h3', textStyle: 'h3' },
      { type: 'text', id: 'card-body', text: copy.cardBody, style: 'body', textStyle: 'body', w: 'fill' },
      { type: 'button', id: 'card-action', label: copy.ghost, variant: 'ghost', size: 'sm' },
    ],
  })
  const row = main('list-row', {
    layout: 'stack-h',
    align: 'center',
    gap: 16,
    padding: [12, 0],
    w: 480,
    ...(look.rowDividers ? { stroke: 'border', strokeWidth: 1, strokeSides: ['bottom'] } : {}),
    children: [
      { type: 'icon', id: 'list-row-icon', icon: copy.rowIcon, size: 20, color: 'muted' },
      {
        type: 'frame',
        id: 'list-row-text',
        layout: 'stack-v',
        gap: 4,
        grow: true,
        children: [
          { type: 'text', id: 'list-row-title', text: copy.rowTitle, style: 'body', textStyle: 'body' },
          { type: 'text', id: 'list-row-meta', text: copy.rowMeta, style: 'small', textStyle: 'small', color: 'muted' },
        ],
      },
      { type: 'text', id: 'list-row-value', text: copy.rowValue, style: 'mono', textStyle: 'mono', color: 'muted' },
      { type: 'icon', id: 'list-row-chevron', icon: 'chevron-right', size: 16, color: 'muted' },
    ],
  })
  const nav = main('nav', {
    layout: 'stack-h',
    align: 'center',
    justify: 'between',
    padding: [16, 32],
    w: 1200,
    fill: look.navFill,
    stroke: 'border',
    strokeWidth: 1,
    strokeSides: ['bottom'],
    ...(look.navShadow && look.navShadow !== 'none' ? { shadow: look.navShadow } : {}),
    ...glass,
    children: [
      { type: 'text', id: 'nav-brand', text: copy.product, style: 'h3', textStyle: 'h3' },
      {
        type: 'frame',
        id: 'nav-links',
        layout: 'stack-h',
        gap: 32,
        align: 'center',
        children: copy.navLinks.map((label, index) => ({ type: 'text', id: `nav-link-${index + 1}`, text: label, style: 'small', textStyle: 'small' }) as DesignNode),
      },
      { type: 'button', id: 'nav-action', label: copy.primary, variant: 'primary', size: 'sm' },
    ],
  })
  const tabStroke = look.tabBar?.stroke ?? 'top'
  const tabBar = main('tab-bar', {
    layout: 'stack-h',
    justify: 'around',
    align: 'center',
    padding: [8, 16],
    w: 390,
    fill: look.navFill,
    ...(tabStroke === 'none' ? {} : { stroke: 'border', strokeWidth: 1, ...(tabStroke === 'top' ? { strokeSides: ['top'] } : {}) }),
    ...(look.tabBar?.radius !== undefined ? { radius: look.tabBar.radius } : {}),
    ...(look.tabBar?.shadow && look.tabBar.shadow !== 'none' ? { shadow: look.tabBar.shadow } : {}),
    ...glass,
    children: copy.tabs.map(([label, icon], index) => ({
      type: 'frame',
      id: `tab-${index + 1}`,
      layout: 'stack-v',
      align: 'center',
      gap: 4,
      padding: [4, 8],
      ...(index === 0 && look.tabBar?.activeFill ? { fill: look.tabBar.activeFill, radius: 999, padding: [4, 16] } : {}),
      children: [
        { type: 'icon', id: `tab-${index + 1}-icon`, icon, size: 22, color: index === 0 ? look.tabActive : 'muted' },
        { type: 'text', id: `tab-${index + 1}-label`, text: label, style: 'small', color: index === 0 ? look.tabActive : 'muted' },
      ],
    }) as DesignNode),
  })
  return [
    button('button-primary', 'primary', copy.primary),
    button('button-secondary', 'secondary', copy.secondary),
    button('button-ghost', 'ghost', copy.ghost),
    main('input', { layout: 'stack-v', w: 320, children: [{ type: 'input', id: 'input-field', kind: 'text', label: copy.inputLabel, placeholder: copy.inputPlaceholder, w: 'fill' }] }),
    main('badge', {
      layout: 'stack-h',
      align: 'center',
      padding: [4, 8],
      radius: look.badgeRadius,
      fill: look.badgeFill,
      ...(look.badgeStroke ? { stroke: look.badgeStroke, strokeWidth: 1 } : {}),
      children: [{ type: 'text', id: 'badge-label', text: copy.badge, style: 'caption', color: look.badgeText }],
    }),
    card,
    row,
    nav,
    tabBar,
  ]
}

/** A board composed from instances of the pack's own components: what Buffy builds should look like this. */
function example(spec: StylePackSpec): FrameNode {
  const { copy, look } = spec
  const instance = (id: string, of: string, extra: Partial<FrameNode> = {}): FrameNode =>
    ({ type: 'frame', id, instanceOf: of, layout: 'stack-v', children: [], ...extra }) as FrameNode
  const cardOverrides = (title: string, meta: string, body?: string) => ({
    overrides: { 'card-title': { text: title }, 'card-meta': { text: meta.toUpperCase() }, ...(body ? { 'card-body': { text: body } } : {}) },
  })
  const hero: FrameNode = {
    type: 'frame',
    id: 'ex-hero',
    layout: 'stack-v',
    gap: 16,
    ...(look.hero?.padding !== undefined
      ? { w: 'fill', padding: look.hero.padding, radius: look.hero.radius ?? 0, ...(look.hero.fill ? { fill: look.hero.fill } : {}), ...(look.hero.gradient ? { gradient: look.hero.gradient } : {}) }
      : { maxW: 760 }),
    children: [
      instance('ex-badge', 'badge', { overrides: { 'badge-label': { text: copy.heroBadge } }, ...(look.stickerRotate ? { rotate: look.stickerRotate } : {}) }),
      { type: 'text', id: 'ex-hero-title', text: copy.heroTitle, style: 'h1', textStyle: 'h1', ...(look.hero?.padding !== undefined ? { w: 'fill' } : {}) },
      { type: 'text', id: 'ex-hero-lede', text: copy.heroLede, style: 'body', textStyle: 'body', w: 'fill' },
      {
        type: 'frame',
        id: 'ex-hero-actions',
        layout: 'stack-h',
        gap: 12,
        children: [instance('ex-primary', 'button-primary'), instance('ex-secondary', 'button-secondary')],
      },
    ],
  }
  const list: FrameNode = {
    type: 'frame',
    id: 'ex-list',
    layout: 'stack-v',
    w: 640,
    children: copy.rows.map(([title, meta, value], index) =>
      instance(`ex-row-${index + 1}`, 'list-row', { w: 'fill', overrides: { 'list-row-title': { text: title }, 'list-row-meta': { text: meta }, 'list-row-value': { text: value } } }),
    ),
  }
  const layout = look.layout ?? 'cards'
  let body: DesignNode[]
  if (layout === 'bento') {
    // Mixed spans on a 4-column grid: a 2×2 lead tile, a wide tile, then a small tile and a loud one.
    const [stat, statLabel] = copy.stat ?? ['98%', 'of teams ship weekly']
    const loud = look.loudTile ?? { gradient: { from: 'primary', to: 'accent', angle: 135 }, color: 'on-primary' }
    body = [
      {
        type: 'frame',
        id: 'ex-cards',
        layout: 'grid',
        columns: 4,
        rows: 2,
        gap: 16,
        w: 'fill',
        children: [
          instance('ex-card-1', 'card', { w: 'fill', colSpan: 2, rowSpan: 2 }),
          instance('ex-card-2', 'card', { w: 'fill', colSpan: 2, ...cardOverrides(copy.rows[1][0], copy.rows[1][1]) }),
          instance('ex-card-3', 'card', { w: 'fill', ...cardOverrides(copy.rows[2][0], copy.rows[2][1]) }),
          {
            type: 'frame',
            id: 'ex-loud',
            name: 'Loud tile',
            layout: 'stack-v',
            justify: 'end',
            gap: 8,
            padding: look.cardPadding || 24,
            w: 'fill',
            radius: look.cardRadius,
            gradient: loud.gradient,
            fill: 'primary',
            clip: true,
            children: [
              { type: 'text', id: 'ex-loud-stat', text: stat, style: 'display', textStyle: 'display', color: loud.color },
              { type: 'text', id: 'ex-loud-label', text: statLabel, style: 'small', textStyle: 'small', color: loud.color, w: 'fill' },
            ],
          },
        ],
      },
      list,
    ]
  } else if (layout === 'dashboard') {
    const chart = look.chart ?? { line: 'primary', area: 'surface-alt', grid: 'border' }
    const [chartTitle, chartCaption] = copy.stat ?? ['Activity', 'Last 24 hours']
    // A small line chart drawn with path shapes: three gridlines, a filled area and the line over it.
    const points: Array<[number, number]> = [
      [0, 0.72],
      [0.1, 0.6],
      [0.2, 0.66],
      [0.3, 0.44],
      [0.4, 0.5],
      [0.5, 0.32],
      [0.6, 0.38],
      [0.7, 0.24],
      [0.8, 0.3],
      [0.9, 0.16],
      [1, 0.2],
    ]
    // The plot spans the panel: board width less the main column's and the panel's padding and stroke.
    const plotW = 1440 - 2 * 32 - 2 * (look.cardPadding || 12) - 2
    const plotH = 160
    body = [
      {
        type: 'frame',
        id: 'ex-cards',
        layout: 'grid',
        columns: 3,
        gap: 12,
        w: 'fill',
        children: copy.rows.map(([title, meta, value], index) => instance(`ex-card-${index + 1}`, 'card', { w: 'fill', ...cardOverrides(value, title, meta) })),
      },
      {
        type: 'frame',
        id: 'ex-chart',
        name: 'Chart panel',
        layout: 'stack-v',
        gap: 12,
        padding: look.cardPadding || 12,
        w: 'fill',
        fill: look.cardFill,
        radius: look.cardRadius,
        stroke: 'border',
        strokeWidth: 1,
        children: [
          {
            type: 'frame',
            id: 'ex-chart-head',
            layout: 'stack-h',
            justify: 'between',
            align: 'center',
            w: 'fill',
            children: [
              { type: 'text', id: 'ex-chart-title', text: chartTitle, style: 'h3', textStyle: 'h3' },
              { type: 'text', id: 'ex-chart-caption', text: chartCaption, style: 'caption', textStyle: 'caption', color: 'muted' },
            ],
          },
          {
            type: 'frame',
            id: 'ex-chart-plot',
            name: 'Plot',
            layout: 'absolute',
            w: plotW,
            h: plotH,
            children: [
              ...[0.25, 0.5, 0.75].map(
                (share, index) =>
                  ({ type: 'shape', id: `ex-chart-grid-${index + 1}`, kind: 'rect', x: 0, y: Math.round(plotH * share), w: plotW, h: 1, fill: chart.grid }) as DesignNode,
              ),
              { type: 'shape', id: 'ex-chart-area', name: 'Area', kind: 'path', x: 0, y: 0, w: plotW, h: plotH, vertices: [...points, [1, 1], [0, 1]], closed: true, fill: chart.area },
              { type: 'shape', id: 'ex-chart-line', name: 'Line', kind: 'path', x: 0, y: 0, w: plotW, h: plotH, vertices: points, stroke: chart.line, strokeWidth: 2 },
            ],
          },
        ],
      },
      { ...list, w: 'fill' },
    ]
  } else {
    body = [
      {
        type: 'frame',
        id: 'ex-cards',
        layout: 'grid',
        columns: 3,
        gap: 24,
        w: 'fill',
        children: copy.rows.map(([title, meta], index) => instance(`ex-card-${index + 1}`, 'card', { w: 'fill', ...(index === 0 ? {} : cardOverrides(title, meta)) })),
      },
      list,
    ]
  }
  const dense = layout === 'dashboard'
  return {
    type: 'frame',
    id: 'ex-root',
    layout: 'stack-v',
    fill: look.canvas,
    ...(look.canvasGradient ? { gradient: look.canvasGradient } : {}),
    children: [
      instance('ex-nav', 'nav', { w: 'fill' }),
      {
        type: 'frame',
        id: 'ex-main',
        layout: 'stack-v',
        gap: dense ? 16 : 48,
        padding: dense ? [24, 32] : [64, 128],
        w: 'fill',
        children: [hero, ...body],
      },
    ],
  }
}

export function buildStylePack(spec: StylePackSpec): Design {
  const mains = components(spec)
  return {
    version: 1,
    title: `${spec.name} style pack`,
    tokens: spec.tokens,
    styles: {
      // No colour on the styles: a node's own colour applies, so styled text can sit on dark or primary fills.
      text: STYLE_PACK_TEXT_STYLES.map((id) => {
        const { color: _color, ...rest } = spec.text[id]
        return { id, name: TEXT_NAMES[id], style: id, ...rest }
      }),
    },
    pages: [
      { id: 'components', title: 'Components' },
      { id: 'example', title: 'Example' },
    ],
    boards: [
      {
        id: 'components-board',
        title: `${spec.name} · components`,
        x: 0,
        y: 0,
        w: 1440,
        h: 960,
        page: 'components',
        background: spec.look.canvas,
        root: { type: 'frame', id: 'components-root', layout: 'stack-h', wrap: true, gap: 48, padding: 64, align: 'start', children: mains },
      },
      { id: 'example-board', title: `${spec.name} · example`, x: 0, y: 0, w: 1440, h: spec.look.layout === 'bento' ? 1440 : spec.look.layout === 'dashboard' ? 1120 : 1040, page: 'example', background: spec.look.canvas, root: example(spec) },
    ],
    system: {
      name: spec.name,
      version: spec.version,
      description: spec.description,
      guidelines: spec.guidelines,
      components: STYLE_PACK_COMPONENTS.map((entry) => entry.id),
    },
  } as Design
}
