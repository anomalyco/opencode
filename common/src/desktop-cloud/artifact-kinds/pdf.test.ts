import { describe, expect, test } from 'bun:test'

import { diffArtifactBodies, restoreArtifactChange } from '../artifact-diff'
import { mergeArtifactBodies, type ArtifactMergeResolution } from '../artifact-merge'
import { applyPdfOps, type PdfOp } from './pdf-ops'
import {
  EMPTY_PDF_BODY,
  PDF_MAX_INK_POINTS,
  PDF_MAX_MARKS,
  PDF_MAX_PAGES,
  PDF_MAX_SOURCE_BYTES,
  pdfBodySchema,
  pdfColorHex,
  type PdfBody,
  type PdfMark,
  type PdfSource,
} from './pdf'

const assetId = (index: number) =>
  `00000000-0000-0000-0000-${String(index).padStart(12, '0')}`
const source: PdfSource = {
  assetId: assetId(1),
  pageCount: 2,
  byteSize: 1024,
  pageDimensions: [
    { width: 612, height: 792 },
    { width: 300, height: 400 },
  ],
}
const mark: PdfMark = {
  id: 'm1',
  pageId: 'p1',
  author: 'user',
  color: 'yellow',
  kind: 'highlight',
  rects: [{ x: 12, y: 15, width: 20, height: 10 }],
}
const body: PdfBody = {
  version: 1,
  sources: [source],
  pages: [
    {
      id: 'p1',
      sourceAssetId: source.assetId,
      sourcePageIndex: 0,
      rotation: 0,
    },
    {
      id: 'p2',
      sourceAssetId: source.assetId,
      sourcePageIndex: 1,
      rotation: 270,
    },
  ],
  marks: [mark],
  fields: { 'patient.fullName': 'Ada' },
  flatten: false,
}

function edited(input: PdfBody, ops: PdfOp[]): PdfBody {
  const result = applyPdfOps(input, ops)
  if (!result.ok) throw new Error(result.error)
  return result.body
}

describe('PDF concurrent edits and history', () => {
  const json = (value: PdfBody) => JSON.stringify(value)

  test('merges independent marks and names only a conflicting mark', () => {
    const mine = edited(body, [{ op: 'updateMark', id: 'm1', changes: { color: 'green' } }])
    const { author: _author, ...draft } = mark
    const theirs = edited(body, [{ op: 'addMark', mark: { ...draft, id: 'm2', pageId: 'p2' } }])
    const merged = mergeArtifactBodies('pdf', json(body), json(mine), json(theirs))
    expect(merged.ok && JSON.parse(merged.body).marks).toEqual([...mine.marks, ...theirs.marks.slice(1)])

    const conflict = edited(body, [{ op: 'updateMark', id: 'm1', changes: { color: 'pink' } }])
    expect(mergeArtifactBodies('pdf', json(body), json(mine), json(conflict))).toMatchObject({
      ok: false,
      units: [{ key: 'marks/m1' }],
    })
  })

  test('reports delete versus new markup without saving a dangling mark', () => {
    const mine = edited(body, [{ op: 'removePages', pageIds: ['p2'] }])
    const { author: _author, ...draft } = mark
    const theirs = edited(body, [{ op: 'addMark', mark: { ...draft, id: 'm2', pageId: 'p2' } }])
    expect(mergeArtifactBodies('pdf', json(body), json(mine), json(theirs))).toMatchObject({
      ok: false,
      units: [{ key: 'pdf:document' }],
    })
  })

  test('an invalid combination never settles to one side, so neither side loses its other edits', () => {
    const { author: _author, ...draft } = mark
    const mine = edited(body, [
      { op: 'removePages', pageIds: ['p2'] },
      { op: 'updateMark', id: 'm1', changes: { color: 'green' } },
      { op: 'setFields', fields: { mine: 'kept' } },
    ])
    const theirs = edited(body, [
      { op: 'addMark', mark: { ...draft, id: 'm2', pageId: 'p2' } },
      { op: 'updateMark', id: 'm1', changes: { color: 'pink' } },
      { op: 'setFields', fields: { theirs: 'kept' } },
    ])
    const merge = (resolve?: ArtifactMergeResolution) =>
      mergeArtifactBodies('pdf', json(body), json(mine), json(theirs), resolve ? { resolve } : {})
    const document = { key: 'pdf:document', label: 'PDF pages and edits' }

    expect(merge()).toMatchObject({ ok: false, units: [{ key: 'marks/m1' }, document] })
    // Either side, or every unit by key: the mark settles and the document stays the reader's choice.
    for (const resolve of ['mine', 'theirs', { 'marks/m1': 'mine', 'pdf:document': 'mine' }, { 'marks/m1': 'theirs', 'pdf:document': 'theirs' }] as const)
      expect(merge(resolve)).toEqual({ ok: false, conflicts: [document.label], units: [document] })

    // A collision that leaves a valid document still settles, keeping both sides' other edits.
    const samePages = { ...mine, pages: body.pages }
    const settled = mergeArtifactBodies('pdf', json(body), json(samePages), json(theirs), { resolve: 'mine' })
    expect(settled.ok && JSON.parse(settled.body)).toMatchObject({
      pages: body.pages,
      marks: [{ id: 'm1', color: 'green' }, { id: 'm2' }],
      fields: { mine: 'kept', theirs: 'kept' },
    })
  })

  test('a mark can be restored independently of page rotation', () => {
    const current = edited(body, [
      { op: 'updateMark', id: 'm1', changes: { color: 'green' } },
      { op: 'rotatePages', pageIds: ['p1'], degrees: 90 },
    ])
    const before = json(body)
    const after = json(current)
    const diff = diffArtifactBodies('pdf', before, after)
    expect(diff.changes.map(({ unit }) => unit)).toEqual(['page', 'mark'])
    const markChange = diff.changes.find(({ unit }) => unit === 'mark')!
    const restored = restoreArtifactChange('pdf', before, after, after, markChange.id)
    expect(restored.ok && JSON.parse(restored.body)).toEqual({ ...current, marks: body.marks })
  })
})

describe('PDF wire validation', () => {
  test('accepts legacy names and normalizes only six-digit custom colors on reads and edits', () => {
    const parsed = pdfBodySchema.parse({ ...body, marks: [{ ...mark, color: '#aB12cD' }] })
    expect(parsed.marks[0]?.color).toBe('#ab12cd')
    const editedColor = edited(body, [{ op: 'updateMark', id: 'm1', changes: { color: '#FF00FF' } }])
    expect(editedColor.marks[0]?.color).toBe('#ff00ff')
    expect(pdfColorHex('yellow', 'highlight')).toBe('#f2c94c')
    expect(pdfColorHex('yellow', 'text')).toBe('#171717')
    expect(pdfColorHex('#f2c94c', 'text')).toBe('#f2c94c')

    for (const color of ['', 'red', '#abc', '#aB12cD80', '#aB12cD\n', '#zz0000', 'url(https://example.test)']) {
      expect(pdfBodySchema.safeParse({ ...body, marks: [{ ...mark, color }] }).success).toBe(false)
      expect(applyPdfOps(body, [{ op: 'updateMark', id: 'm1', changes: { color } }]).ok).toBe(false)
    }
  })

  test('validates records strictly and binds pages and marks to stable IDs and unrotated source bounds', () => {
    expect(pdfBodySchema.safeParse(body).success).toBe(true)
    expect(pdfBodySchema.safeParse(EMPTY_PDF_BODY).success).toBe(true)
    expect(pdfBodySchema.safeParse({ ...body, version: 2 }).success).toBe(false)
    expect(pdfBodySchema.safeParse({ ...body, extra: true }).success).toBe(
      false,
    )
    expect(
      pdfBodySchema.safeParse({
        ...body,
        sources: [{ ...source, pageDimensions: [] }],
      }).success,
    ).toBe(false)
    expect(
      pdfBodySchema.safeParse({
        ...body,
        pages: [{ ...body.pages[0]!, sourcePageIndex: 2 }],
      }).success,
    ).toBe(false)
    expect(
      pdfBodySchema.safeParse({
        ...body,
        pages: [body.pages[0], body.pages[0]],
      }).success,
    ).toBe(false)
    expect(
      pdfBodySchema.safeParse({ ...body, marks: [mark, mark] }).success,
    ).toBe(false)
    const rectangle = { x: 295, y: 390, width: 5, height: 10 }
    expect(
      pdfBodySchema.safeParse({
        ...body,
        marks: [{ ...mark, pageId: 'p2', rects: [rectangle] }],
      }).success,
    ).toBe(true)
    expect(
      pdfBodySchema.safeParse({
        ...body,
        marks: [{ ...mark, pageId: 'p2', rects: [{ ...rectangle, width: 6 }] }],
      }).success,
    ).toBe(false)
  })

  test('enforces source, page, mark, ink and serialized UTF-8 size caps independently', () => {
    const sources = Array.from({ length: 5 }, (_, index) => ({
      ...source,
      assetId: assetId(index + 1),
    }))
    const pages = Array.from({ length: PDF_MAX_PAGES + 1 }, (_, index) => ({
      ...body.pages[0]!,
      id: `p${index}`,
    }))
    const marks = Array.from({ length: PDF_MAX_MARKS + 1 }, (_, index) => ({
      ...mark,
      id: `m${index}`,
    }))
    const ink = {
      id: 'ink1',
      pageId: 'p1',
      author: 'user',
      color: 'yellow',
      kind: 'ink',
      points: Array(PDF_MAX_INK_POINTS + 1).fill({ x: 20, y: 20 }),
    }
    const fields = Object.fromEntries(
      Array.from({ length: 8 }, (_, index) => [
        `field-${index}`,
        'é'.repeat(70_000),
      ]),
    )
    expect(pdfBodySchema.safeParse({ ...body, sources }).success).toBe(false)
    expect(
      pdfBodySchema.safeParse({
        ...body,
        sources: [{ ...source, byteSize: PDF_MAX_SOURCE_BYTES + 1 }],
      }).success,
    ).toBe(false)
    expect(pdfBodySchema.safeParse({ ...body, pages }).success).toBe(false)
    expect(pdfBodySchema.safeParse({ ...body, marks }).success).toBe(false)
    expect(pdfBodySchema.safeParse({ ...body, marks: [ink] }).success).toBe(
      false,
    )
    expect(pdfBodySchema.safeParse({ ...body, fields }).success).toBe(false)
  })
})

describe('PDF patches', () => {
  test('adds, updates and removes marks without accepting a caller-supplied author', () => {
    const newMark = { ...mark, id: 'm2' }
    const added = applyPdfOps(body, [{ op: 'addMark', mark: newMark }], {
      author: 'agent',
    })
    if (!added.ok) throw new Error(added.error)
    expect(added.body.marks[1]?.author).toBe('agent')

    const changed = edited(added.body, [
      {
        op: 'updateMark',
        id: 'm2',
        changes: { color: 'blue', text: 'Keep this' },
      },
      { op: 'removeMark', id: 'm1' },
    ])
    expect(changed.marks).toEqual([
      { ...newMark, color: 'blue', text: 'Keep this', author: 'agent' },
    ])
    expect(
      edited(changed, [{ op: 'updateMark', id: 'm2', changes: { text: null } }])
        .marks[0]?.text,
    ).toBeUndefined()
    expect(
      applyPdfOps(changed, [
        { op: 'updateMark', id: 'm2', changes: { author: 'user' } },
      ]).ok,
    ).toBe(false)
    expect(applyPdfOps(body, [{ op: 'removeMark', id: 'missing' }]).ok).toBe(
      false,
    )
    expect(
      applyPdfOps(body, [
        {
          op: 'updateMark',
          id: 'm1',
          changes: { box: { x: 1, y: 1, width: 2, height: 2 } },
        },
      ]).ok,
    ).toBe(false)
  })

  test('overwrites and clears form values through setFields and persists the independent flatten flag', () => {
    const filled = edited(body, [
      {
        op: 'setFields',
        fields: { 'patient.fullName': null, optedIn: true, status: 'ready' },
      },
      { op: 'setFlatten', flatten: true },
    ])
    expect(filled.fields).toEqual({ optedIn: true, status: 'ready' })
    expect(filled.flatten).toBe(true)
    expect(body.fields).toEqual({ 'patient.fullName': 'Ada' })
    expect(
      applyPdfOps(body, [
        { op: 'setFields', fields: { ['__proto__']: 'unsafe' } },
      ]).ok,
    ).toBe(false)
  })

  test('moves pages by stable ID and rotates relative to the current rotation without disturbing edits', () => {
    const moved = edited(body, [
      { op: 'movePages', pageIds: ['p2'], after: '' },
      { op: 'rotatePages', pageIds: ['p2'], degrees: 90 },
    ])
    expect(moved.pages.map(({ id, rotation }) => [id, rotation])).toEqual([
      ['p2', 0],
      ['p1', 0],
    ])
    expect(moved.marks).toEqual(body.marks)
    expect(moved.fields).toEqual(body.fields)
    expect(
      applyPdfOps(body, [{ op: 'movePages', pageIds: ['p1'], after: 'p1' }]).ok,
    ).toBe(false)
    expect(
      applyPdfOps(body, [
        { op: 'rotatePages', pageIds: ['p1', 'p1'], degrees: 90 },
      ]).ok,
    ).toBe(false)
  })

  test('duplicates marks with distinct IDs and removes only the marks on deleted pages', () => {
    const copies = edited(body, [
      {
        op: 'duplicatePages',
        copies: [
          { pageId: 'p1', id: 'copy1' },
          { pageId: 'p1', id: 'copy2' },
        ],
      },
    ])
    expect(copies.pages.map(({ id }) => id)).toEqual([
      'p1',
      'copy1',
      'copy2',
      'p2',
    ])
    expect(copies.marks.map(({ pageId }) => pageId)).toEqual([
      'p1',
      'copy1',
      'copy2',
    ])
    expect(new Set(copies.marks.map(({ id }) => id)).size).toBe(3)
    expect(
      applyPdfOps(copies, [
        { op: 'duplicatePages', copies: [{ pageId: 'p1', id: 'p2' }] },
      ]).ok,
    ).toBe(false)

    const removed = edited(copies, [
      { op: 'removePages', pageIds: ['copy1', 'p1'] },
    ])
    expect(removed.pages.map(({ id }) => id)).toEqual(['copy2', 'p2'])
    expect(removed.marks.map(({ pageId }) => pageId)).toEqual(['copy2'])
    expect(removed.sources).toEqual(body.sources)
    expect(copies.marks).toHaveLength(3)
  })

  test('inserts a new PDF source atomically with the pages that use it', () => {
    const addedSource = { ...source, assetId: assetId(2) }
    const addedPage = {
      id: 'foreign-1',
      sourceAssetId: addedSource.assetId,
      sourcePageIndex: 1,
      rotation: 0,
    } as const
    const inserted = edited(body, [
      {
        op: 'insertPages',
        source: addedSource,
        pages: [addedPage],
        after: 'p1',
      },
    ])
    expect(inserted.sources).toEqual([source, addedSource])
    expect(inserted.pages.map(({ id }) => id)).toEqual([
      'p1',
      'foreign-1',
      'p2',
    ])
    expect(
      applyPdfOps(body, [{ op: 'insertPages', pages: [addedPage] }]).ok,
    ).toBe(false)
  })

  test('refuses a whole batch when any operation would lose or corrupt PDF data', () => {
    const original = JSON.stringify(body)
    const missing = applyPdfOps(body, [
      { op: 'setFlatten', flatten: true },
      { op: 'removePages', pageIds: ['missing'] },
    ])
    expect(missing).toEqual({
      ok: false,
      error: 'Op 2: Unknown page ID missing',
    })
    const outside = applyPdfOps(body, [
      {
        op: 'addMark',
        mark: {
          ...mark,
          id: 'at-edge',
          rects: [{ x: 612, y: 0, width: 1, height: 1 }],
        },
      },
    ])
    expect(!outside.ok && outside.error).toContain('outside its page')
    expect(
      applyPdfOps(body, [{ op: 'removePages', pageIds: ['p1', 'p2'] }]),
    ).toEqual({ ok: false, error: 'Op 1: Cannot remove the last page' })
    expect(JSON.stringify(body)).toBe(original)
  })
})


test('PDF field keys preserve legacy single-source values and remap scoped values on copy', async () => {
  const { pdfFieldKey, pdfFieldValue, pdfFieldsForSource, pdfQualifiedFieldKey, remapPdfFieldKeys } =
    await import('./pdf-form-keys')
  const original = '00000000-0000-0000-0000-000000000001'
  const added = '00000000-0000-0000-0000-000000000002'
  const copied = '00000000-0000-0000-0000-000000000003'
  const scoped = pdfQualifiedFieldKey(added, 'status')
  const fields = { status: 'Ready', [scoped]: false }
  expect(pdfFieldKey('status', original, original)).toBe('status')
  expect(pdfFieldKey('status', added, original)).toBe(scoped)
  expect(pdfFieldValue(fields, 'status', original, original)).toBe('Ready')
  expect(pdfFieldValue(fields, 'status', added, original)).toBe(false)
  expect(pdfFieldsForSource(fields, added, [original, added])).toEqual({ status: false })
  expect(remapPdfFieldKeys(fields, new Map([[added, copied]]))).toEqual({
    status: 'Ready', [pdfQualifiedFieldKey(copied, 'status')]: false,
  })
})
