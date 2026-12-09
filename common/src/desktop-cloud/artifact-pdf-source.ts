import { z } from 'zod/v4'

import { ARTIFACT_ASSET_ID_PATTERN, ARTIFACT_PDF_MAX_BYTES, ARTIFACT_PDF_MAX_PAGES } from './artifacts'

export const pdfSourceDimensionsSchema = z.object({
  width: z.number().positive(),
  height: z.number().positive(),
}).strict()

export const pdfSourceMetadataSchema = z.object({
  assetId: z.string().regex(ARTIFACT_ASSET_ID_PATTERN),
  pageCount: z.number().int().min(1).max(ARTIFACT_PDF_MAX_PAGES),
  byteSize: z.number().int().min(1).max(ARTIFACT_PDF_MAX_BYTES),
  pageDimensions: z.array(pdfSourceDimensionsSchema).min(1).max(ARTIFACT_PDF_MAX_PAGES),
}).strict().refine(({ pageCount, pageDimensions }) => pageCount === pageDimensions.length, {
  path: ['pageDimensions'],
  message: 'Each source page must have dimensions.',
})

export type PdfSourceMetadata = z.infer<typeof pdfSourceMetadataSchema>

// The first release opens a validated source. It writes bodies the PDF edit model can open.
export const pdfSourceBodySchema = z.object({
  version: z.literal(1),
  sources: z.array(pdfSourceMetadataSchema).max(4),
  pages: z.array(z.object({
    id: z.string().min(1).max(200),
    sourceAssetId: z.string().regex(ARTIFACT_ASSET_ID_PATTERN),
    sourcePageIndex: z.number().int().min(0).lt(ARTIFACT_PDF_MAX_PAGES),
    rotation: z.union([z.literal(0), z.literal(90), z.literal(180), z.literal(270)]),
  }).strict()).max(ARTIFACT_PDF_MAX_PAGES),
  marks: z.array(z.never()),
  fields: z.record(z.string(), z.never()),
  flatten: z.boolean(),
}).strict().superRefine(({ sources, pages }, ctx) => {
  const sourcePages = new Map(sources.map(({ assetId, pageCount }) => [assetId, pageCount]))
  if (sourcePages.size !== sources.length) {
    ctx.addIssue({ code: 'custom', path: ['sources'], message: 'PDF sources must be unique.' })
  }
  const pageIds = new Set(pages.map(({ id }) => id))
  if (pageIds.size !== pages.length) {
    ctx.addIssue({ code: 'custom', path: ['pages'], message: 'PDF page IDs must be unique.' })
  }
  if (sources.length && !pages.length) {
    ctx.addIssue({ code: 'custom', path: ['pages'], message: 'The PDF needs at least one page.' })
  }
  for (const [index, page] of pages.entries()) {
    const count = sourcePages.get(page.sourceAssetId)
    if (count === undefined || page.sourcePageIndex >= count) {
      ctx.addIssue({ code: 'custom', path: ['pages', index], message: 'The page must belong to a source PDF.' })
    }
  }
})

export type PdfSourceBody = z.infer<typeof pdfSourceBodySchema>

export const EMPTY_PDF_SOURCE_BODY: PdfSourceBody = {
  version: 1,
  sources: [],
  pages: [],
  marks: [],
  fields: {},
  flatten: false,
}

export function bodyFromPdfSource(source: PdfSourceMetadata): PdfSourceBody {
  return {
    ...EMPTY_PDF_SOURCE_BODY,
    sources: [source],
    pages: source.pageDimensions.map((_, sourcePageIndex) => ({
      id: 'page-' + (sourcePageIndex + 1),
      sourceAssetId: source.assetId,
      sourcePageIndex,
      rotation: 0,
    })),
  }
}
