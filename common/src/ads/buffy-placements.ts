/**
 * Buffy's inline ad (docs/freebuff-buffy-mode.md, "Ads"): the reply's ad drawn as one more of
 * Buffy's bubbles. Each app has its own id, so delivery, Gravity and reporting tell Buffy apart
 * from Chat/Code. Gravity and first-party both fill them: every campaign on the Chat/Code source
 * below serves here too (`campaignTargetsPlacement`), and an advertiser can also pick a Buffy
 * slot on its own (self-serve).
 *
 * One id per app, not a card and a link: the bubble is the only format Buffy draws.
 */
export const BUFFY_PLACEMENT_SOURCES = {
  'Inline-After-Buffy-Web': 'Inline-After-Agent-Web',
  'Inline-After-Buffy-iOS': 'Inline-After-Agent-iOS',
  'Inline-After-Buffy-Android': 'Inline-After-Agent-Android',
} as const

export type BuffyPlacementId = keyof typeof BUFFY_PLACEMENT_SOURCES

export const BUFFY_WEB_PLACEMENT_ID = 'Inline-After-Buffy-Web' satisfies BuffyPlacementId

export function isBuffyPlacement(
  id: string | null | undefined,
): id is BuffyPlacementId {
  return !!id && Object.hasOwn(BUFFY_PLACEMENT_SOURCES, id)
}

/** The Chat/Code slot a Buffy id inherits its campaigns from; `null` for any other id. */
export function buffyPlacementSource(id: string): string | null {
  return isBuffyPlacement(id) ? BUFFY_PLACEMENT_SOURCES[id] : null
}
