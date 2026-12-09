import { buildStylePack } from './build'

export const SWISS_MINIMAL = buildStylePack({
  id: 'swiss-minimal',
  name: 'Swiss minimal',
  version: 2,
  description: 'Strict grid, big tight grotesk type, black on white, one accent, square corners, hairline rules.',
  guidelines: `Build on a 12-column grid with a 4px spacing unit. Snap every element to column edges and align text flush left.
Palette: text black on background white (or the warm surface), muted grey for secondary text, border grey for 1px rules. Exactly one accent, used sparingly: a link, the active indicator, a status dot, a sale price. Never a second hue.
Type: one grotesk (Inter Tight for headings, Inter for body). Headlines large (display or h1 on desktop, h2 on phone), weight 600, tight negative letter spacing. Body 15px. Labels are the caption style in capitals. Mono (JetBrains Mono) for indexes and metadata (N°0001, dimensions, times).
Hierarchy comes from size, weight and space, never colour or decoration. Generous white space: 96-128px between sections, 24-48px inside. An empty-looking screen is correct: do not fill it.
Components are flat: primary button black, secondary a 1px outline, ghost plain text. Radius 0. No shadows on cards or buttons.
Cards are image, title and grey caption with no box: keep the card component's look and do not add fills or shadows. Lists are full-width rows with 1px bottom rules and a right-aligned value. Tables are typographic, columns on the grid.
Nav: wordmark left, small text links right. Tabs: text with an underline on the active one.
Imagery: large rectangular photo placeholders with square corners, in equal grids or full bleed. Icons: thin line, monochrome, 16-20px.
Never use gradients, glass, blur, illustrations, emoji or pills (except a status dot).`,
  tokens: {
    colors: {
      background: '#ffffff',
      surface: '#f2f1ee',
      'surface-alt': '#fafafa',
      text: '#0a0a0a',
      muted: '#5e5e5e',
      border: '#e5e5e5',
      primary: '#0a0a0a',
      'on-primary': '#ffffff',
      accent: '#c42e00',
    },
    themes: { dark: { background: '#0a0a0a', surface: '#161616', 'surface-alt': '#111111', text: '#f5f5f5', muted: '#a3a3a3', border: '#262626', primary: '#f5f5f5', 'on-primary': '#0a0a0a', accent: '#ff5a26' } },
    fonts: { heading: 'inter-tight', body: 'inter', mono: 'jetbrains-mono' },
    radius: 0,
    spacingUnit: 4,
    spacingScale: [4, 8, 12, 16, 24, 32, 48, 64, 96, 128],
  },
  text: {
    display: { fontSize: 72, weight: 600, lineHeight: 1, letterSpacing: -2 },
    h1: { fontSize: 48, weight: 600, lineHeight: 1.05, letterSpacing: -1 },
    h2: { fontSize: 32, weight: 600, lineHeight: 1.1, letterSpacing: -0.5 },
    h3: { fontSize: 20, weight: 600, lineHeight: 1.2 },
    body: { fontSize: 15, lineHeight: 1.6 },
    small: { fontSize: 13, lineHeight: 1.5 },
    caption: { fontSize: 11, weight: 600, letterSpacing: 1 },
    mono: { fontSize: 13 },
  },
  look: {
    cardRadius: 0,
    cardShadow: 'none',
    cardStroke: false,
    cardFill: 'transparent',
    cardPadding: 0,
    badgeRadius: 0,
    badgeFill: 'text',
    badgeText: 'background',
    navFill: 'background',
    tabActive: 'text',
    rowDividers: true,
    buttonSize: 'md',
    kicker: 'muted',
    canvas: 'background',
  },
  copy: {
    product: 'Kante Objects',
    navLinks: ['Index', 'Studio', 'Contact'],
    primary: 'View the collection',
    secondary: 'Request a quote',
    ghost: 'Read more',
    inputLabel: 'Email',
    inputPlaceholder: 'name@studio.com',
    badge: 'NEW',
    cardMeta: 'N°014 · LACQUERED STEEL',
    cardTitle: 'Bench 01',
    cardBody: 'A single folded sheet, 180 × 38 × 45 cm. Made in runs of forty.',
    rowTitle: 'Stool 03',
    rowMeta: 'Oak, oiled · 45 cm',
    rowValue: '€440',
    rowIcon: 'tag',
    tabs: [['Index', 'layout'], ['Search', 'search'], ['Saved', 'bookmark'], ['Account', 'user']],
    heroBadge: 'NEW SEASON',
    heroTitle: 'Furniture for quiet rooms.',
    heroLede: 'Twelve pieces in steel and oak, made in small runs and sold directly from the studio.',
    rows: [
      ['Bench 01', 'Lacquered steel · 180 cm', '€1,280'],
      ['Stool 03', 'Oak, oiled · 45 cm', '€440'],
      ['Shelf 07', 'Powder-coated steel · 6 bays', '€2,100'],
    ],
  },
})
