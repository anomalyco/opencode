import { describe, expect, test } from 'bun:test'

import {
  FREEBUFF_LADDER_PLAN_COPY,
  FREEBUFF_LADDER_PLAN_PERKS,
  FREEBUFF_LADDER_SUBSCRIPTION_TIERS,
  FREEBUFF_SUBSCRIPTION_TIERS,
  freebuffPlanOpensUltra,
  freebuffSameSubscriptionLineup,
  freebuffSubscriptionLineup,
  freebuffSubscriptionMrrUsd,
  freebuffSubscriptionPoolTierId,
  freebuffSubscriptionTier,
  freebuffSubscriptionTierRank,
  isFreebuffLadderSubscriptionTier,
  nextFreebuffSubscriptionTier,
} from '../freebuff-subscriptions'

describe("the cost ladder's plans", () => {
  test('Premium is $15 and Ultra $25, monthly, with no intro price', () => {
    expect(FREEBUFF_LADDER_SUBSCRIPTION_TIERS.map((t) => [t.id, t.priceUsd, t.introPriceUsd])).toEqual([
      ['premium', 15, 15],
      ['ultra', 25, 25],
    ])
  })

  test('they are found by id, but the classic lineup is unchanged', () => {
    expect(freebuffSubscriptionTier('premium')?.displayName).toBe('Premium')
    expect(freebuffSubscriptionTier('ultra')?.displayName).toBe('Ultra')
    expect(FREEBUFF_SUBSCRIPTION_TIERS.map((t) => t.id)).toEqual(['starter', 'plus', 'pro'])
    expect(freebuffSubscriptionLineup(false)).toBe(FREEBUFF_SUBSCRIPTION_TIERS)
    expect(freebuffSubscriptionLineup(true).map((t) => t.id)).toEqual(['premium', 'ultra'])
  })

  test("Premium grants Starter's pools and Ultra Plus's", () => {
    const pools = (id: string) => {
      const t = freebuffSubscriptionTier(id)!
      return [t.dailySessions, t.fiveDaySessions, t.monthlySessions, t.dailyPremiumSessions]
    }
    expect(pools('premium')).toEqual(pools('starter'))
    expect(pools('ultra')).toEqual(pools('plus'))
    expect(freebuffSubscriptionPoolTierId('premium')).toBe('starter')
    expect(freebuffSubscriptionPoolTierId('ultra')).toBe('plus')
    expect(freebuffSubscriptionPoolTierId('pro')).toBe('pro')
    // Freebucks pricing through the pool tier: freebuff-freebucks.test.ts
    // (export-excluded, like the module).
  })

  test('ranks and the next plan stay inside a lineup', () => {
    expect(freebuffSubscriptionTierRank('premium')).toBeLessThan(freebuffSubscriptionTierRank('ultra'))
    expect(nextFreebuffSubscriptionTier('premium')?.id).toBe('ultra')
    expect(nextFreebuffSubscriptionTier('ultra')).toBeUndefined()
    expect(nextFreebuffSubscriptionTier('starter')?.id).toBe('plus')
    expect(freebuffSameSubscriptionLineup('ultra', 'premium')).toBe(true)
    expect(freebuffSameSubscriptionLineup('ultra', 'starter')).toBe(false)
    expect(freebuffSameSubscriptionLineup('pro', 'plus')).toBe(true)
  })

  test('only Ultra opens Ultra reasoning', () => {
    expect(freebuffPlanOpensUltra('ultra')).toBe(true)
    for (const id of ['premium', 'starter', 'plus', 'pro', null]) expect(freebuffPlanOpensUltra(id)).toBe(false)
    expect(isFreebuffLadderSubscriptionTier('premium')).toBe(true)
    expect(isFreebuffLadderSubscriptionTier('starter')).toBe(false)
  })

  test('MRR counts a ladder plan at its own price', () => {
    expect(freebuffSubscriptionMrrUsd({ tier: 'premium', billingInterval: 'monthly', source: 'stripe' })).toBe(15)
    expect(freebuffSubscriptionMrrUsd({ tier: 'ultra', billingInterval: 'monthly', source: 'stripe' })).toBe(25)
  })

  test('each plan has its pitch and three features, with no hours', () => {
    for (const tier of FREEBUFF_LADDER_SUBSCRIPTION_TIERS) {
      const copy = FREEBUFF_LADDER_PLAN_COPY[tier.id as 'premium' | 'ultra']
      expect(copy.features).toHaveLength(3)
      expect(`${copy.pitch} ${copy.features.join(' ')}`).not.toMatch(/hour/i)
    }
    expect(FREEBUFF_LADDER_PLAN_PERKS).toHaveLength(3)
    expect(FREEBUFF_LADDER_PLAN_PERKS.join(' ')).not.toMatch(/hour/i)
    expect(FREEBUFF_LADDER_PLAN_COPY.premium.pitch).toBe('Premium parallel usage all day long')
    expect(FREEBUFF_LADDER_PLAN_COPY.ultra.pitch).toBe('Parallel ultra agents running all day and night')
  })
})
