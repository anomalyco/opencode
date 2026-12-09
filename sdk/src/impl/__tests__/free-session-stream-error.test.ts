/**
 * These three chat-gate answers are how a free hour ends. Logged at error
 * they were the top CLI/Desktop stream error (8,278 session_expired events
 * on 2026-11-28). A status/code mismatch must stay an error: 409 and 410
 * are also ordinary provider failures.
 */
import { APICallError } from 'ai'
import { describe, expect, test } from 'bun:test'

import { isExpectedFreeSessionStreamError } from '../free-session-stream-error'

function gate(statusCode: number, error: string) {
  return new APICallError({
    message: 'refused',
    url: 'https://www.codebuff.com/api/v1/chat/completions',
    requestBodyValues: {},
    statusCode,
    responseBody: JSON.stringify({ error, message: 'refused' }),
    isRetryable: false,
  })
}

describe('isExpectedFreeSessionStreamError', () => {
  test('the hour ending is expected, and a mismatched or other failure is not', () => {
    expect(isExpectedFreeSessionStreamError(gate(410, 'session_expired'))).toBe(true)
    expect(isExpectedFreeSessionStreamError(gate(428, 'waiting_room_required'))).toBe(true)
    expect(isExpectedFreeSessionStreamError(gate(409, 'session_superseded'))).toBe(true)
    expect(isExpectedFreeSessionStreamError(gate(500, 'session_expired'))).toBe(false)
    expect(isExpectedFreeSessionStreamError(gate(410, 'upstream_error'))).toBe(false)
    expect(isExpectedFreeSessionStreamError(gate(409, 'session_model_mismatch'))).toBe(false)
    expect(isExpectedFreeSessionStreamError(new Error('session_expired'))).toBe(false)
  })
})
