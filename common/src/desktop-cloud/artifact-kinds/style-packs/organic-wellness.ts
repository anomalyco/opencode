import { buildStylePack } from './build'

export const ORGANIC_WELLNESS = buildStylePack({
  id: 'organic-wellness',
  name: 'Organic wellness',
  version: 1,
  description: 'Calm, warm and spacious: cream and sage grounds, light serif headlines, a soft sans, terracotta accents, pill controls and barely-there shadows.',
  guidelines: `Organic wellness is calm, warm and spacious.
Ground: warm cream background; cards on surface or pale sage (surface-alt); dark feature bands in forest green (the deep token). Text is warm near-black, muted for secondary. Never a pure white page or pure black text. Dark theme is an evening mode: warm charcoal, never blue-black.
One accent at a time: the terracotta primary for the main action; the sage accent and the glow tint for secondary fills, chips and chart series.
Type: headlines in a light serif (Fraunces at weight 300-400), sentence case, slight negative tracking. Body and UI in a soft sans (DM Sans) at 16/26. Eyebrows are the caption style: 12px capitals, wide tracking, muted.
Buttons are pills, 48px tall (lg). Primary filled terracotta with cream text; secondary the cream background fill with a 1px border; ghost plain text. At most two buttons per group.
Cards: radius 24-28, padding 32, no border, at most a faint warm shadow ([{"x":0,"y":8,"blur":24,"color":"shadow"}], the warm shadow token). Separate cards with colour, not lines (list rows keep their hairline divider).
Spacing on an 8px rhythm and generous: 24px mobile gutters, 96-128px between web sections. One idea per screen.
Heroes and rings sit on a soft radial glow (a gradient with kind "radial", glow to background, its "center" off to one side).
Imagery: warm natural photos (landscape, plants, skin, textures) with a soft bottom scrim for overlaid text, or simple organic blob and leaf shapes in palette colours. Icons are thin rounded line icons.
Data: thick rounded-cap rings and arcs on a pale track with a centred serif numeral, soft rounded bars, no heavy gridlines.
Tab bars float as a sheet with rounded top corners (radius [24, 24, 0, 0]) or a pill capsule; the active item gets its own inner pill. Frosted panels (backdropBlur over a translucent token) only over photos.
Status colours are earthy: moss success, ochre warning and brick danger (the success, warning and danger tokens), always as that text on its soft tint (success-soft, warning-soft, danger-soft).
Motion is slow (300-500ms) ease-out fades and rises; no bounce.
Copy is gentle and second-person ("How do you feel today?").
Avoid: tech blues, neon, purple gradients, bold all-caps headlines, dense tables, sharp corners, heavy shadows.`,
  tokens: {
    colors: {
      background: '#f6f1e9',
      surface: '#fbf8f3',
      'surface-alt': '#e4e6d9',
      text: '#2b2a26',
      muted: '#6a655b',
      border: '#e2d9cb',
      primary: '#a4532f',
      'on-primary': '#fbf8f3',
      accent: '#7c8b6a',
      deep: '#2f3b2c',
      glow: '#f2dccb',
      'shadow': '#3c2d1e14',
      success: '#4f6b3a',
      warning: '#8a5a12',
      danger: '#9c3b2b',
      'success-soft': '#e3ead9',
      'warning-soft': '#f3e6cc',
      'danger-soft': '#f4dcd6',
    },
    themes: {
      dark: {
        background: '#1c1b18',
        surface: '#262520',
        'surface-alt': '#2f332b',
        text: '#efe9de',
        muted: '#a39c8e',
        border: '#3a3730',
        primary: '#d98563',
        'on-primary': '#1c1b18',
        accent: '#9daa88',
        deep: '#2f3b2c',
        glow: '#3a2c22',
        'shadow': '#00000040',
        success: '#a3c48a',
        warning: '#e0b062',
        danger: '#e48a78',
        'success-soft': '#2a3324',
        'warning-soft': '#3a3020',
        'danger-soft': '#3d2622',
      },
    },
    fonts: { heading: 'fraunces', body: 'dm-sans', mono: 'ibm-plex-mono' },
    radius: 24,
    spacingUnit: 4,
    spacingScale: [4, 8, 12, 16, 24, 32, 48, 64, 96, 128],
  },
  text: {
    display: { fontSize: 56, weight: 300, lineHeight: 1.07, letterSpacing: -1.1 },
    h1: { fontSize: 40, weight: 300, lineHeight: 1.15, letterSpacing: -0.6 },
    h2: { fontSize: 30, weight: 400, lineHeight: 1.2, letterSpacing: -0.3 },
    h3: { fontSize: 22, weight: 500, lineHeight: 1.27 },
    body: { fontSize: 16, lineHeight: 1.62 },
    small: { fontSize: 14, lineHeight: 1.57 },
    caption: { fontSize: 12, weight: 500, letterSpacing: 1.4 },
    mono: { fontSize: 13 },
  },
  look: {
    cardRadius: 24,
    cardShadow: [{ x: 0, y: 8, blur: 24, color: 'shadow' }],
    cardStroke: false,
    cardFill: 'surface',
    cardPadding: 32,
    badgeRadius: 999,
    badgeFill: 'surface-alt',
    badgeText: 'text',
    navFill: 'background',
    tabActive: 'text',
    tabBar: { radius: [24, 24, 0, 0], stroke: 'none', activeFill: 'surface-alt', shadow: [{ x: 0, y: -4, blur: 24, color: 'shadow' }] },
    rowDividers: true,
    buttonSize: 'lg',
    canvas: 'background',
    hero: {
      gradient: {
        kind: 'radial',
        from: 'glow',
        to: 'background',
        center: [0.15, 0.3],
        stops: [
          { color: 'glow', at: 0 },
          { color: 'background', at: 0.85 },
        ],
      },
      radius: 32,
      padding: 64,
    },
    kicker: 'muted',
  },
  copy: {
    product: 'Fernhouse',
    navLinks: ['Rituals', 'Journal', 'Shop'],
    primary: 'Begin your ritual',
    secondary: 'Take the quiz',
    ghost: 'Learn more',
    inputLabel: 'Email',
    inputPlaceholder: 'you@example.com',
    badge: 'Evening',
    cardMeta: 'TODAY · 10 MINUTES',
    cardTitle: 'Slow breathing by the window',
    cardBody: 'Four counts in, six counts out. Let your shoulders drop a little more each time.',
    rowTitle: 'Sleep score',
    rowMeta: 'Rested · 7 h 42 min',
    rowValue: '86',
    rowIcon: 'moon',
    tabs: [['Today', 'sun'], ['Rituals', 'leaf'], ['Journal', 'bookmark'], ['You', 'user']],
    heroBadge: 'Good evening',
    heroTitle: 'How do you feel today?',
    heroLede: 'A few quiet minutes, chosen for your body and the light outside.',
    rows: [
      ['Slow breathing', 'Today · 10 minutes', '10 min'],
      ['Sleep score', 'Rested · 7 h 42 min', '86'],
      ['Evening tea ritual', 'Chamomile and oat', '15 min'],
    ],
  },
})
