/**
 * The Desktop companions and the XP each one unlocks at. One definition for
 * the server that keeps unlocks and the Settings picker
 * (docs/freebuff-xp.md, "Companions").
 */
import { xpAtTier } from './freebuff-xp'

export const COMPANION_CHARACTERS = [
  'buffy',
  'doc',
  'chef',
  'old-buff',
  'rocker',
] as const
export type CompanionCharacter = (typeof COMPANION_CHARACTERS)[number]

/** In unlock order. Every account has Buffy. */
export const COMPANION_UNLOCK_XP: Readonly<Record<CompanionCharacter, number>> =
  {
    buffy: 0,
    doc: 250,
    chef: 1_000,
    'old-buff': 5_000,
    rocker: 10_000,
  }

export type CompanionTier = 'full' | 'limited' | null | undefined

/**
 * The XP `character` needs, on the scale XP is counted at `tier`: limited
 * access earns a fortieth (`xpAtTier`), so it needs a fortieth. ALWAYS compare it
 * with XP read at the SAME tier value: a fortieth-size threshold against
 * full-size XP would unlock everything.
 */
export function companionXpNeeded(
  character: CompanionCharacter,
  tier: CompanionTier,
): number {
  return xpAtTier(COMPANION_UNLOCK_XP[character], tier)
}

/** The companions `xp` (counted at `tier`) has reached, in unlock order. */
export function companionsReached(
  xp: number,
  tier: CompanionTier,
): CompanionCharacter[] {
  return COMPANION_CHARACTERS.filter(
    (character) => xp >= companionXpNeeded(character, tier),
  )
}

/** `companions:unlocks` and `companions:keepUnlocks`. */
export type CompanionUnlocks = {
  /** Counted at `accessTier`. */
  xp: number
  accessTier: 'full' | 'limited'
  /** Kept for good or reached now, in unlock order; always has `buffy`. */
  unlocked: CompanionCharacter[]
  /** Reached now but not saved yet: the page calls `companions:keepUnlocks`. */
  unsaved: CompanionCharacter[]
}

/** The page → Desktop: what the account has. Characters are picked in Settings. */
export type CompanionUnlocksForDesktop = {
  /** Whose they are, so one account's list is never used for another's. */
  account: string
  unlocked: CompanionCharacter[]
}
