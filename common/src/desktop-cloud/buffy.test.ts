import { describe, expect, test } from 'bun:test'

import { readBuffyLimitNotice } from './buffy'

describe('readBuffyLimitNotice', () => {
  test('maps out-of-Freebucks errors for direct turns and wakes', () => {
    const message =
      "You're out of Freebucks for today: Buffy needs 2 and you have 0 left. Your daily Freebucks refill at midnight."
    expect(readBuffyLimitNotice(message)).toEqual({
      kind: 'daily_limit',
      title: 'Daily limit reached',
      detail: 'Resets at midnight',
      retryable: false,
      showPlans: true,
    })
    expect(readBuffyLimitNotice(message, { wake: true })).toEqual({
      kind: 'wake_daily_limit',
      title: 'Buffy couldn’t check in',
      detail: 'Daily limit resets at midnight',
      retryable: false,
      showPlans: true,
    })
  })

  test('maps automatic wake daily cap refusals', () => {
    const message =
      "Buffy has used today's allowance for work it starts on its own (30 Freebucks). It picks up again after midnight, or when you message it."
    expect(readBuffyLimitNotice(message, { wake: true })).toEqual({
      kind: 'wake_limit',
      title: 'Background updates paused',
      detail: 'Resumes at midnight, or message Buffy',
      retryable: false,
      showPlans: true,
    })
  })

  test('maps message/rate limit refusals and preserves concise reset timing', () => {
    const message =
      'Free mode rate limit exceeded (5-hour limit). Freebuff is at high capacity right now. Try again in 12 minutes.'
    expect(readBuffyLimitNotice(message)).toEqual({
      kind: 'message_limit',
      title: 'Message limit reached',
      detail: 'Try again in 12 minutes',
      retryable: true,
      showPlans: true,
    })
  })

  test('ignores non-limit errors', () => {
    expect(
      readBuffyLimitNotice(
        'The cloud agent run failed. Its completed steps have been saved.',
      ),
    ).toBeNull()
    expect(readBuffyLimitNotice(null)).toBeNull()
  })
})
