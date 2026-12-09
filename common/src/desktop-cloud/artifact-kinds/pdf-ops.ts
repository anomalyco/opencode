import { z } from 'zod/v4'

import {
  PDF_MAX_INK_POINTS,
  PDF_MAX_MARKS,
  PDF_MAX_PAGES,
  PDF_MAX_TEXT_RECTS,
  pdfBodySchema,
  pdfColorSchema,
  pdfFieldChangesSchema,
  pdfIdSchema,
  pdfLineBoxSchema,
  pdfLineStartSchema,
  pdfMarkDraftSchema,
  pdfMarkSchema,
  pdfMarkTextSchema,
  pdfPageSchema,
  pdfPointSchema,
  pdfRectSchema,
  pdfSignatureSchema,
  pdfSourceSchema,
  type PdfAuthor,
  type PdfBody,
  type PdfMark,
  type PdfPage,
  type PdfRotation,
} from './pdf'

const pageIds = z.array(pdfIdSchema).min(1).max(PDF_MAX_PAGES)
const after = z.union([pdfIdSchema, z.literal('')]).optional()
const markChanges = z
  .strictObject({
    pageId: pdfIdSchema.optional(),
    color: pdfColorSchema.optional(),
    text: pdfMarkTextSchema.nullable().optional(),
    rects: z.array(pdfRectSchema).min(1).max(PDF_MAX_TEXT_RECTS).optional(),
    points: z.array(pdfPointSchema).min(1).max(PDF_MAX_INK_POINTS).optional(),
    box: pdfLineBoxSchema.optional(),
    from: pdfLineStartSchema.nullable().optional(),
    signature: pdfSignatureSchema.optional(),
  })
  .refine(
    (changes) => Object.values(changes).some((value) => value !== undefined),
    'Supply at least one mark change',
  )

export const PDF_OP_NAMES = [
  'addMark',
  'updateMark',
  'removeMark',
  'setFields',
  'movePages',
  'rotatePages',
  'removePages',
  'duplicatePages',
  'insertPages',
  'setFlatten',
] as const

export const pdfOpSchema = z.discriminatedUnion('op', [
  z.strictObject({ op: z.literal('addMark'), mark: pdfMarkDraftSchema }),
  z.strictObject({
    op: z.literal('updateMark'),
    id: pdfIdSchema,
    changes: markChanges,
  }),
  z.strictObject({ op: z.literal('removeMark'), id: pdfIdSchema }),
  z.strictObject({
    op: z.literal('setFields'),
    fields: pdfFieldChangesSchema,
  }),
  z.strictObject({ op: z.literal('movePages'), pageIds, after }),
  z.strictObject({
    op: z.literal('rotatePages'),
    pageIds,
    degrees: z.union([z.literal(90), z.literal(180), z.literal(270)]),
  }),
  z.strictObject({ op: z.literal('removePages'), pageIds }),
  z.strictObject({
    op: z.literal('duplicatePages'),
    copies: z
      .array(z.strictObject({ pageId: pdfIdSchema, id: pdfIdSchema }))
      .min(1)
      .max(PDF_MAX_PAGES),
  }),
  z.strictObject({
    op: z.literal('insertPages'),
    pages: z.array(pdfPageSchema).min(1).max(PDF_MAX_PAGES),
    source: pdfSourceSchema.optional(),
    after,
  }),
  z.strictObject({ op: z.literal('setFlatten'), flatten: z.boolean() }),
])

export type PdfOp = z.infer<typeof pdfOpSchema>
export type PdfOpResult =
  | { ok: true; body: PdfBody }
  | { ok: false; error: string }

const fail = (error: string): PdfOpResult => ({ ok: false, error })

function issueText(
  issues: readonly { path: PropertyKey[]; message: string }[],
): string {
  return issues
    .slice(0, 5)
    .map(({ path, message }) =>
      path.length ? `${path.map(String).join('.')}: ${message}` : message,
    )
    .join('; ')
}

function missingPage(
  pages: readonly PdfPage[],
  ids: readonly string[],
): string | undefined {
  if (new Set(ids).size !== ids.length)
    return 'A page ID was supplied more than once'
  const existing = new Set(pages.map((page) => page.id))
  const missing = ids.find((id) => !existing.has(id))
  return missing === undefined ? undefined : `Unknown page ID ${missing}`
}

/** An omitted anchor appends, '' inserts first, and an ID inserts after that page. */
function insertAfter(
  pages: readonly PdfPage[],
  inserted: readonly PdfPage[],
  anchor: string | undefined,
): PdfPage[] | string {
  if (anchor === undefined) return [...pages, ...inserted]
  if (anchor === '') return [...inserted, ...pages]
  const index = pages.findIndex(({ id }) => id === anchor)
  if (index === -1) return `Unknown destination page ID ${anchor}`
  return [...pages.slice(0, index + 1), ...inserted, ...pages.slice(index + 1)]
}

/** Duplicate marks keep their order, geometry and authors, with stable IDs owned by the copied page. */
function copyPages(
  body: PdfBody,
  copies: Extract<PdfOp, { op: 'duplicatePages' }>['copies'],
): PdfBody | string {
  if (body.pages.length + copies.length > PDF_MAX_PAGES)
    return `At most ${PDF_MAX_PAGES} pages are allowed`
  const pagesById = new Map(body.pages.map((page) => [page.id, page]))
  const pageIds = new Set(pagesById.keys())
  const marksByPage = new Map<string, PdfMark[]>()
  const usedMarkIds = new Set(body.marks.map((mark) => mark.id))
  for (const mark of body.marks) {
    const marks = marksByPage.get(mark.pageId) ?? []
    marks.push(mark)
    marksByPage.set(mark.pageId, marks)
  }
  const copiesByPage = new Map<string, PdfPage[]>()
  const copiedMarks: PdfMark[] = []
  for (const { pageId, id } of copies) {
    const sourcePage = pagesById.get(pageId)
    if (!sourcePage) return `Unknown page ID ${pageId}`
    if (pageIds.has(id)) return `Duplicate page ID ${id}`
    pageIds.add(id)
    const marks = marksByPage.get(pageId) ?? []
    if (body.marks.length + copiedMarks.length + marks.length > PDF_MAX_MARKS)
      return `At most ${PDF_MAX_MARKS} marks are allowed`
    const pageCopies = copiesByPage.get(pageId) ?? []
    pageCopies.push({ ...sourcePage, id })
    copiesByPage.set(pageId, pageCopies)

    let suffix = 1
    for (const mark of marks) {
      let markId: string
      do {
        const ending = `:mark-${suffix++}`
        markId = `${id.slice(0, 128 - ending.length)}${ending}`
      } while (usedMarkIds.has(markId))
      usedMarkIds.add(markId)
      copiedMarks.push({ ...mark, id: markId, pageId: id })
    }
  }
  return {
    ...body,
    pages: body.pages.flatMap((page) => [
      page,
      ...(copiesByPage.get(page.id) ?? []),
    ]),
    marks: [...body.marks, ...copiedMarks],
  }
}

function applyOp(
  body: PdfBody,
  op: PdfOp,
  author: PdfAuthor,
): PdfBody | string {
  switch (op.op) {
    case 'addMark':
      return { ...body, marks: [...body.marks, { ...op.mark, author }] }
    case 'updateMark': {
      const mark = body.marks.find(({ id }) => id === op.id)
      if (!mark) return `Unknown mark ID ${op.id}`
      const changes = Object.fromEntries(
        Object.entries(op.changes).filter(([, value]) => value !== undefined),
      )
      const next = { ...mark, ...changes }
      if (op.changes.text === null) delete next.text
      if (op.changes.from === null && 'from' in next) delete next.from
      const parsed = pdfMarkSchema.safeParse(next)
      if (!parsed.success) return issueText(parsed.error.issues)
      return {
        ...body,
        marks: body.marks.map((item) => (item === mark ? parsed.data : item)),
      }
    }
    case 'removeMark':
      if (!body.marks.some(({ id }) => id === op.id))
        return `Unknown mark ID ${op.id}`
      return { ...body, marks: body.marks.filter(({ id }) => id !== op.id) }
    case 'setFields': {
      const fields = { ...body.fields }
      for (const [name, value] of Object.entries(op.fields)) {
        if (value === null) delete fields[name]
        else fields[name] = value
      }
      return { ...body, fields }
    }
    case 'movePages':
    case 'rotatePages':
    case 'removePages': {
      const missing = missingPage(body.pages, op.pageIds)
      if (missing) return missing
      const selected = new Set(op.pageIds)
      if (op.op === 'rotatePages') {
        return {
          ...body,
          pages: body.pages.map((page) =>
            selected.has(page.id)
              ? {
                  ...page,
                  rotation: ((page.rotation + op.degrees) % 360) as PdfRotation,
                }
              : page,
          ),
        }
      }

      const remaining = body.pages.filter(({ id }) => !selected.has(id))
      if (op.op === 'removePages') {
        if (remaining.length === 0) return 'Cannot remove the last page'
        return {
          ...body,
          pages: remaining,
          marks: body.marks.filter(({ pageId }) => !selected.has(pageId)),
        }
      }

      const pages = insertAfter(
        remaining,
        body.pages.filter(({ id }) => selected.has(id)),
        op.after,
      )
      return typeof pages === 'string' ? pages : { ...body, pages }
    }
    case 'duplicatePages':
      return copyPages(body, op.copies)
    case 'insertPages': {
      if (
        op.source &&
        !op.pages.some(
          ({ sourceAssetId }) => sourceAssetId === op.source?.assetId,
        )
      ) {
        return 'The inserted pages must use the new source PDF'
      }
      const pages = insertAfter(body.pages, op.pages, op.after)
      if (typeof pages === 'string') return pages
      const sources = op.source ? [...body.sources, op.source] : body.sources
      return { ...body, pages, sources }
    }
    case 'setFlatten':
      return { ...body, flatten: op.flatten }
  }
}

/** A patch either returns its entire valid result or a refusal. It never mutates its input. */
export function applyPdfOps(
  body: unknown,
  ops: readonly unknown[],
  { author = 'user' }: { author?: PdfAuthor } = {},
): PdfOpResult {
  const initial = pdfBodySchema.safeParse(body)
  if (!initial.success) return fail(issueText(initial.error.issues))
  let current = initial.data
  for (const [index, input] of ops.entries()) {
    const op = pdfOpSchema.safeParse(input)
    if (!op.success)
      return fail(`Op ${index + 1}: ${issueText(op.error.issues)}`)
    const updated = applyOp(current, op.data, author)
    if (typeof updated === 'string') return fail(`Op ${index + 1}: ${updated}`)
    const result = pdfBodySchema.safeParse(updated)
    if (!result.success)
      return fail(`Op ${index + 1}: ${issueText(result.error.issues)}`)
    current = result.data
  }
  return { ok: true, body: current }
}
