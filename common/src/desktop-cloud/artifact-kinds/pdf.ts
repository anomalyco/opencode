import { z } from 'zod/v4'

import {
  ARTIFACT_ASSET_ID_PATTERN,
  ARTIFACT_BODY_MAX_BYTES,
  ARTIFACT_PDF_MAX_BYTES,
  ARTIFACT_PDF_MAX_PAGES,
} from '../artifacts'

export const PDF_MAX_SOURCE_BYTES = ARTIFACT_PDF_MAX_BYTES
export const PDF_MAX_SOURCES = 4
export const PDF_MAX_PAGES = ARTIFACT_PDF_MAX_PAGES
export const PDF_MAX_MARKS = 2_000
export const PDF_MAX_INK_POINTS = 2_000
export const PDF_MAX_TEXT_RECTS = 2_000

export const PDF_MARK_COLORS = ['yellow', 'green', 'blue', 'pink'] as const
export const PDF_MARK_KINDS = [
  'highlight',
  'underline',
  'strike',
  'note',
  'text',
  'ink',
  'rect',
  'ellipse',
  'line',
  'arrow',
  'signature',
] as const
const pdfHexColorSchema = z
  .templateLiteral(['#', z.string().regex(/^[0-9a-fA-F]{6}$/)])
  .transform((color): `#${string}` => `#${color.slice(1).toLowerCase()}`)
export const pdfColorSchema = z.union([z.enum(PDF_MARK_COLORS), pdfHexColorSchema])
export const pdfAuthorSchema = z.enum(['user', 'agent'])
export const pdfIdSchema = z
  .string()
  .min(1)
  .max(128)
  .regex(/^[A-Za-z0-9][A-Za-z0-9_.:-]*$/)
export const pdfAssetIdSchema = z.string().regex(ARTIFACT_ASSET_ID_PATTERN)
export const pdfRotationSchema = z.union([
  z.literal(0),
  z.literal(90),
  z.literal(180),
  z.literal(270),
])

const pdfDimension = z.number().positive()
const pdfCoordinate = z.number().nonnegative()
export const pdfPointSchema = z.strictObject({
  x: pdfCoordinate,
  y: pdfCoordinate,
})
export const pdfRectSchema = pdfPointSchema.extend({
  width: pdfDimension,
  height: pdfDimension,
})
export const pdfLineBoxSchema = pdfPointSchema
  .extend({ width: pdfCoordinate, height: pdfCoordinate })
  .refine(
    ({ width, height }) => width > 0 || height > 0,
    'A line needs distinct endpoints',
  )
export const pdfLineStartSchema = z.enum([
  'top-left',
  'top-right',
  'bottom-left',
  'bottom-right',
])
export const pdfMarkTextSchema = z.string().max(20_000)

export const pdfSourceSchema = z
  .strictObject({
    assetId: pdfAssetIdSchema,
    pageCount: z.number().int().positive().max(PDF_MAX_PAGES),
    byteSize: z.number().int().positive().max(PDF_MAX_SOURCE_BYTES),
    pageDimensions: z
      .array(z.strictObject({ width: pdfDimension, height: pdfDimension }))
      .min(1)
      .max(PDF_MAX_PAGES),
  })
  .refine((source) => source.pageDimensions.length === source.pageCount, {
    path: ['pageDimensions'],
    message: 'Each source page needs its unrotated dimensions',
  })

export const pdfPageSchema = z.strictObject({
  id: pdfIdSchema,
  sourceAssetId: pdfAssetIdSchema,
  sourcePageIndex: z
    .number()
    .int()
    .nonnegative()
    .max(PDF_MAX_PAGES - 1),
  rotation: pdfRotationSchema,
})

const unitPointSchema = z.strictObject({
  x: z.number().min(0).max(1),
  y: z.number().min(0).max(1),
})
const signatureStrokes = z
  .array(z.array(unitPointSchema).min(1).max(PDF_MAX_INK_POINTS))
  .min(1)
  .max(PDF_MAX_INK_POINTS)

/** Drawn signature content is normalized inside its box so moving and resizing preserves the strokes. */
export const pdfSignatureSchema = z.discriminatedUnion('mode', [
  z.strictObject({
    mode: z.literal('draw'),
    strokes: signatureStrokes.refine(
      (strokes) =>
        strokes.reduce((count, points) => count + points.length, 0) <=
        PDF_MAX_INK_POINTS,
      'Too many signature points',
    ),
  }),
  z.strictObject({ mode: z.literal('type'), text: z.string().min(1).max(200) }),
  z.strictObject({ mode: z.literal('image'), assetId: pdfAssetIdSchema }),
])

const markBase = z.strictObject({
  id: pdfIdSchema,
  pageId: pdfIdSchema,
  color: pdfColorSchema,
  text: pdfMarkTextSchema.optional(),
})

const textMark = markBase.extend({
  kind: z.enum(['highlight', 'underline', 'strike']),
  rects: z.array(pdfRectSchema).min(1).max(PDF_MAX_TEXT_RECTS),
})
const inkMark = markBase.extend({
  kind: z.literal('ink'),
  points: z.array(pdfPointSchema).min(1).max(PDF_MAX_INK_POINTS),
})
const boxMark = markBase.extend({
  kind: z.enum(['note', 'text', 'rect', 'ellipse']),
  box: pdfRectSchema,
})
const lineMark = markBase.extend({
  kind: z.enum(['line', 'arrow']),
  box: pdfLineBoxSchema,
  from: pdfLineStartSchema.optional(),
})
const signatureMark = markBase.extend({
  kind: z.literal('signature'),
  box: pdfRectSchema,
  signature: pdfSignatureSchema,
})

export const pdfMarkSchema = z.discriminatedUnion('kind', [
  textMark.extend({ author: pdfAuthorSchema }),
  inkMark.extend({ author: pdfAuthorSchema }),
  boxMark.extend({ author: pdfAuthorSchema }),
  lineMark.extend({ author: pdfAuthorSchema }),
  signatureMark.extend({ author: pdfAuthorSchema }),
])

export const pdfMarkDraftSchema = z.discriminatedUnion('kind', [
  textMark.extend({ author: pdfAuthorSchema.optional() }),
  inkMark.extend({ author: pdfAuthorSchema.optional() }),
  boxMark.extend({ author: pdfAuthorSchema.optional() }),
  lineMark.extend({ author: pdfAuthorSchema.optional() }),
  signatureMark.extend({ author: pdfAuthorSchema.optional() }),
])

const FIELD_NAME_MAX = 1_000
const pdfFieldNameSchema = z.string().min(1).max(FIELD_NAME_MAX + 37).refine((key) =>
  key.length <= FIELD_NAME_MAX ||
  (key[36] === ':' && ARTIFACT_ASSET_ID_PATTERN.test(key.slice(0, 36))),
  'PDF field name is too long',
)
export const pdfFieldValueSchema = z.union([
  z.string().max(100_000),
  z.boolean(),
])

/** Check the wire object before Zod's record parser skips the prototype setter key. */
function pdfFieldRecord<T extends z.ZodType>(value: T) {
  return z
    .unknown()
    .superRefine((input, ctx) => {
      if (
        input &&
        typeof input === 'object' &&
        Object.hasOwn(input, '__proto__')
      ) {
        ctx.addIssue({
          code: 'custom',
          path: ['__proto__'],
          message: 'Invalid field name',
        })
      }
    })
    .pipe(z.record(pdfFieldNameSchema, value))
}

const pdfFieldsSchema = pdfFieldRecord(pdfFieldValueSchema)
export const pdfFieldChangesSchema = pdfFieldRecord(
  pdfFieldValueSchema.nullable(),
)

export type PdfPoint = z.infer<typeof pdfPointSchema>
export type PdfRect = z.infer<typeof pdfRectSchema>
export type PdfRotation = z.infer<typeof pdfRotationSchema>
export type PdfColor = z.infer<typeof pdfColorSchema>
export type PdfAuthor = z.infer<typeof pdfAuthorSchema>
export type PdfMark = z.infer<typeof pdfMarkSchema>
export type PdfMarkKind = PdfMark['kind']
export type PdfSignature = z.infer<typeof pdfSignatureSchema>
export type PdfSource = z.infer<typeof pdfSourceSchema>
export type PdfPage = z.infer<typeof pdfPageSchema>
export type PdfFieldValue = z.infer<typeof pdfFieldValueSchema>

/** The same opaque color for on-screen marks and PDF export, including saved legacy marks. */
export function pdfColorHex(color: PdfColor, kind?: PdfMarkKind): `#${string}` {
  switch (color) {
    // The original text editor stored the default as "yellow" but painted the text in dark ink.
    case 'yellow': return kind === 'text' ? '#171717' : '#f2c94c'
    case 'green': return '#6fcf97'
    case 'blue': return '#56a8e8'
    case 'pink': return '#ed85ad'
    default: return color
  }
}

/** Compare geometry against the unrotated source page, independent of the saved display rotation. */
function markFitsPage(
  mark: PdfMark,
  page: { width: number; height: number },
): boolean {
  // Rectangles produced by a text selection can land one floating-point step past a page edge.
  const epsilon = 1e-7
  const inside = ({ x, y }: PdfPoint) =>
    x <= page.width + epsilon && y <= page.height + epsilon
  const rectFits = ({ x, y, width, height }: PdfRect) =>
    inside({ x: x + width, y: y + height })
  if ('rects' in mark) return mark.rects.every(rectFits)
  if ('points' in mark) return mark.points.every(inside)
  return rectFits(mark.box)
}

export const pdfBodySchema = z
  .strictObject({
    version: z.literal(1),
    sources: z.array(pdfSourceSchema).max(PDF_MAX_SOURCES),
    pages: z.array(pdfPageSchema).max(PDF_MAX_PAGES),
    marks: z.array(pdfMarkSchema).max(PDF_MAX_MARKS),
    fields: pdfFieldsSchema,
    flatten: z.boolean(),
  })
  .superRefine((body, ctx) => {
    if (body.sources.length > 0 && body.pages.length === 0) {
      ctx.addIssue({
        code: 'custom',
        path: ['pages'],
        message: 'A PDF must keep at least one page',
      })
    }
    if (body.sources.length === 0 && Object.keys(body.fields).length > 0) {
      ctx.addIssue({
        code: 'custom',
        path: ['fields'],
        message: 'Load a source PDF before setting form fields',
      })
    }

    const sources = new Map<string, PdfSource>()
    for (const [index, source] of body.sources.entries()) {
      if (sources.has(source.assetId)) {
        ctx.addIssue({
          code: 'custom',
          path: ['sources', index, 'assetId'],
          message: 'Duplicate source asset ID',
        })
      }
      sources.set(source.assetId, source)
    }

    const pages = new Map<string, PdfPage>()
    for (const [index, page] of body.pages.entries()) {
      if (pages.has(page.id)) {
        ctx.addIssue({
          code: 'custom',
          path: ['pages', index, 'id'],
          message: 'Duplicate page ID',
        })
      }
      pages.set(page.id, page)
      const source = sources.get(page.sourceAssetId)
      if (!source) {
        ctx.addIssue({
          code: 'custom',
          path: ['pages', index, 'sourceAssetId'],
          message: 'Unknown source PDF',
        })
      } else if (page.sourcePageIndex >= source.pageCount) {
        ctx.addIssue({
          code: 'custom',
          path: ['pages', index, 'sourcePageIndex'],
          message: 'Page index is outside its source PDF',
        })
      }
    }

    const marks = new Set<string>()
    for (const [index, mark] of body.marks.entries()) {
      if (marks.has(mark.id)) {
        ctx.addIssue({
          code: 'custom',
          path: ['marks', index, 'id'],
          message: 'Duplicate mark ID',
        })
      }
      marks.add(mark.id)
      const page = pages.get(mark.pageId)
      const bounds =
        page &&
        sources.get(page.sourceAssetId)?.pageDimensions[page.sourcePageIndex]
      if (!page) {
        ctx.addIssue({
          code: 'custom',
          path: ['marks', index, 'pageId'],
          message: 'Unknown page ID',
        })
      } else if (bounds && !markFitsPage(mark, bounds)) {
        ctx.addIssue({
          code: 'custom',
          path: ['marks', index],
          message: 'Mark is outside its page',
        })
      }
    }

    if (
      new TextEncoder().encode(JSON.stringify(body)).byteLength >
      ARTIFACT_BODY_MAX_BYTES
    ) {
      ctx.addIssue({
        code: 'custom',
        path: [],
        message: 'PDF edits exceed the artifact body size limit',
      })
    }
  })

export type PdfBody = z.infer<typeof pdfBodySchema>

/** An empty internal shell lets the first asset upload be scoped to an artifact. */
export const EMPTY_PDF_BODY: PdfBody = {
  version: 1,
  sources: [],
  pages: [],
  marks: [],
  fields: {},
  flatten: false,
}

export function pdfOutline(body: PdfBody) {
  const marksByPage = new Map<string, number>()
  for (const mark of body.marks)
    marksByPage.set(mark.pageId, (marksByPage.get(mark.pageId) ?? 0) + 1)
  return {
    pages: body.pages.map((page, index) => ({
      page: index + 1,
      id: page.id,
      rotation: page.rotation,
      marks: marksByPage.get(page.id) ?? 0,
    })),
    fields: Object.keys(body.fields).sort(),
  }
}

export const PDF_GUIDE = [
  'A PDF artifact stores an immutable source PDF and a list of edits. An attached source file is required. Open an existing PDF artifact to work on it.',
  'Use read_artifact with pdfPages {start,end?,offset?} for text in the current page order, or pdfFields:true for exact form field names, types, values and choices. A scan without a text layer needs OCR outside this editor.',
  'Use edit_artifact with expectedRevision and typed patch operations. "markText" takes page (a 1-based displayed page number or stable page id), text, kind (highlight, underline, strike), optional colour and optional note. Use an exact, unique excerpt from that page. The server resolves its geometry. If it refuses a repeated excerpt, read the page and supply a longer, unique quote.',
  'Mark colors accept yellow, green, blue, pink, or a six-digit hex color such as #315cc4.',
  'Supported patch ops: "markText", "addMark", "updateMark", "removeMark", "setFields", "movePages", "rotatePages", "removePages", "duplicatePages", "insertPages", and "setFlatten". For page changes, use stable page ids from the outline. Use "setFields" with a fields object; use the exact key from pdfFields, including any source ID prefix. A null value clears a staged edit.',
  'Mark rectangles, ink and shapes use PDF points from the top-left of the unrotated visible page. Use markText for text highlights; never infer coordinates from screen pixels or a text read. A drawn or typed signature is a visual mark only.',
  'Editing existing PDF text, true redaction, and OCR are unavailable. Never claim content was redacted. A mark or shape does not remove underlying text.',
].join('\n')
