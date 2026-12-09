import {
  desktopPlacementSource,
  isWebDesktopPlacement,
  webDesktopPlacement,
} from '../ads/web-desktop-placements'
import {
  canonicalPlacementId,
  legacyPlacementId,
} from '../ads/placement-aliases'
import { BUFFY_WEB_PLACEMENT_ID } from '../ads/buffy-placements'
import {
  DISPLAY_AD_SERVING_LIVE,
  isDarkDisplayAdPlacement,
  isDisplayAdServingLive,
} from '../ads/display-ads/serving'
/**
 * The placements ad rail — first-party text ads in our own inventory.
 *
 * Distinct from the engagement marketplace in `freebuff-ads.ts`, which sells a
 * real developer engaging with an advertiser's social post. These two share an
 * advertiser, a Stripe customer, a review queue and a login, and share nothing
 * about delivery or billing. They are two tabs of one console, not two
 * products.
 *
 * This file is the metric dictionary. It exists because CTR computed three
 * different ways on three surfaces is how an advertiser stops trusting a
 * dashboard, and the definitions below are the only ones any surface may use.
 */

import { AD_CAMPAIGN_STATUSES } from './freebuff-ads'
import { IOS_AD_PLACEMENTS, IOS_AD_SURFACE } from '../ads/ios-placements'
import {
  ANDROID_AD_PLACEMENTS,
  ANDROID_AD_SURFACE,
} from '../ads/android-placements'

import type { AdCampaignStatus } from './freebuff-ads'

/**
 * The bare-bones placements control and delivery planes are wired: campaigns
 * and creatives persist, first-party impressions carry campaign attribution,
 * and clicks settle through the spend ledger.
 *
 * **This constant no longer decides who can reach the console.** That is the
 * `FREEBUFF_PLACEMENTS_AUDIENCE` env knob (`off` | `admin` | `all`, default
 * `off`), read by `placementsAudience()` in
 * `freebuff/web/src/server/advertisers/placements/access.ts`. What survives
 * here is the implementation-state assertion the knob is set against. Delivery
 * rollups expose coverage alongside delivery; an uncovered day is unknown,
 * not a zero and never fixture data.
 */
export const PLACEMENTS_CONSOLE_ENABLED = true

/**
 * How many creative variants one campaign may carry.
 *
 * Lives here rather than beside the store because the campaign BUILDER needs
 * it too, and the store imports the database client -- which cannot be pulled
 * into a client component. It used to be duplicated as a literal in both
 * places with a comment asking the reader to keep them in step, which is the
 * arrangement where the API silently rejects what the form just let you build.
 *
 * Raised 10 -> 25 on 2026-08-28: the house subscription campaign wants a
 * variant per angle per surface, and the CTR bias gets better the more it has
 * to choose between. The ceiling exists to keep human review and the delivery
 * rollup manageable, not to protect the picker.
 */
export const MAX_PLACEMENT_CREATIVES_PER_CAMPAIGN = 25

/**
 * Terminal widths the creative preview offers: the one risky breakpoint plus
 * the widths people actually run.
 *
 * - `48` — the narrowest width that still renders the advertiser's
 *   destination domain (`MIN_INLINE_WIDTH_WITH_DESTINATION`); one column less
 *   and it vanishes, which is the surprising case worth showing.
 * - `80` — the standard terminal, and the default the preview opens on.
 * - `100` — a wide terminal. Not 120: the preview card is drawn at a literal
 *   `${width}ch`, and 120 columns is wider than the preview dialog can show
 *   without a horizontal scrollbar — a preview you have to scroll reads as
 *   broken, and past ~100 columns nothing else changes (body copy can be 500
 *   characters, so no single-line width shows the longest copy uncut anyway).
 *
 * This set was `20/48/60` — every behavioural breakpoint, including the
 * renderer's 20-column floor. In practice nobody runs a 20-column terminal
 * and plenty run wider than 60, so the preview showed the case nobody sees
 * and stopped short of the ones most people do. The 20-column floor is still
 * a real renderer fact (`MIN_INLINE_AD_WIDTH`), and the house-ad width budget
 * still enforces titles there — it is just no longer a preview the console
 * offers an advertiser.
 */
export const PLACEMENT_PREVIEW_WIDTHS = [48, 80, 100] as const

/**
 * Days after a click within which saving the advertised service's env var
 * still counts as that campaign's activation.
 *
 * This must be printed on screen next to the activation count. Without a
 * shared rule the advertiser's install count and ours differ and no dispute
 * can be settled — see {@link ATTRIBUTION_WINDOW_COPY}.
 */
export const ACTIVATION_ATTRIBUTION_WINDOW_DAYS = 30

export const ATTRIBUTION_WINDOW_COPY = `Activation counts within ${ACTIVATION_ATTRIBUTION_WINDOW_DAYS} days of the click`

/**
 * How a placement RENDERS, which is a different question from where it lives.
 *
 * `inline` is every slot that shipped before sponsor breaks: a card in the
 * flow of a transcript or a waiting room, text-first, with an optional small
 * logo. `showcase` is what is left of the SPONSOR BREAK family -- an
 * image-led unit that a text-only creative cannot fill at all. (The two
 * interrupting break formats, `spotlight` and `intermission`, were removed on
 * 2026-11-12; their placement ids are answered `placement_retired`, see
 * `common/src/ads/retired-placements.ts`.)
 *
 * WHY THIS IS NOT A SURFACE. A surface is what the request came from, and
 * every consumer of it is a total map: adding one costs a house creative, a
 * pinned row in the opportunity rollup and an entry in every
 * `Record<AdSurface, ...>`. A break is the same Desktop chat surface as the
 * inline slot beside it, asking for a different renderer -- so the format is
 * a property of the SLOT, and the break id keeps `surface: 'cli_chat'`.
 *
 * The serving consequences live in `packages/internal/src/ad-serving`: a
 * creative with no hero image never fills a non-inline placement, and the
 * text-only house floor is never served into one.
 */
export const PLACEMENT_FORMATS = [
  'inline',
  'showcase',
  'partner',
  'billboard',
  'branded',
  'bubble',
] as const
export type PlacementFormat = (typeof PLACEMENT_FORMATS)[number]

/**
 * The formats the operator `ad_placement` catalog (platform Convex) may
 * STORE: every format but `branded`. Convex is being retired (COD-742) and
 * its stored validator is frozen, and the catalog no longer reaches serving,
 * so a branded slot's format is never written there: its catalog row leaves
 * `format` unset and `resolveCatalogPlacementFormat` degrades that to the
 * static registry, which says `branded`.
 */
export type CatalogPlacementFormat = Exclude<PlacementFormat, 'branded' | 'bubble'>
export const CATALOG_PLACEMENT_FORMATS: readonly CatalogPlacementFormat[] =
  PLACEMENT_FORMATS.filter(isCatalogPlacementFormat)

export function isCatalogPlacementFormat(
  format: string,
): format is CatalogPlacementFormat {
  return (
    format !== 'branded' &&
    format !== 'bubble' &&
    (PLACEMENT_FORMATS as readonly string[]).includes(format)
  )
}

/**
 * The formats that are a sponsor break.
 *
 * NAMED, not derived as "everything except `inline`". The exclusion spelling
 * was correct while the only alternative to inline was a break, and it made
 * the next format added to the list a break by default -- `partner` would
 * have inherited the hero requirement, the text-house refusal and the
 * break-shaped copy limits without anybody writing a line saying so.
 */
export const SPONSOR_BREAK_FORMATS = [
  'showcase',
] as const satisfies readonly PlacementFormat[]

/**
 * A format that IS a break, as a type.
 *
 * Was `Exclude<PlacementFormat, 'inline'>`, which is the exclusion spelling
 * again and had the same failure: `partner` became a `SponsorBreakFormat` the
 * moment it was added, so the console's break preview and its label map were
 * asked for a partner entry they have no business having.
 */
export type SponsorBreakFormat = (typeof SPONSOR_BREAK_FORMATS)[number]

export function isSponsorBreakFormat(format: PlacementFormat): boolean {
  return (SPONSOR_BREAK_FORMATS as readonly PlacementFormat[]).includes(format)
}

/**
 * PARTNER PLACEMENTS: a slot whose chrome belongs to one advertiser.
 *
 * Every other format draws OUR card with THEIR copy in it. A partner slot
 * draws as a piece of the product -- a row in Desktop's skill picker, a pill
 * above its composer, a single coloured line above the CLI's input or under
 * its `/review` command -- in the advertiser's own colour, next to the
 * feature it is about. That only reads as honest when exactly one advertiser
 * can ever
 * appear there, so the format carries an exclusivity fence the other four do
 * not need: a partner placement is served by the first-party CPM leg alone,
 * never by a paid network, never by the house floor, and never by a CPC
 * backfill (`dropForeignPartnerFills`, and the rails' partner-only path).
 *
 * `available: false` on the slots keeps them out of self-serve targeting, so
 * the deal that put an advertiser there is the only way in.
 */
export function isPartnerFormat(format: PlacementFormat): boolean {
  return format === 'partner'
}

/**
 * BILLBOARD PLACEMENTS: Desktop's full-bleed image units, the floating card
 * over the project sidebar and the right panel's Ad tab.
 *
 * Competitive like a display ad, not one advertiser's chrome: any approved
 * first-party campaign whose creative carries the slot's artwork may win it
 * (`ad_placement_creative_asset`, shapes in `common/src/ads/billboard.ts`).
 * But no paid network or text creative can draw one, so a billboard request
 * shares the partner request's ROUTE -- the CPM leg alone, admitting
 * per-conversion campaigns -- without sharing its exclusivity or its knob.
 */
export function isBillboardFormat(format: PlacementFormat): boolean {
  return format === 'billboard'
}

/**
 * BRANDED PLACEMENTS: the display-ad units drawn in the sponsor's own colours
 * (`common/src/ads/display-ads/`): Desktop's top banner, home takeover and
 * Settings › MCP featured row, the CLI's launch splash, statusline and
 * `/deals`.
 *
 * A TEXT creative (title, body, CTA, logo) plus the creative's
 * `brand_color` / `brand_ink`, so no hero and no artwork is required. Like a
 * billboard it is competitive first-party inventory that no paid network can
 * draw, so a branded request takes the billboard ROUTE -- the paid
 * first-party auction alone, never Gravity, never the house floor
 * (`billboardRequestShape`, `dropUnfitBillboardFills`). Every branded slot is
 * DARK until its id is in `DISPLAY_AD_SERVING_LIVE`
 * (`common/src/ads/display-ads/serving.ts`).
 */
export function isBrandedFormat(format: PlacementFormat): boolean {
  return format === 'branded'
}

/**
 * Buffy chat's own ads: a sponsored message drawn as Buffy's message bubble
 * (`common/src/ads/buffy-bubble.ts`). First-party only, because anything
 * that fills it speaks in Buffy's voice: no network, backfill or house copy
 * may, only an advertiser's reviewed creative.
 */
export function isBubbleFormat(format: PlacementFormat): boolean {
  return format === 'bubble'
}

/**
 * Formats no paid network, CPC backfill or house floor may fill, served by
 * the first-party CPM leg alone.
 */
export function isFirstPartyOnlyFormat(format: PlacementFormat): boolean {
  return (
    isPartnerFormat(format) ||
    isBillboardFormat(format) ||
    isBrandedFormat(format) ||
    isBubbleFormat(format)
  )
}

/**
 * Placements an advertiser can buy.
 *
 * EVERY ID HERE IS AN ID A SHIPPING CLIENT ACTUALLY SENDS. Verified against
 * Axiom `ads.fetch_completed` over 7 days, 2026-08-23. That is a stricter test
 * than "exists in the code", and it is the one that matters: an id nobody
 * requests is a campaign that never delivers.
 *
 * Two ways to get this wrong, both of which we did:
 *
 * 1. A SURFACE NAME IS NOT A PLACEMENT. `cli_chat` was listed here once. It is
 *    the surface; the transcript's placement is `CLI-Chat-Inline`.
 *
 * 2. `CLI-Chat-Inline-1..8` ARE NOT SELLABLE, despite existing in
 *    `CLI_CHAT_BATCH_PLACEMENT_IDS`. `getPlacementIds` prefers an explicit
 *    `placementId` over the surface, and every shipping client sends one, so
 *    the batch list is reached only by CLI builds predating the lazy per-slot
 *    auction, a small and decaying share of `CLI-Chat-Inline`'s volume. Do
 *    not sell a decaying legacy path.
 *
 * Keep this in step with `getPlacementIds` in the ads route AND with what
 * clients send. The three disagreeing is a campaign that silently never
 * delivers.
 *
 * Chat was previously listed as unavailable on the grounds of a Gravity
 * exclusivity term. That term does not exist, so chat is sellable -- and it is
 * where nearly all the volume is.
 *
 * `Above-Input-CLI` (was `Single-Ad-Unit-1`) and
 * `Above-Input-Desktop` (was `Desktop-Below-Chat`) are live
 * slots as well as the primary inline units. They remain sellable until their
 * clients retire; leaving either out would route an advertiser's inventory
 * straight past a rendered surface.
 *
 * Ids are CANONICAL (COD-1043, `ads/placement-aliases.ts`). Shipped clients,
 * stored targets and history still use the legacy names, so every lookup here
 * canonicalises first and a legacy id resolves exactly as its new name.
 */
const ORIGINAL_PLACEMENT_SLOTS = [
  ...IOS_AD_PLACEMENTS.map((slot) => ({
    id: slot.id,
    surface: IOS_AD_SURFACE,
    available: 'available' in slot ? slot.available : true,
    format: 'inline' as const,
  })),
  ...ANDROID_AD_PLACEMENTS.map((slot) => ({
    id: slot.id,
    surface: ANDROID_AD_SURFACE,
    available: 'available' in slot ? slot.available : true,
    format: 'inline' as const,
  })),
  {
    id: 'Waiting-Room-1-CLI',
    surface: 'waiting_room',
    available: true,
    format: 'inline',
  },
  {
    id: 'Waiting-Room-2-CLI',
    surface: 'waiting_room',
    available: true,
    format: 'inline',
  },
  {
    id: 'Waiting-Room-3-CLI',
    surface: 'waiting_room',
    available: true,
    format: 'inline',
  },
  {
    id: 'Waiting-Room-4-CLI',
    surface: 'waiting_room',
    available: true,
    format: 'inline',
  },
  // The CLI transcript's inline slot. One id, re-auctioned per eligible slot.
  {
    id: 'Inline-After-Agent-CLI',
    surface: 'cli_chat',
    available: true,
    format: 'inline',
  },
  // The CLI's one-line link after an answer. Dark until the ad network
  // approves the format (see #10807); not self-serve.
  {
    id: 'Inline-Link-After-Agent-CLI',
    surface: 'cli_chat',
    available: false,
    format: 'inline',
  },
  // Desktop's inline slot -- the largest single placement by fill volume.
  {
    id: 'Inline-After-Agent-Desktop',
    surface: 'cli_chat',
    available: true,
    format: 'inline',
  },
  // The one-line link at the end of a Desktop reply: favicon, link text, "Ad".
  // Served when the `inlineAdStyle` policy arm is `link`; not self-serve.
  {
    id: 'Inline-Link-After-Agent-Desktop',
    surface: 'cli_chat',
    available: false,
    format: 'inline',
  },
  {
    id: 'Above-Input-Desktop',
    surface: 'cli_chat',
    available: true,
    format: 'inline',
  },
  {
    id: 'Above-Input-CLI',
    surface: 'cli_chat',
    available: true,
    format: 'inline',
  },
  // The sponsor break that remains. Same surface as the inline Desktop slots
  // on purpose -- see {@link PLACEMENT_FORMATS} for why the format and not the
  // surface is what distinguishes it.
  {
    id: 'Desktop-Showcase',
    surface: 'cli_chat',
    available: true,
    format: 'showcase',
  },
  // Buffy chat's sponsored message bubble, in three looks an advertiser buys
  // separately (`common/src/ads/buffy-bubble.ts`). Drawn in the web workspace's
  // Buffy thread, which hosted Desktop shows; the `Desktop-` source keeps the
  // name-based surface classifiers right, and each has a `:web` copy.
  {
    id: 'Desktop-Buffy-Bubble',
    surface: 'cli_chat',
    available: true,
    format: 'bubble',
  },
  {
    id: 'Desktop-Buffy-Bubble-Image',
    surface: 'cli_chat',
    available: true,
    format: 'bubble',
  },
  {
    id: 'Desktop-Buffy-Bubble-Carousel',
    surface: 'cli_chat',
    available: true,
    format: 'bubble',
  },
  // The partner slots -- two in Desktop, two in the CLI. `available: false`
  // is the exclusivity: the campaign-builder picker reads that flag, so none
  // can be targeted from the console -- an operator puts a campaign on one,
  // by agreement.
  {
    id: 'Desktop-Partner-Skill-Picker',
    surface: 'cli_chat',
    available: false,
    format: 'partner',
  },
  {
    id: 'Desktop-Partner-Composer-PR',
    surface: 'cli_chat',
    available: false,
    format: 'partner',
  },
  // The CLI's two, drawn as a single branded ROW rather than a pill: a
  // terminal has no images and no rounded corners, so the same deal renders
  // as one line of the advertiser's colour across the width it is given.
  {
    id: 'CLI-Partner-Composer-PR',
    surface: 'cli_chat',
    available: false,
    format: 'partner',
  },
  {
    id: 'CLI-Partner-Slash-Review',
    surface: 'cli_chat',
    available: false,
    format: 'partner',
  },
  // LAUNCH intent (`mentionsLaunchKeyword`): the composer pill in Desktop and
  // the composer row in the CLI, for a partner whose product is what comes
  // after the code ships -- the launch video, deck, site and posts. A second
  // pair rather than a second advertiser on the PR pair, because a partner
  // slot is one advertiser's chrome by construction.
  {
    id: 'Desktop-Partner-Composer-Launch',
    surface: 'cli_chat',
    available: false,
    format: 'partner',
  },
  {
    id: 'CLI-Partner-Composer-Launch',
    surface: 'cli_chat',
    available: false,
    format: 'partner',
  },
  // Desktop's two billboards. `available: false` keeps them operator-placed
  // until the console can upload billboard artwork.
  {
    id: 'Desktop-Billboard-Sidebar',
    surface: 'cli_chat',
    available: false,
    format: 'billboard',
  },
  {
    id: 'Desktop-Billboard-Panel',
    surface: 'cli_chat',
    available: false,
    format: 'billboard',
  },
  // The display-ad (branded) units. `available` is the serving gate: an id is
  // sellable exactly when it is in `DISPLAY_AD_SERVING_LIVE`, and until then
  // it is refused by targeting validation and withheld by the serve path.
  ...(
    [
      'Desktop-Top-Banner',
      'Desktop-Home-Takeover',
      'Desktop-MCP-Featured',
      'CLI-Splash',
      'CLI-Statusline',
      'CLI-Deals',
    ] as const
  ).map((id) => ({
    id,
    surface: 'cli_chat' as const,
    available: isDisplayAdServingLive(id),
    format: 'branded' as const,
  })),
  {
    id: 'Legacy-Inline-After-User-Web',
    surface: 'freebuff_web_chat',
    available: true,
    format: 'inline',
  },
  {
    id: 'Legacy-Inline-After-Agent-Web',
    surface: 'freebuff_web_chat',
    available: true,
    format: 'inline',
  },
  {
    id: 'Above-Input-Mobile',
    surface: 'chat_assistant',
    available: true,
    format: 'inline',
  },
] as const

/** Web copies share formats and campaign eligibility, but own their delivery IDs. */
export const PLACEMENT_SLOTS = [
  ...ORIGINAL_PLACEMENT_SLOTS,
  ...ORIGINAL_PLACEMENT_SLOTS.flatMap((slot) => {
    const id = webDesktopPlacement(slot.id)
    if (!id) return []
    // A branded mirror is its own gate: Desktop going live does not open web.
    const available =
      slot.format === 'branded' ? isDisplayAdServingLive(id) : slot.available
    return [{ ...slot, id, surface: 'freebuff_web_chat' as const, available }]
  }),
  // Buffy's bubble on web and Desktop (`ads/buffy-placements.ts`). Gravity and
  // first-party: it inherits the Chat/Code inline slot's campaigns, and is
  // self-serve on its own.
  {
    id: BUFFY_WEB_PLACEMENT_ID,
    surface: 'freebuff_web_chat',
    available: true,
    format: 'inline',
  },
] as const

/**
 * The surface a placement id belongs to, or `undefined` for an id the registry
 * does not describe.
 *
 * Exists because a client may name a placement and omit its surface (Freebuff
 * Desktop's `Desktop-Below-Chat` slot does -- deliberately left that way, since
 * the request surface also steers third-party providers: Gravity reads
 * `cli_chat` as `inline_response`, and below-chat is not inline), and a first-party
 * impression stored with `surface = null` is inert: `ad_placement_delivery`
 * cannot hold it (the column is NOT NULL) and click settlement refuses it
 * before recording anything -- uncounted, unbilled, and on the CPA redirect an
 * error page instead of the advertiser. The registry already knows the answer.
 *
 * The legacy per-slot CLI ids (`CLI-Chat-Inline-1..8`) are deliberately NOT in
 * `PLACEMENT_SLOTS` (they are not sellable, see above), but a CLI build that
 * still sends one is rendering the transcript, so they resolve here.
 */
export function placementSurface(
  placementId: string,
): (typeof PLACEMENT_SLOTS)[number]['surface'] | undefined {
  const canonical = canonicalPlacementId(placementId)
  const slot = PLACEMENT_SLOTS.find((entry) => entry.id === canonical)
  if (slot) return slot.surface
  if (/^CLI-Chat-Inline-\d+$/.test(placementId)) return 'cli_chat'
  return undefined
}

/**
 * The format a placement id renders in. TOTAL, and `inline` for anything the
 * static registry does not describe.
 *
 * Unlike {@link placementSurface} this never answers `undefined`, and the
 * asymmetry is deliberate. A missing surface is inert -- an impression stored
 * with `surface = null` cannot be billed and is caught downstream. A missing
 * FORMAT would have to be guessed by every caller, and the two guesses point
 * opposite ways: guess `inline` and an unknown id renders as the ordinary card
 * it almost certainly is; guess a break and one typo turns a transcript slot
 * into a full-screen interruption. So the fallback is named once, here, and it
 * is the conservative one. The three break ids are in the registry, and only
 * an id in the registry can BE a break.
 *
 * Both serving rails call this after placement resolution. The operator
 * catalog in Convex may override a seeded placement's format; the loader in
 * `freebuff/web/src/server/ad-serving/placement-catalog.ts` carries that value
 * through, and this function is the static fallback it degrades to.
 */
export function placementFormat(placementId: string): PlacementFormat {
  const canonical = canonicalPlacementId(placementId)
  const slot = PLACEMENT_SLOTS.find((entry) => entry.id === canonical)
  return slot?.format ?? 'inline'
}

/** Whether this placement id renders as a sponsor break rather than inline. */
export function isSponsorBreakPlacement(placementId: string): boolean {
  return isSponsorBreakFormat(placementFormat(placementId))
}

/**
 * Whether this placement id is one advertiser's own chrome. See
 * {@link isPartnerFormat} for what that buys and what it costs.
 *
 * Reads the STATIC registry, so it is the right question at a request
 * boundary and the wrong one for a slot an operator promoted in the Convex
 * catalog. The serving fence resolves the catalog first
 * (`resolveCatalogPlacementFormat`) and asks {@link isPartnerFormat}.
 */
export function isPartnerPlacement(placementId: string): boolean {
  return isPartnerFormat(placementFormat(placementId))
}

/** Every partner slot in the registry, in catalog order. */
export const PARTNER_PLACEMENT_IDS: readonly string[] = PLACEMENT_SLOTS.filter(
  (slot) => slot.format === 'partner',
).map((slot) => slot.id)

/** Every billboard slot in the registry, in catalog order. */
export const BILLBOARD_PLACEMENT_IDS: readonly string[] =
  PLACEMENT_SLOTS.filter((slot) => slot.format === 'billboard').map(
    (slot) => slot.id,
  )

/** Every branded (display-ad) slot in the registry, live or dark. */
export const BRANDED_PLACEMENT_IDS: readonly string[] = PLACEMENT_SLOTS.filter(
  (slot) => slot.format === 'branded',
).map((slot) => slot.id)

export function isBrandedPlacement(placementId: string): boolean {
  return isBrandedFormat(placementFormat(placementId))
}

/**
 * Whether a campaign may TARGET this placement id: registered, and not a dark
 * display-ad placement. The one question campaign validation asks, for an
 * advertiser and an operator alike -- `available` additionally decides what
 * an advertiser may add on their own. `live` is a test seam.
 */
export function isTargetablePlacement(
  placementId: string,
  live: ReadonlySet<string> = DISPLAY_AD_SERVING_LIVE,
): boolean {
  return (
    PLACEMENT_SLOTS.some(
      (slot) => slot.id === canonicalPlacementId(placementId),
    ) && !isDarkDisplayAdPlacement(placementId, live)
  )
}

/**
 * What a creative must look like to fill a SPONSOR BREAK.
 *
 * Much tighter than the inline limits (120 / 500 / 80), and not because break
 * copy is less important -- because it is drawn much larger. A break title
 * renders at display size and a break body sits under it as one or two short
 * lines, so inline-length copy does not shrink to fit, it overflows the card
 * or truncates mid-word in front of the person the break just interrupted.
 *
 * These are CONSOLE limits, validated on write, exactly like the inline
 * lengths: no CHECK constraint, because the same row may be perfectly valid
 * copy for an inline slot and the console is where a placement choice and its
 * copy are seen together.
 */
export const SPONSOR_BREAK_CREATIVE_LIMITS = {
  titleMaxLength: 28,
  bodyMaxLength: 60,
  ctaMaxLength: 18,
} as const

/**
 * What a hero image must be. The hero is the break's subject, not a logo:
 * the existing `image_*` columns are the 40px mark served as `favicon` and
 * are never reused here.
 *
 * 16:10 with a 10% tolerance rather than an exact ratio -- an advertiser
 * exporting at 1600x1000 and one exporting at 1920x1080 should both be
 * accepted, and the renderer crops the difference. The floor is the smallest
 * size that still looks deliberate on a high-density display at break width.
 */
export const SPONSOR_BREAK_HERO_SPEC = {
  aspectRatio: 16 / 10,
  aspectRatioTolerance: 0.1,
  minWidth: 1024,
  minHeight: 640,
  maxBytes: 1024 * 1024,
  mediaTypes: ['image/png', 'image/jpeg', 'image/webp'] as const,
} as const

export type SponsorBreakHeroMediaType =
  (typeof SPONSOR_BREAK_HERO_SPEC.mediaTypes)[number]

/**
 * The reporting grain a TRACKED LINK click lands on.
 *
 * Deliberately NOT a `PLACEMENT_SLOTS` entry: a tracked link is not a slot,
 * nothing auctions it, nothing serves an impression into it, and adding it to
 * that list would put it in front of an advertiser choosing where their ad
 * appears. But the delivery rollup groups by `placement_id` and `surface`, so
 * an external click has to carry SOME value for both, and every surface that
 * labels a placement will meet these two.
 *
 * `placementSlotLabel` below is what stops that meeting rendering `undefined`.
 */
export const TRACKED_LINK_PLACEMENT_ID = 'tracked-link'
export const TRACKED_LINK_SURFACE = 'tracked_link'

/** Real, nonbillable outbound clicks from ordinary chat links; never auction inventory. */
export const ORGANIC_LINK_PLACEMENT_ID = 'organic-link'

/**
 * A human label for any `placement_id`, including grains no slot describes.
 *
 * `PLACEMENT_SLOTS` is a catalog of things an advertiser can BUY, and the
 * reporting grain is strictly wider than it -- tracked links today, and
 * whatever the next one is. So this is a formatter with a special case, not a
 * dictionary lookup with a hole: `waiting-room-1` still becomes
 * `Waiting room 1` and `CLI-Chat-Inline` still becomes `CLI Chat Inline`,
 * exactly as the breakdown table already rendered them, and an unknown id
 * degrades to a readable string rather than to `undefined`.
 */
/**
 * The four slots whose name has to say the FORMAT, not the position.
 *
 * The hyphen-splitter below is a good formatter for a slot named after where
 * it sits (`waiting-room-1`, `Desktop-Below-Chat`), and a poor one for a slot
 * named after how it draws. `Single-Ad-Unit-1` becomes "Single Ad Unit 1",
 * which tells an advertiser reading a delivery breakdown nothing about the
 * expandable terminal dock they bought; the three break ids happen to split
 * correctly today and are pinned here anyway, so a rename of the splitter
 * cannot quietly rename a format.
 *
 * The em dash matches the campaign builder's picker labels, so the same slot
 * reads the same way in the place it is bought and the place it is reported.
 */
const PLACEMENT_FORMAT_LABELS: Record<string, string> = {
  // Spotlight and Intermission were removed 2026-11-12; their labels stay so
  // historical delivery rows still read as the slot they were.
  'Desktop-Spotlight': 'Desktop — Spotlight',
  'Desktop-Spotlight:web': 'Web — Spotlight',
  'Desktop-Showcase': 'Desktop — Showcase',
  'Desktop-Buffy-Bubble': 'Desktop — Buffy chat bubble',
  'Desktop-Buffy-Bubble-Image': 'Desktop — Buffy chat image',
  'Desktop-Buffy-Bubble-Carousel': 'Desktop — Buffy chat carousel',
  'Desktop-Intermission': 'Desktop — Intermission',
  'Desktop-Intermission:web': 'Web — Intermission',
  'Inline-Link-After-Agent-Desktop': 'Desktop — Inline link',
  'Inline-Link-After-Agent-CLI': 'CLI — Inline link',
  'Inline-Link-After-Agent-iOS': 'iOS — Inline link',
  'Inline-Link-After-Agent-Android': 'Android — Inline link',
  'Inline-After-Buffy-Web': 'Web — Buffy',
  'Inline-After-Buffy-iOS': 'iOS — Buffy',
  'Inline-After-Buffy-Android': 'Android — Buffy',
  'Above-Input-CLI': 'CLI — Dock',
  // The splitter would render these "Desktop Partner Skill Picker", which
  // names the id rather than the slot. An advertiser reading a breakdown row
  // wants to know WHERE in the app they appeared.
  'Desktop-Partner-Skill-Picker': 'Desktop — Skill picker',
  'Desktop-Partner-Composer-PR': 'Desktop — Composer (PR intent)',
  'CLI-Partner-Composer-PR': 'CLI — Composer (PR intent)',
  'CLI-Partner-Slash-Review': 'CLI — Slash menu (/review)',
  'Desktop-Partner-Composer-Launch': 'Desktop — Composer (launch intent)',
  'CLI-Partner-Composer-Launch': 'CLI — Composer (launch intent)',
  'Desktop-Billboard-Sidebar': 'Desktop — Sidebar billboard',
  'Desktop-Billboard-Panel': 'Desktop — Right panel billboard',
  'Desktop-Top-Banner': 'Desktop — Top banner',
  'Desktop-Home-Takeover': 'Desktop — New chat takeover',
  'Desktop-MCP-Featured': 'Desktop — Featured MCP servers',
  'CLI-Splash': 'CLI — Launch splash',
  'CLI-Statusline': 'CLI — Statusline',
  'CLI-Deals': 'CLI — /deals',
}

export function placementSlotLabel(placementId: string): string {
  // A legacy and a canonical id are one slot, so they read the same. Renamed
  // slots keep the label their legacy id always rendered (COD-1043): a
  // delivery breakdown should not relabel a row because the id moved.
  const canonical = canonicalPlacementId(placementId)
  if (canonical === 'Desktop-Partner-Skill-Picker:web')
    return 'Web — Command menu'
  if (isWebDesktopPlacement(canonical)) {
    const sourceLabel = placementSlotLabel(desktopPlacementSource(canonical))
    return sourceLabel.replace(/^Desktop(?: —)? /, 'Web — ')
  }
  if (canonical === TRACKED_LINK_PLACEMENT_ID) return 'Tracked links'
  if (canonical === ORGANIC_LINK_PLACEMENT_ID) return 'Organic links'
  const formatted = PLACEMENT_FORMAT_LABELS[canonical]
  if (formatted) return formatted
  const named = legacyPlacementId(canonical) ?? canonical
  const [head, ...rest] = named.split('-')
  if (!head) return placementId
  return [head[0]!.toUpperCase() + head.slice(1), ...rest].join(' ')
}

/**
 * The metrics an advertiser sees, split by role.
 *
 * `primary` is what they bought. `diagnostic` explains why that number is what
 * it is. The split is a visual one on screen, not merely an ordering — a
 * dashboard that headlines impressions and CTR is the dashboard every other
 * network already ships.
 */
export const PRIMARY_METRICS = [
  'billableClicks',
  'activations',
  'spend',
  'avgCpc',
  'avgCpa',
] as const
export const DIAGNOSTIC_METRICS = [
  'impressions',
  'clicks',
  'ctr',
  'ecpm',
] as const

export type PrimaryMetric = (typeof PRIMARY_METRICS)[number]
export type DiagnosticMetric = (typeof DIAGNOSTIC_METRICS)[number]
/** Legacy conversion labels remain addressable while conversion reporting is
 * intentionally hidden from the CPC MVP UI. */
export type PlacementMetric =
  | PrimaryMetric
  | DiagnosticMetric
  | 'activations'
  | 'costPerActivation'

export const PLACEMENT_METRIC_LABELS: Record<PlacementMetric, string> = {
  activations: 'Billable activations',
  costPerActivation: 'Avg CPA',
  spend: 'Spend',
  impressions: 'Impressions',
  clicks: 'Clicks',
  billableClicks: 'Billable',
  ctr: 'CTR',
  avgCpc: 'Avg CPC',
  avgCpa: 'Avg CPA',
  ecpm: 'Effective CPM',
}

/** The counts every derived metric is computed from. */
export interface PlacementTotals {
  activations: number
  impressionsServed: number
  impressionsViewed: number
  clicks: number
  billableClicks: number
  /**
   * What the statement billed: at campaign grain, the sum of the spend
   * ledger — back-bills, adjustments and campaign-scoped refunds included —
   * never recomputed from a campaign's current price, which would rewrite
   * history the moment anyone edits that price. At creative grain there is no
   * ledger, so this equals {@link deliverySpendCents}.
   */
  spendCents: number
  /**
   * What the delivery and attribution rows themselves charged, summed from
   * their frozen per-click/per-conversion prices. Rate metrics (eCPC, eCPM,
   * cost per result) divide THIS, never {@link spendCents}: a ledger-only
   * line like a manual back-bill pays for delivery the counters cannot see,
   * so dividing billed spend by delivery counts bends every ratio away from
   * the price actually charged.
   */
  deliverySpendCents: number
  /**
   * Delivery value of invoiced CPM impressions (COD-677): counted impressions
   * at their frozen CPM. The IO is billed outside the product, so this is in
   * neither figure above -- the ledger never sees it and the reconciliation
   * between them must not either -- but it is what the advertiser used, so
   * the console adds it to both when it shows spend and prices results.
   * Absent means zero.
   */
  invoicedValueCents?: number
  /**
   * Billed clicks the hourly invalid-traffic sweep later credited back, and
   * the cents it returned (ledger reason `invalid_traffic_credit`, one row per
   * click), attributed to the Pacific day the credit was written. Campaign
   * grain only: the ledger has no creative, placement or country, so a finer
   * row leaves these absent and the columns render a dash. Already netted out
   * of {@link spendCents}; never out of {@link deliverySpendCents}.
   * See docs/ads/invalid-traffic.md.
   */
  invalidClicksCredited?: number
  invalidTrafficCreditCents?: number
}

/**
 * Divide, or return null.
 *
 * Null rather than NaN or zero, because "no clicks yet" and "a CTR of zero"
 * are different facts and a new campaign shows the first one for days. The UI
 * renders null as an em dash.
 */
function ratio(numerator: number, denominator: number): number | null {
  if (!Number.isFinite(denominator) || denominator <= 0) return null
  return numerator / denominator
}

/**
 * Clickthrough rate, over **viewed** impressions rather than served ones.
 *
 * Served counts ads the client never painted; using it as the denominator
 * deflates every advertiser's CTR against the numbers they see from other
 * networks. Two caveats belong on screen rather than hidden: the click
 * endpoint does not require that the view pixel fired, so the numerator can
 * outrun the denominator; and "viewed" is a pixel our own client fires, which
 * nothing third-party can verify in a terminal. It is a diagnostic here, never
 * a viewability claim we sell against.
 */
export function ctr(totals: PlacementTotals): number | null {
  return ratio(totals.clicks, totals.impressionsViewed)
}

/** Conversion attribution is not part of the CPC MVP. Kept for broad types. */
export function costPerActivation(totals: PlacementTotals): number | null {
  const perActivation = ratio(totals.spendCents, totals.activations)
  return perActivation === null ? null : perActivation / 100
}

/** Spend per billable click. Billable, not raw — the invoice uses billable. */
export function avgCpc(totals: PlacementTotals): number | null {
  const perClick = ratio(totals.spendCents, totals.billableClicks)
  return perClick === null ? null : perClick / 100
}

/** Spend per verified, payable activation. */
export function avgCpa(totals: PlacementTotals): number | null {
  return costPerActivation(totals)
}

/**
 * Effective CPM — yield per thousand viewed impressions.
 *
 * Derived only. It is what lets an advertiser compare us against the
 * CPM-priced inventory they already buy, and it must never be a field they can
 * type into: we do not sell impressions.
 */
export function ecpm(totals: PlacementTotals): number | null {
  const perImpression = ratio(totals.spendCents, totals.impressionsViewed)
  return perImpression === null ? null : (perImpression / 100) * 1000
}

export function spendUsd(totals: PlacementTotals): number {
  return totals.spendCents / 100
}

/**
 * A campaign's state as an advertiser reads it.
 *
 * These map 1:1 onto the existing `ad_campaign_status` enum plus the
 * `billing_active` flag. There is no new state machine, deliberately — the two
 * campaign types share a lifecycle even though they share nothing about
 * delivery.
 */
export const PLACEMENT_DISPLAY_STATUSES = [
  ...AD_CAMPAIGN_STATUSES,
  'not_funded',
] as const
export type PlacementDisplayStatus = (typeof PLACEMENT_DISPLAY_STATUSES)[number]

export const PLACEMENT_STATUS_LABELS: Record<PlacementDisplayStatus, string> = {
  draft: 'Draft',
  pending_review: 'In review',
  rejected: 'Changes needed',
  active: 'Active',
  paused: 'Paused',
  ended: 'Ended',
  not_funded: 'Not funded',
}

/**
 * An approved campaign with no funding is `active` in the database and not
 * serving in reality. Showing it as "Active" is how an advertiser spends a
 * week wondering why nothing is delivering.
 */
export function placementDisplayStatus(campaign: {
  status: AdCampaignStatus
  billingActive: boolean
}): PlacementDisplayStatus {
  if (campaign.status === 'active' && !campaign.billingActive) {
    return 'not_funded'
  }
  return campaign.status
}

/** Statuses that mean the campaign is capable of serving right now. */
export function isServing(campaign: {
  status: AdCampaignStatus
  billingActive: boolean
}): boolean {
  return campaign.status === 'active' && campaign.billingActive
}

/**
 * Why a campaign is not serving, in the advertiser's terms.
 *
 * Every value here is a state we can actually distinguish. There is no
 * "probably no inventory" — asserting a cause we did not observe turns one
 * support ticket into two.
 */
export const NOT_SERVING_REASONS = [
  'awaiting_review',
  'rejected',
  'balance_empty',
  'not_funded',
  'paused',
  'flight_ended',
  'no_creatives',
  // The two spend states. These name the same conditions the serve path
  // refuses a fill for (`daily_cap_spent` / `total_budget_spent` in
  // `ineligibleReason`), deliberately spelled identically: a campaign the
  // auction has stopped filling and a console still showing a serving dot is
  // the single disparity an advertiser is most likely to notice and least
  // able to explain.
  'daily_cap_spent',
  'total_budget_spent',
] as const
export type NotServingReason = (typeof NOT_SERVING_REASONS)[number]

export const NOT_SERVING_COPY: Record<
  NotServingReason,
  { message: string; action: string | null }
> = {
  awaiting_review: {
    message: 'Awaiting review before this campaign can start serving',
    action: null,
  },
  rejected: {
    message: 'Every creative was rejected — edit them to resume',
    action: 'Edit creatives',
  },
  balance_empty: {
    message: 'Not serving — your balance reached zero',
    action: 'Top up',
  },
  not_funded: {
    message: 'Approved, but not funded yet',
    action: 'Add funds',
  },
  paused: {
    message: 'Paused — resume to start serving again',
    action: 'Resume',
  },
  flight_ended: { message: 'This campaign reached its end date', action: null },
  no_creatives: {
    message: 'No approved creatives to serve',
    action: 'Add a creative',
  },
  // Says when it resumes, because it does. Without the reset time this reads
  // as the same dead end as a spent total budget, and the two are a day and a
  // cap change apart.
  daily_cap_spent: {
    message: 'Paused for today — daily cap reached, resumes at midnight PT',
    action: 'Raise daily cap',
  },
  // No action beyond editing: the budget is spent, and the only way forward
  // is a larger one.
  total_budget_spent: {
    message: 'This campaign spent its total budget',
    action: 'Raise total budget',
  },
}

/**
 * Why a day underspent its cap. Same rule as {@link NOT_SERVING_REASONS}: each
 * of these is recorded, never guessed. `no_inventory` is the most common cause
 * and is exactly the one it is most tempting to assume.
 */
export const UNDERSPEND_REASONS = [
  'no_inventory',
  'review_hold',
  'balance_empty',
  'paused',
  'flight_ended',
] as const
export type UnderspendReason = (typeof UNDERSPEND_REASONS)[number]

export const UNDERSPEND_COPY: Record<UnderspendReason, string> = {
  no_inventory: 'no matching inventory',
  review_hold: 'held for review',
  balance_empty: 'balance reached zero',
  paused: 'campaign paused',
  flight_ended: 'flight ended',
}

/**
 * We never bill above the daily cap or the total budget; clicks that land
 * after a cap is reached are absorbed. Billing $52 against a $50 cap is
 * technically defensible and reads as a bait and switch every single time.
 */
export const OVERSHOOT_POLICY_COPY =
  'You are never billed above your daily cap or total budget.'

// ---------------------------------------------------------------------------
// Daily cap
// ---------------------------------------------------------------------------

/**
 * Bounds for a placements campaign's daily cap, in cents.
 *
 * Shared rather than local to the builder because the campaigns API validates
 * the same range. They were two literals in two files agreeing by hand, which
 * is the arrangement where the API rejects what the form just let you build.
 *
 * The ceiling moved 50_000 -> 500_000 cents on 2026-08-31. It was sized
 * around the fixture campaigns' caps ($25-$50/day) with headroom, and headroom
 * sized off the first advertisers stops being headroom the moment one of them
 * scales: the console offered no way to say a number it already knew how to
 * bill, and the campaign had to be edited by an operator. This is a self-serve
 * ceiling, not a limit on what we will take -- past it an advertiser talks
 * to us.
 *
 * Stated in cents rather than as a dollars-per-day figure because this file is
 * published (scripts/public-export-manifest.txt) and the export's leak check
 * reads `$N,NNN/day` as measured internal spend. That guard is deliberately
 * blunt -- it exists because comments in this package leaked real cost figures
 * once already -- so the phrasing moves here, never the pattern there.
 */
export const PLACEMENT_DAILY_CAP_MIN_CENTS = 5_000
export const PLACEMENT_DAILY_CAP_MAX_CENTS = 500_000
export const PLACEMENT_DAILY_CAP_DEFAULT_CENTS = 20_000
export const PLACEMENT_DAILY_CAP_MIN_ERROR = `Daily budget must be at least $${PLACEMENT_DAILY_CAP_MIN_CENTS / 100}.`

/** Whole cents inside the bounds, which is exactly what the API accepts. */
export function clampPlacementDailyCapCents(cents: number): number {
  if (!Number.isFinite(cents)) return PLACEMENT_DAILY_CAP_DEFAULT_CENTS
  return Math.min(
    PLACEMENT_DAILY_CAP_MAX_CENTS,
    Math.max(PLACEMENT_DAILY_CAP_MIN_CENTS, Math.round(cents)),
  )
}

/**
 * The caps the slider can land on, ascending.
 *
 * A linear $5-step track to $5,000 is nearly a thousand positions, which
 * buries the low end inside the first few pixels. The slider starts at the
 * minimum and walks a ladder whose step grows with the number: $5 up to
 * $100, $25 up to $500, $100 up to
 * $1,000, $500 up to $5,000. Every position is a cap someone would choose.
 *
 * The ladder is the SLIDER's resolution and nothing else. The numeric input
 * beside it takes any amount in range, and the API validates the bounds only,
 * so a cap typed off the ladder saves exactly as typed and stays that way
 * until the slider is dragged.
 */
export const PLACEMENT_DAILY_CAP_LADDER: readonly number[] = (() => {
  const bands = [
    { throughCents: 10_000, stepCents: 500 },
    { throughCents: 50_000, stepCents: 2_500 },
    { throughCents: 100_000, stepCents: 10_000 },
    { throughCents: PLACEMENT_DAILY_CAP_MAX_CENTS, stepCents: 50_000 },
  ]
  const values = [PLACEMENT_DAILY_CAP_MIN_CENTS]
  for (const band of bands) {
    let cents = values[values.length - 1]!
    while (cents < band.throughCents) {
      cents = Math.min(band.throughCents, cents + band.stepCents)
      values.push(cents)
    }
  }
  return values
})()

/**
 * Where a cap sits on the ladder -- the nearest rung, since a cap typed into
 * the numeric input is under no obligation to be on one. Ties go to the lower
 * rung so the answer never exceeds the ceiling.
 */
export function placementDailyCapLadderIndex(cents: number): number {
  const target = clampPlacementDailyCapCents(cents)
  let best = 0
  for (let index = 1; index < PLACEMENT_DAILY_CAP_LADDER.length; index += 1) {
    const rung = PLACEMENT_DAILY_CAP_LADDER[index]!
    if (
      Math.abs(rung - target) <
      Math.abs(PLACEMENT_DAILY_CAP_LADDER[best]! - target)
    ) {
      best = index
    }
  }
  return best
}
