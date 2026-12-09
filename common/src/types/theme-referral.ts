/** Referred friends it takes to unlock themes, at limited access or when the tier is unknown. */
export const THEME_REFERRAL_REQUIREMENT = 3 as const
/**
 * The same at full access: one friend. Full-access accounts get a lower bar
 * on every referral reward (docs/freebuff-referral-rewards.md).
 */
export const THEME_REFERRAL_REQUIREMENT_FULL_ACCESS = 1 as const

/** The unlock threshold for an account's access tier; unknown reads as limited. */
export function themeReferralRequirement(
  accessTier: 'full' | 'limited' | null | undefined,
): number {
  return accessTier === 'full'
    ? THEME_REFERRAL_REQUIREMENT_FULL_ACCESS
    : THEME_REFERRAL_REQUIREMENT
}

/** Account entitlement, calculated by the server from a subscription or referred signups. */
export interface ThemeReferralAccess {
  /** 1 at full access, 3 otherwise (`themeReferralRequirement`). */
  requiredReferrals: number
  /** Progress is capped at the unlock threshold; no referred identities leave the server. */
  qualifyingReferrals: number
  unlocked: boolean
  /** A current subscription unlocks themes, which no invite ask is for.
   *  Absent from servers before XP shipped (2026-11-24): there, an unlock
   *  short of the referrals was a subscription. */
  subscribed?: boolean
  /** The account's XP, read only while nothing else unlocks themes (they
   *  also unlock at `XP_THEMES_UNLOCK` XP); absent otherwise. */
  xp?: number
  /** The account once reached a 7-day streak, which unlocks the Streak Fire
   *  theme (`STREAK_THEME_PRESET_ID`) on its own: `unlocked` does not include
   *  it, and it does not unlock the rest. Absent from servers before
   *  2026-11-11, read as false. */
  streakThemeUnlocked?: boolean
  /** The longest streak, in days, the account has reached since the later
   *  streak themes launched (or its current one), which unlocks them for
   *  good (`STREAK_THEME_TIERS`). 0 for an account
   *  without Streak Fire. Absent from older servers, read as 0. */
  streakThemeDays?: number
  /** The account is shown the streak, so clients show its Streak reward
   *  section: the streak themes earned and the next one to earn. True for
   *  every account since `streak_classic_2026_11` shipped (2026-11-22); kept
   *  for app builds that read it. Absent from older servers, read as false. */
  streakThemeOffered?: boolean
  referralCode: string | null
  /** When the account was created (ISO), for the browser workspace's first-visit
   *  welcome. Absent from servers before 2026-11-07. */
  accountCreatedAt?: string | null
}

/**
 * What the hosted workspace draws, once, when a referred friend activates
 * (`packages/auth/src/referral-friend-activated.ts`).
 */
export type FriendActivatedNotice = {
  /** The newest unseen friend's first name, or "A friend". */
  friendName: string
  /** Further unseen friends folded into this one notice. */
  others: number
  /** "1/3 toward custom themes" or "Themes unlocked". */
  progress: string
  access: ThemeReferralAccess
  /** The newest row's time; `seen` stamps every row up to it. */
  through: string
}

export interface ThemeReferralPromptResponse {
  show: boolean
  access: ThemeReferralAccess
  /**
   * The account's timing-experiment arm, or null when it is not in the
   * experiment (or the server predates it). A deferred arm answers
   * `show: false` at the first send and is claimed later with its stage.
   */
  arm?: string | null
}

/** What the first-prompt invitation reports: `shown` once per mount, then each copy or dismissal. */
export type ThemeReferralPromptAction =
  | 'shown'
  | 'copied'
  | 'copy_failed'
  | 'dismissed'

/**
 * What every invite placement reports on `freebuff.theme_referral_prompt`:
 * the card's actions, plus `opened` for a placement that opens on a click and
 * the email invite's answer.
 */
export type ReferralInviteAction =
  | ThemeReferralPromptAction
  | 'opened'
  | 'invite_sent'
  | 'invite_failed'
  /** The streak milestone dialog's Post on X and Share on LinkedIn. */
  | 'posted_x'
  | 'posted_linkedin'
  /** The year card's other platforms (Settings → Usage → Share). */
  | 'posted_facebook'
  | 'posted_whatsapp'
  /** The year card's image handed to the share sheet (Instagram on a phone). */
  | 'shared_image'
  /** The year card's image saved. */
  | 'downloaded'
