import { describe, expect, test } from 'bun:test'

import { ARTIFACT_ANCHOR_MAX_ELEMENTS, parseArtifactCommentAnchor } from './artifacts'

test('Video accepts older clip and frame anchors as well as new targets', () => {
  for (const anchor of [
    { kind: 'video', frame: 0 },
    { kind: 'video', clipId: 'a' },
    { kind: 'video', clipId: 'a', frame: 18 },
    { kind: 'video', clipId: 'a', frame: 18, clipOffsetFrame: 3 },
    { kind: 'video', clipId: 'a', frame: 18, clipOffsetFrame: 3, clipSourceFrame: 40 },
    { kind: 'video', titleId: 'intro' },
    { kind: 'video', range: { startFrame: 2, endFrame: 3 } },
  ]) expect(parseArtifactCommentAnchor('video', anchor)).toEqual({ ok: true, anchor })
  for (const anchor of [
    { kind: 'video' },
    { kind: 'video', frame: 18, clipOffsetFrame: 3 },
    { kind: 'video', frame: 18, clipSourceFrame: 40 },
    { kind: 'video', frame: -1 },
    { kind: 'video', clipId: 'a', titleId: 'intro' },
    { kind: 'video', clipId: 'a', clipOffsetFrame: 1.5 },
    { kind: 'video', range: { startFrame: 2, endFrame: 2 } },
  ]) expect(parseArtifactCommentAnchor('video', anchor).ok).toBe(false)
})

// A comment anchor is stored with its thread: every shape ever written must keep parsing.
describe('whiteboard comment anchors', () => {
  test('a single element (the shape stored before multi-selection) and a point still parse', () => {
    expect(parseArtifactCommentAnchor('whiteboard', { kind: 'whiteboard', elementId: 'n1' }).ok).toBe(true)
    expect(parseArtifactCommentAnchor('whiteboard', { kind: 'whiteboard', x: -40, y: 1200.5 }).ok).toBe(true)
  })

  test('a multi-selection lists every element, the lead first, within the cap', () => {
    const ids = Array.from({ length: ARTIFACT_ANCHOR_MAX_ELEMENTS }, (_, i) => `e${i}`)
    expect(parseArtifactCommentAnchor('whiteboard', { kind: 'whiteboard', elementId: 'e0', elementIds: ids }).ok).toBe(true)
    expect(parseArtifactCommentAnchor('whiteboard', { kind: 'whiteboard', elementId: 'e0', elementIds: [...ids, 'one-more'] }).ok).toBe(false)
    expect(parseArtifactCommentAnchor('whiteboard', { kind: 'whiteboard', elementId: 'e1', elementIds: ['e0', 'e1'] }).ok).toBe(false)
    expect(parseArtifactCommentAnchor('whiteboard', { kind: 'whiteboard', elementId: 'e0', elementIds: ['e0'] }).ok).toBe(false)
    expect(parseArtifactCommentAnchor('whiteboard', { kind: 'whiteboard', elementId: 'e0', x: 1, y: 2 }).ok).toBe(false)
  })
})
