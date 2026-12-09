import z from 'zod/v4'

import { coerceToArray, jsonToolResultSchema, repairInput } from '../utils'

import type { $ToolParams } from '../../constants'

export const fileContentsSchema = z.union([
  z.object({
    path: z.string(),
    content: z.string(),
    referencedBy: z.record(z.string(), z.string().array()).optional(),
  }),
  z.object({
    path: z.string(),
    contentOmittedForLength: z.literal(true),
  }),
])

const toolName = 'read_files'
const endsAgentStep = true

const pathEntrySchema = z
  .string()
  .min(1, 'Paths cannot be empty')
  .describe('Path from the project root.')

/** Models count lines from 0: an `offset` or `limit` of 0 means "from the start" / "default length". */
function zeroWindowAsUnset(entry: Record<string, unknown>) {
  if (entry.offset === 0) delete entry.offset
  if (entry.limit === 0) delete entry.limit
  return entry
}

const windowSchema = z.object({
  path: z.string().min(1, 'Paths cannot be empty'),
  offset: z.number().int().min(1).optional().describe('First line, from 1.'),
  limit: z
    .number()
    .int()
    .positive()
    .optional()
    .describe('Max lines. Default 2,000.'),
})

const windowedEntrySchema = z.union([
  pathEntrySchema,
  repairInput(zeroWindowAsUnset, windowSchema),
])

const legacyInputSchema = z.object({
  paths: z
    .preprocess(coerceToArray, z.array(pathEntrySchema))
    .describe('Files to read.'),
})

/**
 * A window sent as its own entry after the path it belongs to (`["a.dart", {"offset": 3355,
 * "limit": 50}]`; Flash, Nov 2026, ~170 calls/day) joins that path. A pathless window with no plain
 * path before it is left for the schema to reject.
 */
function attachPathlessWindows(value: unknown): unknown {
  const entries = coerceToArray(value)
  if (!Array.isArray(entries)) return entries
  const out: unknown[] = []
  for (const entry of entries) {
    const previous = out.at(-1)
    if (
      entry &&
      typeof entry === 'object' &&
      !('path' in entry) &&
      typeof previous === 'string'
    ) {
      out[out.length - 1] = { path: previous, ...entry }
    } else {
      out.push(entry)
    }
  }
  return out
}

const windowedInputSchema = z.object({
  paths: z
    .preprocess(attachPathlessWindows, z.array(windowedEntrySchema))
    .describe(
      'Each entry is a path, or {path, offset, limit} for a line range.',
    ),
})

const description = `Read text files and images (PNG, JPEG, GIF, WebP). Read many files in one call. A text file stops after 2,000 lines. For a big file, find the lines with code_search, then read a range of a few hundred lines.`

export const readFilesDisplayVariants = {
  legacy: { description, inputSchema: legacyInputSchema },
  windowed: { description, inputSchema: windowedInputSchema },
}

export function readFilePathsOf(paths: unknown): string[] {
  if (!Array.isArray(paths)) return []
  const result: string[] = []
  for (const entry of paths) {
    const path =
      typeof entry === 'string'
        ? entry
        : entry && typeof entry === 'object' && typeof entry.path === 'string'
          ? entry.path
          : undefined
    const trimmed = path?.trim()
    if (trimmed) result.push(trimmed)
  }
  return result
}

export const readFilesParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema: windowedInputSchema,
  // The file listing, then one media part per image that was read, so the
  // model sees the picture rather than its bytes decoded as text.
  outputSchema: jsonToolResultSchema(fileContentsSchema.array()).rest(
    z.object({
      type: z.literal('media'),
      data: z.string(),
      mediaType: z.string(),
    }),
  ),
} satisfies $ToolParams
