import { canonicalPlacementId } from './placement-aliases'

/** Native inventory has its own attribution; never alias it to a web slot. */
export const IOS_AD_SURFACE = 'ios' as const
export const IOS_AD_PLACEMENTS = [
  { id: 'iOS-Chat-After-Assistant-Message', label: 'Chat · after an answer' },
  { id: 'iOS-Coding-After-User-Message', label: 'Coding · after your message' },
  {
    id: 'Inline-After-Agent-iOS',
    label: 'Coding · after an answer',
  },
  // The one-line link at the end of a coding answer; served when the
  // `inlineAdStyle` policy arm is `link`. Operator-run, not self-serve.
  {
    id: 'Inline-Link-After-Agent-iOS',
    label: 'Coding · inline link after an answer',
    available: false,
  },
  // Buffy's bubble after his reply (`buffy-placements.ts`). Gravity and
  // first-party: it inherits the Chat/Code inline slot's campaigns, and is
  // self-serve on its own.
  {
    id: 'Inline-After-Buffy-iOS',
    label: 'Buffy · after a reply',
  },
] as const

export function isIOSAdPlacement(id: string | null | undefined): boolean {
  if (!id) return false
  const canonical = canonicalPlacementId(id)
  return IOS_AD_PLACEMENTS.some((slot) => slot.id === canonical)
}
