import { buildStylePack } from './build'

export const SOFT_CLAY = buildStylePack({
  id: 'soft-clay',
  name: 'Soft clay',
  version: 1,
  description: 'Pastel, pillowy and friendly: a pale lavender canvas, white and pastel cards, big radii, soft purple-tinted shadows and lipped pill buttons.',
  guidelines: `Soft clay is pastel, pillowy and friendly.
Canvas: the pale lavender background, never stark white. Cards are white (surface) or a pastel tint. Dark theme: deep plum background, plum surfaces, pastels become muted tints, the primary brightens.
Corners: every container is rounded. Cards 24-28px; buttons and inputs take tokens.radius (24, a pill at their 48 and 44px heights); chips and tabs are pills. No corner under 8px.
Shadows: soft, wide and tinted purple, never grey-black or crisp. Cards [{"x":0,"y":6,"blur":16,"spread":-4,"color":"shadow-soft"},{"x":0,"y":2,"blur":4,"color":"shadow-faint"}]; floating bars and sheets use shadow-float (y 14, blur 30). An inset highlight layer makes a clay puff. Shadow colours are the shadow tokens, never hex.
Primary button: pill, large, the violet primary with a white label, a solid 4px darker lip beneath ([{"x":0,"y":4,"blur":0,"color":"primary-lip"}]) and a faint inset highlight layer. Pressed shifts down 3px.
Text is soft ink (text), muted for secondary. Headings Nunito 800, body Nunito 500. Large, friendly sizes: h1 30, body 16.
Colour-code categories with the pastel tokens (pastel-peach, pastel-blue, pastel-lime, pastel-pink, pastel-mint); text on pastels stays the text ink. The warm accent marks streaks, rewards and coins.
Lists: each item its own rounded pastel card with a 40-48px clay icon on the left and a round check or chevron on the right; or a grouped white card with hairline dividers for settings.
Navigation: a floating pill tab bar with a soft large shadow, the active item on a tinted pill; round 40px white icon buttons at the top.
Heroes and clouds take a soft vertical gradient (a pale tint into the background). A mascot or 3D clay object goes in onboarding, empty and success states, centred, with one warm line of copy.
Keep density low: 3-6 blocks per screen, 16-20px gutters, 12px between cards, 32px between sections.
Copy is warm and encouraging ("It's okay to miss a day").
Never: sharp corners, black borders, harsh shadows, dense tables, photos mixed with 3D.`,
  tokens: {
    colors: {
      background: '#f6f1fa',
      surface: '#ffffff',
      'surface-alt': '#ede6f7',
      text: '#2b2340',
      muted: '#6e6585',
      border: '#e6def2',
      primary: '#6b4fd8',
      'on-primary': '#ffffff',
      accent: '#ffb36b',
      'primary-lip': '#4e35b0',
      'pastel-peach': '#ffe1c2',
      'pastel-blue': '#d6e8ff',
      'pastel-lime': '#e6f7c2',
      'pastel-pink': '#ffd9ec',
      'pastel-mint': '#cff5e7',
      'hero-tint': '#dcebff',
      'shadow-soft': '#5b46a024',
      'shadow-faint': '#5b46a00f',
      'shadow-float': '#5b46a040',
      'highlight': '#ffffff59',
    },
    themes: {
      dark: {
        background: '#1c1828',
        surface: '#27213a',
        'surface-alt': '#322a4a',
        text: '#f4f0ff',
        muted: '#a9a1c2',
        border: '#3a3256',
        primary: '#a48bff',
        'on-primary': '#1c1828',
        accent: '#ffc48a',
        'primary-lip': '#7a5fe0',
        'pastel-peach': '#4d3a2c',
        'pastel-blue': '#26344d',
        'pastel-lime': '#33401f',
        'pastel-pink': '#4a2a3d',
        'pastel-mint': '#1f4038',
        'hero-tint': '#2c2550',
        'shadow-soft': '#00000059',
        'shadow-faint': '#00000033',
        'shadow-float': '#00000080',
        'highlight': '#ffffff1a',
      },
    },
    fonts: { heading: 'nunito', body: 'nunito', mono: 'jetbrains-mono' },
    radius: 24,
    spacingUnit: 4,
    spacingScale: [4, 8, 12, 16, 20, 24, 32, 40, 48, 56, 64, 128],
  },
  text: {
    display: { fontSize: 40, weight: 800, lineHeight: 1.15, letterSpacing: -0.5 },
    h1: { fontSize: 30, weight: 800, lineHeight: 1.2, letterSpacing: -0.3 },
    h2: { fontSize: 22, weight: 700, lineHeight: 1.27, letterSpacing: -0.2 },
    h3: { fontSize: 18, weight: 700, lineHeight: 1.33 },
    body: { fontSize: 16, weight: 500, lineHeight: 1.5 },
    small: { fontSize: 14, weight: 600, lineHeight: 1.43 },
    caption: { fontSize: 12, weight: 700, letterSpacing: 0.4 },
    mono: { fontSize: 13, weight: 500 },
  },
  look: {
    cardRadius: 24,
    cardShadow: [
      { x: 0, y: 6, blur: 16, spread: -4, color: 'shadow-soft' },
      { x: 0, y: 2, blur: 4, color: 'shadow-faint' },
    ],
    cardStroke: false,
    cardFill: 'surface',
    cardPadding: 24,
    badgeRadius: 999,
    badgeFill: 'pastel-peach',
    badgeText: 'text',
    navFill: 'surface',
    tabActive: 'primary',
    tabBar: {
      radius: 999,
      stroke: 'none',
      activeFill: 'surface-alt',
      shadow: [
        { x: 0, y: 14, blur: 30, spread: -8, color: 'shadow-float' },
        { x: 0, y: 4, blur: 10, color: 'shadow-faint' },
      ],
    },
    buttonShadow: {
      primary: [
        { x: 0, y: 4, blur: 0, color: 'primary-lip' },
        { x: 0, y: 2, blur: 0, color: 'highlight', inset: true },
      ],
      secondary: [{ x: 0, y: 6, blur: 16, spread: -4, color: 'shadow-soft' }],
    },
    rowDividers: true,
    buttonSize: 'lg',
    canvas: 'background',
    hero: { gradient: { from: 'hero-tint', to: 'background', angle: 180 }, radius: 28, padding: 48 },
    kicker: 'primary',
  },
  copy: {
    product: 'Puddle',
    navLinks: ['Today', 'Journal', 'Garden'],
    primary: 'Start check-in',
    secondary: 'Not now',
    ghost: 'Maybe later',
    inputLabel: 'How are you feeling?',
    inputPlaceholder: 'A little tired, but okay',
    badge: '5 day streak',
    cardMeta: 'MORNING ROUTINE',
    cardTitle: 'Drink a glass of water',
    cardBody: 'Small sips count too. Your sprout grows a new leaf when you finish.',
    rowTitle: 'Stretch for two minutes',
    rowMeta: 'Gentle · after lunch',
    rowValue: '2 min',
    rowIcon: 'sprout',
    tabs: [['Today', 'home'], ['Journal', 'bookmark'], ['Garden', 'leaf'], ['You', 'user']],
    heroBadge: 'GOOD MORNING',
    heroTitle: 'Little steps, every day.',
    heroLede: "It's okay to miss a day. Pick one small thing and your sprout will cheer you on.",
    rows: [
      ['Drink a glass of water', 'Morning routine', 'Done'],
      ['Stretch for two minutes', 'Gentle · after lunch', '2 min'],
      ['Write one nice thing', 'Evening reflection', '1 line'],
    ],
  },
})
