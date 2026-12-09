import { jest } from 'bun:test'

/**
 * Runs `work` on a fake clock, firing each pending timer as soon as the work
 * goes idle. The AI SDK's retry backoff (2 s, then 4 s, ...) is a private
 * `setTimeout` that `streamText` does not let a caller shorten, so a test that
 * only counts how many requests a retry made sat out real seconds per retry.
 * The backoff still runs; it just takes no wall time.
 *
 * Callers must `jest.useRealTimers()` in `afterEach` too, so a failed test
 * never leaves the fake clock on for the rest of the process.
 */
export async function onFakeRetryClock<T>(work: () => Promise<T>): Promise<T> {
  jest.useFakeTimers()
  try {
    let settled = false
    const running = work().finally(() => {
      settled = true
    })
    // `setImmediate` is not faked, so each pass lets the mocked fetch and its
    // streams run to idle before the next timer is fired.
    for (let pass = 0; !settled && pass < 10_000; pass++) {
      await new Promise((resolve) => setImmediate(resolve))
      if (!settled && jest.getTimerCount() > 0) jest.advanceTimersToNextTimer()
    }
    return await running
  } finally {
    jest.useRealTimers()
  }
}
