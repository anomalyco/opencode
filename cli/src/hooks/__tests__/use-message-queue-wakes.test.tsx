import { afterEach, beforeEach, expect, test } from 'bun:test'
import { createTestRenderer } from '@opentui/core/testing'
import { createRoot, flushSync } from '@opentui/react'
import React, { useState } from 'react'

import { useMessageQueue } from '../use-message-queue'
import {
  createWakeTurnLimiter,
  recentKills,
  WAKE_TURNS_PER_HOUR,
} from '../../utils/background-wake'

import type { BackgroundWake } from '../../utils/background-wake'

// Every wake spends one of the user's prompts, so which exits become one is
// the whole feature. No processes here: the lane alone.
let queue: ReturnType<typeof useMessageQueue>
let sent: BackgroundWake[][]
let session: { key: string | null; ready: boolean }
let takeTurn: () => boolean
let sendBlocked: boolean
let render: () => Promise<void>
/** Draw without forcing a re-render of the hook. */
let flush: () => Promise<void>
let close: () => void
const chain = { current: false }

const wake = (
  exitCode: number | null = 0,
  overrides: Partial<BackgroundWake> = {},
): BackgroundWake => ({
  exit: {
    processId: 1,
    command: 'x',
    startedAt: 0,
    exitCode,
    stdoutPath: '/t/codebuff-process-a/stdout.log',
    stderrPath: '/t/codebuff-process-a/stderr.log',
  },
  isCurrent: () => true,
  isSeen: () => false,
  ...overrides,
})

const add = async (...wakes: BackgroundWake[]) => {
  flushSync(() => wakes.forEach((w) => queue.addWake(w)))
  await render()
}

beforeEach(async () => {
  sent = []
  session = { key: 's1', ready: true }
  takeTurn = () => true
  sendBlocked = false
  chain.current = false
  const streams = { current: 0 }
  let rerender: () => void
  const Harness = () => {
    const [, setTick] = useState(0)
    rerender = () => setTick((tick) => tick + 1)
    queue = useMessageQueue(async () => {}, chain, streams, {
      sendBlocked,
      wakes: {
        send: async (wakes) => {
          sent.push(wakes)
        },
        session: () => session,
        takeTurn: () => takeTurn(),
      },
    })
    return <text>wakes</text>
  }
  const setup = await createTestRenderer({ width: 20, height: 2 })
  const root = createRoot(setup.renderer)
  flush = async () => {
    await setup.renderOnce()
    await Bun.sleep(5)
  }
  render = async () => {
    // Twice, with time for passive effects: the first may send, and the second
    // sees the lock that send released.
    for (let i = 0; i < 2; i++) {
      flushSync(() => rerender())
      await setup.renderOnce()
      await Bun.sleep(5)
    }
  }
  flushSync(() => root.render(<Harness />))
  await render()
  close = () => {
    flushSync(() => root.unmount())
    setup.renderer.destroy()
  }
})
afterEach(() => close())

/** A turn ends: the effect reruns on a state change, as it does in the app. */
const endTurn = async () => {
  chain.current = false
  flushSync(() => queue.setCanProcessQueue(true))
  await render()
}
const beginTurn = () => {
  chain.current = true
  flushSync(() => queue.setCanProcessQueue(false))
}

test('an exit a kill command aimed at is dropped; the same code otherwise wakes', async () => {
  // Its own pid: the tracker is the process's, and remembers for seconds.
  const target = { ...wake(143).exit, processId: 77 }
  const ended = recentKills.track('kill 77')
  await add(wake(143, { exit: target }))
  ended()
  await add(wake(0, { exit: { ...target, exitCode: 0 } }))
  expect(sent).toHaveLength(0)
  // An OOM kill, or a lost result, while a turn happens to run.
  beginTurn()
  const other = { ...wake(137).exit, processId: 2 }
  await add(wake(137, { exit: other }), wake(null, { exit: { ...other, exitCode: null } }))
  await endTurn()
  expect(sent).toHaveLength(1)
  expect(sent[0]).toHaveLength(2)
})

test('a pending model pick holds a wake; only a lost or new session drops it', async () => {
  session = { key: 's1', ready: false }
  await add(wake())
  expect(sent).toHaveLength(0)
  session = { key: 's1', ready: true }
  await render()
  expect(sent).toHaveLength(1)

  // The pick is sent instead: admission starts another session.
  session = { key: 's1', ready: false }
  await add(wake())
  session = { key: 's2', ready: true }
  await render()
  expect(sent).toHaveLength(1)

  session = { key: 's2', ready: false }
  await add(wake())
  session = { key: null, ready: false }
  sendBlocked = true
  await render()
  session = { key: 's2', ready: true }
  sendBlocked = false
  await render()
  expect(sent).toHaveLength(1)
})

test('a hold for another reason keeps the wake', async () => {
  sendBlocked = true
  await add(wake())
  expect(sent).toHaveLength(0)
  sendBlocked = false
  await render()
  expect(sent).toHaveLength(1)
})

test('an interrupt holds wakes, old and new, until the user’s own turn settles', async () => {
  beginTurn()
  await add(wake(5))
  flushSync(() => queue.pauseQueueIfPending())
  await endTurn()
  await add(wake(6))
  // Another turn ending, or Ctrl-C clearing the queue, lifts and loses nothing.
  flushSync(() => {
    queue.clearQueue()
    queue.resumeQueue()
  })
  await render()
  expect(sent).toHaveLength(0)
  // The hold lifting is the only change, and must be enough.
  flushSync(() => queue.releaseInterruptHold())
  await flush()
  expect(sent).toHaveLength(1)
  expect(sent[0]!.map((w) => w.exit.exitCode)).toEqual([5, 6])
  await render()
  expect(sent).toHaveLength(1)
})

test('a seen exit spends no turn', async () => {
  let turns = 0
  takeTurn = () => ++turns > 0
  await add(wake(0, { isSeen: () => true }))
  expect(sent).toHaveLength(0)
  expect(turns).toBe(0)
})

test('exactly 30 wake turns an hour, and the 31st is dropped, not kept', async () => {
  let now = 0
  takeTurn = createWakeTurnLimiter(() => now)
  for (let i = 0; i < WAKE_TURNS_PER_HOUR + 1; i++) await add(wake())
  expect(WAKE_TURNS_PER_HOUR).toBe(30)
  expect(sent).toHaveLength(30)
  now = 60 * 60 * 1000
  await render()
  expect(sent).toHaveLength(30)
  await add(wake())
  expect(sent).toHaveLength(31)
})
