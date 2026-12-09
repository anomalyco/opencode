import { describe, expect, test } from 'bun:test'

import { sharedQueueSchema } from './chat-queue'
import fixture from './fixtures/shared-queue.json'

// One document every client's tests read and write (web shared-queue.test.ts, iOS
// CloudWorkspaceTests.swift, Android WorkspaceSharedQueueTest.kt): a row one platform queues
// must be one another can send.
describe('the shared queue fixture', () => {
  test('is a document the server accepts, unchanged', () => {
    expect(sharedQueueSchema.parse(fixture)).toEqual(fixture)
  })
})
