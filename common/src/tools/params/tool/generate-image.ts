import z from 'zod/v4'

import { jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

/**
 * Every size is about one megapixel, FLUX's native resolution, and one of the
 * sizes Luminal's FLUX.2 Klein accepts (it refuses any other). The model picks
 * a shape, never a pixel count, so the per-image cost stays fixed.
 */
export const GENERATE_IMAGE_SIZES = {
  '1:1': { width: 1024, height: 1024 },
  '16:9': { width: 1392, height: 752 },
  '9:16': { width: 752, height: 1392 },
  '4:3': { width: 1184, height: 880 },
  '3:4': { width: 880, height: 1184 },
  '3:2': { width: 1248, height: 832 },
  '2:3': { width: 832, height: 1248 },
  '21:9': { width: 1568, height: 672 },
  '9:21': { width: 672, height: 1568 },
} as const

export type GenerateImageAspectRatio = keyof typeof GENERATE_IMAGE_SIZES

export const GENERATE_IMAGE_ASPECT_RATIOS = Object.keys(
  GENERATE_IMAGE_SIZES,
) as [GenerateImageAspectRatio, ...GenerateImageAspectRatio[]]

export const GENERATE_IMAGE_MAX_PROMPT_CHARS = 2000
export const GENERATE_IMAGE_MAX_URL_CHARS = 2048

/**
 * How long the route waits on a Klein job before answering. Klein usually
 * takes seconds but has run 15 s to 3.5 min under load, and every job we stop
 * waiting on is still billed, so wait as long as the edge allows: Cloudflare,
 * which proxies www.codebuff.com, answers 524 when an origin sends no headers
 * for 100 s. The client waits longer than the route, so the route's answer,
 * not a client timeout and a paid resubmit, ends the call.
 */
export const GENERATE_IMAGE_DEADLINE_MS = 95_000
export const GENERATE_IMAGE_CLIENT_TIMEOUT_MS = GENERATE_IMAGE_DEADLINE_MS + 10_000
/** How long the client keeps resuming one job (Klein has run 3.5 min). */
export const GENERATE_IMAGE_MAX_WAIT_MS = 5 * 60_000

const toolName = 'generate_image'
const endsAgentStep = true
const inputSchema = z.object({
  prompt: z
    .string()
    .trim()
    .min(1)
    .max(GENERATE_IMAGE_MAX_PROMPT_CHARS)
    .describe('Subject, setting, style, colors and light.'),
  aspect_ratio: z
    .enum(GENERATE_IMAGE_ASPECT_RATIOS)
    .optional()
    .describe(
      `Default 1:1. ${Object.entries(GENERATE_IMAGE_SIZES)
        .map(([ratio, { width, height }]) => `${ratio} ${width}x${height}`)
        .join(', ')}.`,
    ),
  image_url: z
    .string()
    .trim()
    .max(GENERATE_IMAGE_MAX_URL_CHARS)
    .startsWith('https://')
    .optional()
    .describe(
      'To edit a picture: its https link. Say in prompt what to change and keep.',
    ),
})

const description = `Make or edit one image (about 1 megapixel). Use it only when the task needs new images. Returns a JPEG link. To use it in a project, download it with curl and use the local file, not the link. Do not make text, logos or exact layouts with it.`

export const generateImageParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(
    z.union([
      z.object({
        url: z.string(),
        width: z.number(),
        height: z.number(),
      }),
      z.object({
        errorMessage: z.string(),
      }),
    ]),
  ),
} satisfies $ToolParams
