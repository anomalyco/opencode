import { BUFFY_WEB_PLACEMENT_ID } from './buffy-placements'
import {
  gravitySidebarPlacementId,
  internalGravitySidebarPlacementId,
} from './gravity-sidebar'
import {
  PLACEMENT_RENAMES,
  canonicalPlacementId,
  legacyPlacementId,
  type RenamedPlacementId,
} from './placement-aliases'
import type { AdTargetingClient } from './placement-surfaces'
import { desktopPlacementSource } from './web-desktop-placements'

/**
 * Which renamed placements Gravity knows by their NEW slug (COD-1043).
 *
 * A slug Gravity has not registered fills 0%
 * (`freebuff-desktop/src/server/services/ads.ts`), so each entry flips to
 * `true` in its own PR only after the new slug is registered in the Gravity
 * dashboard, lowest volume first. Rollback is flipping it back: the old slug
 * stays registered until shipped clients stop sending it.
 */
export const GRAVITY_SLUG_FLIPPED: Readonly<
  Record<RenamedPlacementId, boolean>
> = Object.fromEntries(PLACEMENT_RENAMES.map(({ id }) => [id, false])) as Record<
  RenamedPlacementId,
  boolean
>

/** The `placement_id` Gravity is sent for one of our ids (legacy or canonical). */
export function toGravitySlug(
  id: string,
  flipped: Readonly<Record<string, boolean>> = GRAVITY_SLUG_FLIPPED,
): string {
  const canonical = canonicalPlacementId(id)
  const legacy = legacyPlacementId(canonical)
  if (legacy === undefined) return gravitySidebarPlacementId(id)
  return flipped[canonical] ? canonical : legacy
}

/** Our canonical id for a `placement_id` Gravity returned, whichever slug it used. */
export function fromGravitySlug(slug: string): string {
  return canonicalPlacementId(internalGravitySidebarPlacementId(slug))
}

/**
 * The chat slots the installed Desktop app asks Gravity for under its OWN
 * Desktop slug when it draws the hosted Web workspace (`hosted_desktop`).
 *
 * Since the hybrid move the app requests the Web copies (`Inline-After-Agent-Web`,
 * `Above-Input-Web`, `Inline-Link-After-Agent-Web`), which reach Gravity as the
 * same slug browser users send, so Gravity priced Desktop and browser traffic as
 * one. `Desktop-Inline-Chat` and `Desktop-Below-Chat` are what the native Desktop
 * sent before and stay registered. The inline link launched after the hybrid
 * move (#10719), so only its Web slug existed; `Inline-Link-After-Agent-Desktop`
 * was registered in Gravity's dashboard on 2026-12-06. The sidebar goes as its
 * Desktop source too, which Gravity knows as `Sidebar-Desktop`
 * (`gravitySidebarPlacementId`). Our own ids, delivery rows and reporting keep
 * the Web id the client asked for; only the slug on the wire changes.
 */
const HOSTED_DESKTOP_GRAVITY_SOURCES: ReadonlySet<string> = new Set([
  'Inline-After-Agent-Desktop',
  'Above-Input-Desktop',
  'Inline-Link-After-Agent-Desktop',
  'Desktop-Billboard-Sidebar',
])

/**
 * Hosted Desktop slots with no Desktop source to borrow: Buffy's bubble is one
 * Web id (`BUFFY_WEB_PLACEMENT_ID`), so hosted Desktop sends a Gravity-only
 * Desktop slug, registered in Gravity's dashboard on 2026-12-06.
 */
const HOSTED_DESKTOP_GRAVITY_SLUGS: Readonly<Record<string, string>> = {
  [BUFFY_WEB_PLACEMENT_ID]: 'Inline-After-Buffy-Desktop',
}

/** The placement whose slug Gravity is sent for this id from this client. */
export function gravityPlacementForClient(
  id: string,
  client: AdTargetingClient,
): string {
  if (client !== 'hosted_desktop') return id
  if (Object.hasOwn(HOSTED_DESKTOP_GRAVITY_SLUGS, id))
    return HOSTED_DESKTOP_GRAVITY_SLUGS[id]
  const source = canonicalPlacementId(desktopPlacementSource(id))
  return HOSTED_DESKTOP_GRAVITY_SOURCES.has(source) ? source : id
}
