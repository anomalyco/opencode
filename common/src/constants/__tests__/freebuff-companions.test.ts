import { describe, expect, test } from 'bun:test'

import {
  COMPANION_CHARACTERS,
  companionXpNeeded,
  companionsReached,
} from '../freebuff-companions'

const needed = (tier: 'full' | 'limited' | null | undefined) =>
  COMPANION_CHARACTERS.map((character) => companionXpNeeded(character, tier))

describe('companion unlocks', () => {
  test('limited access needs a fortieth; an unknown tier needs the full amount', () => {
    expect(needed('full')).toEqual([0, 250, 1_000, 5_000, 10_000])
    expect(needed('limited')).toEqual([0, 5, 25, 125, 250])
    expect(needed(null)).toEqual(needed('full'))
    expect(needed(undefined)).toEqual(needed('full'))
  })

  test('each unlocks at exactly its XP, in order, and Buffy always', () => {
    for (const tier of ['full', 'limited', null] as const)
      COMPANION_CHARACTERS.forEach((character, i) => {
        const at = companionXpNeeded(character, tier)
        expect(companionsReached(at, tier)).toEqual(
          COMPANION_CHARACTERS.slice(0, i + 1),
        )
        if (at > 0)
          expect(companionsReached(at - 1, tier)).not.toContain(character)
      })
    expect(companionsReached(0, 'full')).toEqual(['buffy'])
  })
})
