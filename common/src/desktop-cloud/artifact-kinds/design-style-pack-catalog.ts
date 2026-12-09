/**
 * Style packs: built-in design systems Buffy installs with `installStylePack`. This file is the
 * light half, imported by design.ts for the agent guide: each pack's catalog line and the naming
 * contract every pack follows. The pack bodies live in ./design-style-packs/ and stay out of
 * design.ts's import graph.
 *
 * The contract is permanent: every pack declares the same token names, text style ids and main
 * component ids and "<Group> / <Variant>" names, so a design built from one pack's components
 * keeps its structure when another pack's system is installed in its place.
 */

export type StylePackEntry = {
  id: string
  name: string
  /** What the style is, in one line. */
  line: string
  /** Kinds of product it suits. */
  use: string
  /** Kinds of product it does not suit. */
  avoid: string
}

export const STYLE_PACK_CATALOG: StylePackEntry[] = [
  {
    id: 'swiss-minimal',
    name: 'Swiss minimal',
    line: 'Strict grid, big tight grotesk type, black on white or warm off-white, one accent, square corners, hairline rules.',
    use: 'design studios, architecture, fashion and furniture, developer platforms, portfolios, product catalogues',
    avoid: 'playful consumer apps, kids, anything that should feel warm or soft',
  },
  {
    id: 'editorial',
    name: 'Editorial',
    line: 'Magazine-like: serif headlines, ink on paper, a narrow reading column, hairline rules, one red accent.',
    use: 'news, blogs, newsletters, long reads, publishers, journals',
    avoid: 'dashboards, dense tools, playful consumer apps',
  },
  {
    id: 'corporate-saas',
    name: 'Corporate SaaS',
    line: 'White and pale grey panels, 1px borders, one violet accent, compact type, tables and forms done well.',
    use: 'B2B dashboards, fintech and billing admin, settings-heavy tools, internal tools',
    avoid: 'marketing campaigns, lifestyle brands, kids',
  },
  {
    id: 'dark-dev-tool',
    name: 'Dark dev-tool',
    line: 'Near-black canvas, one-step-lighter surfaces, hairline borders, small precise type, mono for ids, one indigo accent.',
    use: 'developer tools, AI products, infrastructure and deploy platforms, technical landing pages',
    avoid: 'consumer lifestyle, health, anything that should feel warm or light',
  },
  {
    id: 'neo-brutalism',
    name: 'Neo-brutalism',
    line: 'Off-white canvas, flat saturated colour blocks, 2px black outlines, hard zero-blur offset shadows, big grotesk headlines.',
    use: 'creator tools, indie products, marketplaces, portfolios, launch pages that should feel bold and honest',
    avoid: 'luxury, healthcare, finance that must feel calm, dense enterprise tools',
  },
  {
    id: 'playful-gamified',
    name: 'Playful gamified',
    line: 'Chunky and bright: rounded type, solid hues with a hard darker lip under every button and tile, streaks, XP and progress bars.',
    use: 'learning apps, habit trackers, kids and family, fitness challenges, onboarding that should feel like a game',
    avoid: 'enterprise dashboards, luxury, legal or medical tools',
  },
  {
    id: 'soft-clay',
    name: 'Soft clay',
    line: 'Pastel and pillowy: a pale lavender canvas, big radii, soft purple-tinted shadows, lipped pill buttons and pastel category cards.',
    use: 'wellbeing and self-care, journaling, kids, friendly consumer apps, mascots and 3D illustration',
    avoid: 'dense data, developer tools, serious finance, editorial',
  },
  {
    id: 'retro-y2k',
    name: 'Retro Y2K',
    line: 'A 2000s gadget: cream or gunmetal faceplates, 2px black outlines, hard shadows, pixel LCD readouts, chrome and holographic gradients.',
    use: 'music and radio, games, creative tools, merch and drops, nostalgic consumer brands',
    avoid: 'enterprise software, healthcare, luxury, accessibility-critical forms',
  },
  {
    id: 'glassmorphism',
    name: 'Glassmorphism',
    line: 'Frosted translucent panels with backdrop blur over a vivid gradient mesh or photo, white hairline rims, soft shadows, capsule controls.',
    use: 'weather, media players, music, travel, widgets and overlays on imagery',
    avoid: 'dense tables, long reading, forms-heavy admin, anything without colourful content behind it',
  },
  {
    id: 'vibrant-gradient',
    name: 'Vibrant gradient',
    line: 'Bold consumer style: one big multi-stop gradient hero, huge figures, pill buttons with coloured glows, tinted soft cards, candy accents.',
    use: 'consumer fintech, music and media, social apps, year-in-review moments, mobile-first launches',
    avoid: 'enterprise admin, editorial, luxury, calm health products',
  },
  {
    id: 'organic-wellness',
    name: 'Organic wellness',
    line: 'Calm and warm: cream and sage grounds, light serif headlines, a soft sans, terracotta accents, pill controls, barely-there shadows.',
    use: 'wellness and health, skincare and beauty, yoga and meditation, food, slow lifestyle brands',
    avoid: 'developer tools, dense dashboards, gaming, high-energy campaigns',
  },
  {
    id: 'bento-grid',
    name: 'Bento grid',
    line: 'Feature sections as a grid of rounded tiles in mixed spans, one idea and one visual per tile, at most two loud gradient tiles.',
    use: 'product and feature pages, SaaS and AI launches, portfolios, app overviews, year-in-review pages',
    avoid: 'long reading, dense data tables, checkout flows',
  },
  {
    id: 'luxury-premium',
    name: 'Luxury premium',
    line: 'A fashion house: ivory or noir, high-contrast serif headlines, tracked micro-caps, square corners, hairlines, one muted brass accent.',
    use: 'fashion, jewellery, hotels and travel, fine dining, real estate, premium membership',
    avoid: 'dashboards, playful consumer apps, kids, discount retail',
  },
  {
    id: 'data-dense',
    name: 'Data-dense',
    line: 'Neutral greys, 1px bordered panels, compact tabular type, mono ids, path-drawn charts, colour spent only on status and data series.',
    use: 'analytics and observability, trading and ops consoles, admin tables, monitoring, internal tools',
    avoid: 'marketing pages, consumer lifestyle, onboarding, anything that should feel airy',
  },
]

export const STYLE_PACK_IDS = STYLE_PACK_CATALOG.map((entry) => entry.id)

/** An installed pack is recorded with this artifact id, so a read can find its rules again. */
export const STYLE_PACK_ARTIFACT_PREFIX = 'pack:'
export const stylePackArtifactId = (packId: string) => `${STYLE_PACK_ARTIFACT_PREFIX}${packId}`
export const stylePackIdOf = (artifactId: string): string | null =>
  artifactId.startsWith(STYLE_PACK_ARTIFACT_PREFIX) ? artifactId.slice(STYLE_PACK_ARTIFACT_PREFIX.length) : null

/** Colour tokens every pack declares (the renderer's defaults read the first seven). */
export const STYLE_PACK_TOKENS = ['background', 'surface', 'text', 'muted', 'border', 'primary', 'on-primary', 'surface-alt', 'accent'] as const

/** Text style ids every pack declares, one per text style. */
export const STYLE_PACK_TEXT_STYLES = ['display', 'h1', 'h2', 'h3', 'body', 'small', 'caption', 'mono'] as const

/** Main component ids and names every pack declares, in this order. */
export const STYLE_PACK_COMPONENTS = [
  { id: 'button-primary', name: 'Button / Primary' },
  { id: 'button-secondary', name: 'Button / Secondary' },
  { id: 'button-ghost', name: 'Button / Ghost' },
  { id: 'input', name: 'Input / Text' },
  { id: 'badge', name: 'Badge / Default' },
  { id: 'card', name: 'Card / Default' },
  { id: 'list-row', name: 'List row / Default' },
  { id: 'nav', name: 'Nav / Top' },
  { id: 'tab-bar', name: 'Tab bar / Default' },
] as const

/** The catalog block for the agent guide: one line per pack. */
export const STYLE_PACK_GUIDE_LINES = STYLE_PACK_CATALOG.map(
  (entry) => `  - "${entry.id}": ${entry.line} For ${entry.use}.`,
).join('\n')
