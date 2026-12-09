/**
 * The preview's `tools` field is read by clients that ship apart from the
 * Cloud worker that writes it (COD-1820). A reader that predates the field must
 * still accept the frame, and a malformed one must not cost the text preview.
 */
import { expect, test } from 'bun:test'

import { cloudPreviewToolInputs, validCloudPreview } from './live-preview'

const preview = {
  base: '12',
  attempt: '10',
  parts: [{ kind: 'text' as const, text: 'Writing it.' }],
}

test('a preview carrying calls being written still passes the parts check older readers run', () => {
  const withTools = {
    ...preview,
    tools: [{ id: 'p1', toolName: 'write_file', input: '{"path":"a' }],
  }
  expect(validCloudPreview(withTools)).toBe(true)
  expect(cloudPreviewToolInputs(withTools)).toEqual(withTools.tools)
})

test('malformed calls are dropped without touching the parts', () => {
  for (const tools of [
    'nope',
    [{ id: 'p1', toolName: 'write_file' }],
    [{ id: 'p1', toolName: 'write_file', input: 'x'.repeat(8 * 1024 + 1) }],
  ]) {
    const malformed = { ...preview, tools } as never
    expect(validCloudPreview(malformed)).toBe(true)
    expect(cloudPreviewToolInputs(malformed)).toEqual([])
  }
  expect(cloudPreviewToolInputs(preview)).toEqual([])
})
