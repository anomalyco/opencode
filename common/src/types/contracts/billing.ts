import type { Logger } from './logger'

export type GetOrganizationUsageResponseFn = (params: {
  organizationId: string
  userId: string
  logger: Logger
}) => Promise<{
  type: 'usage-response'
  usage: number
  remainingBalance: number
  balanceBreakdown: Record<string, never>
  next_quota_reset: null
}>
