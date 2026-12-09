/**
 * THE COST LADDER (product, 2026-12-04, Victor): one slider instead of a
 * model picker and Daily hours, for free accounts at limited access or at full
 * access in country tier 3 (`cost_ladder_2026_12`'s `cost_ladder` arm;
 * web/src/server/free-session/cost-ladder.ts). The slider's label is the
 * model. There are no hours: the account's raw provider cost today decides
 * which stops are open.
 *
 *   Low        the free models (Beam first), endless
 *   Efficient  DeepSeek V4.1 Flash Slow, low reasoning
 *   High       DeepSeek V4.1 Flash Slow, more reasoning
 *   Max        a paid plan's
 *   Ultra      a paid plan's
 *
 * A chat starts on Efficient while it is open (product, 2026-12-06, Victor:
 * not High), and High is the person's to choose. High closes at the group's
 * first threshold and Efficient at its second, until the day resets. Each
 * close is a rate-limit popover over the slider with the way to a plan.
 *
 * Shared by the server (which enforces it) and the clients (which only draw
 * what the catalog's `costLadder` block says).
 */

export const COST_LADDER_STOPS = [
  'low',
  'efficient',
  'high',
  'max',
  'ultra',
] as const
export type CostLadderStop = (typeof COST_LADDER_STOPS)[number]

/** Stops a free account can open: the rest need a paid plan. */
export const COST_LADDER_FREE_STOPS = ['low', 'efficient', 'high'] as const
export type CostLadderFreeStop = (typeof COST_LADDER_FREE_STOPS)[number]

export const COST_LADDER_STOP_COPY: Record<
  CostLadderStop,
  { label: string; tooltip: string }
> = {
  low: { label: 'Low', tooltip: 'Low model with endless usage' },
  efficient: { label: 'Efficient', tooltip: 'Balanced model' },
  high: { label: 'High', tooltip: 'Slower model that thinks more' },
  max: { label: 'Max', tooltip: 'Powerful model with maximum reasoning' },
  ultra: { label: 'Ultra', tooltip: 'Ultra model with subagents and speed' },
}

/** The ladder's own rows, by every id they answer to: Flash Slow (Efficient
 *  and High; `fbc/mimo-slow` is its legacy id) and the free chain (Low).
 *  They cost a ladder account no Freebucks. */
export const COST_LADDER_PRICED_FREE: ReadonlySet<string> = new Set([
  'fbc/deepseek-flash-slow',
  'fbc/mimo-slow',
  'fbc/muse-ember-1.1-free',
  'fbc/beam-free',
  'fbc/nemotron-3.5-lightning',
  'fbc/glyph-cluster',
])

export type CostLadderGroup = 'limited' | 'tier3'

export function costLadderRank(stop: CostLadderStop): number {
  return COST_LADDER_STOPS.indexOf(stop)
}

/** Where a chat starts: Efficient while it is open, else Low. */
export function costLadderNewTabStop(
  top: CostLadderFreeStop,
): CostLadderFreeStop {
  return top === 'low' ? 'low' : 'efficient'
}

/** The stop a send asking for `requested` runs on: never above `top`. */
export function costLadderClamp(
  requested: CostLadderStop,
  top: CostLadderFreeStop,
): CostLadderFreeStop {
  const rank = Math.min(costLadderRank(requested), costLadderRank(top))
  return COST_LADDER_FREE_STOPS[Math.max(0, rank)] ?? 'low'
}

/** The popover over the slider when a stop closes, or on a press on a
 *  closed or paid stop, beside its Upgrade button (product copy, 2026-12-06,
 *  Victor). */
export function costLadderPopoverText(
  stop: CostLadderStop,
  reason: 'closed' | 'paid',
): string {
  const label = COST_LADDER_STOP_COPY[stop].label
  return reason === 'paid'
    ? `${label} needs a paid plan.`
    : `${label} limit hit for today to prevent excessive spend & model abuse. Upgrade to unlock more reasoning, speed, & more.`
}

/**
 * An admin testing the ladder on its own account (Settings → Admin on
 * Freebuff Web; `freebuff_admin_cost_ladder_view`). The server serves the
 * account by it wherever the ladder is resolved, so it is the real thing,
 * enforcement included, not a picture.
 *
 *  - `arm`: `experiment` follows the account's own arm; `ladder` and
 *    `control` force one (and record no exposure).
 *  - `group`: the ladder's thresholds, whatever the account's access tier,
 *    country or plan; null keeps its own, and under `ladder` an account
 *    with none gets limited's.
 *  - `startUsd`: null is the live counter. A number is where today's cost
 *    starts, and the account's real use from then adds to it, so a stop can
 *    be left one turn from closing and closed for real.
 *  - `dayEndsAt`: the day ends then instead of at Pacific midnight; after it,
 *    a new day starts at 0 and real use adds to it.
 */
export const COST_LADDER_ADMIN_ARMS = [
  'experiment',
  'ladder',
  'control',
] as const
export type CostLadderAdminArm = (typeof COST_LADDER_ADMIN_ARMS)[number]

export interface CostLadderAdminView {
  arm: CostLadderAdminArm
  group: CostLadderGroup | null
  startUsd: number | null
  dayEndsAt: string | null
  setAt: string
  expiresAt: string
}

/** How long a view stands before it lapses by itself: Settings → Admin is a
 *  toggle the admin switches back, so a month, not a day. */
export const COST_LADDER_ADMIN_VIEW_HOURS = 24 * 30
