import { describe, expect, test } from 'bun:test'

import {
  costLadderClamp,
  costLadderNewTabStop,
  costLadderPopoverText,
} from '../freebuff-cost-ladder'

test('a new tab starts on Efficient while it is open', () => {
  expect(costLadderNewTabStop('high')).toBe('efficient')
  expect(costLadderNewTabStop('efficient')).toBe('efficient')
  expect(costLadderNewTabStop('low')).toBe('low')
})

test('a request never runs above the top open stop', () => {
  expect(costLadderClamp('ultra', 'high')).toBe('high')
  expect(costLadderClamp('high', 'efficient')).toBe('efficient')
  expect(costLadderClamp('efficient', 'low')).toBe('low')
  expect(costLadderClamp('low', 'high')).toBe('low')
})

test('the popover names the stop and why', () => {
  expect(costLadderPopoverText('high', 'closed')).toBe(
    'High limit hit for today to prevent excessive spend & model abuse. Upgrade to unlock more reasoning, speed, & more.',
  )
  expect(costLadderPopoverText('efficient', 'closed')).toBe(
    'Efficient limit hit for today to prevent excessive spend & model abuse. Upgrade to unlock more reasoning, speed, & more.',
  )
  expect(costLadderPopoverText('max', 'paid')).toBe('Max needs a paid plan.')
})
