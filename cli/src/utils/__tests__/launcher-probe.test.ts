import { expect, test } from 'bun:test'

import { isProcessAlive } from '../freebuff-session-relaunch'

// 0.2.38 on Windows: 87% of fatal crashes were the 500 ms launcher poll. Its
// tasklist spawn threw EUNKNOWN/ENOMEM/EPERM synchronously out of the interval.
// The poll now probes with signal 0, and a probe that fails must keep a
// healthy CLI running: only a gone launcher may end it.
test('a failed launcher probe reads as alive; only a gone process reads as dead', () => {
  const killFailingWith = (code: string) => () => {
    throw Object.assign(new Error(`${code}: kill`), { code })
  }

  for (const code of ['EUNKNOWN', 'ENOMEM', 'EPERM']) {
    expect(isProcessAlive(4242, killFailingWith(code))).toBe(true)
  }
  expect(isProcessAlive(4242, killFailingWith('ESRCH'))).toBe(false)
  expect(isProcessAlive(4242, () => true)).toBe(true)
})
