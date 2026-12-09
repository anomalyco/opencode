import { buildStylePack } from './build'

export const LUXURY_PREMIUM = buildStylePack({
  id: 'luxury-premium',
  name: 'Luxury premium',
  version: 1,
  description: 'A fashion house, not an app: ivory or noir, high-contrast serif headlines, tracked micro-caps, square corners, hairlines and one muted brass accent.',
  guidelines: `Build this like a fashion house website, not a software product.
Palette: ivory background (noir in dark), near-black text, muted text for metadata, border hairlines. The only accent is muted brass, used as thin rules, a tier mark or a single word; never as a button fill or a large area.
Type: headlines in a high-contrast serif (Playfair Display), weight 400, large (48-120px), tight line height. Everything else in a light geometric sans (DM Sans, body at weight 300). Labels, nav, buttons and eyebrows are the caption style: UPPERCASE 10-12px with very wide tracking. Never set body text in capitals or headlines in bold.
Layout: one idea per screen. The hero is a full-bleed photo with a 35-55% black scrim, a micro-caps eyebrow, a serif headline and one CTA. Vertical section spacing 96-192px on desktop, 64px or more on mobile. Product grids are 2-3 columns with wide gutters; a card is an image (3:4), brand caps, a serif name and a sans price, with no box or shadow.
Controls: radius 0 everywhere. Primary button = the black fill with an ivory label typed in caps, 48px tall (lg). Secondary = the background fill with a 1px hairline outline (the border token). Tertiary = the ghost button, plain caps text. Inputs = the Input main: a 1px hairline outline at radius 0, its label above. Tabs = text with a 1px underline for the active one. Badges = caps text in a 1px outline box.
Short 40-80px brass rules may flank a centred title.
Imagery: editorial photography, edge to edge, calm or moody light, products on seamless white. Placeholders are surface-alt rectangles at real aspect ratios, never icons or illustrations. Icons thin line only; prefer words ("BAG (0)").
No shadows, gradients, glows or blur on UI (a photo scrim is the only exception).
Avoid: rounded cards, bright colours, emoji, star ratings, discount badges, dense dashboards. When in doubt, remove an element and add whitespace.`,
  tokens: {
    colors: {
      background: '#f7f4ee',
      surface: '#ffffff',
      'surface-alt': '#efebe3',
      text: '#111111',
      muted: '#625e57',
      border: '#d9d4ca',
      primary: '#111111',
      'on-primary': '#f7f4ee',
      accent: '#a48a5f',
    },
    themes: {
      dark: { background: '#0b0b0a', surface: '#151513', 'surface-alt': '#1e1d1a', text: '#f3efe7', muted: '#9a958c', border: '#2c2a26', primary: '#f3efe7', 'on-primary': '#0b0b0a', accent: '#c2a878' },
    },
    fonts: { heading: 'playfair-display', body: 'dm-sans', mono: 'ibm-plex-mono' },
    radius: 0,
    spacingUnit: 8,
    spacingScale: [4, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192],
  },
  text: {
    display: { fontSize: 88, weight: 400, lineHeight: 0.98, letterSpacing: -1.8 },
    h1: { fontSize: 48, weight: 400, lineHeight: 1.05, letterSpacing: -0.5 },
    h2: { fontSize: 32, weight: 400, lineHeight: 1.15 },
    h3: { fontSize: 22, weight: 400, lineHeight: 1.25 },
    body: { fontSize: 15, weight: 300, lineHeight: 1.6, letterSpacing: 0.15 },
    small: { fontSize: 13, lineHeight: 1.5, letterSpacing: 0.25 },
    caption: { fontSize: 11, weight: 500, letterSpacing: 2.4 },
    mono: { fontSize: 12 },
  },
  look: {
    cardRadius: 0,
    cardShadow: 'none',
    cardStroke: false,
    cardFill: 'transparent',
    cardPadding: 0,
    badgeRadius: 0,
    badgeFill: 'transparent',
    badgeText: 'text',
    badgeStroke: 'text',
    navFill: 'background',
    tabActive: 'text',
    rowDividers: true,
    buttonSize: 'lg',
    canvas: 'background',
    hero: { fill: 'surface-alt', radius: 0, padding: 96 },
    kicker: 'muted',
  },
  copy: {
    product: 'MAISON ORRÉ',
    navLinks: ['COLLECTIONS', 'ATELIER', 'BAG (0)'],
    primary: 'DISCOVER',
    secondary: 'BOOK AN APPOINTMENT',
    ghost: 'VIEW DETAILS',
    inputLabel: 'EMAIL',
    inputPlaceholder: 'Your email address',
    badge: 'LIMITED',
    cardMeta: 'MAISON ORRÉ',
    cardTitle: 'The Seville tote',
    cardBody: 'Vegetable-tanned calfskin, hand-stitched in our Florence atelier. €2,400',
    rowTitle: 'Cashmere wrap coat',
    rowMeta: 'Camel · sizes 34-44',
    rowValue: '€3,900',
    rowIcon: 'bookmark',
    tabs: [['Home', 'home'], ['Search', 'search'], ['Saved', 'heart'], ['Account', 'user']],
    heroBadge: 'AUTUMN · WINTER',
    heroTitle: 'Quiet things, made slowly.',
    heroLede: 'The new collection: twelve pieces in wool, silk and leather, each finished by a single hand.',
    rows: [
      ['The Seville tote', 'Calfskin · tan', '€2,400'],
      ['Cashmere wrap coat', 'Camel · sizes 34-44', '€3,900'],
      ['Silk square no. 9', 'Ivory and ink', '€420'],
    ],
  },
})
