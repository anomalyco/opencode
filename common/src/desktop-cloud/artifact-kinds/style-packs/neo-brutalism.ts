import { buildStylePack } from './build'

export const NEO_BRUTALISM = buildStylePack({
  id: 'neo-brutalism',
  name: 'Neo-brutalism',
  version: 1,
  description: 'Off-white canvas, flat saturated blocks, 2px black outlines on cards, hard zero-blur offset shadows, big grotesk type.',
  guidelines: `Neo-brutalism: loud, flat and honest. Every edge is visible and every shadow is hard.
Grounds: the off-white background or a flat saturated block (surface-alt yellow, primary pink, accent teal). Dark theme: charcoal background, one-step-lighter surfaces, an orange primary.
Ink: text, outlines and rules are the border token and hard shadows the shadow token: pure black in light; in dark both turn off-white so every edge still reads on charcoal (3:1 or more). Never grey hairlines or mid-grey text lighter than muted.
Borders: a 2px border (strokeWidth 2) on cards, panels, popovers and modals. The Button / Secondary and Input mains draw their own 1px outline; the primary button has none and stands out by its fill and hard shadow. 1px border rules for table rows and nav dividers. Dashed 1px (strokePattern) for empty states and drop zones.
Shadows: hard only, custom layers with blur 0. Default [{"x":4,"y":4,"blur":0,"color":"shadow"}]; hero cards and modals x and y 8. The same offset everywhere. Shadows only on things you can click or that float; static content stays flat. Never a preset or blurred shadow.
Radius: tokens.radius (4) on buttons, inputs and cards; 0 for colour-block sections and tables; pills (999) only for tags and tabs. Never mix other radii.
Colour: at most three accents per screen, used as large flat fills under black text. No gradients, glass, backdrop blur, glows or translucency.
Type: Space Grotesk 700 for headings with tight tracking, Inter for body, the mono style (JetBrains Mono) in capitals for labels, prices and tags. Headlines big: h1 48, display 96. A wordmark may span the full width.
Layout: make the grid visible. Split the nav into ruled cells, split heroes into two flat colour halves, put tables in a 2px box with 1px row rules.
Components: the primary button is the pink fill with a black label and the hard shadow; secondary is the background fill with its 1px outline and the same shadow; ghost is plain text with none. Selected state = primary or yellow fill plus the hard shadow; unselected = white with a border and no shadow.
Imagery: flat thick-line illustrations, cut-out photos on a flat block with a border-token outline, pixel art, stickers. Icons in the text colour.
One flourish per screen: a single sticker or badge tilted with rotate between -4 and 6 degrees.
Keep contrast high: black on the accents, white on black.`,
  tokens: {
    colors: {
      background: '#f4f4f0',
      surface: '#ffffff',
      'surface-alt': '#ffc900',
      text: '#000000',
      muted: '#4a4a4a',
      border: '#000000',
      primary: '#ff90e8',
      'on-primary': '#000000',
      accent: '#23a094',
      shadow: '#000000',
    },
    themes: {
      dark: { background: '#1c1c1e', surface: '#2c2c2e', 'surface-alt': '#3a3a3c', text: '#ffffff', muted: '#a1a1a6', border: '#f4f4f0', primary: '#ff6b00', 'on-primary': '#000000', accent: '#c6ff00', shadow: '#f4f4f0' },
    },
    fonts: { heading: 'space-grotesk', body: 'inter', mono: 'jetbrains-mono' },
    radius: 4,
    spacingUnit: 4,
    spacingScale: [4, 8, 12, 16, 24, 32, 48, 64, 96, 128],
  },
  text: {
    display: { fontSize: 96, weight: 700, lineHeight: 0.92, letterSpacing: -4 },
    h1: { fontSize: 48, weight: 700, lineHeight: 1.08, letterSpacing: -1 },
    h2: { fontSize: 32, weight: 700, lineHeight: 1.18, letterSpacing: -0.3 },
    h3: { fontSize: 22, weight: 700, lineHeight: 1.27 },
    body: { fontSize: 16, lineHeight: 1.5 },
    small: { fontSize: 14, weight: 500, lineHeight: 1.43 },
    caption: { fontSize: 12, weight: 700, letterSpacing: 0.7 },
    mono: { fontSize: 13, weight: 700 },
  },
  look: {
    cardRadius: 4,
    cardShadow: [{ x: 4, y: 4, blur: 0, color: 'shadow' }],
    cardStroke: true,
    cardStrokeWidth: 2,
    cardFill: 'surface',
    cardPadding: 24,
    badgeRadius: 999,
    badgeFill: 'surface-alt',
    badgeText: 'text',
    badgeStroke: 'border',
    stickerRotate: -4,
    navFill: 'surface',
    tabActive: 'on-primary',
    tabBar: { activeFill: 'primary' },
    buttonShadow: { primary: [{ x: 4, y: 4, blur: 0, color: 'shadow' }], secondary: [{ x: 4, y: 4, blur: 0, color: 'shadow' }] },
    rowDividers: true,
    buttonSize: 'lg',
    canvas: 'background',
    hero: { fill: 'surface-alt', radius: 4, padding: 48 },
    kicker: 'text',
  },
  copy: {
    product: 'Zinepress',
    navLinks: ['Shop', 'Makers', 'Help'],
    primary: 'Start selling',
    secondary: 'See examples',
    ghost: 'Read the guide',
    inputLabel: 'Shop name',
    inputPlaceholder: 'paper-moth',
    badge: 'NEW',
    cardMeta: 'DIGITAL · PDF',
    cardTitle: 'Risograph starter kit',
    cardBody: 'Twelve templates, three paper guides and a colour cheat sheet for your first print run.',
    rowTitle: 'Sticker sheet vol. 2',
    rowMeta: '48 sold this week',
    rowValue: '$12',
    rowIcon: 'tag',
    tabs: [['Home', 'home'], ['Search', 'search'], ['Sales', 'chart'], ['Me', 'user']],
    heroBadge: 'ZERO FEES IN MAY',
    heroTitle: 'Sell the thing you made. Today.',
    heroLede: 'Upload a file, set a price, share one link. Payouts every Friday, no storefront to build.',
    rows: [
      ['Risograph starter kit', 'Digital · PDF', '$24'],
      ['Sticker sheet vol. 2', '48 sold this week', '$12'],
      ['Type specimen poster', 'Print · A2', '$38'],
    ],
  },
})
