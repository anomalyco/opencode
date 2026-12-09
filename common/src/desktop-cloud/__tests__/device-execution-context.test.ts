import { describe, expect, test } from 'bun:test'

import {
  deviceExecutionContext,
  storedDeviceExecutionContext,
} from '../device-execution'

const context = { platform: 'darwin', cwd: '/work', rg: 'rg', nativeTools: true }

describe('device execution context', () => {
  test('registration refuses a key this build does not know', () => {
    expect(deviceExecutionContext.safeParse({ ...context, laterCapability: true }).success).toBe(false)
  })

  test('a stored context drops a key a newer build accepted, and keeps the rest', () => {
    const parsed = storedDeviceExecutionContext.parse({ ...context, laterCapability: true })
    expect(parsed).toEqual(context)
  })

  test('a stored context still refuses a known key with a bad value', () => {
    expect(storedDeviceExecutionContext.safeParse({ ...context, platform: 'plan9' }).success).toBe(false)
  })
})
