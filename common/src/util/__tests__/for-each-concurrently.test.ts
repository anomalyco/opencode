import { describe, expect, it } from 'bun:test'

import { forEachConcurrently } from '../promise'

describe('forEachConcurrently', () => {
  it('starts no further item after one rejects, and lets running ones finish first', async () => {
    const started: number[] = []
    const finished: number[] = []
    let releaseSecond!: () => void
    const second = new Promise<void>((r) => (releaseSecond = r))
    let settled = false
    const run = forEachConcurrently([1, 2, 3, 4, 5], 2, async (item) => {
      started.push(item)
      if (item === 1) throw new Error('boom')
      await second
      finished.push(item)
    }).finally(() => (settled = true))
    await new Promise((r) => setTimeout(r, 0))
    expect(settled).toBe(false)
    releaseSecond()
    await expect(run).rejects.toThrow('boom')
    expect(started).toEqual([1, 2])
    expect(finished).toEqual([2])
  })

  it("throws the rejection that happened first, not the first worker's", async () => {
    const run = forEachConcurrently([1, 2], 2, async (item) => {
      await new Promise((r) => setTimeout(r, item === 1 ? 20 : 1))
      throw new Error(`err-${item}`)
    })
    await expect(run).rejects.toThrow('err-2')
  })

  it('refuses a concurrency that would run nothing, and rounds a fraction up to one', async () => {
    for (const concurrency of [0, -1, Number.NaN])
      await expect(
        forEachConcurrently([1], concurrency, async () => {}),
      ).rejects.toThrow(RangeError)
    const ran: number[] = []
    await forEachConcurrently([1, 2], 0.5, async (item) => void ran.push(item))
    expect(ran).toEqual([1, 2])
  })
})
