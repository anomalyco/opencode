import { buildStylePack } from './build'

export const RETRO_Y2K = buildStylePack({
  id: 'retro-y2k',
  name: 'Retro Y2K',
  version: 1,
  description: 'A 2000s gadget: cream or gunmetal faceplates, 2px black outlines, hard offset shadows, LCD readouts in a pixel face and chrome gradients.',
  guidelines: `Retro Y2K is a UI that looks like a 2000s object: a hi-fi faceplate, an OS window, a music player or a sticker sheet.
Ground: warm cream background (light) or gunmetal (dark). Text, every outline (border) and every hard shadow (shadow) are near-black in light; in dark the outlines and shadows turn cream so they still read on gunmetal (3:1 or more).
Outlines: every panel, window, tab bar and card gets a 2px border (strokeWidth 2) and radius 8 (badges 4 or pill, LCDs 4, device shells 14). The Button / Secondary and Input mains draw their own 1px outline at radius 8; the primary button has none and stands out by its fill and hard shadow.
Shadows are hard, custom layers with blur 0 in the shadow token: buttons and stickers [{"x":4,"y":4,"blur":0,"color":"shadow"}], windows and cards x and y 6. Pressed = no shadow, shifted 2px, surface-alt fill. Wells (a pressed key, an LCD) take an inset layer instead.
Accents: the pink primary, the yellow accent, plus the teal and periwinkle blocks (text on them stays on-primary). At most two accents per component; whole sections may be a flat accent field.
Type: Space Grotesk for headings and body. The mono style is the pixel face (VT323) at 20px or more: use it for LCD readouts, times, prices and counts, never for paragraphs. Labels and badges are the caption style in capitals with tracking.
Show live values (time, track, price, count) in a black LCD panel (the lcd token) with lcd-text pixel text and a thin progress bar.
Group related controls as joined hardware keys sharing one outline; the active key is filled primary with an inset well.
Tab bars are joined outlined cells with pixel clip-art icons over labels; the active cell is filled like a raised folder tab.
Dialogs are OS windows: a 24px title bar with a label and a square close glyph, the outline, a hard shadow, over a dithered pattern or the scrim token (40% black).
Pick one special effect per screen: the chrome gradient (chrome-hi to chrome-lo, with the holo tint as a middle stop), a holographic pastel gradient on one hero object, a dither grille or scanlines.
Imagery: lo-fi photos inside border-token bezels with tiny mono captions; flat line art with a 2px stroke in the border token; stickers tilted with rotate between -8 and 8 degrees.
Mobile: 12-16px margins, 8px gaps, stacked modules like a device. Web: big 50/50 colour-block splits divided by 1px black rules, oversized grotesk headlines.
Avoid: soft shadows, glass, grey hairlines, thin line icons, gradients on every surface, more than five colours on screen.`,
  tokens: {
    colors: {
      background: '#f3ece3',
      surface: '#fffdf8',
      'surface-alt': '#e7ded2',
      text: '#111111',
      muted: '#5e574f',
      border: '#111111',
      primary: '#ff90e8',
      'on-primary': '#111111',
      accent: '#ffc900',
      lcd: '#121212',
      'lcd-text': '#9be39b',
      'chrome-hi': '#f4f5f7',
      'chrome-lo': '#c3c7cd',
      holo: '#efe2ff',
      'highlight': '#ffffffb3',
      shadow: '#111111',
      teal: '#4fd1c5',
      periwinkle: '#a5b4fc',
      scrim: '#00000066',
    },
    themes: {
      dark: {
        background: '#1e1f22',
        surface: '#2b2d31',
        'surface-alt': '#3a3c41',
        text: '#edeae4',
        muted: '#9a968f',
        border: '#edeae4',
        primary: '#ff90e8',
        'on-primary': '#111111',
        accent: '#ffc900',
        lcd: '#0a0a0a',
        'lcd-text': '#8fd18f',
        'chrome-hi': '#4a4c52',
        'chrome-lo': '#26272b',
        holo: '#3a3350',
        'highlight': '#ffffff26',
        shadow: '#edeae4',
        teal: '#4fd1c5',
        periwinkle: '#a5b4fc',
        scrim: '#00000099',
      },
    },
    fonts: { heading: 'space-grotesk', body: 'space-grotesk', mono: 'vt323' },
    radius: 8,
    spacingUnit: 4,
    spacingScale: [4, 8, 12, 16, 24, 32, 48, 64, 96, 128],
  },
  text: {
    display: { fontSize: 64, weight: 500, lineHeight: 1, letterSpacing: -1.3 },
    h1: { fontSize: 40, weight: 500, lineHeight: 1.1, letterSpacing: -0.4 },
    h2: { fontSize: 28, weight: 500, lineHeight: 1.14 },
    h3: { fontSize: 20, weight: 700, lineHeight: 1.2 },
    body: { fontSize: 16, lineHeight: 1.5 },
    small: { fontSize: 13, lineHeight: 1.38 },
    caption: { fontSize: 11, weight: 700, letterSpacing: 0.9 },
    mono: { fontSize: 22, lineHeight: 1.1 },
  },
  look: {
    cardRadius: 8,
    cardShadow: [{ x: 6, y: 6, blur: 0, color: 'shadow' }],
    cardStroke: true,
    cardStrokeWidth: 2,
    cardFill: 'surface',
    cardPadding: 16,
    badgeRadius: 4,
    badgeFill: 'accent',
    badgeText: 'on-primary',
    badgeStroke: 'border',
    stickerRotate: -6,
    navFill: 'surface',
    tabActive: 'on-primary',
    tabBar: { radius: 8, stroke: 'all', activeFill: 'primary' },
    buttonShadow: {
      primary: [{ x: 4, y: 4, blur: 0, color: 'shadow' }],
      secondary: [
        { x: 4, y: 4, blur: 0, color: 'shadow' },
        { x: 2, y: 2, blur: 0, color: 'highlight', inset: true },
      ],
    },
    rowDividers: true,
    buttonSize: 'md',
    canvas: 'background',
    hero: {
      gradient: {
        from: 'chrome-hi',
        to: 'chrome-lo',
        angle: 180,
        stops: [
          { color: 'chrome-hi', at: 0 },
          { color: 'holo', at: 0.55 },
          { color: 'chrome-lo', at: 1 },
        ],
      },
      radius: 14,
      padding: 48,
    },
    kicker: 'muted',
  },
  copy: {
    product: 'TAPEDECK.FM',
    navLinks: ['Stations', 'Mixtapes', 'Shop'],
    primary: 'Press play',
    secondary: 'Browse tapes',
    ghost: 'Track list',
    inputLabel: 'Search the dial',
    inputPlaceholder: 'Station or song',
    badge: 'ON AIR',
    cardMeta: 'SIDE A · 12 TRACKS',
    cardTitle: 'Poolside Sunset Mix',
    cardBody: 'Soft synths and slow disco, recorded live from a rooftop in July.',
    rowTitle: 'Late Night Drive',
    rowMeta: 'Mixtape · 44 min',
    rowValue: '03:42',
    rowIcon: 'play',
    tabs: [['Radio', 'wifi'], ['Tapes', 'layers'], ['Likes', 'heart'], ['Me', 'user']],
    heroBadge: 'NEW TAPE!',
    heroTitle: 'Your summer, on cassette.',
    heroLede: 'Hand-picked mixtapes and a radio dial that never stops. Rewind is free.',
    rows: [
      ['Poolside Sunset Mix', 'Side A · 12 tracks', '45:10'],
      ['Late Night Drive', 'Mixtape · 44 min', '03:42'],
      ['Mall Rat Classics', 'Station · live', 'LIVE'],
    ],
  },
})
