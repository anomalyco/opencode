import { afterEach, expect, test } from 'bun:test'

import { anySignal } from '../abort-signal'

const originalAny = AbortSignal.any

afterEach(() => {
  AbortSignal.any = originalAny
})

/** Chrome 109 (Windows 7/8.1) and iOS 16 to 17.3 WebKit have no `any`. */
function withoutAbortSignalAny() {
  // @ts-expect-error simulating a browser that predates AbortSignal.any
  AbortSignal.any = undefined
}

test('the fallback aborts with the first signal and its reason', () => {
  withoutAbortSignalAny()
  const first = new AbortController()
  const second = new AbortController()
  const merged = anySignal([first.signal, second.signal])
  expect(merged.aborted).toBe(false)

  second.abort('timed out')
  first.abort('cancelled')

  expect(merged.aborted).toBe(true)
  expect(merged.reason).toBe('timed out')
})

test('the fallback is aborted at once when an input already is', () => {
  withoutAbortSignalAny()
  const live = new AbortController()
  const merged = anySignal([live.signal, AbortSignal.abort('gone')])

  expect(merged.aborted).toBe(true)
  expect(merged.reason).toBe('gone')
})

test('the native AbortSignal.any is used where the browser has it', () => {
  const calls: AbortSignal[][] = []
  const native = new AbortController().signal
  AbortSignal.any = (signals) => {
    calls.push([...signals])
    return native
  }
  const input = new AbortController().signal

  expect(anySignal([input])).toBe(native)
  expect(calls).toEqual([[input]])
})
