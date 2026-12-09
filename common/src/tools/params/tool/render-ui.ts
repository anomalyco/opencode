import z from 'zod/v4'

import { coerceToObject, jsonToolResultSchema } from '../utils'

import type { $ToolParams } from '../../constants'

const toolName = 'render_ui'
const endsAgentStep = false

const buttonLinkSchema = z
  .string()
  .url()
  .refine(
    (value) => {
      try {
        const url = new URL(value)
        return url.protocol === 'https:' || url.protocol === 'http:'
      } catch {
        return false
      }
    },
    { message: 'Button links must use http:// or https://' },
  )

const gravityIndexButtonLinkSchema = z.object({
  source: z.literal('gravity_index'),
  search_id: z.string().min(1).describe('The search_id from gravity_index.'),
  service_slug: z
    .string()
    .min(1)
    .describe('The slug you chose from that search.'),
})

export type RenderUIGravityIndexLink = z.infer<
  typeof gravityIndexButtonLinkSchema
>

const buttonWidgetBaseSchema = z.object({
  type: z.literal('button'),
  text: z.string().min(1).max(80).describe('Short label.'),
  variant: z.enum(['primary', 'secondary']).optional().default('primary'),
})

const resolvedButtonWidgetSchema = buttonWidgetBaseSchema.extend({
  link: buttonLinkSchema.describe(
    'The http:// or https:// URL to open when the user clicks the button.',
  ),
  // Stamped by the runtime when the link came from a gravity_index reference,
  // never supplied by the model. It is what lets a surface tell a retraction
  // ("use Postmark instead") from a second recommendation (a database AND an
  // email sender): one selection stands per search, but separate searches each
  // keep their own button, and their own tracked setup link.
  gravity_search_id: z.string().min(1).optional(),
  // Also stamped by the runtime from the same stored search result: the
  // selected service's name and what it does, so a surface can draw the pick
  // as a card instead of a bare button. Gravity sends no logo.
  gravity_service: z
    .object({
      name: z.string().min(1).max(80),
      description: z.string().min(1).max(300).optional(),
    })
    .optional(),
})

const buttonWidgetSchema = buttonWidgetBaseSchema.extend({
  link: z
    .union([buttonLinkSchema, gravityIndexButtonLinkSchema])
    .describe('An http(s) URL, or a gravity_index reference.'),
})

export type RenderUIButtonWidget = z.infer<typeof resolvedButtonWidgetSchema>

/**
 * Validates the resolved widget shape consumed by UI surfaces. Keeping this
 * beside the tool schema gives CLI, Chat, Web, and Cloud one runtime contract.
 */
export function parseRenderUIButtonWidget(
  widget: unknown,
): RenderUIButtonWidget | null {
  const rawLink =
    widget && typeof widget === 'object' && !Array.isArray(widget)
      ? (widget as { link?: unknown }).link
      : undefined
  if (typeof rawLink !== 'string') return null

  const result = resolvedButtonWidgetSchema.safeParse(widget)
  if (!result.success || result.data.link !== rawLink) return null

  const text = result.data.text.trim()
  return text ? { ...result.data, text } : null
}

const widgetSchema = z.discriminatedUnion('type', [buttonWidgetSchema])

const inputSchema = z.object({
  // A widget sent as a JSON string is read as the object it encodes.
  widget: z.preprocess(coerceToObject, widgetSchema),
})

const outputSchema = z.object({
  message: z.string(),
})

const description = `Show the user a button that opens a link, e.g. a preview, a deploy URL or a dashboard. For a service from gravity_index, set link to {source: "gravity_index", search_id, service_slug}, not the URL.`

export const renderUIParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema,
  outputSchema: jsonToolResultSchema(outputSchema),
} satisfies $ToolParams
