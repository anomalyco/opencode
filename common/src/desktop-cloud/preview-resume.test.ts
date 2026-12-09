import { expect, test } from 'bun:test'
import {
  isPreviewResumeMessage,
  PREVIEW_RESUME_FRAGMENT,
  PREVIEW_RESUME_MESSAGE,
  previewResumeTab,
} from './preview-resume'

const HOST = 'pv-0123456789ab-agent37-caa31d54-4e39-49fc-9589-0123456789ab.freebuff.site'

test('a resume is asked only by a tab on the chat’s own preview host, and loads without the fragment', () => {
  expect(
    previewResumeTab(
      [
        { id: 'blank', url: 'about:blank' },
        { id: 'elsewhere', url: `https://example.com/#${PREVIEW_RESUME_FRAGMENT}` },
        { id: 'plain', url: `http://${HOST}/#${PREVIEW_RESUME_FRAGMENT}` },
        { id: 'app', url: `https://${HOST}/docs?x=1#${PREVIEW_RESUME_FRAGMENT}` },
      ],
      HOST,
    ),
  ).toEqual({ id: 'app', url: `https://${HOST}/docs?x=1` })
  expect(previewResumeTab([{ id: 'app', url: `https://${HOST}/#section` }], HOST)).toBeNull()
  expect(previewResumeTab([{ id: 'app', url: `https://${HOST}/` }], HOST)).toBeNull()
})

test('only the page’s own message shape is a resume', () => {
  expect(isPreviewResumeMessage({ type: PREVIEW_RESUME_MESSAGE })).toBe(true)
  expect(isPreviewResumeMessage(PREVIEW_RESUME_MESSAGE)).toBe(false)
  expect(isPreviewResumeMessage({ type: 'other' })).toBe(false)
  expect(isPreviewResumeMessage(null)).toBe(false)
})
