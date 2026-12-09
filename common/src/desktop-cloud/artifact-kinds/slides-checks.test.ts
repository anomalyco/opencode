import { describe, expect, test } from 'bun:test'

import { slidesLayoutIssues } from './slides-layout-report'
import { slidesOverflowIssues } from './slides-overflow'
import type { Deck, Slide } from './slides'

// DA-024: the agent-side fit and contrast checks raised alarms the editor does not.

const deckOf = (slides: Slide[], extra: Partial<Deck> = {}): Deck => ({ version: 1, title: 'T', aspect: '16:9', slides, ...extra })

const Q3 = {
  fonts: { heading: 'inter', body: 'system' },
  tokens: { colors: { ink: '#f4f6f9', soft: '#a3adbd', accent: '#f0b04a', paper: '#13171e', tint: '#202836' } },
  footer: 'Q3 Review · Go-to-Market · Internal',
} satisfies Partial<Deck>

describe('overflow estimate', () => {
  // Q3 Review's "plan" slide: the editor draws a one-line title and two-line items, ending at
  // 348 of the body's 372px; the estimate said "13 lines in an 11-line box".
  const plan: Slide = {
    id: 'plan',
    layout: 'title-body',
    title: 'Ninety days, and the budget behind it',
    style: { title: { size: 'lg' } },
    body: [
      '1. **Weeks 1–4 — Instrument and rebuild the first week.** Guided setup to a shared workspace with three sources; *45% of trials reach first value inside seven days*',
      "2. **Weeks 5–8 — Launch the primary segment motion.** Positioning page, buyer's guide, two customer stories, a five-question script; *40 qualified opportunities*",
      '3. **Weeks 9–12 — Prove the economics.** Packaging tests, the agency partner programme, the security package; *payback under twelve months*',
      '4. **Budget:** 40% product-led self-serve · 25% content and search · 20% founder-led outbound · 10% partners · 5% events',
      '',
      '*Two rules: no launch without a measurement plan, and a decision date for every experiment.*',
    ].join('\n'),
  }

  test('a slide the editor draws as fitting is not flagged', () => {
    expect(slidesOverflowIssues(deckOf([plan], Q3))).toEqual([])
  })

  test('the same body with two more items still is', () => {
    const longer = { ...plan, body: `${plan.body}\n5. ${'More detail on the plan, '.repeat(6)}\n6. ${'And more again. '.repeat(8)}` }
    expect(slidesOverflowIssues(deckOf([longer], Q3)).map((issue) => issue.region)).toEqual(['body'])
  })

  test('a monospace body wraps sooner than a sans one', () => {
    const body = `- ${'word '.repeat(200)}`
    const slide: Slide = { id: 's', layout: 'title-body', title: 'T', body }
    expect(slidesOverflowIssues(deckOf([slide], { fonts: { body: 'system' } }))).toEqual([])
    expect(slidesOverflowIssues(deckOf([slide], { fonts: { body: 'mono' } })).map((issue) => issue.region)).toEqual(['body'])
  })
})

describe('contrast', () => {
  // S10: white labels on a navy band over the header row; the check compared them to the slide.
  const band: Slide = {
    id: 'plans',
    layout: 'blank',
    elements: [
      { id: 'band', type: 'rect', x: 64, y: 104, w: 832, h: 38, fill: 'ink' },
      { id: 'starter', type: 'text', x: 330, y: 113, w: 150, h: 20, text: 'STARTER', size: 13, color: 'paper', bold: true },
      { id: 'team', type: 'text', x: 510, y: 113, w: 150, h: 20, text: 'TEAM', size: 13, color: 'paper', bold: true },
    ],
  }

  test('text on a filled shape is judged against that shape', () => {
    expect(slidesLayoutIssues(deckOf([band])).filter((issue) => issue.kind === 'contrast')).toEqual([])
  })

  test('the same text off the shape is still flagged against the slide', () => {
    const off: Slide = { ...band, elements: [band.elements![0]!, { ...band.elements![1]!, y: 300 } as never] }
    expect(slidesLayoutIssues(deckOf([off])).filter((issue) => issue.kind === 'contrast').map((issue) => issue.elements)).toEqual([['starter']])
  })

  test('a shape drawn over the text does not count as behind it', () => {
    const over: Slide = { ...band, elements: [band.elements![1]!, band.elements![0]!] }
    expect(slidesLayoutIssues(deckOf([over])).filter((issue) => issue.kind === 'contrast').map((issue) => issue.elements)).toEqual([['starter']])
  })
  // DA-074: on a slide's own background the canvas swaps in an ink that reads; Checks judges
  // that ink, not the theme's.
  test("text on a slide's own background is judged in the ink the canvas draws", () => {
    const contrast = (slide: Slide, extra?: Partial<Deck>) =>
      slidesLayoutIssues(deckOf([slide], extra)).filter((issue) => issue.kind === 'contrast')
    const navy: Slide = {
      id: 'navy',
      layout: 'title-body',
      title: 'Results',
      background: '#1f3a5f',
      elements: [{ id: 'note', type: 'text', x: 64, y: 300, w: 300, h: 40, text: 'Up 12%', size: 20 }],
    }
    expect(contrast(navy)).toEqual([])
    // A mid grey reads with neither ink: the slide's text is flagged.
    expect(contrast({ ...navy, elements: undefined, background: '#777777' }).map((issue) => issue.message)).toEqual([
      expect.stringContaining("the slide's text is"),
    ])
    // The deck's own ink already reads on the background, so it is kept and judged as it is.
    expect(contrast(navy, { tokens: Q3.tokens })).toEqual([])
    // A filled shape takes the deck's ink back for its own text: theme ink on a paper fill reads.
    const card: Slide = {
      ...navy,
      elements: [{ id: 'card', type: 'rect', x: 64, y: 200, w: 300, h: 120, fill: 'paper', text: 'Up 12%', size: 20 }],
    }
    expect(contrast(card)).toEqual([])
    // A separate text box over that fill keeps the slide's swapped ink (white on navy), so on the
    // light theme's white paper it is flagged.
    const over: Slide = {
      ...navy,
      elements: [
        { id: 'card', type: 'rect', x: 64, y: 200, w: 300, h: 120, fill: 'paper' },
        { id: 'label', type: 'text', x: 80, y: 220, w: 200, h: 40, text: 'Up 12%', size: 20 },
      ],
    }
    expect(contrast(over).map((issue) => issue.elements)).toEqual([['label']])
  })
})

describe('missing title', () => {
  test('a slide with nothing on it yet is not flagged; one with content and no title is', () => {
    const titles = (slide: Slide) => slidesLayoutIssues(deckOf([slide])).filter((issue) => issue.kind === 'missing-title')
    expect(titles({ id: 'new', layout: 'title-body' })).toEqual([])
    expect(titles({ id: 'body', layout: 'title-body', body: '- a point' })).toHaveLength(1)
    expect(titles({ id: 'box', layout: 'title-body', elements: [{ id: 'r', type: 'rect', x: 0, y: 0, w: 10, h: 10 }] })).toHaveLength(1)
  })
})
