import { describe, expect, test } from 'bun:test'

import { XP_ONE_TIME, XP_PER_FRIEND, xpAtTier } from '../freebuff-xp'

describe('xpAtTier', () => {
  test('full access earns every amount whole', () => {
    expect(xpAtTier(XP_PER_FRIEND, 'full')).toBe(1_000)
    expect(xpAtTier(7, null)).toBe(7)
  })

  test('limited access earns a fortieth, rounded to the nearest 5, never under 1', () => {
    expect(xpAtTier(XP_PER_FRIEND, 'limited')).toBe(25)
    expect(xpAtTier(XP_ONE_TIME.desktop, 'limited')).toBe(25)
    expect(xpAtTier(XP_ONE_TIME.site, 'limited')).toBe(15)
    expect(xpAtTier(XP_ONE_TIME.github, 'limited')).toBe(15)
    expect(xpAtTier(5, 'limited')).toBe(1)
    expect(xpAtTier(0, 'limited')).toBe(0)
  })
})
