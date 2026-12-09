import { ARTIFACT_ASSET_ID_PATTERN } from '../artifacts'
import type { PdfFieldValue } from './pdf'

const UUID_LENGTH = 36

export function pdfQualifiedFieldKey(sourceAssetId: string, name: string): string {
  return sourceAssetId + ':' + name
}

function splitFieldKey(key: string): { assetId: string; name: string } | null {
  const assetId = key.slice(0, UUID_LENGTH)
  const name = key.slice(UUID_LENGTH + 1)
  return key[UUID_LENGTH] === ':' && name && ARTIFACT_ASSET_ID_PATTERN.test(assetId)
    ? { assetId, name } : null
}

/** The original PDF keeps the single-source API. Other PDFs have independent form fields. */
export function pdfFieldKey(
  name: string, sourceAssetId: string, originalSourceAssetId: string | undefined,
  fields?: Readonly<Record<string, PdfFieldValue>>,
): string {
  const qualified = pdfQualifiedFieldKey(sourceAssetId, name)
  return sourceAssetId === originalSourceAssetId && !splitFieldKey(name) &&
    (!fields || !Object.hasOwn(fields, qualified)) ? name : qualified
}

export function pdfFieldValue(
  fields: Readonly<Record<string, PdfFieldValue>>,
  name: string,
  sourceAssetId: string | undefined,
  originalSourceAssetId: string | undefined,
): PdfFieldValue | undefined {
  if (sourceAssetId) {
    const qualified = pdfQualifiedFieldKey(sourceAssetId, name)
    if (Object.hasOwn(fields, qualified)) return fields[qualified]
  }
  return sourceAssetId === originalSourceAssetId && Object.hasOwn(fields, name)
    ? fields[name] : undefined
}

/** Each source sees only its own edits. An explicit qualified value overrides a legacy value. */
export function pdfFieldsForSource(
  fields: Readonly<Record<string, PdfFieldValue>>,
  sourceAssetId: string,
  sourceAssetIds: readonly string[],
): Record<string, PdfFieldValue> {
  const keys = new Set(sourceAssetIds)
  const legacy: Array<[string, PdfFieldValue]> = []
  const scoped: Array<[string, PdfFieldValue]> = []
  for (const [key, value] of Object.entries(fields)) {
    const split = splitFieldKey(key)
    if (split && keys.has(split.assetId)) {
      if (split.assetId === sourceAssetId) scoped.push([split.name, value])
    } else if (sourceAssetId === sourceAssetIds[0]) legacy.push([key, value])
  }
  return Object.fromEntries([...legacy, ...scoped])
}

export function remapPdfFieldKeys(
  fields: Readonly<Record<string, PdfFieldValue>>,
  assetIds: ReadonlyMap<string, string>,
): Record<string, PdfFieldValue> {
  return Object.fromEntries(Object.entries(fields).map(([key, value]) => {
    const old = splitFieldKey(key)
    const mapped = old && assetIds.get(old.assetId)
    return [old && mapped ? pdfQualifiedFieldKey(mapped, old.name) : key, value]
  }))
}
