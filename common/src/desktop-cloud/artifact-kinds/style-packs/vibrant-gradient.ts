import { buildStylePack } from './build'

export const VIBRANT_GRADIENT = buildStylePack({
  id: 'vibrant-gradient',
  name: 'Vibrant gradient',
  version: 1,
  description: 'Bold consumer style: one big multi-stop gradient hero, huge figures, pill buttons with coloured glows, tinted soft cards and candy accents.',
  guidelines: `Vibrant gradient: a confident consumer product with one loud hero and calm content under it.
Themes: the dark theme (plum-black) is the signature for finance, music and media; the light theme is a warm off-white with a coral glow.
Every main screen gets ONE hero zone over the top 40-50%: a multi-stop gradient (hero-a, hero-b, hero-c, then the background so it fades out by about 60% of the hero) or a radial glow placed with "center". Nothing else gets a large gradient. Set gradient colours as tokens so the dark theme swaps them.
Centre one huge figure in the hero (display, weight 800, tight tracking). Shrink the cents. A muted label above it and a pill chip below.
Under the hero, a row of four round 48px action buttons with short labels.
Content lives in cards: radius 20, padding 20, gap 12. Light cards are white with a violet-tinted soft shadow ([{"x":0,"y":8,"blur":24,"spread":-4,"color":"shadow-tint"}]); in dark the shadow-tint token is clear, so cards rely on their surface.
Buttons are pills, large. One primary per screen: the hot-pink primary with a coloured glow ([{"x":0,"y":8,"blur":28,"color":"glow-primary"}]). Secondary is the outlined pill: the background fill with a 1px border.
The tab bar is a floating pill inset 12-16px from the edges, with the active tab on a tinted pill and a soft float shadow.
Type: DM Sans 700-800 for headings and numbers, Inter 500 for body. Never a weight below 500 for UI text. Tabular numbers in mono.
Accents (primary pink, accent violet) go on chips, 44px icon tiles (radius 12, each its own candy gradient) and highlights. The success token for gains and danger for losses.
For media screens, tint the hero gradient from the artwork's dominant colour down to the background.
Text on gradients sits over the darker part; body text never sits on a bright blob.
List rows: an emoji, logo or avatar circle on the left, the amount right-aligned in bold.
Keep it airy: one idea per card, 16px gutters on mobile, a large rounded hero container on web.`,
  tokens: {
    colors: {
      background: '#fff8f5',
      surface: '#ffffff',
      'surface-alt': '#f4eeff',
      text: '#14101f',
      muted: '#6b6478',
      border: '#ece6f2',
      primary: '#d81b60',
      'on-primary': '#ffffff',
      accent: '#5b3df5',
      'hero-a': '#ff9a76',
      'hero-b': '#ffc4a3',
      'hero-c': '#fff1e8',
      glow: '#efe8ff',
      'shadow-tint': '#5b2bd924',
      'shadow-float': '#14101f38',
      'glow-primary': '#d81b6059',
      success: '#0f8a4a',
      danger: '#d92d20',
    },
    themes: {
      dark: {
        background: '#0b0614',
        surface: '#1c1428',
        'surface-alt': '#2a2138',
        text: '#ffffff',
        muted: '#a79fb5',
        border: '#2e2540',
        primary: '#ff3d7f',
        'on-primary': '#0b0614',
        accent: '#6c4dff',
        'hero-a': '#5b2bd9',
        'hero-b': '#3a1a8c',
        'hero-c': '#1a0b2e',
        glow: '#24113f',
        'shadow-tint': '#00000000',
        'shadow-float': '#00000080',
        'glow-primary': '#ff3d7f66',
        success: '#34d399',
        danger: '#ff6b6b',
      },
    },
    fonts: { heading: 'dm-sans', body: 'inter', mono: 'jetbrains-mono' },
    radius: 24,
    spacingUnit: 4,
    spacingScale: [4, 8, 12, 16, 20, 24, 32, 40, 48, 56, 64, 72, 128],
  },
  text: {
    display: { fontSize: 56, weight: 800, lineHeight: 1.07, letterSpacing: -1.7 },
    h1: { fontSize: 34, weight: 800, lineHeight: 1.18, letterSpacing: -0.7 },
    h2: { fontSize: 26, weight: 700, lineHeight: 1.23, letterSpacing: -0.4 },
    h3: { fontSize: 20, weight: 700, lineHeight: 1.3, letterSpacing: -0.2 },
    body: { fontSize: 16, weight: 500, lineHeight: 1.5 },
    small: { fontSize: 14, weight: 500, lineHeight: 1.43 },
    caption: { fontSize: 12, weight: 600, letterSpacing: 0.3 },
    mono: { fontSize: 13, weight: 500 },
  },
  look: {
    cardRadius: 20,
    cardShadow: [{ x: 0, y: 8, blur: 24, spread: -4, color: 'shadow-tint' }],
    cardStroke: false,
    cardFill: 'surface',
    cardPadding: 20,
    badgeRadius: 999,
    badgeFill: 'primary',
    badgeText: 'on-primary',
    navFill: 'surface',
    tabActive: 'text',
    tabBar: { radius: 999, stroke: 'none', activeFill: 'surface-alt', shadow: [{ x: 0, y: 12, blur: 32, spread: -6, color: 'shadow-float' }] },
    buttonShadow: { primary: [{ x: 0, y: 8, blur: 28, color: 'glow-primary' }] },
    rowDividers: true,
    buttonSize: 'lg',
    canvas: 'background',
    canvasGradient: {
      kind: 'radial',
      from: 'glow',
      to: 'background',
      center: [0.8, 0],
      stops: [
        { color: 'glow', at: 0 },
        { color: 'background', at: 0.6 },
      ],
    },
    hero: {
      gradient: {
        from: 'hero-a',
        to: 'background',
        angle: 170,
        stops: [
          { color: 'hero-a', at: 0 },
          { color: 'hero-b', at: 0.35 },
          { color: 'hero-c', at: 0.7 },
          { color: 'background', at: 1 },
        ],
      },
      radius: [36, 36, 8, 8],
      padding: 64,
    },
    kicker: 'primary',
  },
  copy: {
    product: 'Glowpay',
    navLinks: ['Cards', 'Savings', 'Rewards'],
    primary: 'Open an account',
    secondary: 'See the card',
    ghost: 'View all',
    inputLabel: 'Send to',
    inputPlaceholder: 'Name, @tag or phone',
    badge: '+4.2% THIS MONTH',
    cardMeta: 'SAVINGS POT',
    cardTitle: 'Lisbon in June',
    cardBody: '£1,240 of £1,800 saved. Round-ups added £36 this week.',
    rowTitle: 'Night Market Tacos',
    rowMeta: 'Food & drink · 21:14',
    rowValue: '−£18.40',
    rowIcon: 'credit-card',
    tabs: [['Home', 'home'], ['Cards', 'credit-card'], ['Pots', 'gift'], ['Profile', 'user']],
    heroBadge: 'TOTAL BALANCE',
    heroTitle: '£4,982.51',
    heroLede: 'Up £212 since last month. Your Lisbon pot is 69% of the way there.',
    rows: [
      ['Lisbon in June', 'Savings pot · 69%', '£1,240'],
      ['Night Market Tacos', 'Food & drink · 21:14', '−£18.40'],
      ['Salary', 'Income · Friday', '+£2,650'],
    ],
  },
})
