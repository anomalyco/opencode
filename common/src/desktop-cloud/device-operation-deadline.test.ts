import { expect, test } from 'bun:test'

import {
  DEVICE_ELEVATION_MS,
  DEVICE_EXEC_MS,
  DEVICE_LONGEST_OPERATION_MS,
  DEVICE_NEXT_PREPARE_MS,
  deviceOperationMs,
  deviceRequest,
} from './device-execution'
import { NEXT_PREPARE_MS } from '../sites/next-prepare'

const scope = { workspaceId: 'workspace-1', runId: 'run-1', mode: 'build' as const }
const tool = (name: string) => deviceRequest.parse({ method: 'tool', scope, name })

test('a Next.js preparation on the computer gets its own 15 minutes, and a minute to answer', () => {
  expect(deviceOperationMs(tool('sites_prepare_next'))).toBe(DEVICE_NEXT_PREPARE_MS)
  expect(DEVICE_NEXT_PREPARE_MS).toBe(NEXT_PREPARE_MS + 60_000)
})

test('every other operation keeps its deadline', () => {
  for (const name of ['sites_deploy', 'run_terminal_command', 'write_file'])
    expect(deviceOperationMs(tool(name))).toBe(DEVICE_EXEC_MS)
  for (const name of ['request_elevation', 'propose_hook'])
    expect(deviceOperationMs(tool(name))).toBe(DEVICE_ELEVATION_MS)
  expect(deviceOperationMs(deviceRequest.parse({ method: 'manifest', scope }))).toBe(DEVICE_EXEC_MS)
})

test('no operation outlives the longest deadline the lane index and the ledger are kept for', () => {
  for (const name of ['sites_prepare_next', 'request_elevation', 'propose_hook', 'sites_deploy'])
    expect(deviceOperationMs(tool(name))).toBeLessThanOrEqual(DEVICE_LONGEST_OPERATION_MS)
})
