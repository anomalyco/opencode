import { createTestRenderer } from '@opentui/core/testing'
import { createRoot, flushSync } from '@opentui/react'
import { describe, test, expect, beforeEach, afterEach, jest, mock } from 'bun:test'
import React from 'react'

import {
  reportActivity,
  resetActivityTracker,
} from '../../utils/activity-tracker'
import {
  invalidateActivityQuery,
  removeActivityQuery,
  getActivityQueryData,
  setActivityQueryData,
  resetActivityQueryCache,
  isEntryStale,
  setErrorOnlyCacheEntry,
  useActivityQuery,
} from '../use-activity-query'

import type {
  UseActivityQueryOptions,
  UseActivityQueryResult,
} from '../use-activity-query'

describe('use-activity-query utilities', () => {
  beforeEach(() => {
    // Reset cache between tests
    resetActivityQueryCache()
  })

  describe('setActivityQueryData', () => {
    test('stores data in cache', () => {
      setActivityQueryData(['test'], { value: 'hello' })
      expect(getActivityQueryData<{ value: string }>(['test'])).toEqual({ value: 'hello' })
    })

    test('overwrites existing data', () => {
      setActivityQueryData(['test'], { value: 'first' })
      setActivityQueryData(['test'], { value: 'second' })
      expect(getActivityQueryData<{ value: string }>(['test'])).toEqual({ value: 'second' })
    })

    test('handles complex query keys', () => {
      setActivityQueryData(['users', 1], { name: 'John' })
      expect(getActivityQueryData<{ name: string }>(['users', 1])).toEqual({ name: 'John' })
    })

    test('handles query keys with objects', () => {
      setActivityQueryData(['complex', { id: 1 }], { data: 'test' })
      expect(getActivityQueryData<{ data: string }>(['complex', { id: 1 }])).toEqual({
        data: 'test',
      })
    })

    test('different keys store different data', () => {
      setActivityQueryData(['key1'], 'value1')
      setActivityQueryData(['key2'], 'value2')
      expect(getActivityQueryData<string>(['key1'])).toBe('value1')
      expect(getActivityQueryData<string>(['key2'])).toBe('value2')
    })
  })

  describe('getActivityQueryData', () => {
    test('returns undefined for non-existent key', () => {
      expect(getActivityQueryData(['nonexistent'])).toBeUndefined()
    })

    test('returns stored data for existing key', () => {
      setActivityQueryData(['test'], 42)
      expect(getActivityQueryData<number>(['test'])).toBe(42)
    })

    test('returns correct type', () => {
      setActivityQueryData<string[]>(['test'], ['a', 'b', 'c'])
      const data = getActivityQueryData<string[]>(['test'])
      expect(data).toEqual(['a', 'b', 'c'])
    })
  })

  describe('removeActivityQuery', () => {
    test('removes existing cache entry', () => {
      setActivityQueryData(['test'], 'value')
      expect(getActivityQueryData<string>(['test'])).toBe('value')

      removeActivityQuery(['test'])
      expect(getActivityQueryData(['test'])).toBeUndefined()
    })

    test('does nothing for non-existent key', () => {
      // Should not throw
      removeActivityQuery(['nonexistent'])
      expect(getActivityQueryData(['nonexistent'])).toBeUndefined()
    })

    test('only removes specified key', () => {
      setActivityQueryData(['key1'], 'value1')
      setActivityQueryData(['key2'], 'value2')

      removeActivityQuery(['key1'])

      expect(getActivityQueryData(['key1'])).toBeUndefined()
      expect(getActivityQueryData<string>(['key2'])).toBe('value2')
    })
  })

  describe('invalidateActivityQuery', () => {
    test('marks query as stale by setting dataUpdatedAt to 0', () => {
      setActivityQueryData(['test'], 'value')

      // Before invalidation, data exists
      expect(getActivityQueryData<string>(['test'])).toBe('value')

      invalidateActivityQuery(['test'])

      // Data should still exist after invalidation
      expect(getActivityQueryData<string>(['test'])).toBe('value')
    })

    test('does nothing for non-existent key', () => {
      // Should not throw
      invalidateActivityQuery(['nonexistent'])
    })
  })

  describe('query key serialization', () => {
    test('same array values produce same cache key', () => {
      setActivityQueryData(['test', 'key'], 'value')
      expect(getActivityQueryData<string>(['test', 'key'])).toBe('value')
    })

    test('different array values produce different cache keys', () => {
      setActivityQueryData(['test', 'key1'], 'value1')
      setActivityQueryData(['test', 'key2'], 'value2')
      expect(getActivityQueryData<string>(['test', 'key1'])).toBe('value1')
      expect(getActivityQueryData<string>(['test', 'key2'])).toBe('value2')
    })

    test('object keys are serialized correctly', () => {
      setActivityQueryData(['query', { page: 1, sort: 'asc' }], 'page1')
      expect(getActivityQueryData<string>(['query', { page: 1, sort: 'asc' }])).toBe(
        'page1',
      )
    })

    test('nested objects in keys work correctly', () => {
      setActivityQueryData(
        ['query', { filter: { status: 'active', type: 'user' } }],
        'filtered',
      )
      expect(
        getActivityQueryData<string>([
          'query',
          { filter: { status: 'active', type: 'user' } },
        ]),
      ).toBe('filtered')
    })
  })
})

describe('useActivityQuery hook behavior', () => {
  describe('cache entry structure', () => {
    test('setActivityQueryData creates proper cache entry', () => {
      const testData = { users: [1, 2, 3] }
      setActivityQueryData(['users'], testData)

      const retrieved = getActivityQueryData<typeof testData>(['users'])
      expect(retrieved).toEqual(testData)
    })

    test('cache preserves data types', () => {
      // Numbers
      setActivityQueryData(['number'], 42)
      expect(getActivityQueryData<number>(['number'])).toBe(42)

      // Strings
      setActivityQueryData(['string'], 'hello')
      expect(getActivityQueryData<string>(['string'])).toBe('hello')

      // Booleans
      setActivityQueryData(['boolean'], true)
      expect(getActivityQueryData<boolean>(['boolean'])).toBe(true)

      // Arrays
      setActivityQueryData(['array'], [1, 2, 3])
      expect(getActivityQueryData<number[]>(['array'])).toEqual([1, 2, 3])

      // Objects
      setActivityQueryData(['object'], { a: 1, b: 2 })
      expect(getActivityQueryData<{ a: number; b: number }>(['object'])).toEqual({ a: 1, b: 2 })

      // Null
      setActivityQueryData(['null'], null)
      expect(getActivityQueryData<null>(['null'])).toBeNull()
    })
  })

  describe('invalidation behavior', () => {
    test('invalidation preserves existing data', () => {
      const originalData = { id: 1, name: 'Test' }
      setActivityQueryData(['preserve'], originalData)

      invalidateActivityQuery(['preserve'])

      // Data should still be accessible
      expect(getActivityQueryData<typeof originalData>(['preserve'])).toEqual(originalData)
    })

    test('multiple invalidations do not remove data', () => {
      setActivityQueryData(['multi'], 'persistent')

      invalidateActivityQuery(['multi'])
      invalidateActivityQuery(['multi'])
      invalidateActivityQuery(['multi'])

      expect(getActivityQueryData<string>(['multi'])).toBe('persistent')
    })
  })

  describe('remove behavior', () => {
    test('remove completely clears the cache entry', () => {
      setActivityQueryData(['remove-test'], 'data')
      expect(getActivityQueryData<string>(['remove-test'])).toBe('data')

      removeActivityQuery(['remove-test'])
      expect(getActivityQueryData(['remove-test'])).toBeUndefined()

      // Can set new data after removal
      setActivityQueryData(['remove-test'], 'new-data')
      expect(getActivityQueryData<string>(['remove-test'])).toBe('new-data')
    })
  })

  describe('resetActivityQueryCache', () => {
    test('clears all cache entries', () => {
      setActivityQueryData(['key1'], 'value1')
      setActivityQueryData(['key2'], 'value2')
      setActivityQueryData(['key3'], 'value3')

      expect(getActivityQueryData<string>(['key1'])).toBe('value1')
      expect(getActivityQueryData<string>(['key2'])).toBe('value2')
      expect(getActivityQueryData<string>(['key3'])).toBe('value3')

      resetActivityQueryCache()

      expect(getActivityQueryData(['key1'])).toBeUndefined()
      expect(getActivityQueryData(['key2'])).toBeUndefined()
      expect(getActivityQueryData(['key3'])).toBeUndefined()
    })

    test('allows setting new data after reset', () => {
      setActivityQueryData(['test'], 'old')
      resetActivityQueryCache()
      setActivityQueryData(['test'], 'new')
      expect(getActivityQueryData<string>(['test'])).toBe('new')
    })
  })
})

/**
 * Tests simulating the polling behavior to verify refetch intervals work.
 * These tests mock Date.now() to simulate time passing.
 */
describe('polling and staleness simulation', () => {
  let originalDateNow: typeof Date.now
  let mockNow: number

  beforeEach(() => {
    resetActivityQueryCache()
    originalDateNow = Date.now
    mockNow = 1000000
    Date.now = () => mockNow
  })

  afterEach(() => {
    Date.now = originalDateNow
  })

  test('data becomes stale after staleTime passes', () => {
    const testKey = ['stale-time-test']
    const serializedKey = JSON.stringify(testKey)
    const staleTime = 30000 // 30 seconds
    
    // Set data at t=0
    setActivityQueryData(testKey, 'fresh-data')
    
    // Data was set at mockNow (1000000), so dataUpdatedAt = 1000000
    expect(getActivityQueryData<string>(testKey)).toBe('fresh-data')
    expect(isEntryStale(serializedKey, staleTime)).toBe(false) // Fresh
    
    // Advance time by 25 seconds - still fresh
    mockNow += 25000
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // Advance time past staleTime
    mockNow += 10000 // Now 35 seconds have passed
    // Data should now be considered stale (35s > 30s staleTime)
    expect(isEntryStale(serializedKey, staleTime)).toBe(true)
    
    // The data is still accessible even when stale
    expect(getActivityQueryData<string>(testKey)).toBe('fresh-data')
  })

  test('invalidated data is immediately stale', () => {
    const testKey = ['invalidate-stale-test']
    const serializedKey = JSON.stringify(testKey)
    const staleTime = 30000
    
    // Set fresh data
    setActivityQueryData(testKey, 'data')
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // Invalidate immediately makes it stale (dataUpdatedAt = 0)
    invalidateActivityQuery(testKey)
    expect(isEntryStale(serializedKey, staleTime)).toBe(true)
    
    // Data still exists but would be refetched on next access
    expect(getActivityQueryData<string>(testKey)).toBe('data')
  })

  test('updating data resets the staleness timer', () => {
    const testKey = ['reset-timer-test']
    const serializedKey = JSON.stringify(testKey)
    const staleTime = 30000
    
    // Set initial data
    setActivityQueryData(testKey, 'initial')
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // Advance time past staleTime
    mockNow += 35000
    expect(isEntryStale(serializedKey, staleTime)).toBe(true)
    
    // Update data - should reset the timer
    setActivityQueryData(testKey, 'updated')
    expect(isEntryStale(serializedKey, staleTime)).toBe(false) // Fresh again
    
    // Data is fresh again
    expect(getActivityQueryData<string>(testKey)).toBe('updated')
    
    // Advance a little bit - should still be fresh
    mockNow += 10000
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    expect(getActivityQueryData<string>(testKey)).toBe('updated')
  })

  test('staleTime of 0 means always stale', () => {
    const testKey = ['zero-stale-test']
    const serializedKey = JSON.stringify(testKey)
    
    // Set data
    setActivityQueryData(testKey, 'data')
    
    // With staleTime=0, data is always considered stale
    // (this means refetch should happen on every interval tick)
    expect(isEntryStale(serializedKey, 0)).toBe(true)
    expect(getActivityQueryData<string>(testKey)).toBe('data')
  })

  test('non-existent key is always stale', () => {
    const serializedKey = JSON.stringify(['non-existent'])
    expect(isEntryStale(serializedKey, 30000)).toBe(true)
  })
})

/**
 * Tests for edge cases and error scenarios in the caching system.
 */
describe('cache edge cases and error handling', () => {
  beforeEach(() => {
    resetActivityQueryCache()
  })

  test('setting undefined data should still create cache entry', () => {
    const testKey = ['undefined-test']
    
    setActivityQueryData(testKey, undefined)
    
    // getActivityQueryData returns undefined for both "not in cache" and "data is undefined"
    // This is expected behavior - undefined is a valid cached value
    expect(getActivityQueryData(testKey)).toBeUndefined()
  })

  test('setting null data should store null', () => {
    const testKey = ['null-test']
    
    setActivityQueryData(testKey, null)
    
    expect(getActivityQueryData(testKey)).toBeNull()
  })

  test('complex nested objects should be stored correctly', () => {
    const testKey = ['complex-object-test']
    
    const complexData = {
      user: {
        id: 1,
        profile: {
          name: 'Test',
          settings: {
            theme: 'dark',
            notifications: [1, 2, 3],
          },
        },
      },
      timestamp: new Date('2024-01-01'),
    }
    
    setActivityQueryData(testKey, complexData)
    
    const cached = getActivityQueryData<typeof complexData>(testKey)
    expect(cached?.user.profile.settings.notifications).toEqual([1, 2, 3])
    expect(cached?.timestamp).toEqual(new Date('2024-01-01'))
  })

  test('array data should be stored and retrieved correctly', () => {
    const testKey = ['array-test']
    
    const arrayData = [1, 2, 3, { nested: 'value' }]
    setActivityQueryData(testKey, arrayData)
    
    const cached = getActivityQueryData<typeof arrayData>(testKey)
    expect(cached).toEqual(arrayData)
    expect(cached?.[3]).toEqual({ nested: 'value' })
  })

  test('invalidating non-existent key should not throw', () => {
    expect(() => {
      invalidateActivityQuery(['non-existent-key'])
    }).not.toThrow()
  })

  test('removing non-existent key should not throw', () => {
    expect(() => {
      removeActivityQuery(['non-existent-key'])
    }).not.toThrow()
  })

  test('getting data after remove should return undefined', () => {
    const testKey = ['remove-then-get-test']
    
    setActivityQueryData(testKey, 'data')
    removeActivityQuery(testKey)
    
    expect(getActivityQueryData(testKey)).toBeUndefined()
  })

  test('setting data after remove should work', () => {
    const testKey = ['remove-then-set-test']
    
    setActivityQueryData(testKey, 'first')
    removeActivityQuery(testKey)
    setActivityQueryData(testKey, 'second')
    
    expect(getActivityQueryData<string>(testKey)).toBe('second')
  })
})

/**
 * Tests for error-only cache entries and persistent error scenarios.
 * This test suite was added to debug and fix an issue where fetchSubscriptionData
 * was being called every second when the endpoint returned errors.
 */
describe('error-only entries and persistent error handling', () => {
  let originalDateNow: typeof Date.now
  let mockNow: number

  beforeEach(() => {
    resetActivityQueryCache()
    originalDateNow = Date.now
    mockNow = 1000000
    Date.now = () => mockNow
  })

  afterEach(() => {
    Date.now = originalDateNow
  })

  test('setErrorOnlyCacheEntry creates entry with no data and error', () => {
    const testKey = ['error-entry-test']
    const error = new Error('Network error')
    
    setErrorOnlyCacheEntry(testKey, error)
    
    // Data should be undefined (error-only entry)
    expect(getActivityQueryData(testKey)).toBeUndefined()
  })

  test('error-only entry with recent errorUpdatedAt should NOT be stale', () => {
    // This test verifies the fix for the infinite refetch loop bug.
    // 
    // Scenario:
    // 1. Fetch fails with no prior data
    // 2. Error is stored with errorUpdatedAt = now
    // 3. Polling tick fires
    // 4. isEntryStale should return FALSE if errorUpdatedAt is recent
    // 5. This prevents immediate refetch loop
    
    const testKey = ['error-only-fresh-test']
    const serializedKey = JSON.stringify(testKey)
    const staleTime = 30000 // 30 seconds
    const error = new Error('API error')
    
    // Create error-only entry at current time (mockNow = 1000000)
    setErrorOnlyCacheEntry(testKey, error, mockNow)
    
    // Entry has errorUpdatedAt = 1000000, current time = 1000000
    // Time since error: 0ms, staleTime: 30000ms
    // Should NOT be stale because error is recent
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
  })

  test('error-only entry becomes stale after staleTime passes', () => {
    const testKey = ['error-stale-after-time-test']
    const serializedKey = JSON.stringify(testKey)
    const staleTime = 30000 // 30 seconds
    const error = new Error('API error')
    
    // Create error-only entry at current time
    setErrorOnlyCacheEntry(testKey, error, mockNow)
    
    // Initially not stale
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // Advance time by 25 seconds - still fresh
    mockNow += 25000
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // Advance time past staleTime (now 35 seconds since error)
    mockNow += 10000
    expect(isEntryStale(serializedKey, staleTime)).toBe(true)
  })

  test('simulates subscription query polling with persistent errors', () => {
    // This test simulates the exact bug scenario:
    // - useSubscriptionQuery with staleTime=30s, refetchInterval=60s
    // - Endpoint returns errors
    // - Without fix: isEntryStale returns true immediately, causing rapid refetches
    // - With fix: isEntryStale uses errorUpdatedAt, preventing rapid refetches
    
    const subscriptionKey = ['subscription', 'current']
    const serializedKey = JSON.stringify(subscriptionKey)
    const staleTime = 30000 // 30 seconds (matches useSubscriptionQuery)
    const refetchInterval = 60000 // 60 seconds
    const error = new Error('Failed to fetch subscription: 500')
    
    // Simulate first fetch failure at t=0
    setErrorOnlyCacheEntry(subscriptionKey, error, mockNow)
    
    // Immediately after error, entry should NOT be stale
    // This is the critical fix - prevents immediate refetch loop
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // Simulate polling interval at t=1s (as reported in bug)
    mockNow += 1000
    // Entry should still NOT be stale (only 1s since error, staleTime is 30s)
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // Simulate many 1-second intervals - none should trigger refetch until staleTime
    for (let i = 0; i < 28; i++) {
      mockNow += 1000
      expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    }
    
    // Now at t=29s - should still be fresh (29s is not > 30s)
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // At t=30s - should still be fresh (30s is not > 30s, need strictly greater)
    mockNow += 1000
    expect(isEntryStale(serializedKey, staleTime)).toBe(false)
    
    // At t=31s - now stale, refetch should be allowed (31s > 30s)
    mockNow += 1000
    expect(isEntryStale(serializedKey, staleTime)).toBe(true)
  })

  test('staleTime of 0 means always stale even for error-only entries', () => {
    const testKey = ['zero-stale-error-test']
    const serializedKey = JSON.stringify(testKey)
    const error = new Error('Some error')
    
    setErrorOnlyCacheEntry(testKey, error, mockNow)
    
    // With staleTime=0, entry is always considered stale
    expect(isEntryStale(serializedKey, 0)).toBe(true)
  })

  test('successful data takes precedence over errorUpdatedAt for staleness', () => {
    const testKey = ['data-precedence-test']
    const serializedKey = JSON.stringify(testKey)
    const staleTime = 30000
    
    // First, set an error-only entry
    setErrorOnlyCacheEntry(testKey, new Error('Initial error'), mockNow)
    expect(isEntryStale(serializedKey, staleTime)).toBe(false) // Fresh error
    
    // Now set successful data (this is what happens on successful retry)
    setActivityQueryData(testKey, { subscription: 'active' })
    
    // Staleness should now be based on dataUpdatedAt, not errorUpdatedAt
    expect(isEntryStale(serializedKey, staleTime)).toBe(false) // Fresh data
    
    // Advance time past staleTime
    mockNow += 35000
    expect(isEntryStale(serializedKey, staleTime)).toBe(true) // Stale based on dataUpdatedAt
  })
})

const flushMicrotasks = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve()
}

async function advance(ms: number) {
  for (let elapsed = 0; elapsed < ms; elapsed += 100) {
    jest.advanceTimersByTime(100)
    await flushMicrotasks()
  }
}

describe('useActivityQuery rendered', () => {
  const cleanups: Array<() => void> = []

  async function renderActivityQuery<T>(options: UseActivityQueryOptions<T>) {
    const setup = await createTestRenderer({ width: 20, height: 2 })
    jest.useFakeTimers()
    resetActivityTracker()
    const result: { current?: UseActivityQueryResult<T> } = {}
    const Harness = () => {
      result.current = useActivityQuery(options)
      return React.createElement('text', null, 'q')
    }
    const root = createRoot(setup.renderer)
    flushSync(() => root.render(React.createElement(Harness)))
    let mounted = true
    const unmount = () => {
      if (!mounted) return
      mounted = false
      flushSync(() => root.unmount())
    }
    cleanups.push(() => {
      unmount()
      setup.renderer.destroy()
    })
    return { result, unmount }
  }

  beforeEach(() => {
    resetActivityQueryCache()
  })

  afterEach(() => {
    jest.useRealTimers()
    for (const cleanup of cleanups.splice(0)) cleanup()
    resetActivityQueryCache()
    resetActivityTracker()
  })

  test('mounted query rerenders on setActivityQueryData and removeActivityQuery', async () => {
    const queryKey = ['listener']
    const queryFn = mock(async () => 'fetched')
    const { result } = await renderActivityQuery({ queryKey, queryFn })
    await flushMicrotasks()
    expect(queryFn).toHaveBeenCalledTimes(1)
    expect(result.current?.data).toBe('fetched')
    expect(result.current?.isSuccess).toBe(true)

    setActivityQueryData(queryKey, 'optimistic')
    await flushMicrotasks()
    expect(result.current?.data).toBe('optimistic')

    removeActivityQuery(queryKey)
    await flushMicrotasks()
    expect(result.current?.data).toBeUndefined()
    expect(result.current?.isSuccess).toBe(false)
  })

  test('retry defaults to 0: one call, error surfaced, error-only entry stays fresh', async () => {
    const queryKey = ['no-retry']
    const queryFn = mock(() => Promise.reject(new Error('boom')))
    const { result } = await renderActivityQuery({ queryKey, queryFn })
    await advance(5000)

    expect(queryFn).toHaveBeenCalledTimes(1)
    expect(result.current?.error?.message).toBe('boom')
    expect(result.current?.data).toBeUndefined()
    expect(result.current?.isSuccess).toBe(false)
    expect(isEntryStale(JSON.stringify(queryKey), 30_000)).toBe(false)
  })

  test('retry: 1 retries once after 1s, then stops (subscription 401 regression)', async () => {
    const queryFn = mock(() => Promise.reject(new Error('401 Unauthorized')))
    const { result } = await renderActivityQuery({
      queryKey: ['subscription', 'current'],
      queryFn,
      retry: 1,
    })
    expect(queryFn).toHaveBeenCalledTimes(1)

    await advance(900)
    expect(queryFn).toHaveBeenCalledTimes(1)
    await advance(200)
    expect(queryFn).toHaveBeenCalledTimes(2)

    await advance(10_000)
    expect(queryFn).toHaveBeenCalledTimes(2)
    expect(result.current?.error?.message).toBe('401 Unauthorized')
  })

  test('retry: 2 retries after 1s and then 2s, then stops', async () => {
    const queryFn = mock(() => Promise.reject(new Error('down')))
    await renderActivityQuery({ queryKey: ['retry-2'], queryFn, retry: 2 })

    await advance(1100)
    expect(queryFn).toHaveBeenCalledTimes(2)
    await advance(1000)
    expect(queryFn).toHaveBeenCalledTimes(2)
    await advance(1000)
    expect(queryFn).toHaveBeenCalledTimes(3)
    await advance(10_000)
    expect(queryFn).toHaveBeenCalledTimes(3)
  })

  test('a polling refetch after exhausted retries gets a fresh retry budget', async () => {
    const queryFn = mock(() => Promise.reject(new Error('500')))
    await renderActivityQuery({
      queryKey: ['subscription', 'polling'],
      queryFn,
      retry: 1,
      staleTime: 30_000,
      refetchInterval: 60_000,
    })

    await advance(59_000)
    expect(queryFn).toHaveBeenCalledTimes(2)
    await advance(1100)
    expect(queryFn).toHaveBeenCalledTimes(3)
    await advance(1100)
    expect(queryFn).toHaveBeenCalledTimes(4)
    await advance(5000)
    expect(queryFn).toHaveBeenCalledTimes(4)
  })

  test('no retry is scheduled once the last observer has unmounted', async () => {
    let reject: (error: Error) => void = () => {}
    const queryFn = mock(
      () =>
        new Promise<string>((_, rejectFn) => {
          reject = rejectFn
        }),
    )
    const { unmount } = await renderActivityQuery({
      queryKey: ['unmounted'],
      queryFn,
      retry: 1,
    })
    expect(queryFn).toHaveBeenCalledTimes(1)

    unmount()
    reject(new Error('gone'))
    await advance(5000)
    expect(queryFn).toHaveBeenCalledTimes(1)
  })

  test('polling re-reads staleness each tick: fresh data is skipped, invalidated data refetches', async () => {
    const queryKey = ['poll-invalidate']
    let fetches = 0
    const queryFn = mock(async () => `v${++fetches}`)
    const { result } = await renderActivityQuery({
      queryKey,
      queryFn,
      staleTime: 60_000,
      refetchInterval: 1000,
    })
    await flushMicrotasks()
    expect(result.current?.data).toBe('v1')

    await advance(5000)
    expect(queryFn).toHaveBeenCalledTimes(1)

    invalidateActivityQuery(queryKey)
    await advance(1000)
    expect(queryFn).toHaveBeenCalledTimes(2)
    expect(result.current?.data).toBe('v2')

    await advance(59_000)
    expect(queryFn).toHaveBeenCalledTimes(2)
    await advance(3000)
    expect(queryFn).toHaveBeenCalledTimes(3)
    expect(result.current?.data).toBe('v3')
  })

  test('pauseWhenIdle keeps polling while the user is active', async () => {
    const queryFn = mock(async () => 'x')
    await renderActivityQuery({
      queryKey: ['active-poll'],
      queryFn,
      refetchInterval: 1000,
      pauseWhenIdle: true,
      idleThreshold: 10_000,
    })

    await advance(3000)
    expect(queryFn).toHaveBeenCalledTimes(4)
  })

  test('pauseWhenIdle skips idle ticks and refetchOnActivity refetches on return', async () => {
    const queryFn = mock(async () => 'x')
    await renderActivityQuery({
      queryKey: ['idle-poll'],
      queryFn,
      refetchInterval: 1000,
      pauseWhenIdle: true,
      idleThreshold: 500,
      refetchOnActivity: true,
    })

    await advance(5000)
    expect(queryFn).toHaveBeenCalledTimes(1)

    reportActivity()
    await flushMicrotasks()
    expect(queryFn).toHaveBeenCalledTimes(2)
  })
})
