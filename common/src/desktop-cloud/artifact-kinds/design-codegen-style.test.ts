import { describe, expect, test } from 'bun:test'

import { emptyDesign, validateDesign, type Design, type DesignNode, type FrameNode } from './design'
import { boardToHtml, boardToReact, componentToReact, nodeCode, tailwindClasses } from './design-codegen'
import { exportFontStack, googleFontsHref, tokensToCss, tokensToJson, tokensToTailwind, webFontsOf } from './design-styles'
import { systemPackage } from './design-system'

const transpiler = new Bun.Transpiler({ loader: 'tsx' })

/** One board whose root holds `children`; the design must pass the strict validator. */
function design(children: DesignNode[], patch: Partial<Design> = {}, root: Partial<FrameNode> = {}, validate = true): Design {
  const base = emptyDesign('Style fields')
  const out: Design = {
    ...base,
    ...patch,
    boards: [
      {
        id: 'b',
        title: 'Page',
        x: 0,
        y: 0,
        w: 1200,
        h: 800,
        root: { id: 'root', type: 'frame', layout: 'stack-v', children, ...root },
      },
    ],
  }
  const checked = validateDesign(out)
  if (validate && !checked.ok) throw new Error(`fixture invalid: ${JSON.stringify(checked)}`)
  return out
}

/** The CSS rule of one class in the HTML export. */
function rule(html: string, cls: string): string {
  const match = new RegExp(`\\.${cls} \\{([^}]*)\\}`).exec(html)
  if (!match) throw new Error(`no rule .${cls}`)
  return match[1]
}

describe('custom shadows and backdrop blur', () => {
  const glass = design([
    {
      id: 'card',
      name: 'Card',
      type: 'frame',
      layout: 'stack-v',
      fill: '#ffffff80',
      backdropBlur: 12,
      shadow: [
        { x: 0, y: 0, blur: 24, color: 'primary' },
        { x: 4, y: 4, blur: 0, spread: -1, color: '#00000040', inset: true },
      ],
      children: [],
    },
    { id: 'preset', name: 'Preset', type: 'frame', layout: 'stack-v', shadow: 'md', children: [] },
  ])

  test('HTML: layered box-shadow with token variables, backdrop-filter with the Safari prefix', () => {
    const css = rule(boardToHtml(glass, 'b'), 'card')
    expect(css).toContain('box-shadow: 0 0 24px var(--color-primary), inset 4px 4px 0 -1px #00000040;')
    expect(css).toContain('backdrop-filter: blur(12px);')
    expect(css).toContain('-webkit-backdrop-filter: blur(12px);')
    expect(css).toContain('background-color: #ffffff80;')
    // Presets keep their exact value.
    expect(rule(boardToHtml(glass, 'b'), 'preset')).toContain('box-shadow: 0 4px 12px rgba(15, 23, 42, 0.08), 0 2px 4px rgba(15, 23, 42, 0.06);')
  })

  test('React: shadow-[...] with hex colours and backdrop-blur-[Npx], no prefixed junk class', () => {
    const code = boardToReact(glass, 'b')
    expect(code).toContain('shadow-[0_0_24px_#2563eb,_inset_4px_4px_0_-1px_#00000040]')
    expect(code).toContain('backdrop-blur-[12px]')
    expect(code).not.toContain('-webkit-backdrop-filter')
    expect(() => transpiler.transformSync(code)).not.toThrow()
  })
})

describe('gradients with stops and a radial centre', () => {
  const page = design([
    {
      id: 'hero',
      name: 'Hero',
      type: 'frame',
      layout: 'stack-v',
      gradient: { from: 'primary', to: 'surface', stops: [{ color: '#ff0000', at: 1 }, { color: 'primary', at: 0 }, { color: 'nope', at: 0.5 }] },
      children: [],
    },
    { id: 'orb', name: 'Orb', type: 'shape', kind: 'ellipse', w: 80, h: 80, gradient: { from: 'primary', to: 'surface', kind: 'radial', center: [0.25, 0.75] } },
  ], {}, {}, false) // the unknown stop token fails validation; copy-code exports unvalidated designs

  test('stops win over from/to, sorted by position; an unknown token is transparent', () => {
    const html = boardToHtml(page, 'b')
    expect(rule(html, 'hero')).toContain('background-image: linear-gradient(180deg, var(--color-primary) 0%, transparent 50%, #ff0000 100%);')
    expect(rule(html, 'orb')).toContain('background-image: radial-gradient(circle at 25% 75%, var(--color-primary), var(--color-surface));')
    const code = boardToReact(page, 'b')
    expect(code).toContain('bg-[linear-gradient(180deg,_#2563eb_0%,_transparent_50%,_#ff0000_100%)]')
    expect(code).toContain('bg-[radial-gradient(circle_at_25%_75%,_#2563eb,_#f8fafc)]')
    expect(code).not.toContain('undefined')
  })
})

describe('grid spans and rows', () => {
  const grid = (extra: Partial<FrameNode> = {}, children?: DesignNode[]): Design =>
    design([
      {
        id: 'grid',
        name: 'Bento',
        type: 'frame',
        layout: 'grid',
        columns: 3,
        rows: 2,
        children: children ?? [
          { id: 'wide', name: 'Wide', type: 'frame', layout: 'stack-v', colSpan: 2, rowSpan: 2, children: [] },
          { id: 'huge', name: 'Huge', type: 'text', text: 'Too wide', style: 'body', colSpan: 9 },
          { id: 'one', name: 'One', type: 'text', text: 'One', style: 'body', colSpan: 1 },
        ],
        ...extra,
      },
    ])

  test('HTML: spans clamped to the columns, equal row tracks, all reset under md', () => {
    const html = boardToHtml(grid(), 'b')
    expect(rule(html, 'bento')).toContain('grid-template-rows: repeat(2, minmax(0, 1fr));')
    expect(rule(html, 'wide')).toContain('grid-column: span 2 / span 2;')
    expect(rule(html, 'wide')).toContain('grid-row: span 2 / span 2;')
    expect(rule(html, 'huge')).toContain('grid-column: span 3 / span 3;')
    expect(rule(html, 'one')).not.toContain('grid-column')
    const media = html.slice(html.indexOf('@media (max-width: 767px)'))
    expect(media).toMatch(/\.wide \{\s*grid-column: auto;\s*grid-row: auto;\s*\}/)
    expect(media).toMatch(/\.huge \{\s*grid-column: auto;\s*\}/)
    expect(media).toMatch(/\.bento \{\s*grid-template-columns: minmax\(0, 1fr\);\s*grid-template-rows: none;\s*\}/)
  })

  test('React: mobile-first col-auto md:col-span-N, row tracks and the narrow reset', () => {
    const code = boardToReact(grid(), 'b')
    expect(code).toContain('grid grid-cols-1 md:grid-cols-3 grid-rows-none md:grid-rows-2')
    expect(code).toMatch(/className="[^"]*col-auto md:col-span-2 row-auto md:row-span-2/)
    expect(code).toMatch(/className="[^"]*col-auto md:col-span-3/)
    expect(() => transpiler.transformSync(code)).not.toThrow()
  })

  test('a narrow breakpoint with 2 columns clamps spans there instead of resetting; a child override wins', () => {
    const d = grid({ responsive: { phone: { columns: 2 } } }, [
      { id: 'wide', name: 'Wide', type: 'frame', layout: 'stack-v', colSpan: 3, children: [] },
      { id: 'pick', name: 'Pick', type: 'text', text: 'x', style: 'body', colSpan: 3, responsive: { phone: { colSpan: 1 } } },
    ])
    d.boards[0].breakpoints = [{ id: 'phone', title: 'Phone', w: 390 }]
    expect(validateDesign(d).ok).toBe(true)
    const html = boardToHtml(d, 'b')
    const media = html.slice(html.indexOf('@media'))
    expect(media).toMatch(/\.wide \{\s*grid-column: span 2 \/ span 2;\s*\}/)
    expect(media).toMatch(/\.pick \{[^}]*grid-column: auto;/)
  })

  test('nodeCode on a grid child clamps to the parent grid and carries the reset', () => {
    const code = nodeCode(grid(), 'b', 'huge')!
    expect(code.css).toContain('grid-column: span 3 / span 3;')
    expect(code.css).toContain('grid-column: auto;')
    expect(code.tailwind).toContain('col-auto md:col-span-3')
  })

  test('a row span is clamped to the grid\'s explicit rows', () => {
    const d = grid({}, [{ id: 'tall', name: 'Tall', type: 'frame', layout: 'stack-v', rowSpan: 5, children: [] }])
    expect(rule(boardToHtml(d, 'b'), 'tall')).toContain('grid-row: span 2 / span 2;')
    expect(nodeCode(d, 'b', 'tall')!.css).toContain('grid-row: span 2 / span 2;')
    // No explicit rows: up to the canvas's cap of 12.
    const free = grid({ rows: undefined }, [{ id: 'tall', name: 'Tall', type: 'frame', layout: 'stack-v', rowSpan: 7, children: [] }])
    expect(rule(boardToHtml(free, 'b'), 'tall')).toContain('grid-row: span 7 / span 7;')
  })

  test('a one-column grid with rows keeps its row spans on phones (it does not collapse)', () => {
    const d = grid({ columns: 1, rows: 3 }, [{ id: 'tall', name: 'Tall', type: 'frame', layout: 'stack-v', rowSpan: 2, children: [] }])
    const html = boardToHtml(d, 'b')
    expect(rule(html, 'tall')).toContain('grid-row: span 2 / span 2;')
    expect(html).not.toContain('grid-row: auto;')
    expect(html).not.toContain('grid-template-rows: none;')
    expect(boardToReact(d, 'b')).not.toContain('row-auto')
  })

  test('nodeCode reads the board\'s narrow breakpoint, as the board export does', () => {
    const d = grid({ responsive: { phone: { columns: 2 } } }, [
      { id: 'wide', name: 'Wide', type: 'frame', layout: 'stack-v', colSpan: 3, children: [] },
      { id: 'pick', name: 'Pick', type: 'text', text: 'x', style: 'body', colSpan: 3, responsive: { phone: { colSpan: 1 } } },
    ])
    d.boards[0].breakpoints = [{ id: 'phone', title: 'Phone', w: 390 }]
    expect(validateDesign(d).ok).toBe(true)
    const wide = nodeCode(d, 'b', 'wide')!
    expect(wide.css).toMatch(/@media \(max-width: 767px\) \{\s*\.wide \{\s*grid-column: span 2 \/ span 2;/)
    expect(wide.css).not.toContain('grid-column: auto;')
    expect(nodeCode(d, 'b', 'pick')!.css).toContain('grid-column: auto;')
    expect(wide.tailwind).toContain('col-span-2 md:col-span-3')
  })

  test('spans outside a grid are ignored', () => {
    const d = design([{ id: 't', name: 'Loose', type: 'text', text: 'x', style: 'body', colSpan: 2 }])
    expect(boardToHtml(d, 'b')).not.toContain('grid-column')
  })

  test('Tailwind names stop where old versions stop: arbitrary row spans and tracks above 6', () => {
    expect(tailwindClasses([['grid-row', 'span 8 / span 8']])).toEqual(['row-[span_8_/_span_8]'])
    expect(tailwindClasses([['grid-template-rows', 'repeat(8, minmax(0, 1fr))']])).toEqual(['grid-rows-[repeat(8,minmax(0,1fr))]'])
    expect(tailwindClasses([['grid-column', 'span 12 / span 12']])).toEqual(['col-span-12'])
  })
})

describe('weight 300, per-corner radius and rotation', () => {
  const page = design([
    { id: 'light', name: 'Light', type: 'text', text: 'Thin', style: 'body', weight: 300, rotate: -12.5 },
    { id: 'tab', name: 'Tab', type: 'frame', layout: 'stack-v', radius: [12, 12, 0, 0], rotate: 90, children: [] },
    { id: 'even', name: 'Even', type: 'frame', layout: 'stack-v', radius: [8, 8, 8, 8], children: [] },
    { id: 'flat', name: 'Flat', type: 'frame', layout: 'stack-v', radius: [0, 0, 0, 0], children: [] },
    { id: 'pic', name: 'Pic', type: 'image', alt: 'A photo', placeholder: 'photo', radius: [0, 24, 0, 24] },
    { id: 'box', name: 'Box', type: 'shape', kind: 'rect', w: 40, h: 40, fill: 'primary', radius: [4, 0, 4, 0] },
    { id: 'ell', name: 'Ell', type: 'shape', kind: 'ellipse', w: 40, h: 40, fill: 'primary', radius: [4, 0, 4, 0] },
  ])

  test('HTML', () => {
    const html = boardToHtml(page, 'b')
    expect(rule(html, 'light')).toContain('font-weight: 300;')
    expect(rule(html, 'light')).toContain('rotate: -12.5deg;')
    expect(rule(html, 'tab')).toContain('border-radius: 12px 12px 0px 0px;')
    expect(rule(html, 'tab')).toContain('rotate: 90deg;')
    expect(rule(html, 'even')).toContain('border-radius: 8px;')
    expect(rule(html, 'flat')).not.toContain('border-radius')
    expect(rule(html, 'pic')).toContain('border-radius: 0px 24px 0px 24px;')
    expect(rule(html, 'box')).toContain('border-radius: 4px 0px 4px 0px;')
    expect(rule(html, 'ell')).toContain('border-radius: 50%;')
    expect(rule(html, 'ell')).not.toContain('4px 0px')
    expect(html).not.toContain('NaN')
  })

  test('React', () => {
    const code = boardToReact(page, 'b')
    expect(code).toContain('font-light')
    expect(code).toContain('rotate-[-12.5deg]')
    expect(code).toContain('rounded-[12px_12px_0px_0px]')
    expect(code).toContain('rotate-[90deg]')
    expect(code).toContain('rounded-lg')
    expect(code).toContain('rounded-[0px_24px_0px_24px]')
    expect(code).not.toContain('NaN')
  })
})

describe('web fonts', () => {
  const page = design(
    [
      { id: 'title', name: 'Title', type: 'text', text: 'Hello', style: 'h1' },
      { id: 'copy', name: 'Copy', type: 'text', text: 'Body', style: 'body' },
      { id: 'code', name: 'Code', type: 'text', text: 'x = 1', style: 'mono' },
    ],
    { tokens: { ...emptyDesign().tokens!, fonts: { heading: 'source-serif-4', body: 'inter', mono: 'vt323' } } },
  )

  test('export stacks start at the family name, never the app-only variable', () => {
    expect(exportFontStack('source-serif-4').startsWith("'Source Serif 4', ")).toBe(true)
    expect(exportFontStack('system')).toBe("system-ui, -apple-system, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif")
    for (const out of [boardToHtml(page, 'b'), boardToReact(page, 'b'), tokensToCss(page), tokensToJson(page), tokensToTailwind(page), componentToReact(page, 'nope') ?? '']) {
      expect(out).not.toContain('--fbd-font-')
    }
  })

  test('Google Fonts URL asks only for weights each family has', () => {
    expect(webFontsOf(page.tokens)).toEqual(['source-serif-4', 'inter', 'vt323'])
    expect(googleFontsHref(['playfair-display', 'vt323'])).toBe(
      'https://fonts.googleapis.com/css2?family=Playfair+Display:wght@400;500;600;700;800&family=VT323&display=swap',
    )
    expect(googleFontsHref([])).toBeNull()
    expect(webFontsOf(emptyDesign().tokens)).toEqual([])
  })

  test('HTML: a stylesheet link, the font variables with the web stack, mono from tokens.fonts.mono', () => {
    const html = boardToHtml(page, 'b')
    expect(html).toContain(
      '<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Source+Serif+4:wght@300;400;500;600;700;800&amp;family=Inter:wght@300;400;500;600;700;800&amp;family=VT323&amp;display=swap" />',
    )
    expect(html).toContain("--font-heading: 'Source Serif 4', ")
    expect(html).toContain("--font-body: 'Inter', ")
    expect(html).toContain("--font-mono: 'VT323', ")
    // A system-font design loads nothing.
    expect(boardToHtml(design([{ id: 't', type: 'text', text: 'x', style: 'body' }]), 'b')).not.toContain('fonts.googleapis.com')
  })

  test('React: quotes kept where a family needs them, a header note on loading the fonts', () => {
    const code = boardToReact(page, 'b')
    expect(code).toContain("font-['Source_Serif_4',_Charter")
    // A web body font is set on the board itself (the system stack is left to the project).
    expect(code).toMatch(/<main className="[^"]*font-\[Inter,_/)
    expect(boardToReact(design([{ id: 't', type: 'text', text: 'x', style: 'body' }]), 'b')).not.toMatch(/<main className="[^"]*font-\[/)
    expect(code).toContain('Web fonts: load https://fonts.googleapis.com/css2?family=Source+Serif+4')
    // Single-word families drop their quotes; any family with whitespace keeps (or gets) them,
    // or Tailwind reads font-[Inter_Tight,_…] as a font-weight.
    expect(tailwindClasses([['font-family', "Inter, 'Segoe UI', 'Source Serif 4', serif"]])).toEqual(["font-[Inter,_'Segoe_UI',_'Source_Serif_4',_serif]"])
    expect(tailwindClasses([['font-family', "'Inter Tight', Helvetica Neue, var(--x), sans-serif"]])).toEqual(["font-['Inter_Tight',_'Helvetica_Neue',_var(--x),_sans-serif]"])
    for (const cls of code.match(/font-\[[^\]]*\]/g) ?? []) {
      for (const family of cls.slice(6, -1).split(',_')) expect(family).toMatch(/^'[^']*'$|^[-A-Za-z_][\w-]*$/)
    }
    expect(() => transpiler.transformSync(code)).not.toThrow()
  })

  test('token exports: --font-* with the web stack, mono included, an @import note', () => {
    const css = tokensToCss(page)
    expect(css).toContain("--font-heading: 'Source Serif 4', ")
    expect(css).toContain("--font-mono: 'VT323', ")
    expect(css.split('\n')[0]).toBe(`/* Web fonts: @import url("${googleFontsHref(['source-serif-4', 'inter', 'vt323'])}"); */`)
    const json = JSON.parse(tokensToJson(page))
    expect(json.font.mono.$value.startsWith("'VT323'")).toBe(true)
    const tailwind = tokensToTailwind(page)
    expect(tailwind).toContain('"mono": [')
    expect(tailwind).toContain(`"'Source Serif 4'"`)
    // A system-only design keeps its old first line.
    expect(tokensToCss(emptyDesign()).startsWith(':root {')).toBe(true)
  })

  test('system package README names the fonts to load', () => {
    const readme = systemPackage(page).find((file) => file.path === 'README.md')!.content
    expect(readme).toContain('Web fonts (Source Serif 4, Inter, VT323): load https://fonts.googleapis.com/css2?')
    expect(systemPackage(emptyDesign()).find((file) => file.path === 'README.md')!.content).not.toContain('Web fonts')
  })
})
