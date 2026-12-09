import { describe, expect, test } from 'bun:test'
import { FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID } from '@codebuff/common/constants/freebuff-models'

import { CLI_HARNESS } from '../utils/constants'
import { getFreebuffCliAgentIdForModel } from '../utils/freebuff-agent-selection'

/**
 * Which harness real CLI turns run.
 *
 * `CLI_HARNESS` routes every Freebuff picker model to base3
 * (docs/freebuff-base3-harness.md).
 *
 * The values below are written out rather than derived from `CLI_HARNESS`, and
 * that is the entire point: an expectation computed from the constant would
 * follow it and pass either way. Switching harness has to fail here and be
 * updated deliberately, with the benchmark that justifies it.
 */
describe('CLI harness routing', () => {
  test('Freebuff turns run base3', () => {
    expect(CLI_HARNESS).toBe('base3')
    expect(
      getFreebuffCliAgentIdForModel(FREEBUFF_DEEPSEEK_V4_FLASH_MODEL_ID),
    ).toBe('base3-free-deepseek-flash')
  })
})
