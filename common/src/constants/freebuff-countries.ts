/**
 * The free-mode country groups.
 *
 * These live in `common` rather than beside the access-tier logic in
 * `@codebuff/internal` because the landing FAQ is a CLIENT component: the
 * server package pulls in geoip and a database client, and nothing in a
 * browser bundle may import it. `packages/internal/src/free-mode-country/
 * allowed-countries.ts` re-exports these, so the meter and the public copy
 * cannot disagree about which countries get what.
 *
 * Groups are ranked by advertiser value per account (see
 * docs/freebuff-freebucks.md "Country tiers"). The union of the three
 * full-access groups is the full-access allowlist; everywhere else, and any
 * VPN, is limited access.
 *
 * PUBLIC: `common` ships in the public export, and the landing FAQ prints
 * these codes and their allowances anyway.
 */
export const FREE_MODE_TIER_ONE_COUNTRIES = new Set(['US'])

export const FREE_MODE_TIER_TWO_COUNTRIES = new Set([
  'CA',
  'GB',
  'AU',
  'NZ',
  'IE',
  'NO',
  'SE',
  'DK',
  'FI',
  'NL',
  'AT',
  'LU',
  'IS',
  // From tier 3 on 2026-10-16: 14 days of ad revenue per ad-shown account put
  // DE at 0.35x and CH at 0.33x the US, above tier 2's middle (NL 0.31x).
  'DE',
  'CH',
  // From tier 3 on 2026-12-03: over 11-18..12-01 its Gravity revenue per
  // active user-day was $0.36 against $0.17 inference cost (2.1x), level with
  // DE and above NL ($0.35) and CH, and the only tier 3 country above cost.
  'FR',
])

// SG and IL left full access on 2026-09-15 on advertiser value per account.
// KR stays here by decision. SG and IL
// subscribers briefly kept the full-access PAID pools; that carve-out was
// retired on 2026-09-18 and they are now limited access uniformly, plan or no
// plan — see `freebucksPlan`.
export const FREE_MODE_TIER_THREE_COUNTRIES = new Set([
  'ES',
  'IT',
  'PT',
  'BE',
  'LI',
  'MT',
  'KR',
])

/** Countries whose users get the full Freebuff tier: the union of the three
 *  groups above. Everyone else gets the limited tier. */
export const FREE_MODE_ALLOWED_COUNTRIES = new Set([
  ...FREE_MODE_TIER_ONE_COUNTRIES,
  ...FREE_MODE_TIER_TWO_COUNTRIES,
  ...FREE_MODE_TIER_THREE_COUNTRIES,
])

/** ISO codes as public copy lists them: "US, CA and GB". */
export function formatCountryCodes(codes: Iterable<string>): string {
  const list = [...codes]
  if (list.length <= 1) return list[0] ?? ''
  return `${list.slice(0, -1).join(', ')} and ${list[list.length - 1]}`
}
