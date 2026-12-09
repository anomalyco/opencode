import z from 'zod/v4'

import { gravityIndexInputSchema } from '../../../types/gravity-index'
import { jsonToolResultSchema } from '../utils'
import { jsonObjectSchema } from '../../../types/json'

import type { $ToolParams } from '../../constants'

const toolName = 'gravity_index'
const endsAgentStep = true

// The link and key rules were also bullets in each root's system
// prompt; they are here once, next to the tool.
const description = `
Find and set up third-party services (database, auth, payments, email, hosting and more).
Actions:
- search: get a recommendation with install steps, env vars and a setup link. Use it before you choose a service. Choose one service.
- browse, list_categories: list services.
- get_service: details for a slug from a result. Do not guess slugs.
- provision: make the user's account on the service and get credentials. Ask the user first, and call it only after a clear yes. The account uses their Freebuff email. Write the credentials to the env file once and never show the values. If it fails, use the setup link.
Setup link: show it only with render_ui, as a gravity_index link reference (search_id and service_slug). Never write the URL yourself or use the vendor homepage.
Tell the user the env var names to set. Never commit or repeat a key. Do not mention Gravity or search ids to the user.
Do the install steps you can do yourself.
`.trim()

export const gravityIndexParams = {
  toolName,
  endsAgentStep,
  description,
  inputSchema: gravityIndexInputSchema,
  outputSchema: jsonToolResultSchema(
    z.union([
      jsonObjectSchema,
      z.object({
        errorMessage: z.string(),
      }),
    ]),
  ),
} satisfies $ToolParams
