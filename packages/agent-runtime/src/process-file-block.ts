import {
  promptSuccess,
  type PromptResult,
} from '@codebuff/common/util/error'
import { cleanMarkdownCodeBlock } from '@codebuff/common/util/file'
import { FILE_WRITE_GUARD_EVENT } from '@codebuff/common/util/axiom-only-log'
import { applyPatch } from 'diff'

import { createBoundedPatch } from './util/bounded-patch'
import {
  detectTruncatedRewrite,
  truncatedRewriteMessage,
} from './util/truncated-write-guard'

import type { Logger } from '@codebuff/common/types/contracts/logger'

type WriteFileSuccess = {
  tool: 'write_file'
  path: string
  content: string
  patch: string | undefined
  messages: string[]
}

type WriteFileError = {
  tool: 'write_file'
  path: string
  error: string
}

export type WriteFileResult = WriteFileSuccess | WriteFileError

/** Answering a no-op write plainly matters: a model re-sending the file's
 * current content read the bare "skipping" as an invitation to retry. */
export const FILE_CONTENT_UNCHANGED_MESSAGE =
  'The new content was the same as the old content, skipping. The file already has exactly this content, so do not send this write again: continue with the next task, or end your turn.'

/**
 * Processes a file block, replacing the file content entirely or creating a new file.
 * This is fully deterministic — the content parameter is always written as-is.
 *
 * Returns a PromptResult wrapping the result:
 * - `{ aborted: false, value: WriteFileResult }` on success or recoverable error
 */
export async function processFileBlock(
  params: {
    path: string
    initialContentPromise: Promise<string | null>
    newContent: string
    logger: Logger
  },
): Promise<PromptResult<WriteFileResult>> {
  const {
    path,
    initialContentPromise,
    newContent,
    logger,
  } = params
  const initialContent = await initialContentPromise

  if (initialContent === null) {
    const cleanContent = cleanMarkdownCodeBlock(newContent)

    logger.debug(
      { path, cleanContent },
      `processFileBlock: Created new file ${path}`,
    )
    return promptSuccess({
      tool: 'write_file' as const,
      path,
      content: cleanContent,
      patch: undefined,
      messages: [`Created new file ${path}`],
    })
  }

  if (newContent === initialContent) {
    logger.info(
      { newContent },
      `processFileBlock: New was same as old, skipping ${path}`,
    )
    return promptSuccess({
      tool: 'write_file' as const,
      path,
      error: FILE_CONTENT_UNCHANGED_MESSAGE,
    })
  }

  const lineEnding = initialContent.includes('\r\n') ? '\r\n' : '\n'
  const normalizeLineEndings = (str: string) => str.replace(/\r\n/g, '\n')
  const normalizedInitialContent = normalizeLineEndings(initialContent)
  const normalizedNewContent = normalizeLineEndings(newContent)

  // A much shorter copy of the file that stops mid-expression is a cut-off
  // write, not a rewrite: refuse it rather than replace the file with it.
  const truncatedRewrite = detectTruncatedRewrite(
    normalizedInitialContent,
    normalizedNewContent,
  )
  if (truncatedRewrite) {
    logger.warn(
      {
        axiomEvent: FILE_WRITE_GUARD_EVENT,
        metric: 'truncated_rewrite_refused',
        toolName: 'write_file',
        oldLines: truncatedRewrite.oldLines,
        newLines: truncatedRewrite.newLines,
        openBrackets: truncatedRewrite.openBrackets,
      },
      'Refused a write_file that would replace a file with a cut-off copy',
    )
    return promptSuccess({
      tool: 'write_file' as const,
      path,
      error: truncatedRewriteMessage(path, truncatedRewrite),
    })
  }

  let patch = createBoundedPatch(
    path,
    normalizedInitialContent,
    normalizedNewContent,
  )
  const lines = patch.split('\n')
  const hunkStartIndex = lines.findIndex((line) => line.startsWith('@@'))
  if (hunkStartIndex !== -1) {
    patch = lines.slice(hunkStartIndex).join('\n')
  } else {
    logger.debug(
      {
        path,
        initialContent,
        changes: newContent,
        patch,
      },
      `processFileBlock: No change to ${path}`,
    )
    return promptSuccess({
      tool: 'write_file' as const,
      path,
      error: FILE_CONTENT_UNCHANGED_MESSAGE,
    })
  }
  logger.debug(
    {
      path,
      newContent,
      patch,
    },
    `processFileBlock: Updated file ${path}`,
  )

  const patchOriginalLineEndings = withPatchLineEndings(patch, lineEnding)
  const updatedContentOriginalLineEndings = normalizedNewContent.replaceAll(
    '\n',
    lineEnding,
  )

  // The client applies this patch to the file it just sent us. A file that
  // mixes CRLF and LF lines gets CRLF context lines its LF lines never match,
  // and the client answered a bare "Failed to apply patch." to a write that
  // replaces the whole file anyway: send the whole file instead.
  if (applyPatch(initialContent, patchOriginalLineEndings) === false) {
    logger.warn(
      {
        axiomEvent: FILE_WRITE_GUARD_EVENT,
        metric: 'patch_replaced_by_full_write',
        toolName: 'write_file',
        mixedLineEndings:
          initialContent.includes('\r\n') && /(^|[^\r])\n/.test(initialContent),
        noFinalNewline: !initialContent.endsWith('\n'),
      },
      'write_file sent the whole file because its patch did not apply to the current content',
    )
    return promptSuccess({
      tool: 'write_file' as const,
      path,
      content: updatedContentOriginalLineEndings,
      patch: undefined,
      messages: [],
    })
  }

  return promptSuccess({
    tool: 'write_file' as const,
    path,
    content: updatedContentOriginalLineEndings,
    patch: patchOriginalLineEndings,
    messages: [],
  })
}

/**
 * The patch in the file's own line ending. jsdiff's "\ No newline at end of
 * file" marker, and the line just before it, keep a bare `\n`: given CRLF
 * there, every patch for a CRLF file without a final newline failed to apply.
 */
function withPatchLineEndings(patch: string, lineEnding: string) {
  if (lineEnding === '\n') return patch
  const lines = patch.split('\n')
  return lines
    .map((line, i) => {
      if (i === lines.length - 1) return line
      const ending =
        line.startsWith('\\') || lines[i + 1].startsWith('\\')
          ? '\n'
          : lineEnding
      return line + ending
    })
    .join('')
}
