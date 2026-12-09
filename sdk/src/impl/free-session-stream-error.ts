import { getFreebuffGateCode } from '@codebuff/common/types/freebuff-session'
import { extractApiErrorDetails } from '@codebuff/common/util/error'

/**
 * The chat gate's ordinary end of a free hour, as an AI SDK stream error.
 *
 * `session_expired` (410), `waiting_room_required` (428) and
 * `session_superseded` (409) are the session ending, not a provider failure.
 * The CLI tells the user and stops the turn (`handleFreebuffGateError`).
 * Both halves of the gate contract have to match: 409 and 410 are ordinary
 * provider statuses on their own, and an upstream body can echo a code.
 */
const EXPECTED_FREE_SESSION_GATES = new Set([
  'session_expired',
  'waiting_room_required',
  'session_superseded',
])

export function isExpectedFreeSessionStreamError(error: unknown): boolean {
  const details = extractApiErrorDetails(error)
  const code = getFreebuffGateCode({
    error: details.errorCode,
    statusCode: details.statusCode,
  })
  return code !== null && EXPECTED_FREE_SESSION_GATES.has(code)
}
