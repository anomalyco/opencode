/**
 * Buffy chat's sponsored message bubble: an advertiser's reviewed creative
 * drawn as one of Buffy's own message bubbles, after a finished reply the
 * user started (never after a turn Buffy began on its own).
 *
 * Three looks, each its own placement so advertisers buy and report them
 * apart. The Buffy thread asks for all three in ONE request and the server
 * fills and records at most one of them, the best-ranked fill, so one drawn
 * bubble is one served ad.
 */

export const BUFFY_BUBBLE_FORMATS = ['text', 'image', 'carousel'] as const
export type BuffyBubbleFormat = (typeof BUFFY_BUBBLE_FORMATS)[number]

/** The Desktop source id of each look (surface `cli_chat`). */
export const BUFFY_BUBBLE_SOURCE_PLACEMENTS = {
  text: 'Desktop-Buffy-Bubble',
  image: 'Desktop-Buffy-Bubble-Image',
  carousel: 'Desktop-Buffy-Bubble-Carousel',
} as const satisfies Record<BuffyBubbleFormat, string>

/** The id the web workspace's Buffy thread requests (surface `freebuff_web_chat`). */
export const BUFFY_BUBBLE_WEB_PLACEMENTS = {
  text: 'Desktop-Buffy-Bubble:web',
  image: 'Desktop-Buffy-Bubble-Image:web',
  carousel: 'Desktop-Buffy-Bubble-Carousel:web',
} as const satisfies Record<BuffyBubbleFormat, string>

/** The order the thread asks in: the richest look that fills wins a tie. */
export const BUFFY_BUBBLE_REQUEST_ORDER: readonly BuffyBubbleFormat[] = [
  'carousel',
  'image',
  'text',
]

/** A carousel holds this many cards, inclusive. */
export const BUFFY_BUBBLE_CAROUSEL_MIN_CARDS = 2
export const BUFFY_BUBBLE_CAROUSEL_MAX_CARDS = 5
/** A card title is one short line under its picture. */
export const BUFFY_BUBBLE_CARD_TITLE_MAX_LENGTH = 60

/** One carousel card as served to the client. */
export type BuffyBubbleServedCard = {
  /** 0-based, unique within the ad, in display order. */
  position: number
  title: string
  /** The destination shown and opened. */
  url: string
  /** A first-party click capability that also carries `position`. */
  clickUrl: string
  imageUrl: string
}

/** The bubble fields a served ad carries beyond the usual inline ones. */
export type BuffyBubbleServedFields = {
  sponsorName: string
  /** Image look: the creative's hero image. */
  heroImageUrl?: string
  /** Carousel look: 2 to 5 cards, ordered by `position`. */
  cards?: BuffyBubbleServedCard[]
}

export function buffyBubbleFormatOf(
  placementId: string,
): BuffyBubbleFormat | undefined {
  for (const format of BUFFY_BUBBLE_FORMATS) {
    if (
      placementId === BUFFY_BUBBLE_SOURCE_PLACEMENTS[format] ||
      placementId === BUFFY_BUBBLE_WEB_PLACEMENTS[format]
    )
      return format
  }
  return undefined
}

export function isBuffyBubblePlacement(placementId: string): boolean {
  return buffyBubbleFormatOf(placementId) !== undefined
}

/** The per-day ad session for Buffy's one endless thread, in Pacific time,
 *  so frequency caps and opportunity ids reset daily instead of lasting the
 *  account's lifetime. */
export function buffyBubbleSessionId(chatId: string, now: Date = new Date()): string {
  const day = new Intl.DateTimeFormat('en-CA', {
    timeZone: 'America/Los_Angeles',
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).format(now)
  return `buffy:${chatId}:${day}`
}
