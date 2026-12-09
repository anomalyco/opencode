import { describe, expect, test } from 'bun:test'

import { emptyDesign, validateDesign, type Design, type DesignNode } from './design'
import { lintDesign, requiredRatio } from './design-lint'

/**
 * Design lint and the style-pack fields: contrast is skipped (never guessed) behind a backdrop
 * blur, a multi-stop gradient and rotation; weight 300 keeps the WCAG thresholds; off-token
 * covers gradient stop and shadow layer colours. Every skip is paired with a control that shows
 * the same text is flagged without the feature.
 */

/** Pale grey on white: about 1.6:1, fails at any size. */
const faint = (id: string, extra: Partial<DesignNode> = {}): DesignNode =>
  ({ type: 'text', id, text: 'Faint', style: 'body', color: '#cccccc', ...extra }) as DesignNode

const board = (children: DesignNode[], extra: Partial<Design> = {}): Design => {
  const design: Design = {
    ...emptyDesign('Lint'),
    boards: [{ id: 'b', title: 'B', x: 0, y: 0, w: 1440, h: 800, root: { type: 'frame', id: 'root', layout: 'stack-v', fill: 'background', children } }],
    ...extra,
  }
  const parsed = validateDesign(design)
  if (!parsed.ok) throw new Error(parsed.errors.join('; '))
  return design
}
const contrastIds = (design: Design) => lintDesign(design).filter((issue) => issue.rule === 'contrast').map((issue) => issue.nodeId)
const frame = (id: string, children: DesignNode[], extra: Record<string, unknown> = {}): DesignNode =>
  ({ type: 'frame', id, layout: 'stack-v', children, ...extra }) as DesignNode

describe('contrast with style-pack fields', () => {
  test('backdropBlur: unknown with no fill or a translucent fill; an opaque fill still decides', () => {
    expect(contrastIds(board([frame('glass', [faint('t')])]))).toEqual(['t'])
    expect(contrastIds(board([frame('glass', [faint('t')], { backdropBlur: 0 })]))).toEqual(['t'])
    expect(contrastIds(board([frame('glass', [faint('t')], { backdropBlur: 16 })]))).toEqual([])
    expect(contrastIds(board([frame('glass', [faint('t')], { backdropBlur: 16, fill: '#ffffff99' })]))).toEqual([])
    expect(contrastIds(board([frame('glass', [faint('t')], { backdropBlur: 16, fill: '#ffffff' })]))).toEqual(['t'])
  })

  test('multi-stop and radial gradients are skipped like from/to', () => {
    const stops = [
      { color: '#ffffff', at: 0 },
      { color: '#eeeeee', at: 0.5 },
      { color: '#ffffff', at: 1 },
    ]
    expect(contrastIds(board([frame('g', [faint('t')], { fill: '#ffffff' })]))).toEqual(['t'])
    expect(contrastIds(board([frame('g', [faint('t')], { fill: '#ffffff', gradient: { from: '#ffffff', to: '#ffffff', stops } })]))).toEqual([])
    expect(
      contrastIds(board([frame('g', [faint('t')], { fill: '#ffffff', gradient: { from: '#ffffff', to: '#ffffff', kind: 'radial', center: [0.2, 0.8], stops } })])),
    ).toEqual([])
  })

  test('rotation: the rotated node and its siblings are unknown; multiples of 180 and hidden nodes are not', () => {
    const tilted = (rotate: number, hidden = false): DesignNode => ({ type: 'shape', id: 'badge', kind: 'rect', w: 80, h: 80, fill: '#cccccc', rotate, hidden }) as DesignNode
    expect(contrastIds(board([faint('a'), tilted(0)]))).toEqual(['a'])
    expect(contrastIds(board([faint('a'), tilted(180)]))).toEqual(['a'])
    expect(contrastIds(board([faint('a'), tilted(-360)]))).toEqual(['a'])
    expect(contrastIds(board([faint('a'), tilted(12)]))).toEqual([])
    expect(contrastIds(board([faint('a'), tilted(12, true)]))).toEqual(['a'])
    // Rotated text itself.
    expect(contrastIds(board([faint('a', { rotate: -8 })]))).toEqual([])
    // Only siblings: a cousin in another frame is still checked.
    expect(contrastIds(board([frame('row', [tilted(12)]), frame('other', [faint('a')])]))).toEqual(['a'])
  })

  test('a rotated frame: unknown inside unless its own opaque fill decides', () => {
    expect(contrastIds(board([frame('card', [faint('t')], { rotate: 6 })]))).toEqual([])
    expect(contrastIds(board([frame('card', [faint('t')], { rotate: 6, fill: '#ffffff' })]))).toEqual(['t'])
  })
})

describe('weight 300', () => {
  test('keeps the WCAG thresholds', () => {
    expect(requiredRatio(16, 300)).toBe(4.5)
    expect(requiredRatio(20, 300)).toBe(4.5)
    expect(requiredRatio(24, 300)).toBe(3)
  })

  test('light text is linted like any other weight', () => {
    // #949494 on white is about 3.03:1: fine for 24 px light text, not for 16 px.
    const grey = (id: string, fontSize: number) => ({ type: 'text', id, text: 'Light', style: 'body', color: '#949494', weight: 300, fontSize }) as DesignNode
    expect(contrastIds(board([grey('big', 24), grey('small', 16)]))).toEqual(['small'])
  })
})

describe('off-token: gradient stops and shadow layers', () => {
  const system = { system: { name: 'Sys' } }
  const styled = (extra: Record<string, unknown>) => board([frame('card', [], { fill: 'surface', ...extra })], system)
  const offToken = (design: Design) => lintDesign(design).filter((issue) => issue.rule === 'off-token')

  test('hex stop and layer colours are one finding per field; tokens are clean', () => {
    const design = styled({
      gradient: {
        from: 'primary',
        to: 'surface',
        stops: [
          { color: 'primary', at: 0 },
          { color: '#ff00aa', at: 0.5 },
          { color: '#ff00aa', at: 0.7 },
          { color: '#00ffaa', at: 1 },
        ],
      },
      shadow: [
        { x: 0, y: 8, blur: 24, color: '#0f172a33' },
        { x: 4, y: 4, blur: 0, color: 'text' },
      ],
    })
    const issues = offToken(design)
    expect(issues.map((issue) => issue.id)).toEqual(['off-token:card:gradient', 'off-token:card:shadow'])
    expect(issues[0].message).toContain('#ff00aa, #00ffaa')
    expect(issues[1].message).toContain('#0f172a33')
  })

  test('token colours, presets, from/to hexes and fill-styled frames are not flagged', () => {
    expect(
      offToken(styled({ gradient: { from: 'primary', to: 'surface', stops: [{ color: 'primary', at: 0 }, { color: 'surface', at: 1 }] }, shadow: [{ x: 0, y: 0, blur: 32, color: 'primary' }] })),
    ).toEqual([])
    expect(offToken(styled({ shadow: 'md' }))).toEqual([])
    expect(offToken(styled({ gradient: { from: '#ff0000', to: '#00ff00' } }))).toEqual([])
    expect(
      offToken(
        board([frame('card', [], { fillStyle: 'brand', gradient: { from: 'primary', to: 'surface', stops: [{ color: '#ff00aa', at: 0 }, { color: '#00ffaa', at: 1 }] } })], {
          ...system,
          styles: { fills: [{ id: 'brand', name: 'Brand', fill: 'primary' }] },
        }),
      ),
    ).toEqual([])
  })

  test('shapes: hex gradient stops are flagged', () => {
    const design = board([{ type: 'shape', id: 'blob', kind: 'ellipse', w: 80, h: 80, fill: 'primary', gradient: { from: 'primary', to: 'surface', stops: [{ color: '#123456', at: 0 }, { color: 'surface', at: 1 }] } } as DesignNode], system)
    expect(offToken(design).map((issue) => issue.id)).toEqual(['off-token:blob:gradient'])
  })

  test('nothing is flagged without a design system', () => {
    const design = board([frame('card', [], { fill: 'surface', shadow: [{ x: 0, y: 8, blur: 24, color: '#0f172a33' }] })])
    expect(offToken(design)).toEqual([])
  })
})
