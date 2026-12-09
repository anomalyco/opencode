export type SiteDomainState =
  | 'pending_dns'
  | 'verification_required'
  | 'pending_tls'
  | 'ready'
  | 'active'
  | 'removing'
  | 'error'
export interface SiteDomain {
  id: string
  hostname: string
  cnameTarget: string
  verificationName: string
  verificationValue: string
  state: SiteDomainState
  ownershipVerified: boolean
  dnsReady: boolean
  tlsReady: boolean
  message: string | null
  checkedAt: string | null
}
export interface SiteDomains {
  domains: SiteDomain[]
  primaryHostname: string | null
  defaultHostname: string
  /** The permanent address the site was created with; it keeps redirecting after a rename. */
  generatedHostname?: string | null
  /** Present on backends that support editing the Freebuff address. */
  platformDomain?: string
}
export type SiteDomainAction = 'connect' | 'verify' | 'primary' | 'remove'
/**
 * An address in the old Freebuff Web zone. Its DNS is ours, so the owner
 * cannot add the records: the team does, by hand.
 */
export const isFreebuffAppHostname = (hostname: string) =>
  hostname.endsWith('.freebuff.app')
export interface SiteDomainResult {
  operation: {
    id: string
    state: 'running' | 'succeeded' | 'failed' | 'unknown'
    result: Record<string, unknown> | null
  }
}
