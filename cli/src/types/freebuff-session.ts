export type { FreebuffSessionServerResponse } from '@codebuff/common/types/freebuff-session'

import type { FreebuffSessionServerResponse } from '@codebuff/common/types/freebuff-session'

/**
 * CLI session shape. Most states are wire-level `/api/v1/freebuff/session`
 * responses; `takeover_prompt` asks before displacing a server-named holder
 * at capacity (or taking over the legacy single-session trial).
 */
export type FreebuffSessionResponse =
  | FreebuffSessionServerResponse
  | {
      status: 'takeover_prompt'
      model: string
      /** Only this server-named holder may be displaced on confirmation. */
      currentInstanceId?: string
      message?: string
    }

/** On the wire of an `active` `/api/v1/freebuff/session` answer, every one of them (the compact
 *  heartbeat included): this account's background commands may wake its agent. Absent: never. */
export type FreebuffBackgroundWakes = { backgroundWakes?: boolean }

export type FreebuffSessionStatus = FreebuffSessionResponse['status']
