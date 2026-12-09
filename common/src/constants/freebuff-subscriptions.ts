import { FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID } from './freebuff-model-ids'
import {
  FREEBUFF_GEMINI_38_FLASH_MODEL_ID,
  FREEBUFF_GLM_V53_FLASH_MODEL_ID,
  FREEBUFF_GPT_5_6_LUNA_MODEL_ID,
  FREEBUFF_GPT_6_LUNA_MODEL_ID,
  FREEBUFF_GPT_61_SOL_MODEL_ID,
  FREEBUFF_GPT_61_TERRA_MODEL_ID,
  FREEBUFF_GEMINI_4_ARGON_MODEL_ID,
  FREEBUFF_PLAN_METERED_CATALOG_MODEL_IDS,
  FREEBUFF_PRO_ONLY_CATALOG_MODEL_IDS,
  getFreebuffWebModel,
} from './freebuff-models'
import {
  formatDeepSeekExpensiveWindowLocal,
  formatDeepSeekOffPeakWindowLocal,
  isDeepSeekExpensiveWindow,
} from './freebuff-peak-hours'

/**
 * Paid Freebuff subscription tiers.
 *
 * **One subscription per account, not per model.** A tier grants a single
 * pooled session allowance that every subscribable model draws from, so a user
 * picks a plan rather than assembling one. Upgrading swaps the tier on the same
 * subscription; there is exactly one row per user either way.
 *
 * **This file is published.** `common` ships wholesale to the public mirror
 * (docs/public-repo-sync.md), so everything here is world-readable — limits and
 * prices are product facts we would put on a pricing page anyway. Stripe price
 * ids are deliberately NOT here; they live in server env keyed by tier id, so
 * the catalog can be read by a client without handing anyone the objects that
 * mint a checkout.
 */

/** Models a subscription's pooled allowance can be spent on. */
// DeepSeek V4 Pro left this set on 2026-08-26 with its withdrawal from free
// mode (FREEBUFF_PAUSED_FREE_MODEL_IDS). A subscribable model has to be a model
// admission will actually open a session on, or the plan sells a row whose
// first send fails; GLM 5.3 Flash takes its place in the same slot.
export const FREEBUFF_SUBSCRIPTION_MODEL_IDS: readonly string[] =
  FREEBUFF_PLAN_METERED_CATALOG_MODEL_IDS

/**
 * The expensive half of the pool, sub-capped within each day.
 *
 * These rows cost several times Flash per hour-session (figures live in the
 * internal cost notes, not in this exported file). Without a sub-cap a
 * subscriber spending every daily session on them would cost several times
 * one spending them on Flash, at the same price, so the daily allowance would
 * have to be priced for the worst case and would be small for everyone.
 */
export const FREEBUFF_SUBSCRIPTION_PREMIUM_MODEL_IDS: readonly string[] =
  Object.freeze([
    // GLM 5.3 Flash is cheap enough to be unmetered for ordinary full-access
    // users. It remains in this subscription-only classification because that
    // list controls the plan's daily sub-cap, not free-tier entitlement.
    FREEBUFF_GLM_V53_FLASH_MODEL_ID,
    // GPT-6 Luna replaced 5.6 here on 2026-09-22. Priced at 20 like the row it
    // replaces, so a subscriber spending every daily session on it is exactly
    // what this sub-cap exists to bound.
    FREEBUFF_GPT_6_LUNA_MODEL_ID,
    // Gemini 3.8 Flash is the dearest row in the catalog per message, so it
    // belongs in the sub-capped half for exactly the reason this list exists:
    // without the cap, a subscriber spending every daily session here would
    // have to be priced for, and the allowance would shrink for everyone.
    FREEBUFF_GEMINI_38_FLASH_MODEL_ID,
    // GPT-6.1 Sol (2026-09-29) and Gemini 4 Argon (2026-10-13) are dearer
    // still, for the same reason.
    FREEBUFF_GPT_61_SOL_MODEL_ID,
    FREEBUFF_GEMINI_4_ARGON_MODEL_ID,
    // GPT-6.1 Terra (2026-10-26): half Sol's card, still many Flash hours a
    // session.
    FREEBUFF_GPT_61_TERRA_MODEL_ID,
  ])

export function isFreebuffSubscriptionPremiumModelId(modelId: string): boolean {
  return FREEBUFF_SUBSCRIPTION_PREMIUM_MODEL_IDS.includes(modelId)
}

/**
 * The DeepSeek models a plan's peak-hours pause applies to.
 *
 * Named explicitly rather than matched on an id prefix: a prefix would sweep in
 * any future `deepseek/*` id automatically, and silently pausing a model nobody
 * decided to pause is the kind of change that should require an edit here.
 *
 * EMPTY since 2026-08-28, when the peak pause was removed along with Flash's
 * own peak closure. Emptied rather than deleted: the pause is a lever we may
 * want again if a provider reprices, and the list is the whole of it.
 *
 * Flash had to leave for a reason worth recording. While it was `off_peak_only`
 * this membership was INVISIBLE -- the row was already shut at peak, so the
 * plan-pause label suppressed itself and nothing rendered. Reopening the row
 * un-suppressed it, and the label immediately began advertising "Plan paused
 * 5:00 PM - 3:00 AM PDT" for a pause whose enforcement had just been deleted.
 * A test caught it; nothing else would have, because the string had never been
 * reachable before.
 *
 * The general shape: removing one gate can expose copy that a second gate was
 * silently hiding. Two suppressions on one string means neither is load-bearing
 * until the other goes.
 */
export const FREEBUFF_SUBSCRIPTION_PEAK_PAUSED_MODEL_IDS: readonly string[] =
  Object.freeze([])

export function isFreebuffSubscriptionModelId(modelId: string): boolean {
  return FREEBUFF_SUBSCRIPTION_MODEL_IDS.includes(modelId)
}

/** Tier identifiers. Ordered: a higher index is a strictly larger plan. */
export const FREEBUFF_SUBSCRIPTION_TIER_IDS = [
  'starter',
  'plus',
  // Restored 2026-08-31 with the marketed-totals retune. Its Stripe price
  // already existed from the withheld launch, so restoring it was this edit.
  'pro',
] as const
/**
 * The cost ladder's plans (product, 2026-12-07, Victor): Premium and Ultra,
 * offered only to the `cost_ladder` arm of `cost_ladder_2026_12`
 * (web/src/server/free-session/cost-ladder.ts) in place of Starter, Plus and
 * Pro, so the experiment compares the new slider with the new plans against
 * the old picker with the old plans. Ordered like the classic ids: a higher
 * index is a strictly larger plan.
 */
export const FREEBUFF_LADDER_SUBSCRIPTION_TIER_IDS = ['premium', 'ultra'] as const
export type FreebuffLadderSubscriptionTierId =
  (typeof FREEBUFF_LADDER_SUBSCRIPTION_TIER_IDS)[number]
export type FreebuffClassicSubscriptionTierId =
  (typeof FREEBUFF_SUBSCRIPTION_TIER_IDS)[number]
export type FreebuffSubscriptionTierId =
  | FreebuffClassicSubscriptionTierId
  | FreebuffLadderSubscriptionTierId

export const FREEBUFF_SUBSCRIPTION_BILLING_INTERVALS = [
  'monthly',
  'yearly',
] as const
export type FreebuffSubscriptionBillingInterval =
  (typeof FREEBUFF_SUBSCRIPTION_BILLING_INTERVALS)[number]

export function isFreebuffSubscriptionBillingInterval(
  value: unknown,
): value is FreebuffSubscriptionBillingInterval {
  return (
    typeof value === 'string' &&
    FREEBUFF_SUBSCRIPTION_BILLING_INTERVALS.includes(
      value as FreebuffSubscriptionBillingInterval,
    )
  )
}

export interface FreebuffSubscriptionTier<
  Id extends FreebuffSubscriptionTierId = FreebuffSubscriptionTierId,
> {
  id: Id
  displayName: string
  /** Every period after the first, in USD. */
  priceUsd: number
  /** Annual charge in USD. Usage allowances still refresh monthly. */
  yearlyPriceUsd: number
  /**
   * First billing period, in USD.
   *
   * **Proportional, not flat, since 2026-09-03**: $3 / $6 / $15 off, so the
   * discount grows with the tier instead of vanishing into it. A flat $3 was
   * 38% off Starter and 5% off Pro — the tier with the most to prove got the
   * least reason to try. The earlier $2.50/$12 intros went the other way and
   * discounted most of the entry price, which anchored the product at the
   * discount rather than at $8/mo.
   *
   * **This number is DISPLAY ONLY — the charge is a Stripe coupon**
   * (`FREEBUFF_SUBSCRIPTION_INTRO_COUPON_IDS`, resolved in
   * `web/src/server/model-subscriptions/pricing.ts`). Nothing in code can
   * reconcile the two, so changing a figure here without minting the matching
   * coupon advertises a price we do not charge. The coupon ids encode their
   * own amount in cents (`freebuff_intro_pro_1500c`) precisely so the
   * mismatch is visible in the env var.
   *
   * Charged at most once per ACCOUNT. Whichever tier a user starts on consumes
   * it, so upgrading later pays full price — which is why `intro_used` lives
   * on the user's single subscription row rather than per tier.
   */
  introPriceUsd: number
  /** Pooled sessions per Pacific day. One session is one hour. */
  dailySessions: number
  /**
   * Pooled sessions per rolling 5-day window.
   *
   * Sits between the daily and monthly caps so one intense week cannot eat the
   * month. Rolling rather than a fixed period: a fixed one has a reset cliff
   * that rewards waiting for it, and the counting query is identical either way.
   */
  fiveDaySessions: number
  /** Pooled sessions per billing period. */
  monthlySessions: number
  /**
   * How many of the DAILY sessions may be spent on premium models
   * (Luna / GLM 5.3 Flash). The rest must go to the cheaper pool.
   */
  dailyPremiumSessions: number
  /**
   * Whether DeepSeek models are withheld during their double-priced peak
   * windows (common/constants/freebuff-peak-hours.ts). Surfaced to clients as
   * a disclaimer on the plan.
   */
}

/**
 * The FREE tier's marketed allowance (2026-08-31) — the baseline every plan
 * card's TOTALS are built on, and the numbers the free-tier windows enforce.
 *
 * One definition on purpose: the plans page renders `free + plan` totals from
 * this, and the admission windows meter against it, so the advertised number
 * and the enforced number cannot drift. Limited-access accounts have no free
 * premium allowance — their surfaces show plan-only figures and their MiMo
 * pool is metered (and displayed) separately.
 */
export const FREEBUFF_FREE_TIER_ALLOWANCE = Object.freeze({
  dailySessions: 4,
  weeklySessions: 14,
  monthlySessions: 40,
})

/**
 * The first-month introduction ENDS at the close of Oct 24, 2026, Pacific
 * (23:59:59 PDT; this is the first instant it no longer applies). Every tier's
 * intro ends together: offers quote list price and checkout attaches no intro
 * coupon from this instant on.
 */
export const FREEBUFF_SUBSCRIPTION_INTRO_ENDS_AT = '2026-10-25T07:00:00.000Z'
const INTRO_ENDS_AT_MS = Date.parse(FREEBUFF_SUBSCRIPTION_INTRO_ENDS_AT)

/** Whether the first-month introduction is still offered at `now`. The
 *  default reads `Date.now()`, so a test's clock spy reaches it. */
export function freebuffSubscriptionIntroOpen(
  now: Date = new Date(Date.now()),
): boolean {
  return now.getTime() < INTRO_ENDS_AT_MS
}

export const FREEBUFF_SUBSCRIPTION_TIERS: readonly FreebuffSubscriptionTier<FreebuffClassicSubscriptionTierId>[] =
  Object.freeze([
    // Retuned 2026-08-31 to the MARKETED-TOTALS model. The numbers users see
    // are per-tier TOTALS (free allowance + plan): Free 4/14/40/$20, Starter
    // 7/24/70/$35, Plus 11/40/140/$70, Pro 15/80/250/$200. Each plan window
    // here is total − free, because free pools burn first and the plan only
    // meters what they did not absorb. The weekly figures ride the (renamed)
    // rolling window, which widened 5 → 7 days in the same retune — the wire
    // field keeps its `fiveDay` name so released clients keep parsing.
    {
      id: 'starter',
      displayName: 'Starter',
      priceUsd: 8,
      yearlyPriceUsd: 75,
      introPriceUsd: 5,
      dailySessions: 3,
      fiveDaySessions: 10,
      monthlySessions: 30,
      // Equal to dailySessions: the Luna/Pro sub-cap was LIFTED (2026-08-26).
      // Kept as a field rather than deleted so the wire shape and the
      // enforcement stay in place — set it lower again to reinstate the cap
      // without touching code.
      dailyPremiumSessions: 3,
    },
    {
      id: 'plus',
      displayName: 'Plus',
      priceUsd: 25,
      yearlyPriceUsd: 235,
      introPriceUsd: 19,
      dailySessions: 7,
      fiveDaySessions: 26,
      monthlySessions: 100,
      // Equal to dailySessions — sub-cap lifted; see the starter tier note.
      dailyPremiumSessions: 7,
    },
    {
      id: 'pro',
      displayName: 'Pro',
      priceUsd: 60,
      yearlyPriceUsd: 560,
      introPriceUsd: 45,
      dailySessions: 11,
      fiveDaySessions: 66,
      monthlySessions: 210,
      // Sub-cap lifted, like the others.
      dailyPremiumSessions: 11,
    },
  ] satisfies FreebuffSubscriptionTier<FreebuffClassicSubscriptionTierId>[])

/**
 * The cost ladder's plans (`FREEBUFF_LADDER_SUBSCRIPTION_TIER_IDS`). Each
 * grants the pools of the classic tier it is built on
 * (`FREEBUFF_LADDER_POOL_TIER`): Premium Starter's, Ultra Plus's. They differ
 * in price and in what they open: Premium the Max reasoning level, Ultra Max
 * and Ultra (`freebuffPlanOpensUltra`). Monthly only, with no introductory
 * price: `yearlyPriceUsd` is 0 because no yearly price is ever configured for
 * them, so a yearly checkout is refused (`stripePriceIdForTier` finds none).
 */
export const FREEBUFF_LADDER_SUBSCRIPTION_TIERS: readonly FreebuffSubscriptionTier<FreebuffLadderSubscriptionTierId>[] =
  Object.freeze([
    {
      ...ladderPools('starter'),
      id: 'premium',
      displayName: 'Premium',
      priceUsd: 15,
      yearlyPriceUsd: 0,
      introPriceUsd: 15,
    },
    {
      ...ladderPools('plus'),
      id: 'ultra',
      displayName: 'Ultra',
      priceUsd: 25,
      yearlyPriceUsd: 0,
      introPriceUsd: 25,
    },
  ] satisfies FreebuffSubscriptionTier<FreebuffLadderSubscriptionTierId>[])

/**
 * How the plans page and Stripe Checkout sell the ladder's plans (product
 * copy, 2026-12-07, Victor): a pitch line and three features each, and no
 * hours, since the ladder shows none. "5x" and "10x more premium usage" are
 * the Starter and Plus pools each grants (`FREEBUFF_LADDER_POOL_TIER`).
 */
export const FREEBUFF_LADDER_PLAN_COPY: Record<
  FreebuffLadderSubscriptionTierId,
  { pitch: string; features: readonly string[] }
> = {
  premium: {
    pitch: 'Premium parallel usage all day long',
    features: [
      'Premium usage & Max mode',
      '5x more premium usage',
      'More speed, reasoning, & capabilities',
    ],
  },
  ultra: {
    pitch: 'Parallel ultra agents running all day and night',
    features: [
      'Premium usage, Max & Ultra mode',
      '10x more premium usage',
      'More speed, reasoning, & capabilities',
    ],
  },
}

/** What both ladder plans add, listed on each card under its own features.
 *  Not in the Stripe description (`scripts/lib/freebuff-subscription-description.ts`),
 *  which is the plan's pitch and features. The Discord role and community
 *  status follow `entitlingSubscription`, whatever the tier. */
export const FREEBUFF_LADDER_PLAN_PERKS: readonly string[] = [
  'All features on all platforms',
  'Subscriber status on Discord & community',
  'Exclusive priority channels & support',
]

/** The classic tier whose pools each ladder plan grants. */
export const FREEBUFF_LADDER_POOL_TIER: Record<
  FreebuffLadderSubscriptionTierId,
  FreebuffClassicSubscriptionTierId
> = { premium: 'starter', ultra: 'plus' }

function ladderPools(
  id: FreebuffClassicSubscriptionTierId,
): Pick<
  FreebuffSubscriptionTier,
  'dailySessions' | 'fiveDaySessions' | 'monthlySessions' | 'dailyPremiumSessions'
> {
  const tier = FREEBUFF_SUBSCRIPTION_TIERS.find((t) => t.id === id)!
  return {
    dailySessions: tier.dailySessions,
    fiveDaySessions: tier.fiveDaySessions,
    monthlySessions: tier.monthlySessions,
    dailyPremiumSessions: tier.dailyPremiumSessions,
  }
}

export function isFreebuffLadderSubscriptionTier(
  id: string | null | undefined,
): id is FreebuffLadderSubscriptionTierId {
  return (FREEBUFF_LADDER_SUBSCRIPTION_TIER_IDS as readonly string[]).includes(id ?? '')
}

/**
 * The tier whose pools a plan grants: a ladder plan's classic tier, any other
 * id itself. Every pool keyed by tier (Freebucks plans, session windows) reads
 * through this, so a ladder plan never needs pools of its own.
 */
export function freebuffSubscriptionPoolTierId(
  id: string | null | undefined,
): string | null | undefined {
  return isFreebuffLadderSubscriptionTier(id) ? FREEBUFF_LADDER_POOL_TIER[id] : id
}

/** The plans an account is offered: the ladder's two, or the classic three. */
export function freebuffSubscriptionLineup(
  ladder: boolean,
): readonly FreebuffSubscriptionTier[] {
  return ladder ? FREEBUFF_LADDER_SUBSCRIPTION_TIERS : FREEBUFF_SUBSCRIPTION_TIERS
}

/** Whether two plans are in the same lineup, so one can change into the other. */
export function freebuffSameSubscriptionLineup(
  a: string | null | undefined,
  b: string | null | undefined,
): boolean {
  return isFreebuffLadderSubscriptionTier(a) === isFreebuffLadderSubscriptionTier(b)
}

/** Whether a plan opens Ultra (the reasoning level past Max) at any access
 *  tier: the ladder's Ultra plan. Premium opens Max alone. */
export function freebuffPlanOpensUltra(id: string | null | undefined): boolean {
  return id === 'ultra'
}

const TIERS_BY_ID = new Map(
  [...FREEBUFF_SUBSCRIPTION_TIERS, ...FREEBUFF_LADDER_SUBSCRIPTION_TIERS].map(
    (t) => [t.id, t],
  ),
)

export function freebuffSubscriptionTier(
  id: string | null | undefined,
): FreebuffSubscriptionTier | undefined {
  return id ? TIERS_BY_ID.get(id as FreebuffSubscriptionTierId) : undefined
}

/**
 * The cadence a stored `billing_interval` bills at. The column is free text:
 * anything but `yearly` is monthly, its default for every row written before
 * annual billing, so an unknown value is never a crash or a year.
 */
export function freebuffSubscriptionBillingInterval(
  value: string,
): FreebuffSubscriptionBillingInterval {
  return value === 'yearly' ? 'yearly' : 'monthly'
}

/** The longest calendar month. A longer grant needs monthly allowance windows. */
const LONGEST_MONTH_MS = 31 * 24 * 60 * 60 * 1000

/**
 * The cadence a grant is stored with. The allowance code splits only yearly
 * rows into monthly windows; a monthly row's whole period is one window, so a
 * year-long grant stored as monthly never resets its monthly session count or
 * wallet bonus. A grant of one month or less stays monthly.
 */
export function freebuffGrantBillingInterval(
  periodStart: Date,
  periodEnd: Date,
): FreebuffSubscriptionBillingInterval {
  return periodEnd.getTime() - periodStart.getTime() > LONGEST_MONTH_MS
    ? 'yearly'
    : 'monthly'
}

/**
 * The cadence a subscription reports to clients. A grant is never billed: a
 * long one is stored 'yearly' only so its allowance resets monthly, and
 * clients read 'yearly' as a paid annual term that locks plan changes.
 */
export function freebuffReportedBillingInterval(subscription: {
  source: string
  billingInterval?: string | null
}): FreebuffSubscriptionBillingInterval {
  return subscription.source === 'grant'
    ? 'monthly'
    : freebuffSubscriptionBillingInterval(
        subscription.billingInterval ?? 'monthly',
      )
}

/**
 * What one subscription adds to MRR, the unit every MRR figure sums: the list
 * price of its NEXT renewal, monthly-normalised (a yearly plan is a twelfth of
 * its annual charge). A scheduled downgrade prices at the lower tier, which
 * Stripe already bills (`pendingTier`). A grant is never revenue, and a tier
 * the catalog no longer carries prices at 0 rather than a guess.
 *
 * It is a USD list price: a plan billed in INR, EUR, BRL or KRW counts at its
 * USD price, since the local prices are FX-rounded from it
 * (`local-prices.ts`), and one-time coupons (intro, save offer, upgrade
 * credit) are not subtracted. Whether a row counts at all is the caller's
 * rule; `freebuffSubscriptionRenews` is the cancellation half of it.
 */
export function freebuffSubscriptionMrrUsd(subscription: {
  tier: string
  billingInterval: string
  source: string
  pendingTier?: string | null
}): number {
  if (subscription.source === 'grant') return 0
  const tier =
    freebuffSubscriptionTier(subscription.pendingTier) ??
    freebuffSubscriptionTier(subscription.tier)
  if (!tier) return 0
  const interval = freebuffSubscriptionBillingInterval(
    subscription.billingInterval,
  )
  return interval === 'yearly' ? tier.yearlyPriceUsd / 12 : tier.priceUsd
}

/**
 * Whether a live subscription will renew, i.e. still adds MRR. A Stripe plan
 * set to cancel at period end keeps its access until then but leaves MRR from
 * the cancel, as Stripe's Billing MRR does. A prepaid year always carries the
 * flag (nothing renews) and is not a cancellation: it counts a twelfth of the
 * year until it ends.
 */
export function freebuffSubscriptionRenews(subscription: {
  source: string
  cancelAtPeriodEnd: boolean
}): boolean {
  return !(subscription.source === 'stripe' && subscription.cancelAtPeriodEnd)
}

/** What the admin dashboards' MRR counts, for their labels. */
export const FREEBUFF_MRR_DEFINITION =
  'Paid plans with access now (active), at the USD list price of their next ' +
  'renewal, monthly-normalised (a year counts 1/12). Past due, grants and ' +
  'plans set to cancel are held out; prepaid years count. One-time coupons ' +
  "are not subtracted. Stripe's Billing MRR also counts past due, leaves out " +
  'prepaid years and other Stripe products, and subtracts one-time coupons ' +
  'for the month they discount.'

/** The next tier up, or undefined at the top. Drives every upgrade CTA. */
export function nextFreebuffSubscriptionTier(
  id: string | null | undefined,
): FreebuffSubscriptionTier | undefined {
  if (!id) return FREEBUFF_SUBSCRIPTION_TIERS[0]
  const lineup = freebuffSubscriptionLineup(isFreebuffLadderSubscriptionTier(id))
  const index = lineup.findIndex((t) => t.id === id)
  return index === -1 ? undefined : lineup[index + 1]
}

/** Rank for comparing tiers within one lineup (a ladder plan ranks as the
 *  classic tier whose pools it grants). -1 when unknown, so callers can treat
 *  it as none. */
export function freebuffSubscriptionTierRank(id: string | null | undefined) {
  return FREEBUFF_SUBSCRIPTION_TIERS.findIndex(
    (t) => t.id === freebuffSubscriptionPoolTierId(id),
  )
}

/**
 * Human-readable constraints for a tier, for the plan card and the paywall.
 *
 * Built here rather than in each client so the CLI, the Web dropdown and the
 * settings page cannot describe the same plan three different ways.
 */
export function freebuffSubscriptionTierDisclaimers(
  tier: FreebuffSubscriptionTier,
): string[] {
  // Deliberately does NOT restate the day/5-day/month figures: every surface
  // that shows these also shows those three numbers, and repeating them reads
  // as three different rules rather than one.
  const out = [
    // The Luna/Pro sub-cap line is emitted only while a cap actually binds —
    // with the cap lifted (dailyPremiumSessions === dailySessions) the
    // sentence would describe a restriction that does not exist.
    ...(tier.dailyPremiumSessions < tier.dailySessions
      ? [
          `${tier.dailyPremiumSessions} of your ${tier.dailySessions} daily sessions can be GPT-6 Luna or GLM 5.3 Flash; the rest use the standard models`,
        ]
      : []),
    // Says "weekly" and takes the length from the constant: the window widened
    // 5 -> 7 days on 2026-08-31 and only the `fiveDay*` WIRE fields were meant
    // to keep the old name, but this sentence and two account-page labels were
    // left describing a five-day rule that no longer exists.
    `The weekly limit is a rolling ${FREEBUFF_SUBSCRIPTION_FIVE_DAY_WINDOW_DAYS}-day window — it frees up as your oldest sessions age out, rather than resetting on a fixed day`,
    'Daily hours reset at midnight in your local timezone; unused ones do not carry over',
    'Adds to your free sessions rather than replacing them',
  ]
  out.push('Limits are subject to change')
  return out
}

/**
 * Subscription period reset zone. Deliberately the same Pacific day boundary
 * the free pools reset on: a subscriber must not see two different "resets at"
 * times in one picker.
 */
export const FREEBUFF_SUBSCRIPTION_RESET_TIMEZONE = 'America/Los_Angeles'

/** Length of the rolling mid-window, in days. */
// 7 since 2026-08-31 (was 5): the marketed windows are per WEEK. The name and
// every `fiveDay*` wire field survive so released clients keep parsing; only
// the labels changed.
export const FREEBUFF_SUBSCRIPTION_FIVE_DAY_WINDOW_DAYS = 7

/**
 * Models that ONLY a paid session may open — the "Pro" rows.
 *
 * Distinct from `FREEBUFF_SUBSCRIPTION_MODEL_IDS`, which lists models a plan
 * meters. Those are available to everyone and the plan merely adds sessions;
 * these are available to subscribers ONLY, so a free account cannot start one
 * at all. Every id here must ALSO be in that list, or the paywall sells a row
 * the plan it sells cannot open.
 *
 * The rows are still LISTED to a free account, without a price, and selecting
 * one opens the plans page. That is deliberate and is the same call the
 * limited tier's plan rows make: a row the user cannot start is
 * worth drawing when the only thing in the way is a plan we sell. The price is
 * suppressed because a Freebucks figure beside a row Freebucks cannot buy
 * reads as the way in, and sends the user to spend a balance that will not
 * open it.
 *
 * ## Why Gemini 3.8 Flash
 *
 * Gemini 3.8 Flash was withdrawn outright the day it shipped and restored as
 * a Web-only paid row. GPT-5.6 Luna is deliberately NOT in this set: it stays
 * plan-locked at limited access, but full-access users may spend their shared
 * premium allowance on it just as CLI and Desktop users can.
 *
 * ## Scope
 *
 * Enforced on Freebuff Web by default (FREEBUFF_PRO_ENFORCED_SURFACES), and on
 * the CLI and Desktop too for every row in
 * FREEBUFF_PRO_ONLY_EVERY_SURFACE_MODEL_IDS — Gemini 3.8 Flash and GPT-6.1
 * Sol, because they sit in the CLI/Desktop catalogs. Those pickers list it
 * LOCKED to an account without a plan (`freebuffPlanRequired`). MiMo 2.6 Pro
 * and GPT-6 Luna left this set on 2026-09-25, and Muse Spark 1.3 (with 1.2)
 * on 2026-10-09: open to every full-access account, plan-only at limited
 * access (FREEBUFF_LIMITED_TIER_PLAN_ONLY_MODEL_IDS). Gemini was Web-only
 * until then.
 *
 * Withdrawn history: V4 Pro was the one entry for a few hours (#2254) and left
 * on 2026-08-26 with its withdrawal from free mode — a row nothing may admit
 * cannot be sold. Nothing here is reachable without a deploy either way; the
 * `FREEBUFF_PRO_ONLY_MODEL_IDS` env list adds ids without one.
 */
export const FREEBUFF_SUBSCRIPTION_PRO_MODEL_IDS: readonly string[] =
  FREEBUFF_PRO_ONLY_CATALOG_MODEL_IDS

/**
 * Where a Pro row is enforced BY DEFAULT: Freebuff Web.
 *
 * A row in FREEBUFF_PRO_ONLY_EVERY_SURFACE_MODEL_IDS is enforced on the CLI
 * and Desktop too, which is every current row (Gemini 3.8 Flash, GPT-6.1 Sol, Gemini 4
 * Argon). A future Pro row that is Web-only needs nothing
 * more; one added to the shared CLI/Desktop catalog must join that list, or it
 * is served free on those surfaces.
 *
 * Luna is deliberately outside this policy: it is available from the shared
 * premium pool on every full-access surface.
 *
 * Web is identified server-side by the Freebuff Web SERVICE ACCOUNT key, never
 * by a client-supplied header, so a CLI cannot claim to be Web to dodge the
 * paywall — nor claim to be Desktop to reach the paid lane for free.
 */
export const FREEBUFF_PRO_ENFORCED_SURFACES = ['freebuff-web'] as const

/**
 * V4 Pro on Web is served by **DeepSeek direct**, whose card DOUBLES inside the
 * peak windows — which is exactly why the row is closed there rather than sold
 * at twice the cost. Distinct from the plan-level pause: this row is shut
 * outright on Web, for subscribers too.
 *
 * SCOPED TO THE DEEPSEEK ROW BY ID, not to "whatever is Pro-only". It tested
 * the Pro list while that list held exactly one entry and that entry was this
 * model, so the two readings coincided and the narrower one was never written
 * down. They stopped coinciding on 2026-09-04, when Luna and Gemini 3.8 Flash
 * became the Pro rows: both are served by lanes that have no peak window at
 * all, and the old predicate would have shut them for fourteen hours a day
 * with an explanation about DeepSeek's card that is not true of either.
 *
 * The closure belongs to the LANE, so it names the model whose lane it is. A
 * future Pro row on DeepSeek direct joins the list below; one on any other
 * provider must not.
 */
const FREEBUFF_WEB_PEAK_CLOSED_PRO_MODEL_IDS: readonly string[] = Object.freeze(
  [FREEBUFF_DEEPSEEK_V4_PRO_MODEL_ID],
)

export function isFreebuffWebProClosedNow(
  id: string,
  now: Date = new Date(),
): boolean {
  if (!isFreebuffWebPeakClosedProModelId(id)) return false
  return isDeepSeekExpensiveWindow(now)
}

/**
 * Whether the peak closure applies to this row AT ALL, independent of the hour.
 *
 * Separate from `isFreebuffWebProClosedNow` because a PICKER asks a different
 * question than an admission gate does. Admission asks "is it shut right now";
 * the picker has to decide whether to draw an hours badge at every hour,
 * including the hours the row is open — a badge that appeared only once the
 * door was already shut would be useless for planning around.
 *
 * The picker used to derive that badge from `isFreebuffSubscriptionProModelId`,
 * which was indistinguishable from this while V4 Pro was the only Pro row. It
 * stopped being true on 2026-09-04, and the result was Luna and Gemini 3.8
 * Flash both advertising `Open 3:00 AM - 5:00 PM PDT` — hours neither of them
 * has, taken from a third model's provider.
 */
export function isFreebuffWebPeakClosedProModelId(id: string): boolean {
  return FREEBUFF_WEB_PEAK_CLOSED_PRO_MODEL_IDS.includes(id)
}

/** "3:00 AM – 5:00 PM" — when the Web Pro row is open, in the reader's zone. */
export function freebuffWebProOpenWindowLabel(
  now: Date = new Date(),
  timeZone?: string,
): string {
  return formatDeepSeekOffPeakWindowLocal(now, timeZone)
}

/** Whether `model` may only be opened on a paid session. Suffix-tolerant, like
 *  the other model predicates, so a dated provider snapshot cannot dodge it. */
export function isFreebuffSubscriptionProModelId(
  model: string | null | undefined,
  /** Extra ids from the server-side env knob; ignored on the client. */
  extra: readonly string[] = [],
): boolean {
  if (!model) return false
  const ids = [...FREEBUFF_SUBSCRIPTION_PRO_MODEL_IDS, ...extra]
  return ids.some((id) => model === id || model.startsWith(`${id}-`))
}

/**
 * When a PLAN's sessions on this model pause, for a subscriber.
 *
 * Deliberately separate from a model's own availability, because the two
 * differ: DeepSeek V4 Pro is open to everyone at every hour, but PLAN sessions
 * on it pause inside the expensive window — they fall back to the free pools,
 * paused rather than cut off. Only a subscriber sees this, and only on rows
 * where it is true.
 *
 * Lives here rather than beside the availability label because that module is
 * imported by this one; the reverse would be a cycle.
 */
export function getFreebuffPlanPauseWindowLabel(
  id: string,
  now: Date = new Date(),
  timeZone?: string,
): string | undefined {
  if (!FREEBUFF_SUBSCRIPTION_PEAK_PAUSED_MODEL_IDS.includes(id))
    return undefined
  // A model already closed outright at peak needs no second sentence about it —
  // its availability label already names the same window.
  if (getFreebuffWebModel(id)?.availability === 'off_peak_only')
    return undefined
  return `Plan paused ${formatDeepSeekExpensiveWindowLocal(now, timeZone)}`
}

/**
 * The offboarding question, asked once at cancellation.
 *
 * A short fixed list plus `other`, because a free-text-only box produces
 * answers nobody can count. The server validates against these ids, so a
 * client cannot invent a reason that would then have to be cleaned up in
 * reporting.
 */
export const FREEBUFF_CANCELLATION_REASONS = [
  { id: 'too_expensive', label: 'Too expensive' },
  { id: 'not_enough_usage', label: "I didn't use it enough" },
  { id: 'missing_models', label: 'Missing models or features' },
  { id: 'quality', label: 'Quality or reliability' },
  { id: 'other', label: 'Other' },
] as const

export type FreebuffCancellationReasonId =
  (typeof FREEBUFF_CANCELLATION_REASONS)[number]['id']

export function isFreebuffCancellationReason(
  value: unknown,
): value is FreebuffCancellationReasonId {
  return (
    typeof value === 'string' &&
    FREEBUFF_CANCELLATION_REASONS.some((reason) => reason.id === value)
  )
}

/**
 * Whether confirming a cancel ends the plan on the spot, with no refund for
 * the rest of the period. Mirrors the cancel route (web
 * `api/freebuff/subscriptions/cancel/_post.ts`): a grant ends now, a yearly
 * plan in good standing is only set not to renew, and anything else — a
 * monthly plan, or a renewal whose payment failed — ends now. A prepaid year
 * has nothing to cancel and never reaches the confirm step.
 */
export function freebuffCancelEndsImmediately(subscription: {
  source?: string
  billingInterval?: string
  paymentFailedTierId?: string
}): boolean {
  if (subscription.source === 'grant') return true
  return (
    subscription.billingInterval !== 'yearly' ||
    Boolean(subscription.paymentFailedTierId)
  )
}

/**
 * The phrase typed at the final step of a cancel that ends the plan
 * immediately. Users kept cancelling and then asking for the rest of the
 * period back; typing it makes "ends now, no refund" impossible to skim past.
 * Client-side only: the server already requires the typed account email.
 */
export const FREEBUFF_IMMEDIATE_CANCEL_PHRASE =
  'I understand my plan ends immediately'

/**
 * Case-insensitive, ignoring surrounding and repeated whitespace, quotation
 * marks around the sentence, and a trailing `.`, `!` or `…` (phone keyboards
 * add a full stop on a double space). The words must still match in order.
 */
export function freebuffImmediateCancelPhraseMatches(typed: string): boolean {
  const normalize = (value: string) =>
    value
      .replace(/^[\s"'“”‘’«»]+|[\s"'“”‘’«».!…]+$/g, '')
      .replace(/\s+/g, ' ')
      .toLowerCase()
  return normalize(typed) === normalize(FREEBUFF_IMMEDIATE_CANCEL_PHRASE)
}

/**
 * What a subscriber gives up by cancelling, in the one term that matters:
 * today's beta pricing is not the standing price, and it is not held for an
 * account that leaves.
 *
 * Stated as a multiple rather than a future dollar figure because no future
 * price has been set — promising "$24" would be inventing one. Keep this the
 * single source for the wording so the settings page, the cancel dialog and
 * any email cannot drift into three different promises.
 */
export const FREEBUFF_BETA_RATE_LOCK_MULTIPLIER = 3

/**
 * Plan allowances, in HOURS.
 *
 * "3/day" left people guessing at the unit — 3 what? Every allowance here is
 * counted in one-hour sessions, so the copy says hours and the ambiguity goes
 * away. One helper rather than a string per surface, because the settings
 * list, the plans page, the welcome page and the dropdown were each spelling
 * it their own way.
 */
export function freebuffPlanHours(count: number): string {
  return `${count} ${count === 1 ? 'hour' : 'hours'}`
}

/** "24 hrs" — the abbreviated form for secondary lines (bullets, strips),
 *  where the full word crowds a card. Headlines keep `freebuffPlanHours`. */
export function freebuffPlanHrs(count: number): string {
  return `${count} ${count === 1 ? 'hr' : 'hrs'}`
}
