import z from 'zod/v4'

import { jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'list_directory'
const endsAgentStep = true
const inputSchema = z.object({
  path: z.string().describe('Path from the project root.'),
})
const description = `List the files and folders in a folder.`

export const listDirectoryParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(
    z.union([
      z.object({
        files: z.array(z.string()).describe('Array of file names'),
        directories: z.array(z.string()).describe('Array of directory names'),
        path: z.string().describe('The directory path that was listed'),
      }),
      z.object({
        errorMessage: z.string(),
      }),
    ]),
  ),
} satisfies $ToolParams
