import { BUFFY_WEB_PLACEMENT_ID, buffyPlacementSource } from './buffy-placements'
import { canonicalPlacementId, placementIdAliases } from './placement-aliases'

/** Desktop inventory mirrored in the computer-sized Cloud workspace.
 * Identity stays distinct in delivery; matching inherits only toward web.
 * An explicit list prevents arbitrary suffixes from opening campaign targets.
 */
export const WEB_DESKTOP_SOURCE_PLACEMENTS = [
  'Inline-After-Agent-Desktop',
  'Inline-Link-After-Agent-Desktop',
  'Above-Input-Desktop',
  'Desktop-Showcase',
  'Desktop-Buffy-Bubble',
  'Desktop-Buffy-Bubble-Image',
  'Desktop-Buffy-Bubble-Carousel',
  'Desktop-Partner-Skill-Picker',
  'Desktop-Partner-Composer-PR',
  'Desktop-Partner-Composer-Launch',
  'Desktop-Billboard-Sidebar',
  'Desktop-Billboard-Panel',
  // Display-ad (branded) units; each `:web` copy is gated on its own id in
  // `DISPLAY_AD_SERVING_LIVE` (`display-ads/serving.ts`).
  'Desktop-Top-Banner',
  'Desktop-Home-Takeover',
  'Desktop-MCP-Featured',
] as const
export type DesktopPlacementId = (typeof WEB_DESKTOP_SOURCE_PLACEMENTS)[number]

/**
 * The two chat slots renamed in COD-1043 got their own Web ids; every other
 * source keeps `<id>:web`. Explicit, so the pairing is one table rather than a
 * suffix rule plus exceptions.
 */
const WEB_COPY_BY_SOURCE = {
  'Inline-After-Agent-Desktop': 'Inline-After-Agent-Web',
  'Inline-Link-After-Agent-Desktop': 'Inline-Link-After-Agent-Web',
  'Above-Input-Desktop': 'Above-Input-Web',
  'Desktop-Showcase': 'Desktop-Showcase:web',
  'Desktop-Buffy-Bubble': 'Desktop-Buffy-Bubble:web',
  'Desktop-Buffy-Bubble-Image': 'Desktop-Buffy-Bubble-Image:web',
  'Desktop-Buffy-Bubble-Carousel': 'Desktop-Buffy-Bubble-Carousel:web',
  'Desktop-Partner-Skill-Picker': 'Desktop-Partner-Skill-Picker:web',
  'Desktop-Partner-Composer-PR': 'Desktop-Partner-Composer-PR:web',
  'Desktop-Partner-Composer-Launch': 'Desktop-Partner-Composer-Launch:web',
  'Desktop-Billboard-Sidebar': 'Desktop-Billboard-Sidebar:web',
  'Desktop-Billboard-Panel': 'Desktop-Billboard-Panel:web',
  'Desktop-Top-Banner': 'Desktop-Top-Banner:web',
  'Desktop-Home-Takeover': 'Desktop-Home-Takeover:web',
  'Desktop-MCP-Featured': 'Desktop-MCP-Featured:web',
} as const satisfies Record<DesktopPlacementId, string>

export type WebDesktopPlacementId =
  (typeof WEB_COPY_BY_SOURCE)[DesktopPlacementId]

const webCopyBySource = new Map<string, WebDesktopPlacementId>(
  Object.entries(WEB_COPY_BY_SOURCE),
)
const sourceByWebCopy = new Map<string, DesktopPlacementId>(
  Object.entries(WEB_COPY_BY_SOURCE).map(([source, web]) => [
    web,
    source as DesktopPlacementId,
  ]),
)

/** The Web copy of a Desktop source (legacy or canonical id), if it has one. */
export function webDesktopPlacement(
  id: string,
): WebDesktopPlacementId | undefined {
  return webCopyBySource.get(canonicalPlacementId(id))
}

/**
 * The canonical Desktop source a Web copy inherits from (legacy or canonical
 * Web id); any other id comes back unchanged.
 */
export function desktopPlacementSource(id: string): string {
  return sourceByWebCopy.get(canonicalPlacementId(id)) ?? id
}

export function isWebDesktopPlacement(id: string): id is WebDesktopPlacementId {
  return sourceByWebCopy.has(canonicalPlacementId(id))
}

/** What the Web workspace (browser or Desktop) asks for: the Web copies of Desktop's slots, and Buffy's bubble. */
export type WebWorkspacePlacementId =
  | WebDesktopPlacementId
  | typeof BUFFY_WEB_PLACEMENT_ID

export function isWebWorkspacePlacement(
  id: string,
): id is WebWorkspacePlacementId {
  return id === BUFFY_WEB_PLACEMENT_ID || isWebDesktopPlacement(id)
}

/**
 * The ids a placement serves the campaigns of: itself, the Chat/Code slot a
 * Buffy id inherits from (`BUFFY_PLACEMENT_SOURCES`), and the Desktop source a
 * Web copy inherits from.
 */
function servingChain(id: string): string[] {
  const buffySource = buffyPlacementSource(id)
  const ids = buffySource ? [id, buffySource] : [id]
  return [...new Set(ids.flatMap((each) => [each, desktopPlacementSource(each)]))]
}

/**
 * Every stored target id that can serve these placements: each id, what it
 * inherits from (`servingChain`), and every name either has gone by
 * (`ad_placement_target` still holds pre-COD-1043 ids).
 */
export function inheritedPlacementTargets(ids: readonly string[]): string[] {
  return [
    ...new Set(
      ids.flatMap((id) => servingChain(id).flatMap((each) => [each, ...placementIdAliases(each)])),
    ),
  ]
}

export function campaignTargetsPlacement(
  targets: readonly string[],
  placement: string,
): boolean {
  const serving = new Set(servingChain(placement).map(canonicalPlacementId))
  return targets.some((target) => serving.has(canonicalPlacementId(target)))
}
