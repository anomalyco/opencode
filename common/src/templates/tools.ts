import { z } from 'zod/v4'

import { TEMPLATE_ID } from './catalog'

/**
 * The agent's template tools, shared by Desktop and Cloud exactly as the Sites
 * tools are (`common/src/sites/tools.ts`): one spec here, a runtime adapter in
 * each harness. `template_list` is read-only and allowed in plan mode;
 * `template_apply` writes into the workspace and is build-mode only.
 */
export type TemplateToolSpec = {
  name: string
  description: string
  shape: z.ZodRawShape
}

export const TEMPLATE_ARGS = {
  id: z.string().regex(TEMPLATE_ID),
}

export const TEMPLATE_READ_TOOLS = new Set(['template_list'])

export const TEMPLATE_TOOL_SPECS: TemplateToolSpec[] = [
  {
    name: 'template_list',
    description:
      'List the starter templates for an empty project. Check the workspace first: it may already have code.',
    shape: {},
  },
  {
    name: 'template_apply',
    description:
      'Install a template into an empty project. Use it only when the user asked for one or the request clearly fits one. Then read its README.md, change it to fit the request, and tell the user which template you used.',
    shape: { id: TEMPLATE_ARGS.id },
  },
]
