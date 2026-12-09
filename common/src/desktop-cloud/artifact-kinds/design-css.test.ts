import { describe, expect, test } from 'bun:test'

import {
  DESIGN_FONT_IDS,
  DESIGN_FONT_STACKS,
  DESIGN_WEB_FONTS,
  FONT_IDS,
  FONT_STACKS,
  validateDesign,
  type Design,
  type DesignNode,
  type FrameNode,
} from './design'
import { SHADOW_PRESET_CSS, cornerRadii, fontStack, gradientCss, radiusCss, shadowCss } from './design-css'
import { copyNodes, parseClipboard, pasteNodes } from './design-clipboard'
import { applyResponsive, overridableKeys } from './design-resolve'
import { removeColorToken, tokenUsage } from './design-tree'

const tokens: Record<string, string> = { primary: '#4f46e5', ink: '#0f172a' }
const color = (value: string) => (value.startsWith('#') || value === 'transparent' ? value : tokens[value])

describe('shadowCss', () => {
  test('presets keep their values; none and an empty list draw nothing', () => {
    expect(shadowCss('md', color)).toBe(SHADOW_PRESET_CSS.md)
    expect(shadowCss('inner', color)).toBe('inset 0 2px 6px rgba(15, 23, 42, 0.12)')
    expect(shadowCss('none', color)).toBeUndefined()
    expect(shadowCss(undefined, color)).toBeUndefined()
    expect(shadowCss([], color)).toBeUndefined()
  })
  test('custom layers: a hard offset, a glow, an inset with spread, tokens resolved', () => {
    expect(shadowCss([{ x: 6, y: 6, blur: 0, color: 'ink' }], color)).toBe('6px 6px 0 #0f172a')
    expect(shadowCss([{ x: 0, y: 0, blur: 48, spread: 4, color: '#4f46e599' }], color)).toBe('0 0 48px 4px #4f46e599')
    expect(
      shadowCss(
        [
          { x: 0, y: 1, blur: 0, color: '#ffffff33', inset: true },
          { x: 0, y: 8, blur: 24, spread: -8, color: 'primary' },
        ],
        color,
      ),
    ).toBe('inset 0 1px 0 #ffffff33, 0 8px 24px -8px #4f46e5')
  })
  test('an unknown token draws transparent, never "undefined"', () => {
    expect(shadowCss([{ x: 0, y: 2, blur: 4, color: 'gone' }], color)).toBe('0 2px 4px transparent')
  })
})

describe('gradientCss', () => {
  test('from/to keeps the old output exactly', () => {
    expect(gradientCss({ from: 'primary', to: '#ffffff' }, color)).toBe('linear-gradient(180deg, #4f46e5, #ffffff)')
    expect(gradientCss({ from: 'primary', to: 'ink', angle: 90 }, color)).toBe('linear-gradient(90deg, #4f46e5, #0f172a)')
    expect(gradientCss({ from: 'primary', to: 'ink', kind: 'radial' }, color)).toBe('radial-gradient(circle at center, #4f46e5, #0f172a)')
  })
  test('stops win over from/to and are drawn sorted', () => {
    const css = gradientCss(
      { from: '#000000', to: '#ffffff', angle: 135, stops: [{ color: 'ink', at: 1 }, { color: 'primary', at: 0 }, { color: '#f472b6', at: 0.333 }] },
      color,
    )
    expect(css).toBe('linear-gradient(135deg, #4f46e5 0%, #f472b6 33.3%, #0f172a 100%)')
  })
  test('a radial centre and an unknown stop token', () => {
    expect(
      gradientCss({ from: 'primary', to: 'ink', kind: 'radial', center: [0.25, 0], stops: [{ color: 'nope', at: 0 }, { color: 'ink', at: 1 }] }, color),
    ).toBe('radial-gradient(circle at 25% 0%, transparent 0%, #0f172a 100%)')
  })
})

describe('radiusCss and fontStack', () => {
  test('a number and a per-corner tuple', () => {
    expect(radiusCss(undefined)).toBeUndefined()
    expect(radiusCss(12)).toBe('12px')
    expect(radiusCss([16, 16, 0, 0])).toBe('16px 16px 0px 0px')
    expect(cornerRadii(8)).toEqual([8, 8, 8, 8])
    expect(cornerRadii([1, 2, 3, 4])).toEqual([1, 2, 3, 4])
  })
  test('system ids keep their stacks; web fonts read their variable, then the family, then a system stack', () => {
    for (const id of FONT_IDS) expect(fontStack(id)).toBe(FONT_STACKS[id].stack)
    expect(fontStack('inter-tight')).toBe(`var(--fbd-font-inter-tight, 'Inter Tight'), 'Inter Tight', ${FONT_STACKS.system.stack}`)
    expect(fontStack('vt323')).toBe(`var(--fbd-font-vt323, 'VT323'), 'VT323', ${FONT_STACKS.mono.stack}`)
    expect(fontStack('source-serif-4')).toContain("'Source Serif 4'")
    expect(fontStack(undefined)).toBe(FONT_STACKS.system.stack)
    expect(DESIGN_FONT_STACKS.vt323.category).toBe('pixel')
    expect(DESIGN_FONT_STACKS.nunito.category).toBe('rounded')
    expect(Object.keys(DESIGN_FONT_STACKS).sort()).toEqual([...DESIGN_FONT_IDS].sort())
  })
  test('FONT_IDS is unchanged (slides re-export it)', () => {
    expect([...FONT_IDS]).toEqual(['system', 'humanist', 'geometric', 'rounded', 'serif', 'didone', 'mono'])
    expect(DESIGN_FONT_IDS.slice(FONT_IDS.length)).toEqual([...DESIGN_WEB_FONTS])
  })
})

// ---- the contract's fields through validateDesign

const designWith = (children: DesignNode[], extra: Partial<FrameNode> = {}, more: Partial<Design> = {}): Design => ({
  version: 1,
  title: 'Style pack fields',
  tokens: { colors: { primary: '#4f46e5', ink: '#0f172a' }, fonts: { heading: 'fraunces', body: 'inter', mono: 'jetbrains-mono' } },
  boards: [
    {
      id: 'b',
      title: 'B',
      x: 0,
      y: 0,
      w: 1440,
      h: 900,
      breakpoints: [{ id: 'mobile', title: 'Mobile', w: 390 }],
      root: { type: 'frame', id: 'root', layout: 'grid', columns: 3, rows: 2, children, ...extra },
    },
  ],
  ...more,
})

const full: DesignNode[] = [
  {
    type: 'frame', id: 'card', layout: 'stack-v', colSpan: 2, rowSpan: 1, rotate: -4, radius: [24, 24, 0, 0], backdropBlur: 16, fill: '#ffffff99',
    shadow: [{ x: 8, y: 8, blur: 0, color: 'ink' }, { x: 0, y: 0, blur: 64, spread: 8, color: '#4f46e580', inset: true }],
    gradient: { from: 'primary', to: 'ink', kind: 'radial', center: [0.5, 0.2], stops: [{ color: 'primary', at: 0 }, { color: '#f472b6', at: 0.5 }, { color: 'ink', at: 1 }] },
    responsive: { mobile: { colSpan: 1, rowSpan: 1 } },
    children: [{ type: 'text', id: 't', text: 'Light', style: 'body', weight: 300, rotate: 360, responsive: { mobile: { weight: 300 } } }],
  },
  { type: 'image', id: 'img', placeholder: 'photo', alt: 'Photo', radius: [0, 12, 12, 0] },
  { type: 'shape', id: 'sh', kind: 'rect', w: 40, h: 40, radius: [4, 4, 4, 4], rotate: 45 },
]

describe('schema: the style-pack fields', () => {
  test('a body with every new field validates', () => {
    const result = validateDesign(
      designWith(full, {}, { styles: { text: [{ id: 'light', name: 'Light', style: 'body', weight: 300 }], fills: [{ id: 'f', name: 'F', fill: 'primary', gradient: { from: 'primary', to: 'ink', stops: [{ color: 'primary', at: 0 }, { color: 'ink', at: 1 }] } }] } }),
    )
    expect(result.ok ? 'ok' : result.errors.join('; ')).toBe('ok')
  })

  const frame = (fields: Record<string, unknown>) => designWith([{ type: 'frame', id: 'f', layout: 'stack-v', children: [], ...fields } as DesignNode])
  const layer = { x: 0, y: 2, blur: 4, color: '#000000' }
  const refused: Array<[string, unknown]> = [
    ['5 shadow layers', frame({ shadow: [layer, layer, layer, layer, layer] })],
    ['an empty layer list', frame({ shadow: [] })],
    ['blur 129', frame({ shadow: [{ ...layer, blur: 129 }] })],
    ['x 65', frame({ shadow: [{ ...layer, x: 65 }] })],
    ['spread -65', frame({ shadow: [{ ...layer, spread: -65 }] })],
    ['an unknown layer key', frame({ shadow: [{ ...layer, opacity: 1 }] })],
    ['backdropBlur 65', frame({ backdropBlur: 65 })],
    ['colSpan 13', frame({ colSpan: 13 })],
    ['rowSpan 0', frame({ rowSpan: 0 })],
    ['colSpan 1.5', frame({ colSpan: 1.5 })],
    ['rows 13', frame({ rows: 13 })],
    ['rotate 361', frame({ rotate: 361 })],
    ['1 stop', frame({ gradient: { from: 'ink', to: 'ink', stops: [{ color: 'ink', at: 0 }] } })],
    ['7 stops', frame({ gradient: { from: 'ink', to: 'ink', stops: Array.from({ length: 7 }, (_, i) => ({ color: 'ink', at: i / 6 })) } })],
    ['a stop at 1.2', frame({ gradient: { from: 'ink', to: 'ink', stops: [{ color: 'ink', at: 0 }, { color: 'ink', at: 1.2 }] } })],
    ['a centre at -0.1', frame({ gradient: { from: 'ink', to: 'ink', kind: 'radial', center: [-0.1, 0.5] } })],
    ['3 corners', frame({ radius: [1, 2, 3] })],
    ['a corner of 1000', frame({ radius: [1000, 0, 0, 0] })],
    ['weight 200', designWith([{ type: 'text', id: 't', text: 'x', style: 'body', weight: 200 } as unknown as DesignNode])],
    ['rows on a text node', designWith([{ type: 'text', id: 't', text: 'x', style: 'body', rows: 2 } as unknown as DesignNode])],
    ['backdropBlur on a shape', designWith([{ type: 'shape', id: 's', kind: 'rect', w: 1, h: 1, backdropBlur: 4 } as unknown as DesignNode])],
    ['a font outside the lists', { ...frame({}), tokens: { colors: {}, fonts: { heading: 'comic-sans', body: 'inter' } } }],
  ]
  for (const [name, body] of refused) {
    test(`refused: ${name}`, () => {
      expect(validateDesign(body).ok).toBe(false)
    })
  }

  test('shadow and stop colours must name declared tokens', () => {
    const shadow = validateDesign(frame({ shadow: [{ ...layer, color: 'missing' }] }))
    expect(shadow.ok ? '' : shadow.errors.join()).toContain('node f.shadow.0.color: "missing" is not a colour token')
    const stop = validateDesign(frame({ gradient: { from: 'ink', to: 'ink', stops: [{ color: 'ink', at: 0 }, { color: 'nope', at: 1 }] } }))
    expect(stop.ok ? '' : stop.errors.join()).toContain('node f.gradient.stops.1.color: "nope" is not a colour token')
    const style = validateDesign({ ...frame({}), styles: { fills: [{ id: 's', name: 'S', fill: 'ink', gradient: { from: 'ink', to: 'ink', stops: [{ color: 'x-1', at: 0 }, { color: 'ink', at: 1 }] } }] } })
    expect(style.ok ? '' : style.errors.join()).toContain('fill style s.gradient.stops.0.color')
  })

  test('colSpan and rowSpan are responsive keys on every node type', () => {
    for (const type of ['frame', 'text', 'image', 'icon', 'button', 'input', 'divider', 'shape'] as const) {
      expect(overridableKeys(type)).toContain('colSpan')
      expect(overridableKeys(type)).toContain('rowSpan')
    }
    const card = full[0] as FrameNode
    expect(applyResponsive(card, "mobile")).toMatchObject({ colSpan: 1, rowSpan: 1 })
  })

  test('token walkers see shadow and stop colours', () => {
    const design = designWith(full)
    expect(tokenUsage(design, 'ink')).toBe(3) // a shadow layer, gradient.to and the last stop
    const removed = removeColorToken(design, 'ink')
    expect(JSON.stringify(removed.boards)).not.toContain('"ink"')
    expect(validateDesign(removed).ok).toBe(true)
  })

  test('pasting into a design without the tokens bakes shadow and stop colours to hex', () => {
    const payload = parseClipboard(copyNodes(designWith(full), 'b', ['card'])!)!
    const other: Design = { version: 1, title: 'Other', boards: [{ id: 'o', title: 'O', x: 0, y: 0, w: 400, h: 400, root: { type: 'frame', id: 'o-root', layout: 'stack-v', children: [] } }] }
    const pasted = pasteNodes(other, { boardId: 'o', parentId: 'o-root' }, payload)
    expect(validateDesign(pasted.design).ok).toBe(true)
    const card = pasted.design.boards[0].root.children[0] as FrameNode
    expect(Array.isArray(card.shadow) && card.shadow[0].color).toBe('#0f172a')
    expect(card.gradient?.stops?.map((stop) => stop.color)).toEqual(['#4f46e5', '#f472b6', '#0f172a'])
    expect(card).toMatchObject({ colSpan: 2, rotate: -4, backdropBlur: 16, radius: [24, 24, 0, 0] })
  })
})
